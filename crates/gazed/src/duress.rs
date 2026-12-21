// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use image::{GenericImageView, Rgb, RgbImage};
use nalgebra::{Matrix3, Vector3};
use ndarray::Array4;
use ort::{session::Session, value::TensorRef};

use gaze_core::config::InferenceConfig;
use gaze_vision::inference::{ModelFile, create_session};

use crate::users::UserDatabase;

pub const DURESS_DIR: &str = "/var/lib/gaze/duress";

const INPUT_SIZE: u32 = 32;
// Intel's demo crops 1.8x the corner-to-corner eye width, which is about 0.8x the
// distance between eye centres; a tighter crop clips the corners and the lids.
const EYE_CROP_IPD_RATIO: f32 = 0.8;
const MAX_SUPERSAMPLE: u32 = 8;
const STRETCH_CLIP_PERCENT: u32 = 2;
// Caps how far a flat crop is stretched, so sensor noise does not become eye detail.
const MAX_STRETCH_GAIN: f32 = 8.0;
// Stretching an already well exposed crop made closed eyes read as open more often.
const STRETCH_MAX_RANGE: f32 = 160.0;
const PIXEL_MEAN: f32 = 127.0;
const PIXEL_SCALE: f32 = 255.0;
const CLOSED_CLASS: usize = 0;
const CLASS_COUNT: usize = 2;

const MAX_CLOSED_GAP: Duration = Duration::from_millis(500);
// A held wink far from the camera still reads open on some frames, so one open frame
// must not unlock; the attention check uses the same run length for the same reason.
const OPEN_FRAMES_TO_UNLOCK: u32 = 3;

pub struct EyeStateClassifier {
    session: Session,
}

impl EyeStateClassifier {
    pub fn new_with_inference(
        model_path: &ModelFile,
        inference: &InferenceConfig,
    ) -> anyhow::Result<Self> {
        let (session, _) = create_session(model_path, inference)?;
        Ok(Self { session })
    }

    fn eye_transform(eye: (f32, f32), axis: (f32, f32)) -> Option<Matrix3<f32>> {
        let (dx, dy) = if axis.0 < 0.0 {
            (-axis.0, -axis.1)
        } else {
            axis
        };
        let ipd = dx.hypot(dy);
        let side = ipd * EYE_CROP_IPD_RATIO;
        if !side.is_finite() || side <= f32::EPSILON || !eye.0.is_finite() || !eye.1.is_finite() {
            return None;
        }
        let scale = INPUT_SIZE as f32 / side;
        let cos = dx / ipd * scale;
        let sin = dy / ipd * scale;
        let half = INPUT_SIZE as f32 / 2.0;
        Some(Matrix3::new(
            cos,
            sin,
            half - cos * eye.0 - sin * eye.1,
            -sin,
            cos,
            half + sin * eye.0 - cos * eye.1,
            0.0,
            0.0,
            1.0,
        ))
    }

    fn bilinear(img: &impl GenericImageView<Pixel = Rgb<u8>>, x: f32, y: f32) -> [f32; 3] {
        let (max_x, max_y) = (img.width() - 1, img.height() - 1);
        let x = x.clamp(0.0, max_x as f32);
        let y = y.clamp(0.0, max_y as f32);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (x0, y0) = (x0 as u32, y0 as u32);
        let (x1, y1) = ((x0 + 1).min(max_x), (y0 + 1).min(max_y));
        let pixel = |x, y| img.get_pixel(x, y).0.map(f32::from);
        let (a, b, c, d) = (pixel(x0, y0), pixel(x1, y0), pixel(x0, y1), pixel(x1, y1));
        std::array::from_fn(|k| {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bottom = c[k] + (d[k] - c[k]) * fx;
            top + (bottom - top) * fy
        })
    }

    // Nearest-neighbour sampling drops the thin lid and lash edges the model keys on
    // when a large eye is shrunk to 32px, so each output pixel averages its footprint.
    fn sample_crop(
        img: &impl GenericImageView<Pixel = Rgb<u8>>,
        transform: &Matrix3<f32>,
    ) -> Option<RgbImage> {
        if img.width() == 0 || img.height() == 0 {
            return None;
        }
        let inv = transform.try_inverse()?;
        let footprint = inv[(0, 0)].hypot(inv[(1, 0)]);
        let taps = (footprint.ceil() as u32).clamp(1, MAX_SUPERSAMPLE);
        let weight = (taps * taps) as f32;
        let mut crop = RgbImage::new(INPUT_SIZE, INPUT_SIZE);
        for (x, y, out) in crop.enumerate_pixels_mut() {
            let mut sum = [0.0f32; 3];
            for j in 0..taps {
                for i in 0..taps {
                    let u = x as f32 + (i as f32 + 0.5) / taps as f32;
                    let v = y as f32 + (j as f32 + 0.5) / taps as f32;
                    let src = inv * Vector3::new(u, v, 1.0);
                    let sample = Self::bilinear(img, src.x, src.y);
                    for (total, value) in sum.iter_mut().zip(sample) {
                        *total += value;
                    }
                }
            }
            *out = Rgb(sum.map(|total| (total / weight).round().clamp(0.0, 255.0) as u8));
        }
        Some(crop)
    }

    fn level_at(histogram: &[u32; 256], rank: u32) -> f32 {
        let mut seen = 0;
        for (level, &count) in histogram.iter().enumerate() {
            seen += count;
            if seen > rank {
                return level as f32;
            }
        }
        255.0
    }

    // An underexposed eye is a nearly flat patch after the fixed 127/255 scaling, and
    // the model then calls most closed eyes open, which defeats duress and attention.
    fn stretch_contrast(crop: &mut RgbImage) {
        let mut histogram = [0u32; 256];
        for &value in crop.as_raw() {
            histogram[value as usize] += 1;
        }
        let total = crop.as_raw().len() as u32;
        let clip = total * STRETCH_CLIP_PERCENT / 100;
        let low = Self::level_at(&histogram, clip);
        let high = Self::level_at(&histogram, total - 1 - clip);
        if high - low >= STRETCH_MAX_RANGE {
            return;
        }
        let gain = 255.0 / (high - low).max(255.0 / MAX_STRETCH_GAIN);
        let mid = (low + high) / 2.0;
        for value in crop.iter_mut() {
            *value = ((*value as f32 - mid) * gain + 127.5)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }

    fn eye_crop(
        img: &impl GenericImageView<Pixel = Rgb<u8>>,
        eye: (f32, f32),
        axis: (f32, f32),
    ) -> Option<RgbImage> {
        let transform = Self::eye_transform(eye, axis)?;
        let mut crop = Self::sample_crop(img, &transform)?;
        Self::stretch_contrast(&mut crop);
        Some(crop)
    }

    fn pre_process(crop: &RgbImage) -> Array4<f32> {
        let size = INPUT_SIZE as usize;
        let plane_len = size * size;
        let mut tensor = Array4::<f32>::zeros((1, 3, size, size));
        let data = tensor
            .as_slice_mut()
            .expect("preprocess tensor should be contiguous");

        for (x, y, p) in crop.enumerate_pixels() {
            let idx = y as usize * size + x as usize;
            data[idx] = (p[2] as f32 - PIXEL_MEAN) / PIXEL_SCALE;
            data[plane_len + idx] = (p[1] as f32 - PIXEL_MEAN) / PIXEL_SCALE;
            data[2 * plane_len + idx] = (p[0] as f32 - PIXEL_MEAN) / PIXEL_SCALE;
        }
        tensor
    }

    fn closed_probability_from_output(data: &[f32]) -> anyhow::Result<f32> {
        if data.len() != CLASS_COUNT {
            anyhow::bail!(
                "eye-state model produced {} scores, expected {CLASS_COUNT}",
                data.len()
            );
        }
        let closed = data[CLOSED_CLASS];
        if !closed.is_finite() {
            anyhow::bail!("eye-state model produced a non-finite score");
        }
        Ok(closed.clamp(0.0, 1.0))
    }

    pub fn closed_probabilities(
        &mut self,
        img: &impl GenericImageView<Pixel = Rgb<u8>>,
        eyes: [(f32, f32); 2],
    ) -> anyhow::Result<[f32; 2]> {
        let axis = (eyes[1].0 - eyes[0].0, eyes[1].1 - eyes[0].1);
        let mut probabilities = [0.0; 2];
        for (eye, probability) in eyes.into_iter().zip(probabilities.iter_mut()) {
            let crop = Self::eye_crop(img, eye, axis)
                .ok_or_else(|| anyhow::anyhow!("degenerate eye landmarks"))?;
            let tensor = Self::pre_process(&crop);
            let inputs = ort::inputs![TensorRef::from_array_view(&tensor)?];
            let outputs = self.session.run(inputs)?;
            let (_shape, data) = outputs[0].try_extract_tensor::<f32>()?;
            *probability = Self::closed_probability_from_output(data)?;
        }
        Ok(probabilities)
    }
}

pub fn any_eye_closed(probabilities: [f32; 2], threshold: f32) -> bool {
    probabilities.iter().any(|p| *p >= threshold)
}

pub struct DuressTracker {
    hold: Duration,
    closed_since: Option<Instant>,
    last_closed: Option<Instant>,
    open_streak: u32,
}

impl DuressTracker {
    pub fn new(hold: Duration) -> Self {
        Self {
            hold,
            closed_since: None,
            last_closed: None,
            open_streak: 0,
        }
    }

    pub fn observe(&mut self, closed: bool, now: Instant) -> bool {
        if !closed {
            self.closed_since = None;
            self.last_closed = None;
            self.open_streak = self.open_streak.saturating_add(1);
            return false;
        }
        self.open_streak = 0;
        let continues = self
            .last_closed
            .is_some_and(|last| now.saturating_duration_since(last) <= MAX_CLOSED_GAP);
        if !continues {
            self.closed_since = Some(now);
        }
        self.last_closed = Some(now);
        self.closed_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.hold)
    }

    pub fn open_confirmed(&self) -> bool {
        self.open_streak >= OPEN_FRAMES_TO_UNLOCK
    }
}

pub struct DuressLockout {
    dir: PathBuf,
    locked: Mutex<HashSet<String>>,
}

impl DuressLockout {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            locked: Mutex::new(HashSet::new()),
        }
    }

    fn marker(&self, username: &str) -> anyhow::Result<PathBuf> {
        UserDatabase::validate_username(username).map_err(|e| anyhow::anyhow!(e.to_string()))?;
        Ok(self.dir.join(username))
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.locked.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_locked(&self, username: &str) -> bool {
        if self.memory().contains(username) {
            return true;
        }
        let Ok(marker) = self.marker(username) else {
            return true;
        };
        match std::fs::symlink_metadata(&marker) {
            Ok(_) => true,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    pub fn lock(&self, username: &str) -> anyhow::Result<()> {
        let mut locked = self.memory();
        locked.insert(username.to_string());
        let marker = self.marker(username)?;
        crate::models::ensure_private_dir(&self.dir)?;
        if let Some(parent) = self.dir.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&marker)?
            .sync_all()?;
        std::fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    pub fn clear(&self, username: &str) -> anyhow::Result<bool> {
        let mut locked = self.memory();
        let marker = self.marker(username)?;
        match std::fs::remove_file(&marker) {
            Ok(()) => {
                if let Err(error) = std::fs::File::open(&self.dir).and_then(|dir| dir.sync_all()) {
                    locked.insert(username.to_string());
                    return Err(error.into());
                }
                locked.remove(username);
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if self.dir.exists() {
                    std::fs::File::open(&self.dir)?.sync_all()?;
                }
                Ok(locked.remove(username))
            }
            Err(e) => {
                locked.insert(username.to_string());
                Err(e.into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn pre_process_outputs_nchw_bgr_scaled_around_127() {
        let crop = RgbImage::from_pixel(INPUT_SIZE, INPUT_SIZE, Rgb([255, 127, 0]));
        let tensor = EyeStateClassifier::pre_process(&crop);
        assert_eq!(tensor.shape(), &[1, 3, 32, 32]);
        assert!((tensor[[0, 0, 0, 0]] - (-127.0 / 255.0)).abs() < 1e-6);
        assert!(tensor[[0, 1, 0, 0]].abs() < 1e-6);
        assert!((tensor[[0, 2, 0, 0]] - (128.0 / 255.0)).abs() < 1e-6);
    }

    fn mapped(transform: &Matrix3<f32>, x: f32, y: f32) -> (f32, f32) {
        let p = transform * Vector3::new(x, y, 1.0);
        (p.x, p.y)
    }

    fn near(actual: (f32, f32), expected: (f32, f32)) -> bool {
        (actual.0 - expected.0).abs() < 1e-3 && (actual.1 - expected.1).abs() < 1e-3
    }

    #[test]
    fn eye_transform_centres_a_square_of_eight_tenths_ipd_on_the_eye() {
        let transform = EyeStateClassifier::eye_transform((100.0, 50.0), (64.0, 0.0)).unwrap();
        assert!(near(mapped(&transform, 100.0, 50.0), (16.0, 16.0)));
        assert!(near(mapped(&transform, 125.6, 75.6), (32.0, 32.0)));
    }

    #[test]
    fn eye_transform_levels_a_rolled_eye_line() {
        let transform = EyeStateClassifier::eye_transform((100.0, 50.0), (0.0, 64.0)).unwrap();
        assert!(near(mapped(&transform, 100.0, 50.0), (16.0, 16.0)));
        assert!(near(mapped(&transform, 100.0, 75.6), (32.0, 16.0)));
        assert!(near(mapped(&transform, 125.6, 50.0), (16.0, 0.0)));
    }

    #[test]
    fn eye_transform_ignores_the_landmark_order() {
        let forward = EyeStateClassifier::eye_transform((100.0, 50.0), (60.0, 8.0)).unwrap();
        let reversed = EyeStateClassifier::eye_transform((100.0, 50.0), (-60.0, -8.0)).unwrap();
        assert!((forward - reversed).abs().max() < 1e-6);
    }

    #[test]
    fn eye_transform_rejects_degenerate_landmarks() {
        assert!(EyeStateClassifier::eye_transform((10.0, 10.0), (0.0, 0.0)).is_none());
        assert!(EyeStateClassifier::eye_transform((f32::NAN, 10.0), (40.0, 0.0)).is_none());
        assert!(EyeStateClassifier::eye_transform((10.0, 10.0), (f32::INFINITY, 0.0)).is_none());
        assert!(EyeStateClassifier::eye_transform((10.0, 10.0), (f32::NAN, 1.0)).is_none());
    }

    #[test]
    fn sample_crop_averages_detail_finer_than_an_output_pixel() {
        let img = RgbImage::from_fn(400, 200, |x, _| Rgb([if x % 2 == 0 { 0 } else { 255 }; 3]));
        let transform = EyeStateClassifier::eye_transform((200.0, 100.0), (160.0, 0.0)).unwrap();
        let crop = EyeStateClassifier::sample_crop(&img, &transform).unwrap();
        assert_eq!(crop.dimensions(), (INPUT_SIZE, INPUT_SIZE));
        assert!(crop.as_raw().iter().all(|v| (120..=135).contains(v)));
    }

    #[test]
    fn sample_crop_clamps_at_the_frame_edge() {
        let img = RgbImage::from_pixel(20, 20, Rgb([90, 90, 90]));
        let transform = EyeStateClassifier::eye_transform((1.0, 1.0), (30.0, 0.0)).unwrap();
        let crop = EyeStateClassifier::sample_crop(&img, &transform).unwrap();
        assert!(crop.as_raw().iter().all(|&v| v == 90));
        let empty = RgbImage::new(0, 0);
        assert!(EyeStateClassifier::sample_crop(&empty, &transform).is_none());
    }

    #[test]
    fn stretch_contrast_spreads_a_dark_crop_over_the_full_range() {
        let mut crop = RgbImage::from_fn(INPUT_SIZE, INPUT_SIZE, |x, _| {
            Rgb([(20 + x * 40 / (INPUT_SIZE - 1)) as u8; 3])
        });
        EyeStateClassifier::stretch_contrast(&mut crop);
        assert_eq!(crop.as_raw().iter().min(), Some(&0));
        assert_eq!(crop.as_raw().iter().max(), Some(&255));
    }

    #[test]
    fn stretch_contrast_limits_the_gain_on_a_flat_crop() {
        let mut flat = RgbImage::from_pixel(INPUT_SIZE, INPUT_SIZE, Rgb([80, 80, 80]));
        EyeStateClassifier::stretch_contrast(&mut flat);
        assert!(flat.as_raw().iter().all(|&v| v == 128));

        let mut faint = RgbImage::from_fn(INPUT_SIZE, INPUT_SIZE, |x, _| {
            Rgb([if x < INPUT_SIZE / 2 { 80 } else { 84 }; 3])
        });
        EyeStateClassifier::stretch_contrast(&mut faint);
        let spread = crop_spread(&faint);
        assert!(spread <= (4.0 * MAX_STRETCH_GAIN).ceil() as u8 + 1);
    }

    #[test]
    fn stretch_contrast_leaves_a_well_exposed_crop_alone() {
        let original = RgbImage::from_fn(INPUT_SIZE, INPUT_SIZE, |x, _| {
            Rgb([(30 + x * 190 / (INPUT_SIZE - 1)) as u8; 3])
        });
        let mut crop = original.clone();
        EyeStateClassifier::stretch_contrast(&mut crop);
        assert_eq!(crop, original);
    }

    fn crop_spread(crop: &RgbImage) -> u8 {
        let raw = crop.as_raw();
        raw.iter().max().unwrap() - raw.iter().min().unwrap()
    }

    #[test]
    fn closed_probability_reads_the_first_class() {
        let p = EyeStateClassifier::closed_probability_from_output(&[0.93, 0.07]).unwrap();
        assert!((p - 0.93).abs() < 1e-6);
        assert!(EyeStateClassifier::closed_probability_from_output(&[0.5]).is_err());
        assert!(EyeStateClassifier::closed_probability_from_output(&[f32::NAN, 0.5]).is_err());
    }

    #[test]
    fn either_closed_eye_counts() {
        assert!(any_eye_closed([0.95, 0.01], 0.9));
        assert!(any_eye_closed([0.01, 0.92], 0.9));
        assert!(!any_eye_closed([0.4, 0.89], 0.9));
    }

    #[test]
    fn a_blink_never_reaches_the_hold() {
        let start = Instant::now();
        let mut tracker = DuressTracker::new(Duration::from_millis(600));
        assert!(!tracker.observe(true, start));
        assert!(!tracker.observe(true, start + Duration::from_millis(200)));
        assert!(!tracker.observe(false, start + Duration::from_millis(250)));
        assert!(!tracker.observe(true, start + Duration::from_millis(300)));
        assert!(!tracker.observe(true, start + Duration::from_millis(800)));
    }

    #[test]
    fn a_held_closure_trips_after_the_hold() {
        let start = Instant::now();
        let mut tracker = DuressTracker::new(Duration::from_millis(600));
        for ms in (0..600).step_by(100) {
            assert!(!tracker.observe(true, start + Duration::from_millis(ms)));
        }
        assert!(tracker.observe(true, start + Duration::from_millis(600)));
    }

    #[test]
    fn a_long_gap_restarts_the_hold() {
        let start = Instant::now();
        let mut tracker = DuressTracker::new(Duration::from_millis(600));
        assert!(!tracker.observe(true, start));
        assert!(!tracker.observe(true, start + Duration::from_millis(2000)));
        assert!(!tracker.observe(true, start + Duration::from_millis(2300)));
        assert!(tracker.observe(true, start + Duration::from_millis(2600)));
    }

    #[test]
    fn unlocking_needs_a_run_of_open_frames() {
        let start = Instant::now();
        let mut tracker = DuressTracker::new(Duration::from_millis(600));
        assert!(!tracker.open_confirmed());
        for frame in 1..OPEN_FRAMES_TO_UNLOCK {
            tracker.observe(false, start + Duration::from_millis(u64::from(frame) * 33));
            assert!(!tracker.open_confirmed());
        }
        tracker.observe(false, start + Duration::from_millis(100));
        assert!(tracker.open_confirmed());
    }

    #[test]
    fn a_closed_frame_restarts_the_open_run() {
        let start = Instant::now();
        let mut tracker = DuressTracker::new(Duration::from_millis(600));
        for ms in [0, 33, 66] {
            tracker.observe(false, start + Duration::from_millis(ms));
        }
        assert!(tracker.open_confirmed());
        assert!(!tracker.observe(true, start + Duration::from_millis(100)));
        assert!(!tracker.open_confirmed());
        tracker.observe(false, start + Duration::from_millis(133));
        assert!(!tracker.open_confirmed());
    }

    #[test]
    fn a_zero_hold_trips_on_the_first_closed_frame() {
        let mut tracker = DuressTracker::new(Duration::ZERO);
        assert!(tracker.observe(true, Instant::now()));
    }

    #[test]
    fn lockout_persists_across_instances_until_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("duress");
        let lockout = DuressLockout::new(&dir);
        assert!(!lockout.is_locked("alice"));

        lockout.lock("alice").unwrap();
        assert!(lockout.is_locked("alice"));
        assert!(!lockout.is_locked("bob"));
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        let reloaded = DuressLockout::new(&dir);
        assert!(reloaded.is_locked("alice"));
        assert!(reloaded.clear("alice").unwrap());
        assert!(!reloaded.is_locked("alice"));
        assert!(!reloaded.clear("alice").unwrap());
    }

    #[test]
    fn lockout_rejects_path_tricks_and_fails_closed_on_them() {
        let temp = tempfile::tempdir().unwrap();
        let lockout = DuressLockout::new(temp.path().join("duress"));
        assert!(lockout.lock("../etc").is_err());
        assert!(lockout.is_locked("../etc"));
        assert!(lockout.clear("a/b").is_err());
    }

    #[test]
    fn lockout_holds_in_memory_when_the_directory_is_unwritable() {
        let temp = tempfile::tempdir().unwrap();
        let blocker = temp.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let lockout = DuressLockout::new(blocker.join("duress"));
        assert!(lockout.lock("alice").is_err());
        assert!(lockout.is_locked("alice"));
    }
}
