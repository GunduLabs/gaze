// SPDX-FileCopyrightText: 2026 Gundu Labs
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::core::*;
use gaze_core::dbus::GazeProxy;
use std::ffi::{CStr, CString};
use std::os::fd::AsRawFd;
use std::os::raw::{c_char, c_int};
use std::os::unix::thread::JoinHandleExt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tokio::time::timeout;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PamMode {
    #[default]
    Sequential,
    Simultaneous,
    Retry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PamOptions {
    pub mode: PamMode,
    pub kde_login: bool,
    /// Vouches that this stack only serves someone at the machine, for a root greeter or
    /// locker Gaze does not know by name.
    pub local: bool,
}

pub fn parse_pam_options<'a, I>(args: I) -> PamOptions
where
    I: IntoIterator<Item = &'a str>,
{
    let mut options = PamOptions::default();
    for arg in args {
        match arg {
            "simultaneous" => options.mode = PamMode::Simultaneous,
            "retry" => options.mode = PamMode::Retry,
            "kde-login" => options.kde_login = true,
            "local" => options.local = true,
            unknown => log_unknown_option(unknown),
        }
    }
    options
}

// A typo such as `retyr` would otherwise run a different mode with nothing to explain why.
fn log_unknown_option(arg: &str) {
    log_warning(format!("pam_gaze: ignoring unknown module option '{arg}'"));
}

fn log_warning(message: String) {
    let Ok(message) = CString::new(message) else {
        return;
    };
    unsafe {
        libc::syslog(
            libc::LOG_AUTHPRIV | libc::LOG_WARNING,
            c"%s".as_ptr(),
            message.as_ptr(),
        )
    };
}

pub unsafe fn parse_raw_pam_options(argc: c_int, argv: *const *const c_char) -> PamOptions {
    if argc <= 0 || argv.is_null() {
        return PamOptions::default();
    }
    let args: Vec<String> = (0..argc as isize)
        .map(|i| unsafe { *argv.offset(i) })
        .filter(|arg| !arg.is_null())
        .map(|arg| {
            unsafe { CStr::from_ptr(arg) }
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    parse_pam_options(args.iter().map(String::as_str))
}

const POLKIT_PROMPT_SETTLE: Duration = Duration::from_millis(150);

// Polkit dialogs ignore echo-off confirmation prompts, so keep a password request pending
// for the agent to answer and flip the dialog into confirm mode via the info-message token.
unsafe fn confirm_via_polkit_dialog(pamh: PamHandle, is_internal: bool) -> c_int {
    let state = new_auth_state();
    let prompt_thread = spawn_prompt_thread(pamh, &state, || {});
    wait_for_prompt_started(&state);
    // Let the pending request reach the dialog before the confirm token,
    // or the dialog re-shows the password entry.
    std::thread::sleep(POLKIT_PROMPT_SETTLE);

    unsafe { confirm_graphical_polkit(pamh, &state, prompt_thread, is_internal) }
}

/// Bounds every daemon round trip before the scan, which has its own budget.
const DAEMON_SETUP_TIMEOUT: Duration = Duration::from_secs(5);

struct FaceSession {
    config: gaze_core::config::Config,
    proxy: GazeProxy<'static>,
    is_internal: bool,
    /// The keyring was opened by the login that started this session.
    unlocks_open_session: bool,
}

async fn open_face_session(username: &str, service: Option<&str>) -> Result<FaceSession, c_int> {
    within_setup_timeout(async {
        let (config, proxy) = setup_auth_env().await.ok_or(PAM_AUTHINFO_UNAVAIL)?;
        if confirmation_requires_fallback(Some(&config.auth), service) {
            return Err(PAM_IGNORE);
        }

        match enrollment_disposition(has_enrolled_faces_on(&proxy, username).await) {
            EnrollmentDisposition::Ignore => return Err(PAM_IGNORE),
            EnrollmentDisposition::Unavailable => return Err(PAM_AUTHINFO_UNAVAIL),
            EnrollmentDisposition::Continue => {}
        }

        let pam_internal = gaze_core::dbus::get_pam_internal(&proxy).await;
        let is_internal = service.is_some_and(|s| is_service_internal(s, &pam_internal));
        let unlocks_open_session = keyring_backend(service, &config).is_some()
            && user_session_is_active(proxy.inner().connection(), username).await;
        Ok(FaceSession {
            config,
            proxy,
            is_internal,
            unlocks_open_session,
        })
    })
    .await
}

async fn within_setup_timeout<T>(
    setup: impl std::future::Future<Output = Result<T, c_int>>,
) -> Result<T, c_int> {
    timeout(DAEMON_SETUP_TIMEOUT, setup)
        .await
        .unwrap_or_else(|_| {
            log_warning(format!(
                "pam_gaze: gazed did not answer within {}s, skipping face authentication",
                DAEMON_SETUP_TIMEOUT.as_secs()
            ));
            Err(PAM_AUTHINFO_UNAVAIL)
        })
}

const RETRY_BACKOFF: Duration = Duration::from_millis(500);

/// Longer than the two seconds KScreenLocker counts as a quick failure, and short enough that
/// the reason is on screen before its UI fades and cancels the scan.
const DARK_WAIT: Duration = Duration::from_secs(3);

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Reached(AuthOutcome, Option<gaze_core::dbus::CaptureStatus>),
    /// The attempt reached its time limit without producing a result.
    Exhausted,
    /// The daemon was unavailable to handle the request.
    Failed,
}

type Attempt<E> = Result<(AuthOutcome, Option<gaze_core::dbus::CaptureStatus>), E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GiveUpRetry {
    Never,
    UnlessDark,
    BrieflyDark,
}

impl GiveUpRetry {
    fn for_service(service: Option<&str>) -> Self {
        if service_restarts_at_once(service) {
            Self::BrieflyDark
        } else if service_retries_transient_give_up(service) {
            Self::UnlessDark
        } else {
            Self::Never
        }
    }

    /// A dark frame is likely to remain dark; an empty frame may be only a brief delay. An idle
    /// camera means the daemon refused outright (duress lock, lid closed, no usable templates).
    fn worth_another_look(
        self,
        status: Option<gaze_core::dbus::CaptureStatus>,
        waited: Duration,
    ) -> bool {
        use gaze_core::dbus::CaptureStatus;
        match status {
            Some(CaptureStatus::Unused) => false,
            Some(CaptureStatus::TooDark) => self == Self::BrieflyDark && waited < DARK_WAIT,
            _ => self != Self::Never,
        }
    }
}

async fn verify_within(
    proxy: &GazeProxy<'static>,
    username: &str,
    service: Option<&str>,
    budget: Duration,
    require_keyring: bool,
) -> Verdict {
    let verdict = verify_until(budget, GiveUpRetry::for_service(service), || {
        authenticate_biometric_with_status_on(proxy, username, service, require_keyring)
    })
    .await;

    // Running out of budget drops the attempt mid-flight, and its release guard would spawn
    // onto a runtime this call is about to drop. Give the daemon its camera back explicitly.
    if !matches!(verdict, Verdict::Reached(AuthOutcome::Match, _)) {
        release_claim(proxy).await;
    }
    verdict
}

async fn verify_until<F, Fut, E>(budget: Duration, retry: GiveUpRetry, mut attempt: F) -> Verdict
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Attempt<E>>,
{
    let started = tokio::time::Instant::now();
    let deadline = started + budget;
    let left = |deadline: tokio::time::Instant| {
        deadline.saturating_duration_since(tokio::time::Instant::now())
    };
    let mut given_up = None;
    // "No face detected" beats a bare timeout.
    let expired = |given_up: Option<_>| match given_up {
        Some(status) => Verdict::Reached(AuthOutcome::Unavailable, status),
        None => Verdict::Exhausted,
    };

    loop {
        let remaining = left(deadline);
        if remaining.is_zero() {
            return expired(given_up);
        }

        match timeout(remaining, attempt()).await {
            Ok(Ok((AuthOutcome::Unavailable, status)))
                if retry.worth_another_look(status, started.elapsed()) =>
            {
                given_up = Some(status);
                // Saturating: underflow would panic across the PAM FFI boundary.
                tokio::time::sleep(RETRY_BACKOFF.min(left(deadline))).await;
            }
            Ok(Ok((outcome, status))) => return Verdict::Reached(outcome, status),
            Ok(Err(_)) => return Verdict::Failed,
            Err(_) => return expired(given_up),
        }
    }
}

fn failure_message(verdict: &Verdict, is_internal: bool) -> Option<&'static str> {
    let (internal, text) = match verdict {
        Verdict::Reached(AuthOutcome::Match, _) => return None,
        Verdict::Reached(AuthOutcome::NoMatch, _) => {
            (GAZE_MSG_FACE_NOT_RECOGNIZED, FACE_NOT_RECOGNIZED)
        }
        Verdict::Reached(AuthOutcome::Unavailable, status) => {
            (internal_give_up_message(*status), give_up_message(*status))
        }
        Verdict::Reached(AuthOutcome::PasswordRequired, _) => {
            return Some(password_required_message(is_internal));
        }
        Verdict::Exhausted => (GAZE_MSG_FACE_TIMED_OUT, FACE_TIMED_OUT),
        Verdict::Reached(AuthOutcome::DaemonLost, _) | Verdict::Failed => {
            (GAZE_MSG_FACE_UNAVAILABLE, FACE_UNAVAILABLE)
        }
    };
    Some(if is_internal { internal } else { text })
}

fn give_up_code(service: Option<&str>, verdict: &Verdict) -> c_int {
    let may_clear = match verdict {
        // gazed is restarted after a crash, so the next scan may find it again.
        Verdict::Exhausted | Verdict::Reached(AuthOutcome::DaemonLost, _) => true,
        Verdict::Reached(AuthOutcome::Unavailable, status) => {
            *status != Some(gaze_core::dbus::CaptureStatus::Unused)
        }
        _ => false,
    };
    if may_clear && service_retires_unavailable_slot(service) {
        PAM_AUTH_ERR
    } else {
        PAM_AUTHINFO_UNAVAIL
    }
}

fn retry_is_warranted(verdict: Option<FirstPassVerdict>) -> bool {
    verdict.is_none_or(FirstPassVerdict::allows_retry)
}

fn sequential_handoff(verdict: &Verdict) -> Option<FirstPassVerdict> {
    // Only a non-match or a prompt refusing face suppresses the later retry PAM entry. Timeouts
    // and unavailable cameras leave identity undecided, so that entry may try again.
    match verdict {
        Verdict::Reached(AuthOutcome::Match, _) => None,
        Verdict::Reached(AuthOutcome::NoMatch | AuthOutcome::PasswordRequired, _) => {
            Some(FirstPassVerdict::NoMatch)
        }
        _ => Some(FirstPassVerdict::Undecided),
    }
}

unsafe fn do_authenticate_sequential(pamh: PamHandle, flags: c_int, options: PamOptions) -> c_int {
    let service = unsafe { get_pam_service(pamh) };
    if service_defers_to_face_service(service.as_deref())
        || service_defers_to_face_slot(service.as_deref())
    {
        return PAM_IGNORE;
    }

    let is_retry = options.mode == PamMode::Retry;
    if is_retry && !retry_is_warranted(unsafe { read_first_pass_verdict(pamh) }) {
        return PAM_AUTHINFO_UNAVAIL;
    }

    let silent = caller_wants_silence(flags);

    let (username, rt) = match unsafe { username_and_runtime(pamh) } {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let is_polkit = matches!(service, Some(ref s) if s == "polkit-1");

    let matched = rt.block_on(async {
        let FaceSession {
            config,
            proxy,
            is_internal,
            unlocks_open_session,
        } = open_face_session(&username, service.as_deref()).await?;

        let prompt = if is_internal {
            if is_polkit && !is_retry {
                GAZE_MSG_LOOK_OR_PASSWORD
            } else {
                GAZE_MSG_LOOK_CAMERA
            }
        } else if is_retry {
            LOOK_AFTER_PASSWORD_PROMPT
        } else if is_polkit {
            LOOK_OR_PASSWORD_PROMPT
        } else {
            LOOK_PROMPT
        };
        // KScreenLocker reads an info message as "this unlock had a prompt".
        let prompt_line =
            unsafe { announce_prompt(pamh, service.as_deref(), silent, prompt, is_internal) };

        let budget = camera_auth_timeout(
            &config.auth,
            &config.liveness,
            &config.cameras,
            service.as_deref(),
        );

        let require_keyring = keyring_backend(service.as_deref(), &config).is_some();
        let verdict = verify_within(
            &proxy,
            &username,
            service.as_deref(),
            budget,
            require_keyring,
        )
        .await;
        if let Some(handoff) = sequential_handoff(&verdict) {
            unsafe { record_first_pass_verdict(pamh, handoff) };
        }
        let Some(message) = failure_message(&verdict, is_internal) else {
            return Ok((config, is_internal, unlocks_open_session, prompt_line));
        };
        unsafe { report_outcome(pamh, service.as_deref(), silent, message, is_internal) };
        Err(match verdict {
            Verdict::Reached(AuthOutcome::NoMatch, _) => PAM_AUTH_ERR,
            _ => give_up_code(service.as_deref(), &verdict),
        })
    });
    let (loaded_config, is_internal, unlocks_open_session, prompt_line) = match matched {
        Ok(session) => session,
        Err(code) => return code,
    };

    let authenticated = if !confirmation_required(Some(&loaded_config.auth), service.as_deref()) {
        unsafe { report_face_verified(pamh, service.as_deref(), silent, prompt_line, is_internal) };
        PAM_SUCCESS
    } else if is_polkit {
        unsafe { confirm_via_polkit_dialog(pamh, is_internal) }
    } else {
        let confirmed = if is_internal {
            unsafe { confirm_authentication_internal(pamh) }
        } else {
            unsafe { confirm_authentication(pamh, service.as_deref(), prompt_line) }
        };
        if confirmed { PAM_SUCCESS } else { PAM_AUTH_ERR }
    };
    unsafe {
        finish_face_login(
            pamh,
            authenticated,
            service.as_deref(),
            &loaded_config,
            &username,
            silent,
            is_internal,
            unlocks_open_session,
        )
    }
}

/// Release the keyring credential after a face login, and keep pam_kwallet5 from prompting a
/// second time when there is none. Every mode needs this, or the greeter asks again.
#[allow(clippy::too_many_arguments)]
unsafe fn finish_face_login(
    pamh: PamHandle,
    authenticated: c_int,
    service: Option<&str>,
    config: &gaze_core::config::Config,
    username: &str,
    silent: bool,
    is_internal: bool,
    unlocks_open_session: bool,
) -> c_int {
    let result = finish_keyring(
        authenticated,
        service,
        config,
        unlocks_open_session,
        || unsafe {
            supply_keyring_token(pamh, username, keyring_backend(service, config).unwrap())
        },
    );
    if authenticated == PAM_SUCCESS && result == PAM_AUTHINFO_UNAVAIL {
        unsafe {
            report_outcome(
                pamh,
                service,
                silent,
                if is_internal {
                    GAZE_MSG_KEYRING_UNAVAILABLE
                } else {
                    KEYRING_UNAVAILABLE
                },
                is_internal,
            )
        };
    }
    // pam_kwallet5 prompts when PAM_AUTHTOK is null, but ignores an empty token.
    // Successful unenrolled/opted-out face logins must not create a second greeter prompt.
    if result == PAM_SUCCESS && is_kwallet_login(service) {
        let mut existing = std::ptr::null();
        if unsafe { pam_get_item(pamh, PAM_AUTHTOK, &mut existing) } != PAM_SUCCESS {
            return PAM_AUTHINFO_UNAVAIL;
        }
        if existing.is_null()
            && unsafe { pam_set_item(pamh, PAM_AUTHTOK, c"".as_ptr().cast()) } != PAM_SUCCESS
        {
            return PAM_AUTHINFO_UNAVAIL;
        }
    }
    result
}

/// greetd has no token-only service like `gdm-face`, so the credential is released into its
/// session stack. `greetd-greeter` runs the greeter itself and never qualifies.
fn is_gnome_keyring_login(service: Option<&str>) -> bool {
    matches!(service, Some(FACE_PAM_SERVICE) | Some(GREETD_PAM_SERVICE))
}

fn keyring_backend(
    service: Option<&str>,
    config: &gaze_core::config::Config,
) -> Option<gaze_security::keyring::Backend> {
    use gaze_security::keyring::Backend;
    if is_gnome_keyring_login(service) && config.storage.unlock_gnome_keyring {
        Some(Backend::Gnome)
    } else if is_kwallet_login(service) && config.storage.unlock_kwallet {
        Some(Backend::KWallet)
    } else {
        None
    }
}

fn finish_keyring<F>(
    authenticated: c_int,
    service: Option<&str>,
    config: &gaze_core::config::Config,
    unlocks_open_session: bool,
    supply: F,
) -> c_int
where
    F: FnOnce() -> Result<(), ()>,
{
    if authenticated != PAM_SUCCESS || keyring_backend(service, config).is_none() {
        return authenticated;
    }
    if config.storage.validate_keyring(&config.liveness).is_err() || supply().is_err() {
        return if unlocks_open_session {
            PAM_SUCCESS
        } else {
            PAM_AUTHINFO_UNAVAIL
        };
    }
    PAM_SUCCESS
}

unsafe fn supply_keyring_token(
    pamh: PamHandle,
    username: &str,
    backend: gaze_security::keyring::Backend,
) -> Result<(), ()> {
    unsafe { keyring_token(pamh, username, backend) }
        .map_err(|err| log_keyring_failure(username, backend, &err))
}

unsafe fn keyring_token(
    pamh: PamHandle,
    username: &str,
    backend: gaze_security::keyring::Backend,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        unsafe { libc::geteuid() } == 0,
        "the PAM host is not running as root"
    );
    let mut existing = std::ptr::null();
    anyhow::ensure!(
        unsafe { pam_get_item(pamh, PAM_AUTHTOK, &mut existing) } == PAM_SUCCESS,
        "PAM_AUTHTOK could not be read"
    );
    // GDM's empty password placeholder must not prevent the keyring hand-off.
    if unsafe { existing_token_has_password(existing.cast()) } {
        return Ok(());
    }
    // An unenrolled user has nothing to unlock: leave the keyring locked as before rather
    // than failing the face login for everyone who has not run `gaze keyring`.
    let Some(secret) = gaze_security::keyring::load_for(backend, username)? else {
        return Ok(());
    };
    // Linux-PAM copies the token; our zeroizing buffer is dropped immediately afterwards.
    anyhow::ensure!(
        unsafe { pam_set_item(pamh, PAM_AUTHTOK, secret.as_ptr().cast()) } == PAM_SUCCESS,
        "PAM_AUTHTOK could not be set"
    );
    Ok(())
}

// The chain names the failing step (shadow record, credential file, TPM), never the secret.
fn log_keyring_failure(
    username: &str,
    backend: gaze_security::keyring::Backend,
    err: &anyhow::Error,
) {
    let Ok(message) = CString::new(format!(
        "pam_gaze: {} unlock unavailable for {username}: {err:#}",
        backend.name()
    )) else {
        return;
    };
    unsafe {
        libc::syslog(
            libc::LOG_AUTHPRIV | libc::LOG_WARNING,
            c"%s".as_ptr(),
            message.as_ptr(),
        )
    };
}

const PROMPT_RETIRE_TIMEOUT: Duration = Duration::from_secs(2);
const PROMPT_SIGNAL_INTERVAL: Duration = Duration::from_millis(50);

async fn authenticate_biometric_with_timeout(
    proxy: &GazeProxy<'static>,
    username: &str,
    service: Option<&str>,
    timeout_duration: Duration,
    require_keyring: bool,
) -> Option<AuthOutcome> {
    match timeout(
        timeout_duration,
        authenticate_biometric_with_status_on(proxy, username, service, require_keyring),
    )
    .await
    {
        Ok(Ok((outcome, _))) => Some(outcome),
        Ok(Err(_)) | Err(_) => None,
    }
}

fn first_pass_verdict(outcome: Option<AuthOutcome>) -> FirstPassVerdict {
    match outcome {
        Some(AuthOutcome::NoMatch | AuthOutcome::PasswordRequired) => FirstPassVerdict::NoMatch,
        _ => FirstPassVerdict::Undecided,
    }
}

extern "C" fn interrupt_noop_handler(_sig: c_int) {}

#[inline(never)]
fn interrupt_handler_address() -> usize {
    interrupt_noop_handler as *const () as usize
}

struct InterruptHandlerState {
    active: usize,
    previous: Option<libc::sigaction>,
}

static INTERRUPT_HANDLER_STATE: std::sync::Mutex<InterruptHandlerState> =
    std::sync::Mutex::new(InterruptHandlerState {
        active: 0,
        previous: None,
    });

/// Borrows process-wide SIGUSR1 while a prompt is being interrupted.
/// Overlapping guards restore the host disposition only after the last drop.
struct InterruptHandler {
    installed: bool,
}

impl InterruptHandler {
    fn install() -> Self {
        let mut state = INTERRUPT_HANDLER_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active > 0 {
            state.active += 1;
            return Self { installed: true };
        }

        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = interrupt_handler_address();
            libc::sigemptyset(&mut action.sa_mask);
            action.sa_flags = 0;
            let mut previous: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(libc::SIGUSR1, &action, &mut previous) != 0 {
                return Self { installed: false };
            }
            state.previous = Some(previous);
            state.active = 1;
            Self { installed: true }
        }
    }
}

impl Drop for InterruptHandler {
    fn drop(&mut self) {
        if !self.installed {
            return;
        }
        let mut state = INTERRUPT_HANDLER_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.active == 0 {
            return;
        }
        state.active -= 1;
        if state.active == 0
            && let Some(previous) = state.previous.take()
        {
            unsafe {
                libc::sigaction(libc::SIGUSR1, &previous, std::ptr::null_mut());
            }
        }
    }
}

enum PromptUnblock {
    Injected,
    SignalOnly,
    NoTerminal,
}

/// The caller must hold an [`InterruptHandler`] until the thread is joined: at SIGUSR1's
/// default disposition, a signal still in flight would kill the host process.
fn signal_prompt_until_finished(
    state: &SharedAuthState,
    tid: libc::pthread_t,
    deadline: Duration,
) -> bool {
    let start = std::time::Instant::now();

    let (lock, condvar) = &**state;
    let mut shared_state = lock.lock();
    while !shared_state.finished && start.elapsed() < deadline {
        unsafe {
            libc::pthread_kill(tid, libc::SIGUSR1);
        }
        condvar.wait_for(&mut shared_state, PROMPT_SIGNAL_INTERVAL);
    }
    shared_state.finished
}

/// Bounded, because an injected newline only helps a conversation that reads the terminal. A
/// graphical agent reads its own socket and would never see it.
fn wait_for_prompt_finish_within(state: &SharedAuthState, deadline: Duration) -> bool {
    let start = std::time::Instant::now();
    let (lock, condvar) = &**state;
    let mut shared_state = lock.lock();
    while !shared_state.finished {
        let Some(left) = deadline.checked_sub(start.elapsed()) else {
            break;
        };
        condvar.wait_for(&mut shared_state, left);
    }
    shared_state.finished
}

/// Only terminal-reading conversations can be retired with newline injection or EINTR.
/// A graphical locker may inherit /dev/tty while still waiting on its own uninterruptible dialog.
fn prompt_is_retirable(service: Option<&str>) -> bool {
    service_reads_the_tty(service) && has_interactive_tty()
}

fn prompt_is_finished(state: &SharedAuthState) -> bool {
    let (lock, _) = &**state;
    lock.lock().finished
}

/// sudo records a password read cut short by a signal as an interrupt and fails the command
/// even though PAM succeeded, and its askpass path waits out every signal for the helper to exit.
fn host_fails_interrupted_prompt(service: Option<&str>) -> bool {
    matches!(service, Some("sudo" | "sudo-i"))
}

const FINISH_PROMPT_HINT: &str = "Face Verified. Press Enter to continue.";

fn retire_prompt(
    state: &SharedAuthState,
    prompt_thread: thread::JoinHandle<()>,
    service: Option<&str>,
) {
    let tid = prompt_thread.as_pthread_t();
    // Held past the join, so no signal outlives the handler.
    let _interrupts = InterruptHandler::install();
    let no_signals = host_fails_interrupted_prompt(service);

    // Nothing to unblock if the user already answered, and an injected newline would be left
    // for the confirmation prompt, which takes a bare newline as the confirmation.
    let mut retired = prompt_is_finished(state);
    let mut newline_left = false;

    if !retired {
        retired = match unblock_terminal() {
            PromptUnblock::Injected => {
                let consumed = wait_for_prompt_finish_within(state, PROMPT_RETIRE_TIMEOUT);
                newline_left = !consumed;
                consumed
            }
            PromptUnblock::SignalOnly | PromptUnblock::NoTerminal if no_signals => false,
            // Signalling interrupts the blocking read itself, so it needs no terminal and is the
            // only lever left when there is none.
            PromptUnblock::SignalOnly | PromptUnblock::NoTerminal => {
                signal_prompt_until_finished(state, tid, PROMPT_RETIRE_TIMEOUT)
            }
        };
    }

    // An askpass helper or a terminal that refused the newline: only the user can end the read.
    if !retired && no_signals {
        let _ = write_tty_line(service, FINISH_PROMPT_HINT);
        wait_for_prompt_finish(state);
        retired = true;
    }

    // The thread holds the handle `pam_end` is about to free, so it cannot be abandoned. Keep
    // interrupting rather than blocking in `join` with nothing left trying to wake it.
    while !retired {
        retired = signal_prompt_until_finished(state, tid, PROMPT_RETIRE_TIMEOUT);
    }

    let _ = prompt_thread.join();

    if newline_left {
        discard_terminal_input();
    }
}

fn discard_terminal_input() {
    let Ok(tty) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    else {
        return;
    };
    let fd = tty.as_raw_fd();
    if unsafe { libc::tcgetpgrp(fd) == libc::getpgrp() } {
        unsafe { libc::tcflush(fd, libc::TCIFLUSH) };
    }
}

/// Push a newline into the tty's input queue to unblock the PAM conversation read. TIOCSTI is
/// compiled out or sysctl-disabled on hardened kernels, so failure falls back to signalling.
fn unblock_terminal() -> PromptUnblock {
    let Ok(tty) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
    else {
        return PromptUnblock::NoTerminal;
    };

    let fd = tty.as_raw_fd();
    let nl = b'\n' as libc::c_char;
    if unsafe { libc::ioctl(fd, libc::TIOCSTI, &nl as *const libc::c_char) == 0 } {
        PromptUnblock::Injected
    } else {
        PromptUnblock::SignalOnly
    }
}

/// Block prompt signals on this thread and its children so only the prompt thread receives them.
/// That thread unblocks them to let Ctrl-C and host timeouts interrupt the intended read.
struct RouteSignalsToPrompt {
    previous: libc::sigset_t,
}

impl RouteSignalsToPrompt {
    fn install() -> Self {
        let set = host_prompt_signals();
        let mut previous: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous) };
        Self { previous }
    }
}

impl Drop for RouteSignalsToPrompt {
    fn drop(&mut self) {
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, std::ptr::null_mut()) };
    }
}

unsafe fn do_authenticate_simultaneous(
    pamh: PamHandle,
    flags: c_int,
    _options: PamOptions,
) -> c_int {
    // Before the runtime and the D-Bus connection exist, so their threads inherit the mask.
    let signals_to_prompt = RouteSignalsToPrompt::install();
    let service = unsafe { get_pam_service(pamh) };
    if service_defers_to_face_service(service.as_deref())
        || service_defers_to_face_slot(service.as_deref())
    {
        return PAM_IGNORE;
    }

    let silent = caller_wants_silence(flags);

    // A prompt with no possible response would block indefinitely rather than race.
    if service_cannot_be_prompted(service.as_deref()) {
        return PAM_IGNORE;
    }

    let (username, rt) = match unsafe { username_and_runtime(pamh) } {
        Ok(ctx) => ctx,
        Err(code) => return code,
    };

    let FaceSession {
        config,
        proxy,
        is_internal,
        unlocks_open_session,
    } = match rt.block_on(open_face_session(&username, service.as_deref())) {
        Ok(session) => session,
        Err(code) => return code,
    };

    let require_confirmation = confirmation_required(Some(&config.auth), service.as_deref());
    let auth = config.auth.clone();
    let require_keyring = keyring_backend(service.as_deref(), &config).is_some();
    let finish = |authenticated: c_int| unsafe {
        finish_face_login(
            pamh,
            authenticated,
            service.as_deref(),
            &config,
            &username,
            silent,
            is_internal,
            unlocks_open_session,
        )
    };

    let is_polkit = matches!(service, Some(ref s) if s == "polkit-1");
    // Only a terminal conversation can be retired; any other one would resume its wait after
    // every signal. Polkit is exempt: it consumes the prompt for confirmation.
    let concurrent = prompt_is_retirable(service.as_deref()) || is_polkit;

    // Without a concurrent prompt the password is only asked for after the scan, so offering
    // it now would invite typing into a field that is not listening yet.
    let opening_prompt = match (is_internal, concurrent) {
        (true, true) => GAZE_MSG_LOOK_OR_PASSWORD,
        (true, false) => GAZE_MSG_LOOK_CAMERA,
        (false, true) => LOOK_OR_PASSWORD_PROMPT,
        (false, false) => LOOK_PROMPT,
    };
    let prompt_line = unsafe {
        announce_prompt(
            pamh,
            service.as_deref(),
            silent,
            opening_prompt,
            is_internal,
        )
    };

    if !concurrent {
        drop(signals_to_prompt);
        let verdict = rt.block_on(verify_within(
            &proxy,
            &username,
            service.as_deref(),
            camera_auth_timeout(&auth, &config.liveness, &config.cameras, service.as_deref()),
            require_keyring,
        ));
        if let Some(handoff) = sequential_handoff(&verdict) {
            unsafe { record_first_pass_verdict(pamh, handoff) };
        }
        if let Some(message) = failure_message(&verdict, is_internal) {
            unsafe { report_outcome(pamh, service.as_deref(), silent, message, is_internal) };
            return PAM_AUTHINFO_UNAVAIL;
        }
        if require_confirmation {
            // Its own conversation, on this thread, so there is nothing left to unblock.
            let confirmed = if is_internal {
                unsafe { confirm_authentication_internal(pamh) }
            } else {
                unsafe { confirm_authentication(pamh, service.as_deref(), prompt_line) }
            };
            return finish(if confirmed { PAM_SUCCESS } else { PAM_AUTH_ERR });
        }
        unsafe { report_face_verified(pamh, service.as_deref(), silent, prompt_line, is_internal) };
        return finish(PAM_SUCCESS);
    }

    let state = new_auth_state();

    let notify = Arc::new(tokio::sync::Notify::new());
    let notify_clone = Arc::clone(&notify);
    let prompt_thread = spawn_prompt_thread(pamh, &state, move || {
        notify_clone.notify_one();
    });

    let biometric_fut = authenticate_biometric_with_timeout(
        &proxy,
        &username,
        service.as_deref(),
        camera_auth_timeout(&auth, &config.liveness, &config.cameras, service.as_deref()),
        require_keyring,
    );
    let password_fut = notify.notified();

    enum SelectorResult {
        Biometric(Option<AuthOutcome>),
        Password,
    }

    let select_res = rt.block_on(async {
        tokio::select! {
            bio_res = biometric_fut => SelectorResult::Biometric(bio_res),
            _ = password_fut => SelectorResult::Password,
        }
    });

    match select_res {
        SelectorResult::Password => {
            // The cancelled verifier's drop guard needs the runtime to run its release task.
            rt.block_on(release_claim(&proxy));
            unsafe { record_first_pass_verdict(pamh, FirstPassVerdict::Preempted) };
            let fallback = unsafe { wait_for_password_and_fallback(pamh, &state) };
            let _ = prompt_thread.join();
            fallback
        }
        SelectorResult::Biometric(bio_res) => {
            if bio_res != Some(AuthOutcome::Match) {
                unsafe { record_first_pass_verdict(pamh, first_pass_verdict(bio_res)) };
                if bio_res == Some(AuthOutcome::PasswordRequired) {
                    wait_for_prompt_started(&state);
                    std::thread::sleep(POLKIT_PROMPT_SETTLE);
                    unsafe {
                        report_outcome(
                            pamh,
                            service.as_deref(),
                            silent,
                            password_required_message(is_internal),
                            is_internal,
                        )
                    };
                }
                let fallback = unsafe { wait_for_password_and_fallback(pamh, &state) };
                let _ = prompt_thread.join();
                return fallback;
            }

            if !require_confirmation {
                retire_prompt(&state, prompt_thread, service.as_deref());
                unsafe {
                    report_face_verified(
                        pamh,
                        service.as_deref(),
                        silent,
                        PromptLine::Printed,
                        is_internal,
                    )
                };
                return finish(PAM_SUCCESS);
            }

            if !is_polkit {
                retire_prompt(&state, prompt_thread, service.as_deref());
                let confirmed = if is_internal {
                    unsafe { confirm_authentication_internal(pamh) }
                } else {
                    unsafe { confirm_authentication(pamh, service.as_deref(), PromptLine::Printed) }
                };
                finish(if confirmed { PAM_SUCCESS } else { PAM_AUTH_ERR })
            } else {
                finish(unsafe {
                    confirm_graphical_polkit(pamh, &state, prompt_thread, is_internal)
                })
            }
        }
    }
}

pub unsafe fn do_authenticate(pamh: PamHandle, flags: c_int, options: PamOptions) -> c_int {
    let result = unsafe { authenticate_in_scope(pamh, flags, options) };
    settled_code(unsafe { get_pam_service(pamh) }.as_deref(), result)
}

fn settled_code(service: Option<&str>, result: c_int) -> c_int {
    if result == PAM_IGNORE && service_must_not_ignore(service) {
        PAM_AUTHINFO_UNAVAIL
    } else {
        result
    }
}

unsafe fn authenticate_in_scope(pamh: PamHandle, flags: c_int, options: PamOptions) -> c_int {
    let service = unsafe { get_pam_service(pamh) };
    if face_auth_out_of_scope(
        service.as_deref(),
        unsafe { get_pam_rhost(pamh) }.as_deref(),
    ) {
        return PAM_IGNORE;
    }
    if unsafe { libc::geteuid() } == 0
        && !root_service_is_local(
            service.as_deref(),
            unsafe { get_pam_tty(pamh) }.as_deref(),
            options.local,
        )
    {
        return PAM_IGNORE;
    }
    if unsafe { libc::geteuid() } == 0
        && invoked_by_another_user(
            unsafe { libc::getuid() },
            unsafe { get_username(pamh) }
                .as_deref()
                .and_then(account_uid),
        )
    {
        return PAM_IGNORE;
    }
    // Retry entries keep their own first-pass logic and are meant to scan again.
    let once_per_pass =
        options.mode != PamMode::Retry && !service_restarts_at_once(service.as_deref());
    if once_per_pass && unsafe { scanned_in_this_pass(pamh) } {
        return PAM_IGNORE;
    }
    let result = unsafe { authenticate_face(pamh, flags, options) };
    if once_per_pass && result != PAM_SUCCESS && result != PAM_IGNORE {
        unsafe { record_scan_finished(pamh) };
    }
    unsafe { track_duress_clear(pamh, result) };
    result
}

unsafe fn authenticate_face(pamh: PamHandle, flags: c_int, options: PamOptions) -> c_int {
    // The managed login entry owns the scan. Shared distro stacks may contain another
    // Gaze entry (including simultaneous/retry); reaching it on fallback must not scan again.
    if is_kwallet_login(unsafe { get_pam_service(pamh) }.as_deref()) {
        let mut attempted = std::ptr::null();
        if unsafe { pam_get_data(pamh, c"gaze_kde_login_attempted".as_ptr(), &mut attempted) }
            == PAM_SUCCESS
        {
            return PAM_IGNORE;
        }
        if options.kde_login
            && unsafe {
                pam_set_data(
                    pamh,
                    c"gaze_kde_login_attempted".as_ptr(),
                    c"attempted".as_ptr().cast_mut().cast(),
                    None,
                )
            } != PAM_SUCCESS
        {
            return PAM_AUTHINFO_UNAVAIL;
        }
    }
    match options.mode {
        PamMode::Sequential | PamMode::Retry => unsafe {
            do_authenticate_sequential(pamh, flags, options)
        },
        PamMode::Simultaneous => unsafe { do_authenticate_simultaneous(pamh, flags, options) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaze_core::dbus::CaptureStatus;
    use std::cell::Cell;
    use std::sync::mpsc;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Instant;

    fn keyring_config() -> gaze_core::config::Config {
        let mut config = gaze_core::config::Config::default();
        config.storage.encrypt_templates = true;
        config.storage.unlock_gnome_keyring = true;
        config.liveness.enabled = true;
        config
    }

    #[test]
    fn a_refusal_or_a_dark_frame_is_not_retried() {
        use gaze_core::dbus::CaptureStatus;
        let slot = GiveUpRetry::for_service(Some(KDE_FINGERPRINT_PAM_SERVICE));
        assert!(slot.worth_another_look(Some(CaptureStatus::NoFace), Duration::ZERO));
        assert!(slot.worth_another_look(None, Duration::ZERO));
        assert!(!slot.worth_another_look(Some(CaptureStatus::TooDark), Duration::ZERO));
        assert!(!slot.worth_another_look(Some(CaptureStatus::Unused), Duration::ZERO));
        assert!(!GiveUpRetry::for_service(Some("sudo")).worth_another_look(None, Duration::ZERO));
    }

    #[test]
    fn the_kde_face_method_never_ignores_since_its_stack_could_unlock() {
        assert_eq!(
            settled_code(Some(KDE_FACE_PAM_SERVICE), PAM_IGNORE),
            PAM_AUTHINFO_UNAVAIL
        );
        for code in [PAM_SUCCESS, PAM_AUTH_ERR, PAM_AUTHINFO_UNAVAIL] {
            assert_eq!(settled_code(Some(KDE_FACE_PAM_SERVICE), code), code);
        }
        for service in [Some(KDE_FINGERPRINT_PAM_SERVICE), Some("sudo"), None] {
            assert_eq!(settled_code(service, PAM_IGNORE), PAM_IGNORE, "{service:?}");
        }
    }

    #[test]
    fn the_kde_face_method_waits_out_darkness_but_not_a_refusal() {
        use gaze_core::dbus::CaptureStatus;
        let method = GiveUpRetry::for_service(Some(KDE_FACE_PAM_SERVICE));
        assert!(method.worth_another_look(Some(CaptureStatus::TooDark), Duration::ZERO));
        assert!(method.worth_another_look(Some(CaptureStatus::NoFace), Duration::ZERO));
        assert!(!method.worth_another_look(Some(CaptureStatus::Unused), Duration::ZERO));
    }

    #[test]
    fn only_sudo_is_never_signalled_out_of_its_prompt() {
        assert!(host_fails_interrupted_prompt(Some("sudo")));
        assert!(host_fails_interrupted_prompt(Some("sudo-i")));
        assert!(!host_fails_interrupted_prompt(Some("su")));
        assert!(!host_fails_interrupted_prompt(None));
    }

    #[test]
    fn failed_face_liveness_or_confirmation_never_reads_a_credential() {
        for failure in [
            PAM_AUTH_ERR,
            PAM_AUTHINFO_UNAVAIL,
            PAM_IGNORE,
            PAM_SERVICE_ERR,
        ] {
            assert_eq!(
                finish_keyring(
                    failure,
                    Some(FACE_PAM_SERVICE),
                    &keyring_config(),
                    false,
                    || panic!("must not release")
                ),
                failure
            );
        }
    }

    #[test]
    fn a_missing_credential_blocks_a_login_but_not_an_open_session() {
        for (service, wallet) in [(FACE_PAM_SERVICE, false), ("plasmalogin", true)] {
            let mut config = keyring_config();
            config.storage.unlock_gnome_keyring = !wallet;
            config.storage.unlock_kwallet = wallet;
            let finish = |authenticated, open_session| {
                finish_keyring(authenticated, Some(service), &config, open_session, || {
                    Err(())
                })
            };
            assert_eq!(finish(PAM_SUCCESS, false), PAM_AUTHINFO_UNAVAIL);
            assert_eq!(finish(PAM_SUCCESS, true), PAM_SUCCESS);
            for failure in [PAM_AUTH_ERR, PAM_AUTHINFO_UNAVAIL, PAM_IGNORE] {
                assert_eq!(finish(failure, true), failure);
            }
        }
    }

    #[test]
    fn every_scan_that_does_not_match_has_a_message() {
        assert_eq!(
            failure_message(&Verdict::Reached(AuthOutcome::Match, None), false),
            None
        );
        for (verdict, text, internal) in [
            (
                Verdict::Reached(AuthOutcome::NoMatch, Some(CaptureStatus::Usable)),
                FACE_NOT_RECOGNIZED,
                GAZE_MSG_FACE_NOT_RECOGNIZED,
            ),
            (
                Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::TooDark)),
                FACE_TOO_DARK,
                GAZE_MSG_FACE_TOO_DARK,
            ),
            (
                Verdict::Reached(AuthOutcome::DaemonLost, Some(CaptureStatus::Ready)),
                FACE_UNAVAILABLE,
                GAZE_MSG_FACE_UNAVAILABLE,
            ),
            (Verdict::Failed, FACE_UNAVAILABLE, GAZE_MSG_FACE_UNAVAILABLE),
            (Verdict::Exhausted, FACE_TIMED_OUT, GAZE_MSG_FACE_TIMED_OUT),
        ] {
            assert_eq!(failure_message(&verdict, false), Some(text));
            assert_eq!(failure_message(&verdict, true), Some(internal));
        }
    }

    #[test]
    fn the_omarchy_timeout_outlasts_the_longest_scan() {
        let service = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../integrations/omarchy/Service.qml"
        ))
        .unwrap();
        let limit: u64 = service
            .split("id: faceTimeoutTimer")
            .nth(1)
            .and_then(|timer| timer.split("interval:").nth(1))
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap()
            .parse()
            .unwrap();
        let longest = DAEMON_SETUP_TIMEOUT
            + Duration::from_secs(CAMERA_AUTH_TIMEOUT_SECS)
            + Duration::from_millis(gaze_core::config::MAX_AUTH_DELAY_MS)
            + gaze_core::config::CAMERA_FALLBACK_BUDGET
                * gaze_core::config::MAX_CAMERA_FALLBACKS as u32;
        assert!(Duration::from_millis(limit) > longest);
    }

    #[test]
    fn keyring_is_opt_in_and_limited_to_login_services() {
        assert_eq!(
            finish_keyring(
                PAM_SUCCESS,
                Some(FACE_PAM_SERVICE),
                &Default::default(),
                false,
                || panic!("disabled")
            ),
            PAM_SUCCESS
        );
        for service in [
            None,
            Some("sudo"),
            Some("gdm-password"),
            Some("kde-fingerprint"),
            Some("login"),
            Some("greetd-greeter"),
        ] {
            assert_eq!(
                finish_keyring(PAM_SUCCESS, service, &keyring_config(), false, || panic!(
                    "not a keyring login"
                )),
                PAM_SUCCESS
            );
        }
        for service in [FACE_PAM_SERVICE, GREETD_PAM_SERVICE] {
            assert_eq!(
                finish_keyring(PAM_SUCCESS, Some(service), &keyring_config(), false, || Ok(
                    ()
                )),
                PAM_SUCCESS
            );
            assert_eq!(
                finish_keyring(
                    PAM_SUCCESS,
                    Some(service),
                    &keyring_config(),
                    false,
                    || Err(())
                ),
                PAM_AUTHINFO_UNAVAIL
            );
        }
    }

    #[test]
    fn kwallet_release_is_limited_to_successful_enabled_kde_logins() {
        let mut config = keyring_config();
        config.storage.unlock_gnome_keyring = false;
        config.storage.unlock_kwallet = true;
        for service in ["sddm", "plasmalogin", "plasmalogin-fingerprint"] {
            for failure in [
                PAM_AUTH_ERR,
                PAM_AUTHINFO_UNAVAIL,
                PAM_IGNORE,
                PAM_SERVICE_ERR,
            ] {
                assert_eq!(
                    finish_keyring(failure, Some(service), &config, false, || panic!(
                        "failed authentication"
                    )),
                    failure
                );
            }
            assert_eq!(
                finish_keyring(PAM_SUCCESS, Some(service), &config, false, || Ok(())),
                PAM_SUCCESS
            );
            assert_eq!(
                finish_keyring(PAM_SUCCESS, Some(service), &config, false, || Err(())),
                PAM_AUTHINFO_UNAVAIL
            );
            config.liveness.enabled = false;
            assert_eq!(
                finish_keyring(PAM_SUCCESS, Some(service), &config, false, || panic!(
                    "no liveness"
                )),
                PAM_AUTHINFO_UNAVAIL
            );
            config.liveness.enabled = true;
            config.storage.encrypt_templates = false;
            assert_eq!(
                finish_keyring(PAM_SUCCESS, Some(service), &config, false, || panic!(
                    "no TPM"
                )),
                PAM_AUTHINFO_UNAVAIL
            );
            config.storage.encrypt_templates = true;
        }
        for service in [
            None,
            Some("sudo"),
            Some("polkit-1"),
            Some("kde"),
            Some("kde-fingerprint"),
            Some("kde-smartcard"),
            Some("gdm-face"),
            Some("sddm-autologin"),
            Some("login"),
        ] {
            assert_eq!(
                finish_keyring(PAM_SUCCESS, service, &config, false, || panic!(
                    "not a KDE login"
                )),
                PAM_SUCCESS
            );
        }
        config.storage.unlock_kwallet = false;
        assert_eq!(
            finish_keyring(PAM_SUCCESS, Some("sddm"), &config, false, || panic!(
                "disabled"
            )),
            PAM_SUCCESS
        );
        assert!(parse_pam_options(["kde-login"]).kde_login);
        assert!(parse_pam_options(["local"]).local);
        assert!(!parse_pam_options(["retyr"]).local);
        assert_eq!(parse_pam_options(["retyr"]).mode, PamMode::Sequential);
    }

    #[test]
    fn keyring_replaces_gdms_empty_password_placeholder() {
        assert!(!unsafe { existing_token_has_password(std::ptr::null()) });
        assert!(!unsafe { existing_token_has_password(c"".as_ptr()) });
        assert!(unsafe { existing_token_has_password(c"password".as_ptr()) });
    }

    #[test]
    fn keyring_requires_tpm_configuration_and_liveness() {
        let mut config = keyring_config();
        config.storage.encrypt_templates = false;
        assert_eq!(
            finish_keyring(
                PAM_SUCCESS,
                Some(FACE_PAM_SERVICE),
                &config,
                false,
                || panic!("no TPM")
            ),
            PAM_AUTHINFO_UNAVAIL
        );
        config.storage.encrypt_templates = true;
        config.liveness.enabled = false;
        assert_eq!(
            finish_keyring(
                PAM_SUCCESS,
                Some(FACE_PAM_SERVICE),
                &config,
                false,
                || panic!("no liveness")
            ),
            PAM_AUTHINFO_UNAVAIL
        );
    }

    #[test]
    fn successful_biometrics_supply_token_once_and_failure_requests_password_fallback() {
        let supplied = Cell::new(0);
        assert_eq!(
            finish_keyring(
                PAM_SUCCESS,
                Some(FACE_PAM_SERVICE),
                &keyring_config(),
                false,
                || {
                    supplied.set(supplied.get() + 1);
                    Ok(())
                }
            ),
            PAM_SUCCESS
        );
        assert_eq!(supplied.get(), 1);
        assert_eq!(
            finish_keyring(
                PAM_SUCCESS,
                Some(FACE_PAM_SERVICE),
                &keyring_config(),
                false,
                || Err(())
            ),
            PAM_AUTHINFO_UNAVAIL
        );
    }

    #[test]
    fn mode_parsing_defaults_to_sequential() {
        assert_eq!(
            parse_pam_options(Vec::<&str>::new()).mode,
            PamMode::Sequential
        );
        assert_eq!(
            parse_pam_options(["debug", "silent"]).mode,
            PamMode::Sequential
        );
    }

    #[test]
    fn mode_parsing_detects_retry() {
        assert_eq!(parse_pam_options(["retry"]).mode, PamMode::Retry);
        assert_eq!(parse_pam_options(["debug", "retry"]).mode, PamMode::Retry);
    }

    #[test]
    fn last_mode_token_wins() {
        assert_eq!(
            parse_pam_options(["simultaneous", "retry"]).mode,
            PamMode::Retry
        );
        assert_eq!(
            parse_pam_options(["retry", "simultaneous"]).mode,
            PamMode::Simultaneous
        );
    }

    #[test]
    fn only_terminal_conversations_are_retirable() {
        for service in TTY_CONVERSATION_SERVICES {
            assert!(service_reads_the_tty(Some(service)));
        }
        assert!(!service_reads_the_tty(Some("hyprlock")));
        assert!(!service_reads_the_tty(Some("polkit-1")));
        assert!(!service_reads_the_tty(None));
    }

    #[test]
    fn a_definitive_non_match_stands_the_retry_down() {
        assert!(!retry_is_warranted(Some(FirstPassVerdict::NoMatch)));
    }

    #[test]
    fn an_undecided_first_pass_earns_a_retry() {
        assert!(retry_is_warranted(Some(FirstPassVerdict::Undecided)));
        assert!(retry_is_warranted(Some(FirstPassVerdict::Preempted)));
    }

    #[test]
    fn a_retry_module_standing_alone_still_runs() {
        assert!(retry_is_warranted(None));
    }

    #[test]
    fn only_a_reached_non_match_hands_off_as_non_match() {
        assert_eq!(
            sequential_handoff(&Verdict::Reached(AuthOutcome::NoMatch, None)),
            Some(FirstPassVerdict::NoMatch)
        );
        assert_eq!(
            sequential_handoff(&Verdict::Reached(AuthOutcome::Unavailable, None)),
            Some(FirstPassVerdict::Undecided)
        );
        assert_eq!(
            sequential_handoff(&Verdict::Exhausted),
            Some(FirstPassVerdict::Undecided)
        );
        assert_eq!(
            sequential_handoff(&Verdict::Failed),
            Some(FirstPassVerdict::Undecided)
        );
    }

    #[test]
    fn kde_lock_slots_fail_a_give_up_the_next_look_could_clear() {
        let clearable = [
            Verdict::Reached(AuthOutcome::DaemonLost, Some(CaptureStatus::Ready)),
            Verdict::Exhausted,
            Verdict::Reached(AuthOutcome::Unavailable, None),
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::NoFace)),
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::TooDark)),
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::Clipped)),
        ];
        let lasting = [
            Verdict::Failed,
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::Unused)),
        ];
        for slot in [
            KDE_FINGERPRINT_PAM_SERVICE,
            KDE_SMARTCARD_PAM_SERVICE,
            KDE_FACE_PAM_SERVICE,
        ] {
            for verdict in &clearable {
                assert_eq!(
                    give_up_code(Some(slot), verdict),
                    PAM_AUTH_ERR,
                    "{slot} {verdict:?}"
                );
            }
            for verdict in &lasting {
                assert_eq!(
                    give_up_code(Some(slot), verdict),
                    PAM_AUTHINFO_UNAVAIL,
                    "{slot} {verdict:?}"
                );
            }
        }
        for service in [
            Some(PLASMALOGIN_FACE_PAM_SERVICE),
            Some("kde"),
            Some("sudo"),
            None,
        ] {
            for verdict in clearable.iter().chain(&lasting) {
                assert_eq!(
                    give_up_code(service, verdict),
                    PAM_AUTHINFO_UNAVAIL,
                    "{service:?} {verdict:?}"
                );
            }
        }
    }

    #[test]
    fn a_match_hands_nothing_off() {
        assert_eq!(
            sequential_handoff(&Verdict::Reached(AuthOutcome::Match, None)),
            None
        );
    }

    #[test]
    fn a_timed_out_camera_is_undecided_not_a_non_match() {
        assert_eq!(first_pass_verdict(None), FirstPassVerdict::Undecided);
        assert_eq!(
            first_pass_verdict(Some(AuthOutcome::Unavailable)),
            FirstPassVerdict::Undecided
        );
        assert_eq!(
            first_pass_verdict(Some(AuthOutcome::NoMatch)),
            FirstPassVerdict::NoMatch
        );
    }

    #[test]
    fn mode_parsing_detects_simultaneous() {
        assert_eq!(
            parse_pam_options(["simultaneous"]).mode,
            PamMode::Simultaneous
        );
        assert_eq!(
            parse_pam_options(["debug", "simultaneous", "other"]).mode,
            PamMode::Simultaneous
        );
        assert_eq!(parse_pam_options(["grosshack"]).mode, PamMode::Sequential);
    }

    #[test]
    fn options_parsing_detects_modes() {
        assert_eq!(
            parse_pam_options(Vec::<&str>::new()),
            PamOptions {
                mode: PamMode::Sequential,
                kde_login: false,
                local: false,
            }
        );
        assert_eq!(
            parse_pam_options(["simultaneous"]),
            PamOptions {
                mode: PamMode::Simultaneous,
                kde_login: false,
                local: false,
            }
        );
        assert_eq!(
            parse_pam_options(["other", "simultaneous"]),
            PamOptions {
                mode: PamMode::Simultaneous,
                kde_login: false,
                local: false,
            }
        );
    }

    type Unreachable = &'static str;

    fn scripted(
        script: Vec<Attempt<Unreachable>>,
    ) -> impl FnMut() -> std::future::Ready<Attempt<Unreachable>> {
        let calls = Cell::new(0usize);
        move || {
            let index = calls.get().min(script.len() - 1);
            calls.set(calls.get() + 1);
            std::future::ready(script[index])
        }
    }

    #[test]
    fn a_refused_prompt_goes_to_the_password_without_another_scan() {
        let verdict = Verdict::Reached(AuthOutcome::PasswordRequired, None);

        assert_eq!(
            sequential_handoff(&verdict),
            Some(FirstPassVerdict::NoMatch)
        );
        assert_eq!(
            first_pass_verdict(Some(AuthOutcome::PasswordRequired)),
            FirstPassVerdict::NoMatch
        );
        assert_eq!(
            give_up_code(Some("polkit-1"), &verdict),
            PAM_AUTHINFO_UNAVAIL
        );
        assert_eq!(password_required_message(true), GAZE_MSG_PASSWORD_REQUIRED);
        assert_eq!(password_required_message(false), FACE_PASSWORD_REQUIRED);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_prompt_is_final_even_where_retrying_is_enabled() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![
                Ok((AuthOutcome::PasswordRequired, None)),
                Ok((AuthOutcome::Match, None)),
            ]),
        )
        .await;
        assert_eq!(
            verdict,
            Verdict::Reached(AuthOutcome::PasswordRequired, None)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_match_is_returned_without_retrying() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![Ok((AuthOutcome::Match, None))]),
        )
        .await;
        assert_eq!(verdict, Verdict::Reached(AuthOutcome::Match, None));
    }

    #[tokio::test(start_paused = true)]
    async fn a_no_match_is_final_even_where_retrying_is_enabled() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![
                Ok((AuthOutcome::NoMatch, None)),
                Ok((AuthOutcome::Match, None)),
            ]),
        )
        .await;
        assert_eq!(verdict, Verdict::Reached(AuthOutcome::NoMatch, None));
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_frame_is_retried_until_a_face_arrives() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![
                Ok((AuthOutcome::Unavailable, Some(CaptureStatus::NoFace))),
                Ok((AuthOutcome::Unavailable, Some(CaptureStatus::NoFace))),
                Ok((AuthOutcome::Match, None)),
            ]),
        )
        .await;
        assert_eq!(verdict, Verdict::Reached(AuthOutcome::Match, None));
    }

    #[tokio::test(start_paused = true)]
    async fn darkness_is_not_retried() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![
                Ok((AuthOutcome::Unavailable, Some(CaptureStatus::TooDark))),
                Ok((AuthOutcome::Match, None)),
            ]),
        )
        .await;
        assert_eq!(
            verdict,
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::TooDark))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn darkness_is_waited_out_for_the_kde_face_method() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::BrieflyDark,
            scripted(vec![
                Ok((AuthOutcome::Unavailable, Some(CaptureStatus::TooDark))),
                Ok((AuthOutcome::Match, None)),
            ]),
        )
        .await;
        assert_eq!(verdict, Verdict::Reached(AuthOutcome::Match, None));
    }

    #[tokio::test(start_paused = true)]
    async fn lasting_darkness_is_reported_after_a_short_wait() {
        let started = tokio::time::Instant::now();
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::BrieflyDark,
            scripted(vec![Ok((
                AuthOutcome::Unavailable,
                Some(CaptureStatus::TooDark),
            ))]),
        )
        .await;
        assert_eq!(
            verdict,
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::TooDark))
        );
        assert!(started.elapsed() >= DARK_WAIT);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn a_give_up_is_returned_once_without_retrying() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::Never,
            scripted(vec![
                Ok((AuthOutcome::Unavailable, Some(CaptureStatus::NoFace))),
                Ok((AuthOutcome::Match, None)),
            ]),
        )
        .await;
        assert_eq!(
            verdict,
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::NoFace))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn retrying_stops_at_the_budget_and_reports_the_last_reason() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![Ok((
                AuthOutcome::Unavailable,
                Some(CaptureStatus::NoFace),
            ))]),
        )
        .await;
        assert_eq!(
            verdict,
            Verdict::Reached(AuthOutcome::Unavailable, Some(CaptureStatus::NoFace))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_scan_that_never_returns_is_reported_as_exhausted() {
        let verdict = verify_until(Duration::from_secs(12), GiveUpRetry::UnlessDark, || {
            std::future::pending::<Attempt<Unreachable>>()
        })
        .await;
        assert_eq!(verdict, Verdict::Exhausted);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_daemon_falls_back_before_the_scan() {
        let start = tokio::time::Instant::now();
        let result = within_setup_timeout(std::future::pending::<Result<(), c_int>>()).await;
        assert_eq!(result, Err(PAM_AUTHINFO_UNAVAIL));
        assert_eq!(start.elapsed(), DAEMON_SETUP_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_within_the_setup_timeout_is_kept() {
        assert_eq!(within_setup_timeout(async { Ok(1) }).await, Ok(1));
        assert_eq!(
            within_setup_timeout(async { Err::<(), _>(PAM_IGNORE) }).await,
            Err(PAM_IGNORE)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreachable_daemon_is_not_retried() {
        let verdict = verify_until(
            Duration::from_secs(12),
            GiveUpRetry::UnlessDark,
            scripted(vec![Err("no bus")]),
        )
        .await;
        assert_eq!(verdict, Verdict::Failed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_zero_budget_does_not_scan_at_all() {
        let verdict = verify_until(
            Duration::ZERO,
            GiveUpRetry::UnlessDark,
            || -> std::future::Ready<Attempt<Unreachable>> {
                panic!("must not attempt verification with no budget")
            },
        )
        .await;
        assert_eq!(verdict, Verdict::Exhausted);
    }

    static PROCESS_WIDE_SIGNAL_DISPOSITION: Mutex<()> = Mutex::new(());

    fn exclusive_signals() -> MutexGuard<'static, ()> {
        PROCESS_WIDE_SIGNAL_DISPOSITION
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn mark_finished(state: &SharedAuthState) {
        let (lock, condvar) = &**state;
        lock.lock().finished = true;
        condvar.notify_all();
    }

    fn parked_thread() -> (thread::JoinHandle<()>, mpsc::Sender<()>) {
        let (tx, rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || while rx.recv().is_ok() {});
        (handle, tx)
    }

    #[test]
    fn a_finished_prompt_is_retired_without_signalling() {
        let _signals = exclusive_signals();
        let state = new_auth_state();
        mark_finished(&state);
        let (handle, tx) = parked_thread();

        let _interrupts = InterruptHandler::install();
        let start = Instant::now();
        let retired =
            signal_prompt_until_finished(&state, handle.as_pthread_t(), Duration::from_secs(5));

        assert!(retired);
        assert!(
            start.elapsed() < Duration::from_millis(250),
            "should not have waited: {:?}",
            start.elapsed()
        );

        drop(tx);
        let _ = handle.join();
    }

    #[test]
    fn an_unanswerable_prompt_is_abandoned_at_the_deadline() {
        let _signals = exclusive_signals();
        let state = new_auth_state();
        let (handle, tx) = parked_thread();
        let deadline = Duration::from_millis(250);

        let _interrupts = InterruptHandler::install();
        let start = Instant::now();
        let retired = signal_prompt_until_finished(&state, handle.as_pthread_t(), deadline);
        let waited = start.elapsed();

        assert!(
            !retired,
            "an unfinished prompt must report that it was abandoned"
        );
        assert!(waited >= deadline, "gave up too early: {waited:?}");
        assert!(
            waited < Duration::from_secs(2),
            "did not honour the deadline: {waited:?}"
        );

        drop(tx);
        let _ = handle.join();
    }

    #[test]
    fn overlapping_interrupt_handlers_restore_only_after_the_last_guard() {
        extern "C" fn host_handler(_sig: c_int) {}

        let _signals = exclusive_signals();
        let mut host: libc::sigaction = unsafe { std::mem::zeroed() };
        host.sa_sigaction = host_handler as *const () as usize;
        let mut original: libc::sigaction = unsafe { std::mem::zeroed() };
        unsafe { libc::sigaction(libc::SIGUSR1, &host, &mut original) };

        let first = InterruptHandler::install();
        let second = InterruptHandler::install();
        drop(first);

        let mut during: libc::sigaction = unsafe { std::mem::zeroed() };
        unsafe { libc::sigaction(libc::SIGUSR1, std::ptr::null(), &mut during) };
        assert_eq!(
            during.sa_sigaction,
            interrupt_handler_address(),
            "the interrupt handler must remain active while another guard still exists"
        );

        drop(second);
        let mut after: libc::sigaction = unsafe { std::mem::zeroed() };
        unsafe { libc::sigaction(libc::SIGUSR1, std::ptr::null(), &mut after) };
        assert_eq!(
            after.sa_sigaction, host.sa_sigaction,
            "the host's handler must be restored only after the last guard drops"
        );

        unsafe { libc::sigaction(libc::SIGUSR1, &original, std::ptr::null_mut()) };
    }

    #[test]
    fn the_hosts_signal_disposition_is_given_back() {
        // This runs inside sudo, login, or a display manager. Leaving SIGUSR1 pointed at our
        // no-op handler would silently disarm whatever the host uses it for.
        extern "C" fn host_handler(_sig: c_int) {}

        let _signals = exclusive_signals();
        let mut host: libc::sigaction = unsafe { std::mem::zeroed() };
        host.sa_sigaction = host_handler as *const () as usize;
        let mut original: libc::sigaction = unsafe { std::mem::zeroed() };
        unsafe { libc::sigaction(libc::SIGUSR1, &host, &mut original) };

        {
            let _interrupts = InterruptHandler::install();
            let mut during: libc::sigaction = unsafe { std::mem::zeroed() };
            unsafe { libc::sigaction(libc::SIGUSR1, std::ptr::null(), &mut during) };
            assert_eq!(
                during.sa_sigaction,
                interrupt_handler_address(),
                "the interrupting handler must be in place while signalling"
            );
        }

        let mut after: libc::sigaction = unsafe { std::mem::zeroed() };
        unsafe { libc::sigaction(libc::SIGUSR1, std::ptr::null(), &mut after) };
        assert_eq!(
            after.sa_sigaction, host.sa_sigaction,
            "the host's handler must be back"
        );

        unsafe { libc::sigaction(libc::SIGUSR1, &original, std::ptr::null_mut()) };
    }

    #[test]
    fn an_answered_prompt_is_retired_without_touching_the_terminal() {
        let _signals = exclusive_signals();
        let state = new_auth_state();
        mark_finished(&state);
        let (handle, tx) = parked_thread();

        assert!(prompt_is_finished(&state));
        drop(tx);
        retire_prompt(&state, handle, None);
    }

    #[test]
    fn waiting_for_an_injected_newline_gives_up_at_the_deadline() {
        // A conversation that never reads the terminal keeps `finished` false. The wait has to
        // return anyway, or `retire_prompt` would park here instead of signalling.
        let state = new_auth_state();
        let deadline = Duration::from_millis(250);

        let start = Instant::now();
        let finished = wait_for_prompt_finish_within(&state, deadline);
        let waited = start.elapsed();

        assert!(!finished);
        assert!(waited >= deadline, "returned too early: {waited:?}");
        assert!(
            waited < Duration::from_secs(2),
            "did not honour the deadline: {waited:?}"
        );

        mark_finished(&state);
        let start = Instant::now();
        assert!(wait_for_prompt_finish_within(&state, deadline));
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "a finished prompt should not be waited on"
        );
    }

    #[test]
    fn a_prompt_that_finishes_late_is_still_retired() {
        // The unblock attempt times out, then the conversation returns. `retire_prompt` must
        // notice and join rather than keep signalling.
        let _signals = exclusive_signals();
        let state = new_auth_state();
        let (handle, tx) = parked_thread();

        let waker = {
            let state = state.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(300));
                mark_finished(&state);
            })
        };

        // Let the thread itself exit; `retire_prompt` still has to notice `finished` before it
        // stops signalling, which is what this exercises.
        drop(tx);
        retire_prompt(&state, handle, None);
        let _ = waker.join();
    }
}
