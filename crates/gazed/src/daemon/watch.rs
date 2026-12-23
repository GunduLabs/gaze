// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use super::access::reconcile_account;
use super::*;
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use tracing::debug;

#[derive(Clone)]
pub struct WakePrewarm {
    pub warm_ir: WarmIrHandle,
    pub settings: ConfigState,
    pub camera_lease: CameraLease,
    pub sleeping: tokio::sync::watch::Receiver<bool>,
}

static WARM_IR_GENERATION: AtomicU64 = AtomicU64::new(1);

async fn any_session_locked(conn: &zbus::Connection) -> zbus::Result<bool> {
    let paths = gaze_core::dbus::session_paths_on(conn)
        .await
        .map_err(|err| zbus::Error::Failure(err.to_string()))?;
    for path in paths {
        let session = zbus::Proxy::new(
            conn,
            "org.freedesktop.login1",
            path,
            "org.freedesktop.login1.Session",
        )
        .await?;
        if session.get_property::<bool>("LockedHint").await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn trigger_wake_prewarm(prewarm: WakePrewarm, conn: zbus::Connection) {
    if !prewarm.settings.read().await.auth.prewarms_ir_on_resume() {
        return;
    }
    if *prewarm.sleeping.borrow() {
        return;
    }
    match any_session_locked(&conn).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(err) => {
            debug!(error = %err, "Wake IR prewarm skipped: cannot read session lock state");
            return;
        }
    }
    let epoch = WARM_IR_EPOCH.load(Ordering::SeqCst);
    let Some((cameras, sources)) = ({
        let config = prewarm.settings.read().await;
        if config.auth.abort_if_lid_closed && AuthDaemon::is_lid_closed().await {
            return;
        }
        config.cameras.systems().into_iter().next().map(|cameras| {
            let sources = resolve_configured_sources(&cameras);
            (cameras, sources)
        })
    }) else {
        return;
    };
    if sources.ir.trim().is_empty()
        || verify::ir_waits_for_rgb(!sources.rgb.is_empty(), sources.serial_capture)
    {
        return;
    }
    let Ok(lease) = prewarm.camera_lease.clone().try_lock_owned() else {
        return;
    };

    let opened = tokio::task::spawn_blocking(move || {
        Camera::prewarm_ir_privileged(
            &sources.ir,
            cameras.ir_frame_size(),
            cameras.ir_bridge_source(),
        )
    })
    .await;

    let cam = match opened {
        Ok(Ok(cam)) => cam,
        Ok(Err(err)) => {
            debug!(error = %err, "Wake IR prewarm skipped");
            return;
        }
        Err(err) => {
            debug!(error = %err, "Wake IR prewarm task failed");
            return;
        }
    };

    if *prewarm.sleeping.borrow() || WARM_IR_EPOCH.load(Ordering::SeqCst) != epoch {
        tokio::task::spawn_blocking(move || drop(cam));
        return;
    }

    let generation = WARM_IR_GENERATION.fetch_add(1, Ordering::Relaxed);
    let previous = {
        let mut slot = prewarm.warm_ir.lock().unwrap_or_else(|e| e.into_inner());
        slot.replace(WarmIrSlot {
            camera: cam,
            generation,
        })
    };
    drop(lease);
    if let Some(prev) = previous {
        tokio::task::spawn_blocking(move || drop(prev));
    }

    let warm_ir = prewarm.warm_ir.clone();
    tokio::spawn(async move {
        tokio::time::sleep(WARM_IR_TTL).await;
        let expired = {
            let mut slot = warm_ir.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|s| s.generation == generation) {
                slot.take()
            } else {
                None
            }
        };
        if let Some(slot) = expired {
            tokio::task::spawn_blocking(move || drop(slot));
            debug!(generation, "Expired unused wake-prewarmed IR camera");
        }
    });
}

const RESUME_SEEN_MARKER: &str = "/run/gaze/resume-seen";

pub fn resume_seen_marker_exists() -> bool {
    std::path::Path::new(RESUME_SEEN_MARKER).exists()
}

fn persist_resume_seen_marker() -> std::io::Result<()> {
    if let Some(parent) = std::path::Path::new(RESUME_SEEN_MARKER).parent() {
        std::fs::create_dir_all(parent)?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(RESUME_SEEN_MARKER)?;
    Ok(())
}

pub(super) async fn prepare_for_sleep_stream(
    conn: &zbus::Connection,
) -> zbus::Result<zbus::MessageStream> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.login1")
        .interface("org.freedesktop.login1.Manager")
        .member("PrepareForSleep")
        .path("/org/freedesktop/login1")
        .build()?;
    zbus::MessageStream::for_match_rule(rule, conn, None).await
}

async fn preparing_for_sleep(conn: &zbus::Connection) -> zbus::Result<bool> {
    zbus::Proxy::new(
        conn,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await?
    .get_property("PreparingForSleep")
    .await
}

pub async fn watch_resume(
    conn: zbus::Connection,
    resume_pending: Arc<AtomicBool>,
    resume_seen: Arc<AtomicBool>,
    sleeping: tokio::sync::watch::Sender<bool>,
    wake_prewarm: Option<WakePrewarm>,
) -> zbus::Result<()> {
    let mut stream = prepare_for_sleep_stream(&conn).await?;

    if let Ok(true) = preparing_for_sleep(&conn).await {
        sleeping.send_replace(true);
    }

    loop {
        let msg = match stream.next().await {
            Some(Ok(msg)) => msg,
            Some(Err(e)) => return Err(e),
            None => {
                return Err(zbus::Error::Failure(
                    "PrepareForSleep stream ended".to_string(),
                ));
            }
        };
        match msg.body().deserialize::<bool>() {
            Ok(true) => {
                if let Some(prewarm) = wake_prewarm.as_ref() {
                    clear_warm_ir(&prewarm.warm_ir);
                }
                sleeping.send_replace(true);
            }
            Ok(false) => {
                crate::orientation::recheck_accelerometer();
                if let Err(e) = persist_resume_seen_marker() {
                    warn!("Failed to persist resume marker: {e}");
                }
                sleeping.send_modify(|state| {
                    resume_pending.store(true, Ordering::SeqCst);
                    resume_seen.store(true, Ordering::SeqCst);
                    *state = false;
                });
                if let Some(prewarm) = wake_prewarm.as_ref() {
                    tokio::spawn(trigger_wake_prewarm(prewarm.clone(), conn.clone()));
                }
            }
            Err(_) => {}
        }
    }
}

/// Clear pending under the watch lock without erasing a newer resume.
pub(super) fn acknowledge_resume(
    sleeping: &mut tokio::sync::watch::Receiver<bool>,
    resume_pending: &AtomicBool,
) -> bool {
    let state = sleeping.borrow_and_update();
    if state.has_changed() || *state {
        return false;
    }
    resume_pending.store(false, Ordering::SeqCst);
    true
}

pub(super) async fn sleep_reaches(
    sleeping: &mut tokio::sync::watch::Receiver<bool>,
    state: bool,
) -> bool {
    sleeping.wait_for(|s| *s == state).await.is_ok()
}

pub(super) async fn hold_for_sleep(
    sleeping: &mut tokio::sync::watch::Receiver<bool>,
    cancel: &mut oneshot::Receiver<()>,
    lid_wait: bool,
) -> SleepHold {
    let already_sleeping = *sleeping.borrow();
    if lid_wait && !already_sleeping {
        info!("Lid is closed, waiting to see whether the system suspends");
        tokio::select! {
            biased;
            _ = &mut *cancel => return SleepHold::Cancelled,
            started = tokio::time::timeout(LID_SLEEP_WAIT, sleep_reaches(sleeping, true)) => {
                if !matches!(started, Ok(true)) {
                    return SleepHold::LidClosed;
                }
            }
        }
    }

    let sleeping_now = *sleeping.borrow();
    if !sleeping_now {
        return SleepHold::Awake;
    }

    info!("System is suspending, holding face auth until resume");
    tokio::select! {
        biased;
        _ = &mut *cancel => SleepHold::Cancelled,
        _ = sleep_reaches(sleeping, false) => {
            info!("Resumed, restarting face auth");
            SleepHold::Resumed
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SleepHold {
    Awake,
    Resumed,
    Cancelled,
    LidClosed,
}

fn forget_deleted_accounts(
    db: &mut UserDatabase,
    duress_lockout: &DuressLockout,
    accounts: &LocalAccounts,
) -> Result<(), UserDbError> {
    for username in db.deleted_accounts(accounts)? {
        if let Err(error) = duress_lockout.clear(&username) {
            warn!(username, %error, "Could not clear a deleted account's duress lockout");
        }
        db.forget_account(&username)?;
        info!(username, "Account deleted, removed its face templates");
    }
    Ok(())
}

/// Records from older versions lack the time that dates a later deletion.
fn date_owner_records(
    db: &mut UserDatabase,
    duress_lockout: &DuressLockout,
    resolved: &[(String, u32)],
    accounts: &LocalAccounts,
) {
    for (username, uid) in resolved {
        // A directory account can shadow a local one that has the same name and another UID.
        if accounts.local_uid(username) == Some(*uid)
            && let Err(error) = reconcile_account(db, duress_lockout, username, *uid, accounts)
        {
            warn!(username, %error, "Could not record the owner of these face templates");
        }
    }
}

/// Forget accounts deleted while the daemon was stopped, then keep watching for deletions.
pub fn watch_deleted_accounts(db: Arc<Mutex<UserDatabase>>, duress_lockout: Arc<DuressLockout>) {
    let inotify = Inotify::init(InitFlags::IN_CLOEXEC).and_then(|inotify| {
        let changes = AddWatchFlags::IN_MOVED_TO | AddWatchFlags::IN_CLOSE_WRITE;
        inotify.add_watch("/etc", changes).map(|_| inotify)
    });
    std::thread::spawn(move || {
        // Always read the accounts under the lock, so the list is newer than every record.
        let forget_deleted = || {
            let mut store = db.blocking_lock();
            let accounts = LocalAccounts::read();
            if let Err(error) = forget_deleted_accounts(&mut store, &duress_lockout, &accounts) {
                warn!(%error, "Could not remove the face templates of deleted accounts");
            }
            store.enrolled_users()
        };
        // Resolving names can wait on the network, so do it without the lock.
        let resolved: Vec<_> = forget_deleted()
            .into_iter()
            .filter_map(|username| {
                let uid = AuthDaemon::username_uid(&username).ok()?;
                Some((username, uid))
            })
            .collect();
        let mut store = db.blocking_lock();
        let accounts = LocalAccounts::read();
        date_owner_records(&mut store, &duress_lockout, &resolved, &accounts);
        drop(store);

        let inotify = match inotify {
            Ok(inotify) => inotify,
            Err(error) => {
                warn!(%error, "Cannot watch for deleted accounts");
                return;
            }
        };
        loop {
            match inotify.read_events() {
                Ok(events) => {
                    if !events
                        .iter()
                        .any(|event| event.name.as_deref() == Some("passwd".as_ref()))
                    {
                        continue;
                    }
                    forget_deleted();
                }
                Err(nix::errno::Errno::EINTR) => {}
                Err(error) => {
                    warn!(%error, "Stopped watching for deleted accounts");
                    return;
                }
            }
        }
    });
}

/// Subscribe to NameOwnerChanged, resolving only once the match rule is installed. Call it
/// before requesting the well-known name, or a sender vanishing in between strands the claim.
pub async fn subscribe_claim_owners(
    conn: &zbus::Connection,
) -> zbus::Result<fdo::NameOwnerChangedStream> {
    fdo::DBusProxy::new(conn)
        .await?
        .receive_name_owner_changed()
        .await
}

/// Release claims and forget registered PAM services when their sender vanishes.
/// Uses one subscription for the daemon's lifetime.
pub async fn watch_claim_owner(
    mut stream: fdo::NameOwnerChangedStream,
    claim_state: ClaimStateHandle,
    active_cancel: ActiveCancelHandle,
    pam_internal: PamInternalSets,
) -> zbus::Result<()> {
    while let Some(signal) = stream.next().await {
        let Ok(args) = signal.args() else {
            continue;
        };

        let name = args.name().as_str();
        if args.new_owner().is_none()
            && forget_pam_internal_sender(&mut *pam_internal.lock().await, name)
        {
            info!(sender = %name, "Sender vanished, dropping its internal PAM services");
        }
        let epoch = {
            let state = claim_state.lock().await;
            match &*state {
                Some(claim)
                    if is_vanish_of(
                        name,
                        args.new_owner().as_ref().map(|o| o.as_str()),
                        &claim.sender,
                    ) =>
                {
                    Some(claim.epoch)
                }
                _ => None,
            }
        };
        let Some(epoch) = epoch else {
            continue;
        };

        let name = name.to_string();
        if release_claim_epoch(&claim_state, &active_cancel, epoch).await {
            info!(sender = %name, "Sender vanished, auto-releasing claim");
        }
    }

    Err(zbus::Error::Failure(
        "NameOwnerChanged stream ended; claims will only be released on timeout".to_string(),
    ))
}

pub(super) async fn session_properties_stream(
    conn: &zbus::Connection,
) -> zbus::Result<zbus::MessageStream> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.login1")
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .path_namespace(gaze_core::dbus::LOGIN_SESSION_PATH_PREFIX)
        .build()?;
    zbus::MessageStream::for_match_rule(rule, conn, None).await
}

pub(super) fn locked_hint_from_changed(body: &zbus::message::Body) -> Option<bool> {
    let (interface, changed, _invalidated): (
        String,
        std::collections::HashMap<String, zbus::Variant>,
        Vec<String>,
    ) = body.deserialize().ok()?;

    locked_hint_from_parts(&interface, &changed)
}

/// Parse boolean `LockedHint` changes from logind Session signals.
fn locked_hint_from_parts(
    interface: &str,
    changed: &std::collections::HashMap<String, zbus::Variant>,
) -> Option<bool> {
    if interface != "org.freedesktop.login1.Session" {
        return None;
    }

    match changed.get("LockedHint")? {
        zbus::Variant::Bool(locked) => Some(*locked),
        _ => None,
    }
}

/// Records when each session locks, so the start delay can be measured from it.
pub async fn watch_session_locks(
    conn: zbus::Connection,
    lock_epochs: LockEpochs,
) -> zbus::Result<()> {
    let mut stream = session_properties_stream(&conn).await?;

    loop {
        let msg = match stream.next().await {
            Some(Ok(msg)) => msg,
            Some(Err(e)) => return Err(e),
            None => {
                return Err(zbus::Error::Failure(
                    "session LockedHint stream ended".to_string(),
                ));
            }
        };
        let Some(path) = msg.header().path().map(|p| p.to_string()) else {
            continue;
        };
        let Some(locked) = locked_hint_from_changed(&msg.body()) else {
            continue;
        };

        let live = gaze_core::dbus::session_paths_on(&conn).await.ok();

        let mut epochs = lock_epochs.lock().await;
        if let Some(live) = live {
            epochs.retain(|session, _| live.iter().any(|path| path == session));
        }
        if locked {
            epochs.entry(path).or_insert_with(std::time::Instant::now);
        } else {
            epochs.remove(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed_with(
        value: Option<zbus::Variant>,
    ) -> std::collections::HashMap<String, zbus::Variant> {
        let mut map = std::collections::HashMap::new();
        if let Some(value) = value {
            map.insert("LockedHint".to_string(), value);
        }
        map
    }

    #[test]
    fn a_deleted_or_recreated_account_leaves_no_faces_or_duress_lockout() {
        let temp = tempfile::tempdir().unwrap();
        let users = temp.path().join("users");
        let passwd = temp.path().join("passwd");
        let backup = temp.path().join("passwd-");
        let mut db = UserDatabase::new(users.to_str().unwrap(), 4).unwrap();
        let duress = DuressLockout::new(temp.path().join("duress"));
        let accounts = |names: &[&str]| {
            let lines: String = names
                .iter()
                .map(|name| format!("{name}:x:1500:1500::/:/bin/sh\n"))
                .collect();
            std::fs::write(&passwd, lines).unwrap();
            LocalAccounts::read_from(&passwd, &backup)
        };
        for name in ["bob", "eve"] {
            let face = vec![(Array1::from_vec(vec![1.0, 0.0]), Spectrum::Rgb)];
            db.add_template(name, "face", "1", face).unwrap();
            duress.lock(name).unwrap();
        }
        let both = accounts(&["root", "bob", "eve"]);
        for name in ["bob", "eve"] {
            reconcile_account(&mut db, &duress, name, 1500, &both).unwrap();
        }
        forget_deleted_accounts(&mut db, &duress, &both).unwrap();
        assert!(duress.is_locked("bob") && duress.is_locked("eve"));

        forget_deleted_accounts(&mut db, &duress, &accounts(&["root", "eve"])).unwrap();
        assert!(!duress.is_locked("bob") && duress.is_locked("eve"));
        assert_eq!(db.enrolled_users(), ["eve"]);

        reconcile_account(&mut db, &duress, "eve", 1600, &both).unwrap();
        assert!(!duress.is_locked("eve"));
        assert!(db.enrolled_users().is_empty());
    }

    #[test]
    fn a_directory_account_that_shadows_a_local_one_keeps_its_faces() {
        let temp = tempfile::tempdir().unwrap();
        let users = temp.path().join("users");
        let passwd = temp.path().join("passwd");
        std::fs::write(
            &passwd,
            "root:x:0:0::/:/bin/sh\nbob:x:1500:1500::/:/bin/sh\n",
        )
        .unwrap();
        let accounts = LocalAccounts::read_from(&passwd, &temp.path().join("passwd-"));
        let mut db = UserDatabase::new(users.to_str().unwrap(), 4).unwrap();
        let duress = DuressLockout::new(temp.path().join("duress"));
        let face = vec![(Array1::from_vec(vec![1.0, 0.0]), Spectrum::Rgb)];
        db.add_template("bob", "face", "1", face).unwrap();
        for _ in 0..2 {
            reconcile_account(&mut db, &duress, "bob", 70_000, &accounts).unwrap();
            date_owner_records(&mut db, &duress, &[("bob".into(), 70_000)], &accounts);
        }
        assert_eq!(db.enrolled_users(), ["bob"]);
    }

    #[test]
    fn resume_markers_survive_stop_start_until_reboot_in_both_units() {
        let unit = include_str!("../../../../packaging/systemd/gazed.service");
        let nix = include_str!("../../../../packaging/nix/nixos-module.nix");
        assert!(
            unit.lines()
                .any(|line| line == "RuntimeDirectoryPreserve=yes")
        );
        assert!(nix.contains("RuntimeDirectoryPreserve = \"yes\";"));
    }

    #[test]
    fn a_new_resume_is_not_cleared_before_its_grace_period() {
        let (tx, mut sleeping) = tokio::sync::watch::channel(false);
        let pending = AtomicBool::new(false);
        tx.send_replace(true);
        tx.send_modify(|state| {
            pending.store(true, Ordering::SeqCst);
            *state = false;
        });
        assert!(!acknowledge_resume(&mut sleeping, &pending));
        assert!(pending.load(Ordering::SeqCst));
        assert!(acknowledge_resume(&mut sleeping, &pending));
        assert!(!pending.load(Ordering::SeqCst));
    }

    #[test]
    fn a_sleeping_system_cannot_acknowledge_resume() {
        let (_tx, mut sleeping) = tokio::sync::watch::channel(true);
        let pending = AtomicBool::new(true);
        assert!(!acknowledge_resume(&mut sleeping, &pending));
        assert!(pending.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn an_awake_system_is_not_held() {
        let (_tx, mut sleeping) = tokio::sync::watch::channel(false);
        let (_cancel_tx, mut cancel) = oneshot::channel::<()>();
        assert_eq!(
            hold_for_sleep(&mut sleeping, &mut cancel, false).await,
            SleepHold::Awake
        );
    }

    #[tokio::test]
    async fn a_suspending_system_holds_auth_until_resume() {
        let (tx, mut sleeping) = tokio::sync::watch::channel(true);
        let (_cancel_tx, mut cancel) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            tx.send_replace(false);
        });
        assert_eq!(
            hold_for_sleep(&mut sleeping, &mut cancel, false).await,
            SleepHold::Resumed
        );
    }

    #[tokio::test]
    async fn a_closed_lid_followed_by_suspend_is_held_until_resume() {
        let (tx, mut sleeping) = tokio::sync::watch::channel(false);
        let (_cancel_tx, mut cancel) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::task::yield_now().await;
            tx.send_replace(true);
            tokio::time::sleep(Duration::from_millis(100)).await;
            tx.send_replace(false);
        });
        assert_eq!(
            hold_for_sleep(&mut sleeping, &mut cancel, true).await,
            SleepHold::Resumed
        );
    }

    #[tokio::test]
    async fn cancelling_ends_a_held_attempt() {
        let (_tx, mut sleeping) = tokio::sync::watch::channel(true);
        let (cancel_tx, mut cancel) = oneshot::channel::<()>();
        cancel_tx.send(()).unwrap();
        assert_eq!(
            hold_for_sleep(&mut sleeping, &mut cancel, true).await,
            SleepHold::Cancelled
        );
    }

    #[test]
    fn session_locked_hint_true_and_false_both_parse() {
        for locked in [true, false] {
            assert_eq!(
                locked_hint_from_parts(
                    "org.freedesktop.login1.Session",
                    &changed_with(Some(zbus::Variant::Bool(locked))),
                ),
                Some(locked)
            );
        }
    }

    #[test]
    fn unrelated_interfaces_are_ignored() {
        for interface in [
            "",
            "org.freedesktop.DBus.Properties",
            "org.freedesktop.login1.Manager",
            "org.freedesktop.login1.session",
        ] {
            assert_eq!(
                locked_hint_from_parts(interface, &changed_with(Some(zbus::Variant::Bool(true))),),
                None,
                "interface {interface:?} must not yield a lock state"
            );
        }
    }

    #[test]
    fn missing_or_non_boolean_locked_hint_is_ignored() {
        let session = "org.freedesktop.login1.Session";
        assert_eq!(locked_hint_from_parts(session, &changed_with(None)), None);
        assert_eq!(
            locked_hint_from_parts(
                session,
                &changed_with(Some(zbus::Variant::Str("true".into()))),
            ),
            None,
            "a string LockedHint must not be trusted"
        );
        assert_eq!(
            locked_hint_from_parts(session, &changed_with(Some(zbus::Variant::U32(1))),),
            None
        );
    }

    #[test]
    fn other_properties_do_not_trigger_lock_tracking() {
        let mut map = std::collections::HashMap::new();
        map.insert("Active".to_string(), zbus::Variant::Bool(true));
        assert_eq!(
            locked_hint_from_parts("org.freedesktop.login1.Session", &map),
            None
        );
    }
}
