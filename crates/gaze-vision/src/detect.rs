// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-FileCopyrightText: 2026 Hamza Gouda
// SPDX-License-Identifier: GPL-3.0-or-later

use opencv::core::Mat;
use opencv::prelude::*;
use ort::{session::Session, value::TensorRef};
use std::fmt;

use crate::inference::{InferenceRuntime, ModelFile, create_session};
use gaze_core::config::InferenceConfig;

#[derive(Debug)]
pub enum DetectError {
    InitFailed(String),
    ImageProcessing(opencv::Error),
    Io(std::io::Error),
    OrtSession(ort::Error),
    NoFacesDetected,
    InferenceFailed(String),
}

impl fmt::Display for DetectError {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InitFailed(msg) => write!(fmt, "detector init failed: {msg}"),
            Self::ImageProcessing(err) => write!(fmt, "image processing: {err}"),
            Self::Io(err) => write!(fmt, "IO: {err}"),
            Self::OrtSession(err) => write!(fmt, "ORT session: {err}"),
            Self::NoFacesDetected => write!(fmt, "no faces detected"),
            Self::InferenceFailed(msg) => write!(fmt, "inference failed: {msg}"),
        }
    }
}

impl std::error::Error for DetectError {}

impl From<opencv::Error> for DetectError {
    fn from(err: opencv::Error) -> Self {
        Self::ImageProcessing(err)
    }
}

impl From<std::io::Error> for DetectError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<ort::Error> for DetectError {
    fn from(err: ort::Error) -> Self {
        Self::OrtSession(err)
    }
}

pub type DetectResult = (ndarray::Array2<f32>, Option<ndarray::Array3<f32>>, Mat);

pub struct FaceDetector {
    session: Session,
    inference_runtime: InferenceRuntime,
    input_size: (usize, usize), // (width, height)
    conf_threshold: f32,
    iou_threshold: f32,
    resized_buf: Mat,
    input_buf: ndarray::Array4<f32>,
}

impl FaceDetector {
    pub fn new_with_inference(
        model_path: &ModelFile,
        inference: &InferenceConfig,
    ) -> Result<Self, DetectError> {
        let (session, inference_runtime) = create_session(model_path, inference)
            .map_err(|error| DetectError::InitFailed(format!("{error:#}")))?;
        let input_size = (320, 320);

        Ok(Self {
            session,
            inference_runtime,
            input_size,
            conf_threshold: 0.1,
            iou_threshold: 0.4,
            resized_buf: Mat::default(),
            input_buf: ndarray::Array4::<f32>::zeros((1, 3, input_size.1, input_size.0)),
        })
    }

    pub fn inference_runtime(&self) -> &InferenceRuntime {
        &self.inference_runtime
    }

    pub fn pad_to_square(img: &Mat) -> Result<Mat, DetectError> {
        use opencv::core;
        let width = img.cols();
        let height = img.rows();
        let max_dim = width.max(height);
        let mut padded = Mat::default();

        let top = (max_dim - height) / 2;
        let bottom = max_dim - height - top;
        let left = (max_dim - width) / 2;
        let right = max_dim - width - left;

        opencv::core::copy_make_border(
            img,
            &mut padded,
            top,
            bottom,
            left,
            right,
            opencv::core::BORDER_CONSTANT,
            core::Scalar::all(0.0),
        )?;
        Ok(padded)
    }

    fn pre_process_into(
        mat_square: &Mat,
        input_size: (usize, usize),
        mat_resized: &mut Mat,
        input_array: &mut ndarray::Array4<f32>,
    ) -> Result<(), DetectError> {
        let (w, h) = input_size;
        opencv::imgproc::resize(
            mat_square,
            mat_resized,
            opencv::core::Size::new(w as i32, h as i32),
            0.0,
            0.0,
            opencv::imgproc::INTER_LINEAR,
        )?;

        let plane_len = h * w;
        if input_array.shape() != [1, 3, h, w] {
            *input_array = ndarray::Array4::<f32>::zeros((1, 3, h, w));
        }
        let data = input_array.as_slice_mut().expect("contiguous ndarray");
        let mat_data = mat_resized.data_bytes()?;
        let channels = mat_resized.channels() as usize;
        if !matches!(channels, 3 | 4) {
            return Err(DetectError::InferenceFailed(format!(
                "expected a 3 or 4 channel frame, got {channels}"
            )));
        }
        if mat_data.len() != plane_len * channels {
            return Err(DetectError::InferenceFailed(format!(
                "resized image data length {} does not match plane length {}",
                mat_data.len(),
                plane_len * channels
            )));
        }

        for (idx, pixel) in mat_data.chunks_exact(channels).enumerate() {
            data[idx] = (pixel[2] as f32 - 127.5) / 128.0;
            data[plane_len + idx] = (pixel[1] as f32 - 127.5) / 128.0;
            data[2 * plane_len + idx] = (pixel[0] as f32 - 127.5) / 128.0;
        }
        Ok(())
    }

    #[cfg(test)]
    fn pre_process(
        mat_square: &Mat,
        input_size: (usize, usize),
    ) -> Result<ndarray::Array4<f32>, DetectError> {
        let mut mat_resized = Mat::default();
        let mut input_array = ndarray::Array4::<f32>::zeros((1, 3, input_size.1, input_size.0));
        Self::pre_process_into(mat_square, input_size, &mut mat_resized, &mut input_array)?;
        Ok(input_array)
    }

    pub fn detect_with_color(
        &mut self,
        img: &Mat,
        expect_monochrome: bool,
    ) -> Result<DetectResult, DetectError> {
        let mat_square = Self::pad_to_square(img)?;
        Self::pre_process_into(
            &mat_square,
            self.input_size,
            &mut self.resized_buf,
            &mut self.input_buf,
        )?;
        let (w, h) = self.input_size;

        let inputs = ort::inputs![TensorRef::from_array_view(&self.input_buf)?];
        let outputs = self.session.run(inputs)?;

        let num_outputs = outputs.len();
        if num_outputs != 9 && num_outputs != 6 {
            return Err(DetectError::InferenceFailed(format!(
                "expected 6 or 9 model outputs, got {}",
                num_outputs
            )));
        }

        // SCRFD emits one tensor per stride per head, laid out as scores, then boxes, then
        // optional keypoints, so head `i` for a stride lives at i, i+3 and i+6. Two anchors a cell.
        let has_kps = num_outputs == 9;
        let strides = [8, 16, 32];
        let num_anchors = 2;

        let mut candidate_boxes = Vec::new();
        let mut candidate_scores = Vec::new();
        let mut candidate_kps = Vec::new();

        for (i, stride) in strides.iter().enumerate() {
            let grid_w = w / stride;
            let grid_h = h / stride;

            let score_tensor = &outputs[i];
            let bbox_tensor = &outputs[i + 3];

            let (_, score_data) = score_tensor.try_extract_tensor::<f32>()?;
            let (_, bbox_data) = bbox_tensor.try_extract_tensor::<f32>()?;

            let kps_data = if has_kps {
                let kps_tensor = &outputs[i + 6];
                let (_, data) = kps_tensor.try_extract_tensor::<f32>()?;
                Some(data)
            } else {
                None
            };

            let points = grid_h * grid_w * num_anchors;
            if score_data.len() < points
                || bbox_data.len() < points * 4
                || kps_data.is_some_and(|data| data.len() < points * 10)
            {
                return Err(DetectError::InferenceFailed(format!(
                    "detector heads for stride {stride} are too small for a {grid_w}x{grid_h} \
                     grid with {num_anchors} anchors: scores {}, boxes {}, keypoints {:?}",
                    score_data.len(),
                    bbox_data.len(),
                    kps_data.map(<[f32]>::len)
                )));
            }

            for y in 0..grid_h {
                for x in 0..grid_w {
                    let anchor_x = (x * stride) as f32;
                    let anchor_y = (y * stride) as f32;

                    for a in 0..num_anchors {
                        let point_idx = (y * grid_w + x) * num_anchors + a;

                        let score = score_data[point_idx];
                        if score >= self.conf_threshold {
                            // Anchor-free FCOS encoding, so the four values are distances from
                            // the anchor point to each edge in stride units, not corner offsets.
                            let b_idx = point_idx * 4;
                            let l = bbox_data[b_idx] * (*stride as f32);
                            let t = bbox_data[b_idx + 1] * (*stride as f32);
                            let r = bbox_data[b_idx + 2] * (*stride as f32);
                            let b = bbox_data[b_idx + 3] * (*stride as f32);

                            let x1 = anchor_x - l;
                            let y1 = anchor_y - t;
                            let x2 = anchor_x + r;
                            let y2 = anchor_y + b;

                            candidate_boxes.push([x1, y1, x2, y2]);
                            candidate_scores.push(score);

                            if let Some(kd) = &kps_data {
                                let k_idx = point_idx * 10;
                                let mut kps = [0.0f32; 10];
                                for k in 0..5 {
                                    let kx = anchor_x + kd[k_idx + k * 2] * (*stride as f32);
                                    let ky = anchor_y + kd[k_idx + k * 2 + 1] * (*stride as f32);
                                    kps[k * 2] = kx;
                                    kps[k * 2 + 1] = ky;
                                }
                                candidate_kps.push(kps);
                            }
                        }
                    }
                }
            }
        }

        std::mem::drop(outputs);

        if candidate_boxes.is_empty() {
            return Err(DetectError::NoFacesDetected);
        }

        let nms_indices = nms(&candidate_boxes, &candidate_scores, self.iou_threshold);
        if nms_indices.is_empty() {
            return Err(DetectError::NoFacesDetected);
        }

        // Keep boxes and landmarks in the padded image's coordinates: callers crop and align
        // against the returned mat_rgb, so subtracting the padding here would misplace them.
        let scale_x = (mat_square.cols() as f32) / (w as f32);
        let scale_y = (mat_square.rows() as f32) / (h as f32);

        // An IR frame with R == G == B at every pixel reads the same as BGR or RGB, and the
        // black padding keeps that true, so `mat_square` can be returned without a copy.
        let mat_rgb = if expect_monochrome && mat_is_monochrome_bgr(img) {
            mat_square
        } else {
            let mut converted = Mat::default();
            opencv::imgproc::cvt_color_def(
                &mat_square,
                &mut converted,
                opencv::imgproc::COLOR_BGR2RGB,
            )?;
            converted
        };

        let mut final_bboxes = ndarray::Array2::<f32>::zeros((nms_indices.len(), 5));
        let mut final_kpss = if has_kps {
            Some(ndarray::Array3::<f32>::zeros((nms_indices.len(), 5, 2)))
        } else {
            None
        };

        for (out_idx, &in_idx) in nms_indices.iter().enumerate() {
            let bbox = candidate_boxes[in_idx];
            let score = candidate_scores[in_idx];

            final_bboxes[[out_idx, 0]] = bbox[0] * scale_x;
            final_bboxes[[out_idx, 1]] = bbox[1] * scale_y;
            final_bboxes[[out_idx, 2]] = bbox[2] * scale_x;
            final_bboxes[[out_idx, 3]] = bbox[3] * scale_y;
            final_bboxes[[out_idx, 4]] = score;

            if let Some(ref mut kpss) = final_kpss {
                let kps = candidate_kps[in_idx];
                for k in 0..5 {
                    kpss[[out_idx, k, 0]] = kps[k * 2] * scale_x;
                    kpss[[out_idx, k, 1]] = kps[k * 2 + 1] * scale_y;
                }
            }
        }

        tracing::debug!(
            "Face detection completed: found {} face(s)",
            final_bboxes.nrows()
        );

        Ok((final_bboxes, final_kpss, mat_rgb))
    }

    pub fn benchmark_infer(&mut self) -> Result<(), DetectError> {
        self.input_buf.fill(0.0);
        let inputs = ort::inputs![TensorRef::from_array_view(&self.input_buf)?];
        self.session.run(inputs)?;
        Ok(())
    }
}

fn mat_is_monochrome_bgr(mat: &Mat) -> bool {
    let rows = mat.rows();
    let cols = mat.cols();
    if mat.channels() != 3 || !mat.is_continuous() || rows <= 0 || cols <= 0 {
        return false;
    }
    let Ok(bytes) = mat.data_bytes() else {
        return false;
    };
    if bytes.len() != rows as usize * cols as usize * 3 {
        return false;
    }
    bytes
        .as_chunks::<3>()
        .0
        .iter()
        .all(|[b, g, r]| b == g && g == r)
}

fn nms(boxes: &[[f32; 4]], scores: &[f32], iou_threshold: f32) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..boxes.len()).collect();
    indices.sort_by(|&a, &b| scores[b].total_cmp(&scores[a]));

    let mut keep = Vec::new();
    while !indices.is_empty() {
        let current = indices[0];
        keep.push(current);
        indices.retain(|&idx| idx != current && iou(&boxes[current], &boxes[idx]) < iou_threshold);
    }

    keep
}

fn iou(box1: &[f32; 4], box2: &[f32; 4]) -> f32 {
    let x1 = box1[0].max(box2[0]);
    let y1 = box1[1].max(box2[1]);
    let x2 = box1[2].min(box2[2]);
    let y2 = box1[3].min(box2[3]);

    let intersection_width = (x2 - x1).max(0.0);
    let intersection_height = (y2 - y1).max(0.0);
    let intersection_area = intersection_width * intersection_height;

    let area1 = (box1[2] - box1[0]) * (box1[3] - box1[1]);
    let area2 = (box2[2] - box2[0]) * (box2[3] - box2[1]);
    let union_area = area1 + area2 - intersection_area;

    if union_area <= 0.0 {
        0.0
    } else {
        intersection_area / union_area
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::core::{CV_8UC3, Scalar};

    fn filled(cols: i32, rows: i32, value: f64) -> Mat {
        Mat::new_rows_cols_with_default(rows, cols, CV_8UC3, Scalar::all(value)).unwrap()
    }

    #[test]
    fn pre_process_matches_converting_to_rgb_before_resizing() {
        for (width, height, typ) in [
            (640, 480, CV_8UC3),
            (63, 95, CV_8UC3),
            (320, 320, CV_8UC3),
            (640, 480, opencv::core::CV_8UC4),
        ] {
            let mut frame =
                Mat::new_rows_cols_with_default(height, width, typ, Scalar::all(0.0)).unwrap();
            for (idx, byte) in frame.data_bytes_mut().unwrap().iter_mut().enumerate() {
                *byte = (idx * 37 + idx / 11) as u8;
            }
            let square = FaceDetector::pad_to_square(&frame).unwrap();
            let tensor = FaceDetector::pre_process(&square, (320, 320)).unwrap();

            let mut rgb = Mat::default();
            opencv::imgproc::cvt_color_def(&square, &mut rgb, opencv::imgproc::COLOR_BGR2RGB)
                .unwrap();
            let mut resized = Mat::default();
            opencv::imgproc::resize(
                &rgb,
                &mut resized,
                opencv::core::Size::new(320, 320),
                0.0,
                0.0,
                opencv::imgproc::INTER_LINEAR,
            )
            .unwrap();

            assert_eq!(tensor.shape(), &[1, 3, 320, 320]);
            let data = tensor.as_slice().unwrap();
            for (idx, pixel) in resized
                .data_bytes()
                .unwrap()
                .as_chunks::<3>()
                .0
                .iter()
                .enumerate()
            {
                for channel in 0..3 {
                    assert_eq!(
                        data[channel * 320 * 320 + idx],
                        (pixel[channel] as f32 - 127.5) / 128.0
                    );
                }
            }
        }
    }

    #[test]
    fn test_iou() {
        let box1 = [10.0, 10.0, 20.0, 20.0];
        let box2 = [15.0, 10.0, 25.0, 20.0];
        assert!((iou(&box1, &box2) - 0.33333).abs() < 1e-4);

        let box3 = [30.0, 30.0, 40.0, 40.0];
        assert_eq!(iou(&box1, &box3), 0.0);
    }

    #[test]
    fn test_nms() {
        let boxes = vec![
            [10.0, 10.0, 20.0, 20.0],
            [12.0, 12.0, 22.0, 22.0],
            [100.0, 100.0, 110.0, 110.0],
        ];
        let scores = vec![0.9, 0.8, 0.95];

        let keep = nms(&boxes, &scores, 0.4);
        assert_eq!(keep, vec![2, 0]);
    }

    #[test]
    fn nms_does_not_panic_on_nan_scores() {
        let boxes = vec![
            [10.0, 10.0, 20.0, 20.0],
            [100.0, 100.0, 110.0, 110.0],
            [200.0, 200.0, 210.0, 210.0],
        ];
        let scores = vec![f32::NAN, 0.9, f32::NAN];

        let keep = nms(&boxes, &scores, 0.4);
        assert_eq!(keep.len(), 3);
        assert!(keep.contains(&1));
    }

    #[test]
    fn iou_of_a_box_with_itself_is_one() {
        let square = [10.0, 10.0, 20.0, 20.0];
        assert!((iou(&square, &square) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn iou_is_symmetric() {
        let a = [0.0, 0.0, 10.0, 10.0];
        let b = [5.0, 5.0, 15.0, 15.0];
        assert_eq!(iou(&a, &b), iou(&b, &a));
    }

    #[test]
    fn iou_of_a_fully_contained_box_is_the_area_ratio() {
        let outer = [0.0, 0.0, 10.0, 10.0];
        let inner = [0.0, 0.0, 5.0, 5.0];
        assert!((iou(&outer, &inner) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn boxes_that_only_touch_along_an_edge_do_not_overlap() {
        let left = [0.0, 0.0, 10.0, 10.0];
        let right = [10.0, 0.0, 20.0, 10.0];
        assert_eq!(iou(&left, &right), 0.0);
    }

    #[test]
    fn degenerate_boxes_score_zero_instead_of_dividing_by_zero() {
        let point = [5.0, 5.0, 5.0, 5.0];
        assert_eq!(iou(&point, &point), 0.0);
        assert!(iou(&point, &[0.0, 0.0, 10.0, 10.0]).is_finite());
    }

    #[test]
    fn nms_on_no_candidates_keeps_nothing() {
        assert!(nms(&[], &[], 0.4).is_empty());
    }

    #[test]
    fn nms_keeps_a_lone_candidate() {
        assert_eq!(nms(&[[0.0, 0.0, 10.0, 10.0]], &[0.5], 0.4), vec![0]);
    }

    #[test]
    fn nms_returns_survivors_in_descending_score_order() {
        let boxes = vec![
            [0.0, 0.0, 10.0, 10.0],
            [100.0, 100.0, 110.0, 110.0],
            [200.0, 200.0, 210.0, 210.0],
        ];
        let scores = vec![0.1, 0.9, 0.5];

        let keep = nms(&boxes, &scores, 0.4);

        assert_eq!(keep, vec![1, 2, 0]);
    }

    #[test]
    fn nms_suppresses_an_overlap_that_exactly_reaches_the_threshold() {
        // Half of the taller box is covered by the shorter one, so their IoU is exactly 0.5.
        let boxes = vec![[0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 10.0, 5.0]];
        let scores = vec![0.9, 0.8];

        assert_eq!(iou(&boxes[0], &boxes[1]), 0.5);
        assert_eq!(nms(&boxes, &scores, 0.5), vec![0]);
        assert_eq!(nms(&boxes, &scores, 0.51), vec![0, 1]);
    }

    #[test]
    fn pad_to_square_centres_a_wide_frame_between_top_and_bottom_bars() {
        let padded = FaceDetector::pad_to_square(&filled(4, 2, 200.0)).unwrap();

        assert_eq!((padded.cols(), padded.rows()), (4, 4));
        let bytes = padded.data_bytes().unwrap();
        let row = 4 * 3;
        assert!(
            bytes[..row].iter().all(|b| *b == 0),
            "top bar must be black"
        );
        assert!(bytes[row..row * 2].iter().all(|b| *b == 200));
        assert!(bytes[row * 2..row * 3].iter().all(|b| *b == 200));
        assert!(
            bytes[row * 3..].iter().all(|b| *b == 0),
            "bottom bar must be black"
        );
    }

    #[test]
    fn pad_to_square_gives_an_odd_remainder_to_the_bottom_and_right() {
        let padded = FaceDetector::pad_to_square(&filled(5, 2, 200.0)).unwrap();
        assert_eq!((padded.cols(), padded.rows()), (5, 5));

        let bytes = padded.data_bytes().unwrap();
        let row = 5 * 3;
        // top = (5 - 2) / 2 = 1, bottom = 5 - 2 - 1 = 2.
        assert!(bytes[..row].iter().all(|b| *b == 0));
        assert!(bytes[row..row * 3].iter().all(|b| *b == 200));
        assert!(bytes[row * 3..].iter().all(|b| *b == 0));
    }

    #[test]
    fn pad_to_square_widens_a_tall_frame() {
        let padded = FaceDetector::pad_to_square(&filled(2, 5, 200.0)).unwrap();
        assert_eq!((padded.cols(), padded.rows()), (5, 5));
    }

    #[test]
    fn pad_to_square_leaves_an_already_square_frame_alone() {
        let padded = FaceDetector::pad_to_square(&filled(3, 3, 200.0)).unwrap();

        assert_eq!((padded.cols(), padded.rows()), (3, 3));
        assert!(padded.data_bytes().unwrap().iter().all(|b| *b == 200));
    }

    #[test]
    fn detect_errors_describe_themselves() {
        assert_eq!(
            DetectError::InitFailed("no model".to_string()).to_string(),
            "detector init failed: no model"
        );
        assert_eq!(
            DetectError::NoFacesDetected.to_string(),
            "no faces detected"
        );
        assert_eq!(
            DetectError::InferenceFailed("bad shape".to_string()).to_string(),
            "inference failed: bad shape"
        );
        let io = DetectError::Io(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(io.to_string().starts_with("IO: "));
    }

    #[test]
    fn an_io_failure_converts_into_the_io_variant() {
        let err: DetectError = std::io::Error::from(std::io::ErrorKind::PermissionDenied).into();
        assert!(matches!(err, DetectError::Io(_)));
    }

    #[test]
    fn monochrome_bgr_check_distinguishes_grey_from_color() {
        let grey = filled(16, 16, 128.0);
        assert!(mat_is_monochrome_bgr(&grey));

        let color =
            Mat::new_rows_cols_with_default(16, 16, CV_8UC3, Scalar::new(10.0, 128.0, 220.0, 0.0))
                .unwrap();
        assert!(!mat_is_monochrome_bgr(&color));

        let rgba = filled(16, 16, 128.0);
        let mut four_ch = Mat::default();
        opencv::imgproc::cvt_color_def(&rgba, &mut four_ch, opencv::imgproc::COLOR_BGR2BGRA)
            .unwrap();
        assert!(!mat_is_monochrome_bgr(&four_ch));
    }

    #[test]
    fn monochrome_bgr_check_rejects_a_grey_frame_with_a_small_color_patch() {
        let mut frame = filled(64, 64, 128.0);
        {
            let mut corner = Mat::roi_mut(&mut frame, opencv::core::Rect::new(0, 0, 4, 4)).unwrap();
            corner
                .set_to_def(&Scalar::new(10.0, 128.0, 220.0, 0.0))
                .unwrap();
        }
        assert!(!mat_is_monochrome_bgr(&frame));

        let mut frame = filled(64, 64, 128.0);
        let bytes = frame.data_bytes_mut().unwrap();
        let last = bytes.len() - 1;
        bytes[last] = 129;
        assert!(!mat_is_monochrome_bgr(&frame));
    }

    #[test]
    fn monochrome_bgr_check_rejects_a_wide_frame_colored_off_center() {
        let mut frame = filled(160, 40, 128.0);
        {
            let mut strip =
                Mat::roi_mut(&mut frame, opencv::core::Rect::new(0, 0, 40, 40)).unwrap();
            strip
                .set_to_def(&Scalar::new(10.0, 128.0, 220.0, 0.0))
                .unwrap();
        }
        assert!(!mat_is_monochrome_bgr(&frame));
    }

    #[test]
    fn pre_process_into_reuses_buffers_across_calls() {
        let square1 = filled(64, 64, 128.0);
        let square2 = filled(128, 128, 255.0);
        let mut resized = Mat::default();
        let mut input = ndarray::Array4::<f32>::zeros((1, 3, 320, 320));
        let initial_ptr = input.as_ptr();

        FaceDetector::pre_process_into(&square1, (320, 320), &mut resized, &mut input).unwrap();
        assert_eq!(input.as_ptr(), initial_ptr);

        FaceDetector::pre_process_into(&square2, (320, 320), &mut resized, &mut input).unwrap();
        assert_eq!(input.as_ptr(), initial_ptr);
        assert!(
            input
                .iter()
                .all(|&v| (v - (255.0 - 127.5) / 128.0).abs() < 1e-6)
        );
    }
}
