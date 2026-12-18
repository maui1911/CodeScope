//! `codescope-bots serve`: the host. See `docs/bots/README.md` §4 and `host-api.md` §1.

use std::fs::{File, OpenOptions, TryLockError};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::net::TcpListener;

use crate::api::{self, AppState};
use crate::cases;
use crate::db::Db;
use crate::git::Git;
use crate::hooks::{self, Hooks};
use crate::paths::HostPaths;
use crate::phone::{self, Phones};
use crate::remote;
use crate::runner::{self, Launcher};
use crate::store;
use crate::sync::{self, Places};
use crate::time;
use crate::wakes;

const MINUTE: Duration = Duration::from_secs(60);
const RECHECK: Duration = Duration::from_secs(60);
const EXPIRY_TICK: Duration = Duration::from_secs(15);
const LOG_TICK: Duration = Duration::from_secs(1);
const CLOSING: Duration = Duration::from_secs(2);
const RUNS_TICK: Duration = Duration::from_secs(2);
const VERIFY_TICK: Duration = Duration::from_secs(5);

/// Reads the bots repo at `HEAD`, picks up the wakes a stop interrupted, runs wakes, syncs the
/// bots repo, and serves the API on loopback until Ctrl-C or SIGTERM, which stops the running
/// wakes for the next start to resume.
pub async fn serve(paths: &HostPaths) -> Result<()> {
    paths.ensure_dirs().context("creating the host's folders")?;
    let _lock = lock_instance(&paths.state_dir)?;
    let db = Db::open(&paths.database_file())?;
    let repo_dir = paths.repo_dir();
    clone_once(paths)?;
    let accepted = db.read(sync::accepted).await?;
    let git = Git::new(&repo_dir);
    let places = Places {
        access: paths.repo_access(),
        secrets: paths.secrets_dir(),
    };
    let secrets = places.secrets()?;
    let (repo, refused) = sync::load_at_start(&git, accepted.as_deref(), &secrets)
        .with_context(|| {
            format!(
                "reading the bots repo at {}; set CODESCOPE_BOTS_REPO to have the host clone it",
                repo_dir.display()
            )
        })?;
    let head = git.head()?;
    let name = repo.host.name.clone();
    let commit = repo.commit.clone().unwrap_or_default();
    if let Some((head, why)) = &refused {
        eprintln!("codescope-bots: {name} serves {commit}, as {head} is refused: {why}");
    }
    let within = listen_within()?;
    let address = SocketAddr::from((within.unwrap_or(Ipv4Addr::LOCALHOST.into()), paths.port));
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("listening on {address}"))?;
    let now = time::now();
    let noted = refused.clone();
    let no_phone_page = repo.host.phone.is_none();
    let recovered = db
        .write(move |tx| {
            if accepted.as_deref() != Some(commit.as_str()) {
                sync::accept(tx, &commit, now)?;
            }
            sync::describe_from(tx, &head)?;
            if let Some((head, why)) = &noted {
                sync::refuse(tx, head, &commit, why, now)?;
            }
            phone::keep_served(tx, None)?;
            if no_phone_page {
                phone::none_served(tx, now)?;
            }
            crate::runs::recover(tx, now)?;
            crate::newborn::recover(tx)?;
            crate::proposals::recover(tx)?;
            wakes::recover(tx, now)
        })
        .await?;
    let hooks_address = hooks::address(&repo.host)?
        .map(|at| SocketAddr::new(within.unwrap_or(at.ip()), at.port()));
    let phone_page = phone::address(&repo.host)?
        .map(|(at, url)| (SocketAddr::new(within.unwrap_or(at.ip()), at.port()), url));
    let state = AppState::new(db, repo, Arc::new(time::now));
    state.set_secrets_dir(paths.secrets_dir());
    state.copies().set_dir(paths.code_dir());
    let hooks = Hooks {
        state: state.clone(),
        secrets: paths.secrets_dir(),
    };
    match (hooks_address, &paths.dev_slot) {
        (Some(address), Some(slot)) => {
            let why = format!(
                "dev slot {slot} hears hooks on its API's port only, and leaves {address} to the \
                 host it runs next to"
            );
            eprintln!("codescope-bots: no hook is heard on {address}: {why}");
            let data = serde_json::json!({ "address": address, "why": why });
            log(&state, "hooks.off", data).await;
        }
        (Some(address), None) => {
            tokio::spawn(hooks::listen(address, hooks.clone()));
        }
        (None, _) => {}
    }
    match (phone_page, &paths.dev_slot) {
        (Some((address, _)), Some(slot)) => {
            let why = format!(
                "dev slot {slot} serves no phone page, and leaves {address} to the host it runs \
                 next to"
            );
            eprintln!("codescope-bots: the phone page is not served on {address}: {why}");
            let data = serde_json::json!({ "address": address, "why": why });
            log(&state, "phone.off", data).await;
        }
        (Some((address, url)), None) => {
            let phones = Phones::new(state.clone(), url)?;
            tokio::spawn(phone::push::serve(phones.push()));
            tokio::spawn(phone::listen(address, phones));
        }
        (None, _) => {}
    }
    tokio::spawn(hooks::watch(hooks.clone(), state.stopping()));
    tokio::spawn(crate::imap::serve(
        state.clone(),
        paths.secrets_dir(),
        state.stopping(),
    ));
    tokio::spawn(expire_asks(state.clone()));
    tokio::spawn(follow_log(state.clone()));
    let (stop_syncing, syncing) = tokio::sync::watch::channel(false);
    let syncing_stop = syncing.clone();
    let refused = refused.map(|(commit, _)| commit);
    let sync = tokio::spawn(sync::run(state.clone(), places, refused, syncing));
    let wakes = start_wakes(paths, &state);
    let secrets_dir = paths.secrets_dir();
    let read_secrets = Arc::new(move || {
        let places = Places {
            access: Default::default(),
            secrets: secrets_dir.clone(),
        };
        places.secrets().unwrap_or_default()
    });
    let secrets_for_checks = read_secrets.clone();
    let runner = Arc::new(crate::ansible::Hands {
        ssh: crate::runs::Ssh {
            key: paths.actor_key_file(),
            known_hosts: paths.known_hosts_file(),
        },
        ansible: crate::ansible::Ansible {
            clones: paths.repos_dir(),
            secrets: paths.secrets_dir(),
            known_hosts: paths.known_hosts_file(),
            program: PathBuf::from("ansible-playbook"),
            redact: Arc::new(move |text| crate::runs::redact(text, &secrets_for_checks())),
            timeout: crate::ansible::TIMEOUT,
        },
        mail: crate::drafts::MailHands {
            state: state.clone(),
            secrets: paths.secrets_dir(),
        },
        freescout: crate::tickets::TicketHands {
            state: state.clone(),
            secrets: paths.secrets_dir(),
        },
        board: crate::board::BoardHands {
            state: state.clone(),
            secrets: paths.secrets_dir(),
        },
        api: crate::connection::call::ApiHands {
            state: state.clone(),
            secrets: paths.secrets_dir(),
        },
    });
    let usage_url = match (&paths.dev_slot, std::env::var("CODESCOPE_BOTS_USAGE_URL")) {
        (Some(_), Ok(url)) => url,
        _ => crate::usage::URL.to_string(),
    };
    tokio::spawn(crate::schedules::serve(
        state.clone(),
        Git::new(&repo_dir),
        crate::schedules::TICK,
    ));
    tokio::spawn(crate::sending::tidy(
        state.clone(),
        paths.secrets_dir(),
        crate::sending::TIDY_EVERY,
    ));
    tokio::spawn(crate::governor::serve(
        state.clone(),
        paths.secrets_dir(),
        usage_url,
        crate::governor::EVERY,
    ));
    let verifies = tokio::spawn(crate::verify::serve(
        state.clone(),
        paths.secrets_dir(),
        syncing_stop.clone(),
        VERIFY_TICK,
    ));
    let runs = tokio::spawn(crate::runs::serve(
        state.clone(),
        runner,
        move || read_secrets(),
        syncing_stop.clone(),
        RUNS_TICK,
    ));
    eprintln!(
        "codescope-bots: {name} serves on http://{address}; {} interrupted wakes queued again",
        recovered.len()
    );
    let stopper = state.clone();
    let app = api::router(state.clone()).merge(hooks::router(hooks));
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            stopped().await;
            stopper.stop();
        })
        .await?;
    wakes.stop().await;
    let _ = stop_syncing.send(true);
    let _ = tokio::time::timeout(CLOSING, sync).await;
    let _ = tokio::time::timeout(CLOSING, runs).await;
    let _ = tokio::time::timeout(CLOSING, verifies).await;
    let deadline = tokio::time::Instant::now() + CLOSING;
    while state.open_streams() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// The address inside its own container the host listens on, for the API, the hooks and the phone
/// page alike, as `CODESCOPE_BOTS_LISTEN` says: a container's loopback is nobody else's, so which
/// of the machine's addresses lead there is up to what the container publishes.
fn listen_within() -> Result<Option<IpAddr>> {
    match std::env::var("CODESCOPE_BOTS_LISTEN") {
        Ok(text) if !text.is_empty() => match text.parse() {
            Ok(address) => Ok(Some(address)),
            Err(_) => bail!("CODESCOPE_BOTS_LISTEN takes an IP address, not {text:?}"),
        },
        _ => Ok(None),
    }
}

/// Clones the bots repo `CODESCOPE_BOTS_REPO` names, on `CODESCOPE_BOTS_BRANCH` when that is
/// set, for a host that has no clone yet. A clone that is there stays as it is.
fn clone_once(paths: &HostPaths) -> Result<()> {
    let dir = paths.repo_dir();
    let set = |name: &str| std::env::var(name).ok().filter(|value| !value.trim().is_empty());
    let Some(url) = set("CODESCOPE_BOTS_REPO").filter(|_| !dir.exists()) else {
        return Ok(());
    };
    eprintln!("codescope-bots: cloning the bots repo from {url}");
    remote::clone_to(&url, set("CODESCOPE_BOTS_BRANCH").as_deref(), &paths.repo_access(), &dir)
        .with_context(|| format!("cloning the bots repo from {url}"))
}

/// Takes the lock that only one `serve` per set of folders can hold; it lasts while the file is
/// open.
pub fn lock_instance(state_dir: &Path) -> Result<File> {
    let path = state_dir.join("serve.lock");
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            bail!("another codescope-bots serve runs on these folders already")
        }
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking {}", path.display()))
        }
    }
}

struct Wakes {
    task: tokio::task::JoinHandle<()>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Wakes {
    async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

fn start_wakes(paths: &HostPaths, state: &AppState) -> Wakes {
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(run_wakes(paths.clone(), state.clone(), stopping));
    Wakes { task, stop }
}

async fn run_wakes(
    paths: HostPaths,
    state: AppState,
    mut stopping: tokio::sync::watch::Receiver<bool>,
) {
    #[cfg(unix)]
    let sandboxes =
        crate::slots::Slots::start(&paths.slots_dir(), &paths.run_dir, stopping.clone());
    #[cfg(not(unix))]
    let sandboxes: Result<runner::NoSandbox> = Err(anyhow::anyhow!("wakes run on Linux only"));
    let launcher: Arc<dyn Launcher> = match sandboxes {
        Ok(sandboxes) => Arc::new(sandboxes),
        Err(error) => return wakes_off(&state, format!("{error:#}")).await,
    };
    let mut off: Option<String> = None;
    loop {
        let sandbox = launcher.clone();
        let ready = tokio::task::spawn_blocking(move || {
            sandbox.check()
        })
        .await;
        let why = match ready {
            Ok(Ok(())) => break,
            Ok(Err(error)) => format!("{error:#}"),
            Err(error) => format!("checking the sandbox: {error}"),
        };
        if off.as_ref() != Some(&why) {
            wakes_off(&state, format!("{why} The host looks again every minute")).await;
            off = Some(why);
        }
        tokio::select! {
            _ = tokio::time::sleep(RECHECK) => {}
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    }
    if off.is_some() {
        eprintln!("codescope-bots: wakes run again");
        log(&state, "host.wakes_on", serde_json::json!({})).await;
    }
    let host = runner::Host {
        state,
        paths,
        launcher,
        minute: MINUTE,
    };
    #[cfg(unix)]
    let attached = tokio::spawn(crate::attach::listen(
        host.clone(),
        host.paths.attach_socket(),
        stopping.clone(),
    ));
    runner::serve_wakes(host, async move {
        let _ = stopping.wait_for(|stop| *stop).await;
    })
    .await;
    #[cfg(unix)]
    let _ = attached.await;
}

async fn wakes_off(state: &AppState, why: String) {
    eprintln!("codescope-bots: no wake runs, they stay queued: {why}");
    log(state, "host.wakes_off", serde_json::json!({ "why": why })).await;
}

async fn log(state: &AppState, kind: &'static str, data: serde_json::Value) {
    let now = state.now();
    let logged = state
        .db
        .write(move |tx| store::log(tx, now, kind, data))
        .await;
    if let Err(error) = logged {
        eprintln!("codescope-bots: logging {kind}: {error:#}");
    }
}

async fn expire_asks(state: AppState) {
    let mut tick = tokio::time::interval(EXPIRY_TICK);
    loop {
        tick.tick().await;
        let now = state.now();
        if let Err(error) = state.db.write(move |tx| cases::expire_asks(tx, now)).await {
            eprintln!("codescope-bots: expiring asks: {error:#}");
        }
    }
}

pub(crate) async fn follow_log(state: AppState) {
    let mut tick = tokio::time::interval(LOG_TICK);
    loop {
        tick.tick().await;
        match state.db.read(store::last_seq).await {
            Ok(last) => state.db.saw(last),
            Err(error) => eprintln!("codescope-bots: reading the log: {error:#}"),
        }
    }
}

async fn stopped() {
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                terminate.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate => {}
    }
    eprintln!("codescope-bots: stopping");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_host_on_the_same_folders_is_refused_until_the_first_stops() {
        let dir = tempfile::tempdir().unwrap();
        let first = lock_instance(dir.path()).unwrap();
        let error = lock_instance(dir.path()).unwrap_err();
        assert!(error.to_string().contains("already"), "{error}");
        drop(first);
        lock_instance(dir.path()).unwrap();
    }
}
