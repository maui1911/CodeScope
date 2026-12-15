//! `codescope-bots ctl …`: the owner's commands on the host's own machine. They write the
//! database directly; a running host sends the change to its streams within a second.

use std::io::{BufRead, IsTerminal, Read};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::connectors::is_secret_name;
use crate::config::HostConfig;
use crate::devices::{self, CODE_LIFETIME, Kind};
use crate::git::Git;
use crate::paths::HostPaths;
use crate::phone;
use crate::store::Store;
use crate::sync;
use crate::time::{self, MINUTE, rfc3339};

fn open(paths: &HostPaths) -> Result<Store> {
    paths.ensure_dirs()?;
    Store::open_beside_host(&paths.database_file())
}

/// `ctl pair [--device NAME] [--scopes read,chat,approve] [--pin]`: prints a pairing code, and
/// with `--pin` the PIN the device approves `irreversible` actions with. `ctl pair --phone`
/// prints the link that pairs a phone.
pub fn pair(paths: &HostPaths, args: &[&str]) -> Result<String> {
    let mut device = None;
    let mut scopes = None;
    let mut pin = false;
    let mut phone = false;
    let mut rest = args.iter();
    while let Some(&flag) = rest.next() {
        match flag {
            "--pin" => {
                pin = true;
                continue;
            }
            "--phone" => {
                phone = true;
                continue;
            }
            "--device" | "--scopes" => {}
            _ => bail!("ctl pair takes --device, --scopes, --pin and --phone, not {flag}"),
        }
        let Some(&value) = rest.next() else {
            bail!("{flag} needs a value");
        };
        if flag == "--device" {
            device = Some(value);
        } else {
            scopes = Some(value);
        }
    }
    if phone {
        if pin || scopes.is_some() {
            bail!(
                "a phone does what CodeScope does and has a passkey: --phone takes --device only"
            );
        }
        return pair_phone(paths, device);
    }
    let scopes = scopes.unwrap_or("read,chat");
    let mut store = open(paths)?;
    let tx = store.begin()?;
    let (code, pin) = if pin {
        let (code, pin) = devices::create_code_with_pin(&tx, device, scopes, time::now())?;
        (code, Some(pin))
    } else {
        (devices::create_code(&tx, device, scopes, time::now())?, None)
    };
    tx.commit()?;
    let mut said = format!(
        "Pairing code: {code}   (valid {} minutes, once)",
        CODE_LIFETIME / MINUTE
    );
    if let Some(pin) = pin {
        said.push_str(&format!(
            "\nPIN for irreversible approvals: {pin}   (shown this once; the host keeps only its \
             hash)"
        ));
    }
    Ok(said)
}

fn pair_phone(paths: &HostPaths, device: Option<&str>) -> Result<String> {
    let mut store = open(paths)?;
    let git = Git::new(paths.repo_dir());
    // What the host serves, which is not `HEAD` while it refuses that.
    let commit = match sync::accepted(store.conn())? {
        Some(commit) => commit,
        None => git.head()?,
    };
    let text = git.read(&commit, "host.json")?.context("the bots repo has no host.json")?;
    let host: HostConfig = serde_json::from_str(&text).context("reading host.json")?;
    let Some((_, url)) = phone::address(&host)? else {
        bail!("host.json has no phone, so this host serves no phone page; see docs/bots/phone.md");
    };
    let tx = store.begin()?;
    let code = devices::create_phone_code(&tx, device, time::now())?;
    tx.commit()?;
    Ok(format!(
        "Open this on the phone (valid {} minutes, once):\n{}",
        CODE_LIFETIME / MINUTE,
        url.pairing_link(&code)
    ))
}

/// `ctl devices`: every device ever paired.
pub fn list(paths: &HostPaths) -> Result<String> {
    let store = open(paths)?;
    let rows = devices::list(store.conn())?;
    if rows.is_empty() {
        return Ok("No devices are paired.".into());
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|d| {
            let used = d.last_used_at.map_or("never used".to_string(), |at| {
                format!("used {}", rfc3339(at))
            });
            let state = d
                .revoked_at
                .map_or(String::new(), |at| format!("  revoked {}", rfc3339(at)));
            format!(
                "{}  {}  {}  {}  paired {}  {used}{state}",
                d.id,
                if d.kind == Kind::Phone.as_str() {
                    format!("{} (phone)", d.name)
                } else {
                    d.name.clone()
                },
                if d.platform.is_empty() {
                    "-"
                } else {
                    &d.platform
                },
                d.scopes,
                rfc3339(d.paired_at)
            )
        })
        .collect();
    Ok(lines.join("\n"))
}

/// `ctl devices revoke <id>`: ends the device's token at once.
pub fn revoke(paths: &HostPaths, id: &str) -> Result<String> {
    let mut store = open(paths)?;
    let tx = store.begin()?;
    let revoked = devices::revoke(&tx, id, time::now())?;
    tx.commit()?;
    if !revoked {
        bail!("no paired device {id}; ctl devices lists them");
    }
    Ok(format!("Revoked {id}; its token no longer works."))
}

/// `ctl secret NAME`: keeps what is typed or piped in as the host's secret `NAME`. With
/// `--random` it makes one and shows it, and with `--ssh-key` a key pair, of which it shows the
/// public half; neither goes over a secret that is there.
pub fn secret(paths: &HostPaths, name: &str, how: &[&str]) -> Result<String> {
    if !is_secret_name(name) {
        bail!("{name:?} is no secret's name: lowercase letters, digits, '.', '_' and '-'");
    }
    paths.ensure_dirs()?;
    let dir = paths.secrets_dir();
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(name);
    if !how.is_empty() && file.exists() {
        bail!("there is a secret {name} already; remove {} first", file.display());
    }
    match how {
        [] => {
            keep(&file, &typed(name)?)?;
            Ok(format!("Kept the secret {name}."))
        }
        ["--random"] => {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes)
                .map_err(|e| anyhow::anyhow!("the system gave no randomness: {e}"))?;
            let made: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            keep(&file, &made)?;
            Ok(format!("Kept the secret {name}, for the other side too:\n{made}"))
        }
        ["--ssh-key"] => {
            let public = dir.join(format!("{name}.pub"));
            if public.exists() {
                bail!("there is a {name}.pub already; remove {} first", public.display());
            }
            let made = std::process::Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", name, "-f"])
                .arg(&file)
                .output()
                .context("running ssh-keygen")?;
            if !made.status.success() {
                bail!("ssh-keygen: {}", String::from_utf8_lossy(&made.stderr).trim());
            }
            let public = std::fs::read_to_string(public)?;
            Ok(format!("Kept the key {name}. Its public half:\n{}", public.trim()))
        }
        _ => bail!("ctl secret takes --random or --ssh-key, not {how:?}"),
    }
}

/// The secret from stdin: one line that the terminal does not show, or all of what is piped.
fn typed(name: &str) -> Result<String> {
    let stdin = std::io::stdin();
    let mut text = String::new();
    if stdin.is_terminal() {
        eprint!("{name} (not shown): ");
        let _hidden = Hidden::on();
        stdin.lock().read_line(&mut text)?;
        eprintln!();
    } else {
        stdin.lock().read_to_string(&mut text)?;
    }
    if text.trim().is_empty() {
        bail!("nothing was given, so nothing is kept");
    }
    // A private key has to end its last line.
    Ok(format!("{}\n", text.trim().replace("\r\n", "\n")))
}

fn keep(file: &Path, text: &str) -> Result<()> {
    let new = file.with_file_name(format!(
        ".{}.new",
        file.file_name().unwrap_or_default().to_string_lossy()
    ));
    let _ = std::fs::remove_file(&new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut to = options.open(&new).with_context(|| format!("writing {}", new.display()))?;
    std::io::Write::write_all(&mut to, text.as_bytes())?;
    drop(to);
    std::fs::rename(&new, file).with_context(|| format!("writing {}", file.display()))
}

/// The terminal without its echo, put back when this goes.
#[cfg(unix)]
struct Hidden(nix::sys::termios::Termios);

#[cfg(unix)]
impl Hidden {
    fn on() -> Option<Self> {
        use nix::sys::termios::{LocalFlags, SetArg, tcgetattr, tcsetattr};
        let before = tcgetattr(std::io::stdin()).ok()?;
        let mut quiet = before.clone();
        quiet.local_flags.remove(LocalFlags::ECHO);
        tcsetattr(std::io::stdin(), SetArg::TCSANOW, &quiet).ok()?;
        Some(Hidden(before))
    }
}

#[cfg(unix)]
impl Drop for Hidden {
    fn drop(&mut self) {
        use nix::sys::termios::{SetArg, tcsetattr};
        let _ = tcsetattr(std::io::stdin(), SetArg::TCSANOW, &self.0);
    }
}

#[cfg(not(unix))]
struct Hidden;

#[cfg(not(unix))]
impl Hidden {
    fn on() -> Option<Self> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Roots;

    #[test]
    fn a_secret_is_made_once_and_its_name_stays_in_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let paths = HostPaths::resolve(None, &Roots::under(dir.path()));
        for name in ["../x", "Upper", "", ".hidden"] {
            assert!(secret(&paths, name, &["--random"]).is_err(), "{name:?}");
        }
        let said = secret(&paths, "kuma-hook", &["--random"]).unwrap();
        let file = paths.secrets_dir().join("kuma-hook");
        let made = std::fs::read_to_string(&file).unwrap();
        assert_eq!((made.len(), said.lines().last()), (64, Some(made.as_str())));
        let again = secret(&paths, "kuma-hook", &["--random"]).unwrap_err().to_string();
        assert!(again.contains("already"), "{again}");
        keep(&file, "typed\n").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "typed\n");
        let other = paths.secrets_dir().join("deploy.pub");
        keep(&other, "another secret\n").unwrap();
        let over = secret(&paths, "deploy", &["--ssh-key"]).unwrap_err().to_string();
        assert!(over.contains("deploy.pub already"), "{over}");
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "another secret\n");
        std::fs::remove_file(&other).unwrap();
        assert_eq!(std::fs::read_dir(paths.secrets_dir()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn pair_prints_a_phones_link_when_the_host_serves_the_page() {
        let dir = tempfile::tempdir().unwrap();
        let paths = HostPaths::resolve(None, &Roots::under(dir.path()));
        let repo = paths.repo_dir();
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("host.json"), r#"{ "name": "ops" }"#).unwrap();
        crate::git::tests::commit_all(&repo);
        let off = pair(&paths, &["--phone"]).unwrap_err().to_string();
        assert!(off.contains("host.json has no phone"), "{off}");
        let on = r#"{ "name": "ops", "phone": { "listen": "127.0.0.1:7343",
                      "url": "https://bots.example.com" } }"#;
        std::fs::write(repo.join("host.json"), on).unwrap();
        crate::git::tests::commit_all(&repo);
        for both in [&["--phone", "--pin"][..], &["--phone", "--scopes", "read"]] {
            let error = pair(&paths, both).unwrap_err().to_string();
            assert!(error.contains("--phone takes --device only"), "{error}");
        }
        let said = pair(&paths, &["--phone", "--device", "My phone"]).unwrap();
        let link = said.lines().last().unwrap();
        let code = link.strip_prefix("https://bots.example.com/#pair=").unwrap().to_string();
        let store = open(&paths).unwrap();
        let request = codescope_bots_proto::api::PairRequest {
            code,
            device: String::new(),
            platform: String::new(),
            app_version: String::new(),
        };
        let now = time::now();
        assert!(devices::redeem(store.conn(), &request, "ops", now).unwrap().is_none());
        assert!(devices::redeem_phone(store.conn(), &request, "ops", now).unwrap().is_some());
        drop(store);
        assert!(list(&paths).unwrap().contains("My phone (phone)"));
    }

    #[test]
    fn pair_names_the_flag_it_does_not_take() {
        let dir = tempfile::tempdir().unwrap();
        let paths = HostPaths::resolve(None, &Roots::under(dir.path()));
        let error = pair(&paths, &["--code"]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ctl pair takes --device, --scopes, --pin and --phone, not --code"
        );
        let error = pair(&paths, &["--device"]).unwrap_err();
        assert_eq!(error.to_string(), "--device needs a value");
        assert!(
            pair(&paths, &["--device", "Desk"])
                .unwrap()
                .starts_with("Pairing code: ")
        );
    }
}
