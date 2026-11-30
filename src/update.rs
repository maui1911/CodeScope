//! In-app updater — the binary-crate half.
//!
//! `core/src/update_check.rs` owns the version model + the GitHub
//! poll. This module owns the runtime state, the background thread,
//! and the platform-specific apply step (atomic exe-swap on Win /
//! Linux, browser fallback on macOS).
//!
//! Threading: `UpdateState` is shared between the gpui render loop
//! and at most two background threads (one poller, one installer).
//! `RwLock` because reads are frequent (every frame snapshots the
//! state) and writes are rare (~1 per state transition).

use std::ops::ControlFlow;
use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;

use codescope_core::update_check::{self, CheckError, Checked, Endpoints, ReleaseInfo, Route};
use semver::Version;

/// The running binary's semver, parsed from `CARGO_PKG_VERSION`. Lives
/// in the binary crate (not `codescope-core`) because `env!` expands
/// in the crate being compiled — the core helper crate has its own
/// independent version. The expect panics only if the root manifest
/// holds a non-semver string, which would be a build-time bug.
fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION"))
        .expect("CARGO_PKG_VERSION must be valid semver")
}

const STARTUP_DELAY: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_secs(3 * 60 * 60);
const AFTER_RESET: Duration = Duration::from_secs(60);

/// State machine for the updater. Transitions are driven by the
/// poller (Idle / Checking ↔ Available / UpToDate / CheckFailed) and
/// the installer (Available → Downloading → Installing → Ready, or
/// any → Failed).
#[derive(Clone, Debug, PartialEq)]
pub enum UpdateStatus {
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    /// The check got no answer; `message` says why, and when it tries again sooner than usual.
    CheckFailed {
        message: String,
    },
    Downloading {
        /// Bytes received so far.
        received: u64,
        /// Total expected bytes. `None` when the server doesn't
        /// report Content-Length.
        total: Option<u64>,
    },
    Installing,
    /// Atomic swap done; awaiting user-triggered restart.
    Ready(ReleaseInfo),
    /// The install stopped; `message` says where.
    Failed {
        message: String,
    },
}

/// Shared handle to the updater's current status. Wrap once in
/// `AppShell::new`; clone the `Arc` into background threads.
pub type UpdateState = Arc<RwLock<UpdateStatus>>;

pub fn new_state() -> UpdateState {
    Arc::new(RwLock::new(UpdateStatus::Idle))
}

/// Snapshot the status. Cheap — clones the small enum (ReleaseInfo
/// is the heaviest payload, ~200 bytes).
pub fn snapshot(state: &UpdateState) -> UpdateStatus {
    state.read().clone()
}

const WATCH_BUSY: Duration = Duration::from_millis(250);
const WATCH_SETTLED: Duration = Duration::from_secs(2);

/// How long the window waits before it looks at the status again: 250 ms while a check or an
/// install runs, 2 s otherwise.
pub fn watch_interval(status: &UpdateStatus) -> Duration {
    match status {
        UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installing => {
            WATCH_BUSY
        }
        _ => WATCH_SETTLED,
    }
}

/// Wakes the poll thread for a check right away, as *Check for updates* does.
pub struct CheckTrigger(mpsc::Sender<()>);

impl CheckTrigger {
    /// Marks `state` Checking and wakes the poll thread; `false`, with `state` untouched, while
    /// an install is downloading, installing or waiting for a restart.
    pub fn check_now(&self, state: &UpdateState) -> bool {
        {
            let mut guard = state.write();
            if install_in_flight(&guard) {
                return false;
            }
            *guard = UpdateStatus::Checking;
        }
        let _ = self.0.send(());
        true
    }
}

/// Spawn the polling thread: a check 15 seconds after start, then every
/// 3 hours, or after GitHub lifts its rate limit when that comes sooner.
/// The returned trigger starts a check at once.
///
/// Dev override: `CODESCOPE_DEV_FAKE_UPDATE_TOAST=1` short-circuits
/// the check with a synthetic release 99.0.0 for the current
/// platform's archive. Used by RELEASE-VALIDATION.md to exercise the
/// toast without staging a real release.
pub fn start_poll(state: UpdateState) -> CheckTrigger {
    let (wake, woken) = mpsc::channel();
    std::thread::Builder::new()
        .name("update-poll".into())
        .spawn(move || {
            wait_for(&woken, STARTUP_DELAY);
            poll_loop(&state, check_github, unix_now, |delay| {
                wait_for(&woken, delay);
                ControlFlow::Continue(())
            });
        })
        .expect("spawn update-poll thread");
    CheckTrigger(wake)
}

/// Sleep for `delay` or until a [`CheckTrigger`] fires, whichever comes
/// first; requests that piled up meanwhile count as one.
fn wait_for(woken: &mpsc::Receiver<()>, delay: Duration) {
    if let Err(mpsc::RecvTimeoutError::Disconnected) = woken.recv_timeout(delay) {
        std::thread::sleep(delay);
    }
    while woken.try_recv().is_ok() {}
}

fn poll_loop(
    state: &UpdateState,
    mut check: impl FnMut() -> Result<Checked, CheckError>,
    mut now: impl FnMut() -> u64,
    mut wait: impl FnMut(Duration) -> ControlFlow<()>,
) {
    loop {
        let delay = poll_once(state, &mut check, &mut now);
        if wait(delay).is_break() {
            return;
        }
    }
}

/// One check: marks `state` Checking, stores the answer, and returns how
/// long to wait for the next one.
fn poll_once(
    state: &UpdateState,
    check: &mut impl FnMut() -> Result<Checked, CheckError>,
    now: &mut impl FnMut() -> u64,
) -> Duration {
    // Atomically: bail if an install is in flight, otherwise mark
    // Checking. Doing both under one write lock closes the race where
    // the user clicks Update between a separate read-guard and the
    // Checking write — the install thread's Downloading state would
    // otherwise be clobbered.
    {
        let mut guard = state.write();
        if install_in_flight(&guard) {
            return POLL_INTERVAL;
        }
        *guard = UpdateStatus::Checking;
    }

    let (next, delay) = check_outcome(check(), now());

    // Commit the result only if we're still Checking. A click during
    // the (blocking, possibly multi-second) check may have
    // transitioned us to Downloading/Installing; the check-and-set
    // under the write lock ensures we never overwrite that newer state.
    let mut guard = state.write();
    if matches!(*guard, UpdateStatus::Checking) {
        *guard = next;
    }
    delay
}

fn check_outcome(result: Result<Checked, CheckError>, now: u64) -> (UpdateStatus, Duration) {
    match result {
        Ok(Checked { update: Some(info), .. }) => (UpdateStatus::Available(info), POLL_INTERVAL),
        Ok(Checked { update: None, .. }) => (UpdateStatus::UpToDate, POLL_INTERVAL),
        Err(CheckError::RateLimited { reset_at }) => {
            let until_reset = Duration::from_secs(reset_at.saturating_sub(now));
            let delay = (until_reset + AFTER_RESET).min(POLL_INTERVAL);
            let message = format!(
                "GitHub's limit for checks without sign-in is used up on this network. \
                 Trying again at {}.",
                crate::notifications::format_hhmm(now + delay.as_secs())
            );
            (UpdateStatus::CheckFailed { message }, delay)
        }
        Err(CheckError::Failed(err)) => {
            (UpdateStatus::CheckFailed { message: format!("{err:#}") }, POLL_INTERVAL)
        }
    }
}

/// True when the user has an install in flight or awaiting restart —
/// states the background poll must never overwrite.
fn install_in_flight(status: &UpdateStatus) -> bool {
    matches!(
        status,
        UpdateStatus::Downloading { .. } | UpdateStatus::Installing | UpdateStatus::Ready(_)
    )
}

fn check_github() -> Result<Checked, CheckError> {
    let result = if std::env::var("CODESCOPE_DEV_FAKE_UPDATE_TOAST").is_ok() {
        Ok(Checked {
            update: Some(fake_release_info()),
            route: Route::Web,
        })
    } else {
        update_check::check_latest_at(&release_endpoints(), &current_version(), unix_now())
    };
    log_update(&describe_check(&result));
    result
}

fn describe_check(result: &Result<Checked, CheckError>) -> String {
    let found = |update: &Option<ReleaseInfo>| match update {
        Some(info) => format!("{} available", info.tag),
        None => "up to date".to_owned(),
    };
    match result {
        Ok(Checked { update, route: Route::Web }) => {
            format!("check: {} (website)", found(update))
        }
        Ok(Checked { update, route: Route::Api { web_error } }) => {
            format!("check: {} (API; the website failed: {web_error})", found(update))
        }
        Err(CheckError::RateLimited { reset_at }) => format!(
            "check failed: rate limited until {}",
            codescope_core::time::iso8601_from_unix_secs(*reset_at as i64)
        ),
        Err(CheckError::Failed(err)) => format!("check failed: {err:#}"),
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or_default()
}

/// Dev-only stand-in for GitHub (`CODESCOPE_DEV_UPDATE_BASE`, the root of
/// a local server that answers the website's paths and the API's under
/// `/api`), so a live test can show what a used-up rate limit looks
/// like. Compiled out of release builds for the same reason as
/// `dev_update_url_override`.
#[cfg(debug_assertions)]
fn release_endpoints() -> Endpoints {
    match std::env::var("CODESCOPE_DEV_UPDATE_BASE") {
        Ok(base) => Endpoints {
            api: format!("{base}/api"),
            web: base,
        },
        Err(_) => Endpoints::github(),
    }
}

#[cfg(not(debug_assertions))]
fn release_endpoints() -> Endpoints {
    Endpoints::github()
}

fn fake_release_info() -> ReleaseInfo {
    ReleaseInfo {
        version: Version::parse("99.0.0").unwrap(),
        tag: "v99.0.0".into(),
        archive_url: "http://127.0.0.1:0/fake".into(),
        archive_name: update_check::archive_name("v99.0.0").unwrap_or_default(),
        release_notes_url: "https://github.com/maui1911/CodeScope/releases".into(),
    }
}

/// Spawn the install thread. Downloads the archive, atomic-swaps the
/// running binary, and transitions the state to `Ready` on success
/// or `Failed` on error.
///
/// Dev override: `CODESCOPE_DEV_UPDATE_URL=https://example/file.zip`
/// overrides the archive URL — point it at a hand-staged archive
/// served by a local HTTP server for end-to-end testing without
/// publishing a real release.
pub fn start_install(state: UpdateState, info: ReleaseInfo) {
    std::thread::Builder::new()
        .name("update-install".into())
        .spawn(move || {
            run_install(&state, info);
        })
        .expect("spawn update-install thread");
}

/// Path of the binary this process was started from, captured at boot by
/// [`remember_launch_exe`]. Read later rather than at restart time because
/// on Linux `current_exe()` follows `/proc/self/exe`, which points at the
/// unlinked old image (`… (deleted)`) once `self_replace` has swapped the
/// file; the launch path itself holds the new binary on every platform.
static LAUNCH_EXE: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// Record the running binary's path. Call once from `main`, before any
/// update can swap the file.
pub fn remember_launch_exe() {
    LAUNCH_EXE.get_or_init(|| std::env::current_exe().ok());
}

/// Start the freshly-swapped binary as the next instance (#341). The
/// child waits for this process to exit before taking the single-instance
/// lock, so the caller must quit right after a successful return.
pub fn relaunch() -> Result<(), String> {
    let exe = LAUNCH_EXE
        .get()
        .cloned()
        .flatten()
        .ok_or_else(|| "launch path unknown".to_string())?;
    let dev = std::env::var_os("CODESCOPE_DEV");
    let mut cmd =
        codescope_core::relaunch::relaunch_command(&exe, std::process::id(), dev.as_deref());
    let spawned = match cmd.spawn() {
        // An enclosing job that forbids breakaway rejects the spawn.
        #[cfg(windows)]
        Err(err) => {
            log_update(&format!("restart: spawn with job breakaway failed ({err}), retrying"));
            codescope_core::relaunch::without_job_breakaway(&mut cmd);
            cmd.spawn()
        }
        other => other,
    };
    let result = spawned
        .map(|_| ())
        .map_err(|err| format!("spawn {}: {err}", exe.display()));
    match &result {
        Ok(()) => log_update(&format!("restart: spawned {}", exe.display())),
        Err(message) => log_update(&format!("restart failed: {message}")),
    }
    result
}

/// Dev-only override for the download URL (`CODESCOPE_DEV_UPDATE_URL`),
/// used by the RELEASE-VALIDATION.md end-to-end loop to point the
/// installer at a locally-served archive. Compiled out of release
/// builds: honoring an arbitrary env-supplied URL in a shipped binary
/// would let anyone who can set the process environment redirect the
/// self-update to an attacker-controlled archive. Release builds always
/// download from the GitHub release asset URL.
#[cfg(all(not(target_os = "macos"), debug_assertions))]
fn dev_update_url_override() -> Option<String> {
    std::env::var("CODESCOPE_DEV_UPDATE_URL").ok()
}

#[cfg(all(not(target_os = "macos"), not(debug_assertions)))]
fn dev_update_url_override() -> Option<String> {
    None
}

/// How many times to (re)attempt the archive download before giving
/// up. Truncation by a middlebox is usually transient, so a couple of
/// fresh attempts clear it; 3 keeps the worst-case wait bounded.
#[cfg(not(target_os = "macos"))]
const DOWNLOAD_ATTEMPTS: u32 = 3;

/// Append one timestamped line to `update.log` in the state dir
/// (`%LOCALAPPDATA%\CodeScope\` on Windows). Update failures used to
/// surface only in a transient toast and a temp dir that
/// `tempfile::tempdir()` deletes on return — two user-reported
/// failures in a row came back with "no logs". Best-effort: a failure
/// to log must never fail the update.
fn log_update(msg: &str) {
    use std::io::Write as _;
    // Detect once and make sure the state dir exists — `AppPaths` is
    // a resolve-once contract, and an update can run before anything
    // else has created the dir (Copilot review on PR #301).
    static LOG_PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let path = LOG_PATH.get_or_init(|| {
        let paths = codescope_core::paths::AppPaths::detect();
        let _ = std::fs::create_dir_all(&paths.state_dir);
        paths.state_dir.join("update.log")
    });
    let ts = codescope_core::time::now_iso8601();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{ts} {msg}");
    }
}

/// Verdict on whether a finished download received the whole body.
/// Pure so the truncation rule is unit-testable without a socket. A
/// `None` total means the server sent no `Content-Length` and we
/// can't verify — we accept it rather than reject a legitimate
/// chunked response.
#[cfg(not(target_os = "macos"))]
fn verify_complete(received: u64, total: Option<u64>) -> Result<(), String> {
    match total {
        // Short read — the common, retryable case: a middlebox cutting
        // a large HTTPS download ends the body early with a clean EOF.
        Some(total) if received < total => Err(format!(
            "Download incomplete: received {received} of {total} bytes \
             (connection truncated — check a VPN/proxy or antivirus that \
             inspects HTTPS, then retry)"
        )),
        // Over-read — the server sent more than it advertised. Not a
        // truncation; the archive is suspect either way, so reject with
        // an honest, distinct message rather than the "incomplete" one.
        Some(total) if received > total => Err(format!(
            "Download size mismatch: received {received} bytes but the \
             server advertised {total} (unexpected — retry)"
        )),
        _ => Ok(()),
    }
}

/// Second gate on a finished download: does the file actually *look*
/// like the archive we asked for? `verify_complete` only proves we
/// received every byte the server promised — a complete download of
/// the *wrong content* (a JSON error body, an HTML block page) passes
/// it and then dies in the extractor as "Could not find EOCD", which
/// tells the user nothing. Pure so the rule is unit-testable.
#[cfg(not(target_os = "macos"))]
fn verify_archive_magic(archive_path: &std::path::Path, head: &[u8]) -> Result<(), String> {
    let (magic, kind): (&[u8], &str) = match archive_path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
    {
        "zip" => (b"PK\x03\x04", "zip"),
        // `.tar.gz` — `Path::extension` gives us the `gz` half.
        "gz" => (&[0x1f, 0x8b], "gzip"),
        // Unrecognised suffix: we have no expectation to check, and
        // `self_update`'s extractor rejects it on its own terms.
        _ => return Ok(()),
    };
    if head.starts_with(magic) {
        return Ok(());
    }
    Err(format!(
        "Downloaded file is not a {kind} archive (starts with {head:02x?}) — \
         the server returned something other than the release asset. Retry; \
         if it persists, report this with update.log."
    ))
}

/// Download `url` into `archive_path`, streaming byte-progress into
/// `state`, with completeness verification and a small retry budget.
/// Returns the user-facing failure message on the final failure.
#[cfg(not(target_os = "macos"))]
fn download_archive(
    client: &reqwest::blocking::Client,
    url: &str,
    archive_path: &std::path::Path,
    state: &UpdateState,
) -> Result<(), String> {
    let mut last_err = String::from("Download failed");
    for attempt in 1..=DOWNLOAD_ATTEMPTS {
        match download_once(client, url, archive_path, state) {
            Ok(()) => return Ok(()),
            Err(err) => {
                log_update(&format!(
                    "download attempt {attempt}/{DOWNLOAD_ATTEMPTS} failed: {err}"
                ));
                last_err = err;
                if attempt < DOWNLOAD_ATTEMPTS {
                    // Linear backoff; the file is recreated (truncated)
                    // on the next attempt by `download_once`.
                    std::thread::sleep(std::time::Duration::from_millis(
                        750 * attempt as u64,
                    ));
                }
            }
        }
    }
    Err(last_err)
}

/// One download attempt: (re)create the file, stream the body, verify
/// the full length arrived. Each call truncates `archive_path` so a
/// retry never appends onto a partial file.
#[cfg(not(target_os = "macos"))]
fn download_once(
    client: &reqwest::blocking::Client,
    url: &str,
    archive_path: &std::path::Path,
    state: &UpdateState,
) -> Result<(), String> {
    let mut archive_file = std::fs::File::create(archive_path).map_err(|err| {
        format!("Could not create archive file {}: {err:#}", archive_path.display())
    })?;

    // GitHub's API asset URL (`api.github.com/…/releases/assets/{id}`)
    // answers a GET without this header with metadata JSON; the
    // `releases/download` URL in `ReleaseInfo::archive_url` serves the
    // archive either way.
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .map_err(|err| format!("Download request failed: {err:#}"))?;
    response
        .error_for_status_ref()
        .map_err(|err| format!("Download failed: {err:#}"))?;

    let total = response.content_length();
    let mut received: u64 = 0;
    *state.write() = UpdateStatus::Downloading { received, total };

    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match std::io::Read::read(&mut response, &mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => return Err(format!("Download read error: {err:#}")),
        };
        std::io::Write::write_all(&mut archive_file, &buf[..n])
            .map_err(|err| format!("Write error: {err:#}"))?;
        received += n as u64;
        *state.write() = UpdateStatus::Downloading { received, total };
    }
    std::io::Write::flush(&mut archive_file)
        .map_err(|err| format!("Flush error: {err:#}"))?;
    drop(archive_file); // close before Extract reads it

    verify_complete(received, total)?;

    // Read the header back rather than tracking it through the stream
    // loop — one 4-byte read of a file we just wrote, against a 6 MB
    // download. A short read on a regular file would fail the magic
    // check below, which is the honest outcome anyway.
    let mut head = [0u8; 4];
    let read = std::fs::File::open(archive_path)
        .and_then(|mut file| std::io::Read::read(&mut file, &mut head))
        .map_err(|err| format!("Could not re-read the downloaded archive: {err:#}"))?;
    verify_archive_magic(archive_path, &head[..read])
}

#[cfg(not(target_os = "macos"))]
fn run_install(state: &UpdateState, info: ReleaseInfo) {
    // The first Downloading{received, total} state is written once the
    // HTTP response is in hand (with the real Content-Length below), so
    // there's no separate received=0/total=None pre-write here — it
    // would only ever be overwritten before a frame could render it.
    let download_url = dev_update_url_override().unwrap_or_else(|| info.archive_url.clone());
    log_update(&format!(
        "install start: v{} from {download_url} (running v{})",
        info.version,
        env!("CARGO_PKG_VERSION"),
    ));

    let temp_dir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(err) => {
            *state.write() = UpdateStatus::Failed {
                message: format!("Could not create temp dir: {err:#}"),
            };
            return;
        }
    };

    let archive_path = temp_dir.path().join(&info.archive_name);

    // Stream the download ourselves so we can drive byte-progress into
    // the state slot. self_update::Download has no programmatic progress
    // hook in 0.41. reqwest::blocking is safe here — run_install is on a
    // plain std thread, not a tokio runtime.
    //
    // Timeouts, measured against a local slow/stalling server: the
    // blocking client's default `timeout` (30 s) applies per
    // read/write *operation*, not to the whole request — a slow but
    // moving download never trips it, but a mid-body stall longer
    // than 30 s (a CDN hiccup) kills the attempt, and all three
    // retries land inside the same hiccup window (~92 s total). That
    // matches the v0.5.1 → v0.5.2 in-app update failing on a gigabit
    // line. 120 s per operation rides out such stalls, while a
    // genuinely hung socket still fails cleanly instead of hanging
    // the updater forever; the connect timeout fails an unreachable
    // host fast.
    let client = match reqwest::blocking::Client::builder()
        .user_agent(concat!("CodeScope/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(120))
        .connect_timeout(std::time::Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            *state.write() = UpdateStatus::Failed {
                message: format!("Could not build HTTP client: {err:#}"),
            };
            return;
        }
    };

    // Download with completeness verification + a few retries. A
    // TLS-inspecting proxy / middlebox cutting a large download short
    // ends the body with a clean EOF, so a naive read loop accepts a
    // truncated zip and the failure only surfaces later as a baffling
    // "Could not find EOCD" extract error (#270-follow-up). Verifying
    // received == Content-Length here turns that into an honest
    // "download incomplete", and retrying self-heals transient
    // truncation.
    if let Err(message) = download_archive(&client, &download_url, &archive_path, state) {
        log_update(&format!("install failed: {message}"));
        *state.write() = UpdateStatus::Failed { message };
        return;
    }

    *state.write() = UpdateStatus::Installing;

    // Extract the new binary from the archive, then self_replace it
    // over the running exe. self_replace::self_replace handles the
    // rename-then-write dance per-platform.
    let extracted = match extract_binary(&archive_path) {
        Ok(p) => p,
        Err(err) => {
            let message = format!("Extract failed: {err:#}");
            log_update(&format!("install failed: {message}"));
            *state.write() = UpdateStatus::Failed { message };
            return;
        }
    };

    if let Err(err) = self_update::self_replace::self_replace(&extracted) {
        let message = format!("Self-replace failed: {err:#}");
        log_update(&format!("install failed: {message}"));
        *state.write() = UpdateStatus::Failed { message };
        return;
    }

    log_update(&format!("install complete: v{} ready, restart to apply", info.version));
    *state.write() = UpdateStatus::Ready(info);
}

#[cfg(target_os = "macos")]
fn run_install(state: &UpdateState, _info: ReleaseInfo) {
    // macOS: no in-app apply path in v1. The toast action that would
    // normally land here is replaced upstream with an
    // OpenReleasesPage action — so this branch should never fire. We
    // surface a Failed state if it does, so the failure is visible
    // rather than silent.
    *state.write() = UpdateStatus::Failed {
        message: "In-app apply is not supported on macOS yet — \
                  open the releases page to download manually."
            .into(),
    };
}

#[cfg(not(target_os = "macos"))]
fn extract_binary(archive_path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    use anyhow::{Context, anyhow};

    let parent = archive_path
        .parent()
        .ok_or_else(|| anyhow!("archive path has no parent: {}", archive_path.display()))?;
    let extract_dir = parent.join("extracted");
    std::fs::create_dir_all(&extract_dir).context("create extract dir")?;

    self_update::Extract::from_source(archive_path)
        .extract_into(&extract_dir)
        .context("extract archive")?;

    // Candidate binary names, in preference order. The Windows zip is
    // staged by release.yml which renames the binary to `CodeScope.exe`,
    // but cargo-dist's Linux tar.gz packs the cargo bin name as-built —
    // `codescope` (lowercase). List both per platform so a change to
    // either packaging path doesn't silently break self-update.
    let exe_names: &[&str] = if cfg!(target_os = "windows") {
        &["CodeScope.exe", "codescope.exe"]
    } else {
        &["codescope", "CodeScope"]
    };

    // Look for the binary at the archive root, then one level down
    // (tar.gz may nest the binary inside a versioned folder by
    // cargo-dist convention; Windows zip is flat).
    for exe_name in exe_names {
        let direct = extract_dir.join(exe_name);
        if direct.exists() {
            return Ok(direct);
        }
    }
    for entry in std::fs::read_dir(&extract_dir)? {
        let entry = entry?;
        for exe_name in exe_names {
            let candidate = entry.path().join(exe_name);
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    Err(anyhow!(
        "could not find any of {:?} inside extracted archive at {}",
        exe_names,
        extract_dir.display()
    ))
}

/// Open the GitHub releases page in the default browser. macOS apply
/// fallback + general "view release notes" entry point.
pub fn open_releases_page() -> anyhow::Result<()> {
    let url = format!(
        "https://github.com/{}/{}/releases/latest",
        update_check::REPO_OWNER,
        update_check::REPO_NAME
    );
    open::that(&url).map_err(Into::into)
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::{download_once, new_state, verify_archive_magic, verify_complete};
    use std::path::Path;

    #[test]
    fn full_download_is_complete() {
        assert!(verify_complete(5_717_213, Some(5_717_213)).is_ok());
    }

    #[test]
    fn truncated_download_is_rejected() {
        // A middlebox cutting the stream short: fewer bytes than the
        // advertised Content-Length must fail here, before extract.
        let err = verify_complete(1_000, Some(5_717_213)).unwrap_err();
        assert!(err.contains("received 1000 of 5717213"), "{err}");
        assert!(err.to_lowercase().contains("incomplete"), "{err}");
    }

    #[test]
    fn unknown_total_cannot_be_verified_so_accepts() {
        // No Content-Length header → we can't prove truncation, so we
        // don't reject a legitimate chunked response.
        assert!(verify_complete(1_000, None).is_ok());
    }

    #[test]
    fn over_read_is_rejected_with_a_distinct_message() {
        // More bytes than advertised must fail, but not as a
        // "truncated/incomplete" download — that wording would be wrong.
        let err = verify_complete(6_000_000, Some(5_717_213)).unwrap_err();
        assert!(err.contains("size mismatch"), "{err}");
        assert!(!err.to_lowercase().contains("incomplete"), "{err}");
    }

    #[test]
    fn zip_magic_is_accepted() {
        let path = Path::new("CodeScope-v1.2.3-windows.zip");
        assert!(verify_archive_magic(path, b"PK\x03\x04").is_ok());
    }

    #[test]
    fn gzip_magic_is_accepted() {
        let path = Path::new("codescope-x86_64-unknown-linux-gnu.tar.gz");
        assert!(verify_archive_magic(path, &[0x1f, 0x8b, 0x08, 0x00]).is_ok());
    }

    #[test]
    fn github_asset_metadata_json_is_rejected_before_extract() {
        // The regression this whole guard exists for: GitHub's API
        // asset URL answers a header-less GET with 200 + metadata JSON.
        // That body is *complete*, so `verify_complete` passes it —
        // this must catch it and say something true, not leave the
        // extractor to report "Could not find EOCD".
        let path = Path::new("CodeScope-v1.2.3-windows.zip");
        let err = verify_archive_magic(path, br#"{"ur"#).unwrap_err();
        assert!(err.contains("not a zip archive"), "{err}");
    }

    #[test]
    fn unknown_extension_is_not_second_guessed() {
        assert!(verify_archive_magic(Path::new("payload.bin"), b"junk").is_ok());
    }

    /// Body a GitHub asset URL returns for a GET that does *not* ask
    /// for the raw bytes — trimmed, but byte-for-byte in shape.
    const ASSET_METADATA_JSON: &[u8] =
        br#"{"url":"https://api.github.com/repos/o/r/releases/assets/1","id":1}"#;
    /// Stand-in for the real archive. `download_once` only inspects the
    /// magic, so four bytes plus filler is a faithful enough zip here.
    const ARCHIVE_BYTES: &[u8] = b"PK\x03\x04and then some payload";

    /// One-shot HTTP server that mimics GitHub's asset endpoint: raw
    /// bytes when the request carries `Accept: application/octet-stream`,
    /// asset metadata JSON when it doesn't. Returns the URL to GET.
    fn spawn_github_like_asset_server() -> String {
        use std::io::{BufRead as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let url = format!("http://{}/assets/1", listener.local_addr().expect("addr"));
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
            let mut wants_raw_bytes = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let line = line.to_ascii_lowercase();
                if line.starts_with("accept:") && line.contains("application/octet-stream") {
                    wants_raw_bytes = true;
                }
            }
            let (content_type, body) = if wants_raw_bytes {
                ("application/octet-stream", ARCHIVE_BYTES)
            } else {
                ("application/json", ASSET_METADATA_JSON)
            };
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
            let _ = stream.flush();
        });
        url
    }

    #[test]
    fn download_asks_github_for_the_raw_asset_bytes() {
        // End-to-end regression guard for the "Could not find EOCD"
        // reports: drop the `Accept: application/octet-stream` header
        // from `download_once` and this server hands back metadata
        // JSON instead of the archive, failing the assertions below —
        // which is exactly what shipped in v0.5.0 through v0.5.3.
        let url = spawn_github_like_asset_server();
        let dir = tempfile::tempdir().expect("temp dir");
        let archive_path = dir.path().join("CodeScope-v99.0.0-windows.zip");
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .expect("build client");

        download_once(&client, &url, &archive_path, &new_state()).expect("download succeeds");

        let written = std::fs::read(&archive_path).expect("read archive");
        assert_eq!(written, ARCHIVE_BYTES, "server served the metadata JSON path");
    }
}

#[cfg(test)]
mod poll_tests {
    use super::*;
    use crate::notifications::format_hhmm;

    const NOW: u64 = 1_796_030_000;

    fn release(tag: &str) -> ReleaseInfo {
        ReleaseInfo {
            version: Version::parse(tag.trim_start_matches('v')).unwrap(),
            tag: tag.into(),
            archive_url: format!("https://github.com/o/r/releases/download/{tag}/a.zip"),
            archive_name: "a.zip".into(),
            release_notes_url: format!("https://github.com/o/r/releases/tag/{tag}"),
        }
    }

    fn offered(tag: &str) -> Result<Checked, CheckError> {
        Ok(Checked {
            update: Some(release(tag)),
            route: Route::Web,
        })
    }

    fn current() -> Result<Checked, CheckError> {
        Ok(Checked {
            update: None,
            route: Route::Web,
        })
    }

    fn limited(reset_at: u64) -> Result<Checked, CheckError> {
        Err(CheckError::RateLimited { reset_at })
    }

    /// Runs the poll loop over `answers`, one per check, and returns each wait with the status
    /// it left behind.
    fn run(
        state: &UpdateState,
        answers: Vec<Result<Checked, CheckError>>,
    ) -> Vec<(Duration, UpdateStatus)> {
        let checks = answers.len();
        let mut answers = answers.into_iter();
        let mut waits = Vec::new();
        poll_loop(
            state,
            || answers.next().expect("one answer per check"),
            || NOW,
            |delay| {
                waits.push((delay, snapshot(state)));
                if waits.len() == checks {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        );
        waits
    }

    fn failure(status: &UpdateStatus) -> &str {
        match status {
            UpdateStatus::CheckFailed { message } => message,
            other => panic!("expected CheckFailed, got {other:?}"),
        }
    }

    #[test]
    fn used_up_limit_says_when_it_tries_again_and_does() {
        let state = new_state();

        let waits = run(&state, vec![limited(NOW + 1_140), offered("v0.10.0")]);

        let (delay, status) = &waits[0];
        assert_eq!(*delay, Duration::from_secs(1_200), "a minute after the reset");
        assert_eq!(
            failure(status),
            format!(
                "GitHub's limit for checks without sign-in is used up on this network. \
                 Trying again at {}.",
                format_hhmm(NOW + 1_200)
            )
        );
        assert!(
            matches!(&waits[1].1, UpdateStatus::Available(info) if info.tag == "v0.10.0"),
            "the check after the wait ran: {:?}",
            waits[1].1
        );
    }

    #[test]
    fn far_reset_waits_no_longer_than_the_usual_interval() {
        let waits = run(&new_state(), vec![limited(NOW + 5 * 60 * 60)]);

        let (delay, status) = &waits[0];
        assert_eq!(*delay, POLL_INTERVAL);
        let retry_at = NOW + POLL_INTERVAL.as_secs();
        assert!(failure(status).contains(format_hhmm(retry_at).as_ref()), "{status:?}");
    }

    #[test]
    fn lifted_limit_retries_a_minute_later() {
        let waits = run(&new_state(), vec![limited(NOW - 10)]);

        assert_eq!(waits[0].0, AFTER_RESET);
    }

    #[test]
    fn other_failure_waits_the_usual_interval() {
        let answer = Err(CheckError::Failed(anyhow::anyhow!("github.com answered 503")));

        let waits = run(&new_state(), vec![answer]);

        assert_eq!(waits[0].0, POLL_INTERVAL);
        assert_eq!(failure(&waits[0].1), "github.com answered 503");
    }

    #[test]
    fn up_to_date_waits_the_usual_interval() {
        let waits = run(&new_state(), vec![current()]);

        assert_eq!(waits[0].0, POLL_INTERVAL);
        assert!(matches!(waits[0].1, UpdateStatus::UpToDate), "{:?}", waits[0].1);
    }

    #[test]
    fn install_in_flight_skips_the_check() {
        let state = new_state();
        *state.write() = UpdateStatus::Ready(release("v0.10.0"));
        let mut waits = Vec::new();

        poll_loop(
            &state,
            || panic!("no check while an install waits for a restart"),
            || NOW,
            |delay| {
                waits.push(delay);
                ControlFlow::Break(())
            },
        );

        assert_eq!(waits, vec![POLL_INTERVAL]);
        assert!(matches!(snapshot(&state), UpdateStatus::Ready(_)));
    }

    #[test]
    fn check_now_marks_checking_and_wakes_the_poll_thread() {
        let (wake, woken) = mpsc::channel();
        let state = new_state();
        *state.write() = UpdateStatus::CheckFailed { message: "limit".into() };

        assert!(CheckTrigger(wake).check_now(&state));

        assert!(matches!(snapshot(&state), UpdateStatus::Checking));
        assert!(woken.try_recv().is_ok());
    }

    #[test]
    fn check_now_leaves_an_install_alone() {
        let (wake, woken) = mpsc::channel();
        let state = new_state();
        *state.write() = UpdateStatus::Downloading { received: 1, total: Some(2) };

        assert!(!CheckTrigger(wake).check_now(&state));

        assert!(matches!(snapshot(&state), UpdateStatus::Downloading { .. }));
        assert!(woken.try_recv().is_err());
    }

    #[test]
    fn trigger_ends_the_wait_and_counts_once() {
        let (wake, woken) = mpsc::channel();
        for _ in 0..3 {
            wake.send(()).unwrap();
        }
        let started = std::time::Instant::now();

        wait_for(&woken, Duration::from_secs(30));

        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(woken.try_recv().is_err(), "the extra requests were drained");
    }

    #[test]
    fn wait_without_a_trigger_still_lasts_the_delay() {
        let (wake, woken) = mpsc::channel::<()>();
        drop(wake);
        let started = std::time::Instant::now();

        wait_for(&woken, Duration::from_millis(200));

        assert!(started.elapsed() >= Duration::from_millis(200));
    }

    #[test]
    fn window_looks_often_while_a_check_or_install_runs() {
        let busy = [
            UpdateStatus::Checking,
            UpdateStatus::Downloading { received: 1, total: None },
            UpdateStatus::Installing,
        ];
        for status in busy {
            assert_eq!(watch_interval(&status), WATCH_BUSY, "{status:?}");
        }
        let settled = [
            UpdateStatus::Idle,
            UpdateStatus::UpToDate,
            UpdateStatus::Available(release("v0.10.0")),
            UpdateStatus::CheckFailed { message: "limit".into() },
            UpdateStatus::Ready(release("v0.10.0")),
        ];
        for status in settled {
            assert_eq!(watch_interval(&status), WATCH_SETTLED, "{status:?}");
        }
    }

    #[test]
    fn log_names_the_route_and_why_the_website_failed() {
        let checked = Ok(Checked {
            update: Some(release("v0.10.0")),
            route: Route::Api { web_error: "github.com answered 503".into() },
        });

        let line = describe_check(&checked);

        assert!(line.contains("v0.10.0"), "{line}");
        assert!(line.contains("API"), "{line}");
        assert!(line.contains("github.com answered 503"), "{line}");
    }

    #[test]
    fn log_says_until_when_the_limit_holds() {
        let line = describe_check(&limited(NOW + 1_140));

        let until = codescope_core::time::iso8601_from_unix_secs((NOW + 1_140) as i64);
        assert!(line.contains(&until), "{line}");
    }
}
