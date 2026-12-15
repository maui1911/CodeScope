//! How git signs in at the bots repo's remote: with a token over HTTPS, or with a key over SSH.
//! And the first clone, for a host that starts without one. See `docs/bots/README.md` §4.4.

use std::path::{Path, PathBuf};
use std::result::Result as Either;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;

use crate::git::Git;

pub(crate) const SSH_OPTIONS: &str =
    "-o BatchMode=yes -o ConnectTimeout=30 -o ServerAliveInterval=15 -o ServerAliveCountMax=4";

const CLONING: Duration = Duration::from_secs(300);

/// The variables a git command needs for one remote; they can hold its token.
pub type Env = Vec<(String, String)>;

/// The secrets git signs in with, each used when its file is there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    /// The SSH key, for a remote over SSH.
    pub key: PathBuf,
    /// The token, for a remote over HTTPS.
    pub token: PathBuf,
}

impl Access {
    /// The variables that have git reach `url` without asking anything: the token as a header for
    /// that server alone, or `ssh` with the key and no other, else with `own_ssh` or plain `ssh`.
    /// `Err` says why the token is not sent.
    pub fn env(&self, url: &str, own_ssh: Option<&str>) -> Result<Either<Env, String>> {
        let Some(server) = http_server(url) else {
            return Ok(Ok(vec![("GIT_SSH_COMMAND".into(), self.ssh(own_ssh))]));
        };
        let token = match std::fs::read_to_string(&self.token) {
            Ok(token) if !token.trim().is_empty() => token.trim().to_string(),
            Ok(_) => return Ok(Ok(vec![])),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Ok(vec![])),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", self.token.display()));
            }
        };
        if !server.starts_with("https://") && !is_loopback(&server) {
            return Ok(Err(format!("the host sends its token over https only, not to {server}")));
        }
        // Gitea, GitHub and GitLab take the token as the password, whatever the name.
        let basic = format!("codescope-bots:{token}");
        let basic = base64::engine::general_purpose::STANDARD.encode(basic);
        let settings = [
            (format!("http.{server}/.extraHeader"), format!("Authorization: Basic {basic}")),
            // A redirect would carry the header to wherever it points.
            ("http.followRedirects".into(), "false".into()),
        ];
        let mut env = vec![("GIT_CONFIG_COUNT".to_string(), settings.len().to_string())];
        for (at, (key, value)) in settings.into_iter().enumerate() {
            env.push((format!("GIT_CONFIG_KEY_{at}"), key));
            env.push((format!("GIT_CONFIG_VALUE_{at}"), value));
        }
        Ok(Ok(env))
    }

    fn ssh(&self, own: Option<&str>) -> String {
        if self.key.is_file() {
            let path = self.key.to_string_lossy().replace('\'', r"'\''");
            format!("ssh -i '{path}' -o IdentitiesOnly=yes {SSH_OPTIONS}")
        } else {
            format!("{} {SSH_OPTIONS}", own.unwrap_or("ssh"))
        }
    }
}

/// `env` as [`Git`] takes it.
pub fn borrowed(env: &Env) -> Vec<(&str, &str)> {
    env.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect()
}

/// The scheme, name and port of an `http` or `https` URL, as git matches them; `None` for a
/// remote git reaches another way.
fn http_server(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let server = authority.rsplit_once('@').map_or(authority, |(_, server)| server);
    Some(format!("{scheme}://{server}"))
}

fn is_loopback(server: &str) -> bool {
    let authority = server.split_once("://").map_or(server, |(_, authority)| authority);
    let name = match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    name == "localhost" || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Clones `url` into `dir`, which is not there yet, on `branch` or the remote's own. A clone that
/// fails leaves nothing behind.
pub fn clone_to(url: &str, branch: Option<&str>, access: &Access, dir: &Path) -> Result<()> {
    if url.starts_with('-') || url.trim().is_empty() {
        bail!("{url:?} is no address of a repository");
    }
    if http_server(url).is_some() && url.split('/').nth(2).is_some_and(|s| s.contains('@')) {
        bail!("the repository's address holds a name or a token; the token is a secret of its own");
    }
    let env = match access.env(url, None)? {
        Ok(env) => env,
        Err(why) => bail!("{why}"),
    };
    let parent = dir.parent().context("the clone's folder has no parent")?;
    let making = dir.with_extension("cloning");
    let clear = || match std::fs::remove_dir_all(&making) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    };
    clear().with_context(|| format!("clearing {}", making.display()))?;
    let to = making.to_string_lossy();
    let mut args = vec!["clone", "--quiet"];
    if let Some(branch) = branch {
        args.extend(["--branch", branch]);
    }
    args.extend(["--", url, &to]);
    if let Err(error) = Git::new(parent).network(&args, &borrowed(&env), CLONING) {
        let _ = clear();
        return Err(error);
    }
    std::fs::rename(&making, dir).with_context(|| format!("moving the clone to {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::clone_with;

    fn access(dir: &Path, token: Option<&str>) -> Access {
        let access = Access { key: dir.join("key"), token: dir.join("token") };
        if let Some(token) = token {
            std::fs::write(&access.token, token).unwrap();
        }
        access
    }

    #[test]
    fn a_token_goes_to_its_own_server_over_https_and_follows_no_redirect() {
        let dir = tempfile::tempdir().unwrap();
        let access = access(dir.path(), Some("t0ken\n"));
        let env = access.env("https://git.example.com:8443/me/ops.git", None).unwrap().unwrap();
        let get = |name: &str| env.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
        assert_eq!(get("GIT_CONFIG_COUNT"), Some("2"));
        assert_eq!(get("GIT_CONFIG_KEY_0"), Some("http.https://git.example.com:8443/.extraHeader"));
        // codescope-bots:t0ken
        let header = "Authorization: Basic Y29kZXNjb3BlLWJvdHM6dDBrZW4=";
        assert_eq!(get("GIT_CONFIG_VALUE_0"), Some(header));
        assert_eq!(get("GIT_CONFIG_KEY_1"), Some("http.followRedirects"));
        assert_eq!(get("GIT_CONFIG_VALUE_1"), Some("false"));
        let plain = access.env("http://git.example.com/me/ops.git", None).unwrap().unwrap_err();
        assert!(plain.contains("https only"), "{plain}");
        for evil in ["http://localhost.evil.example/x", "http://127.0.0.1.evil.example/x"] {
            assert!(access.env(evil, None).unwrap().is_err(), "{evil}");
        }
        for near in ["http://127.0.0.1:3300/a/b", "http://localhost/a", "http://[::1]:3000/a"] {
            assert!(access.env(near, None).unwrap().is_ok(), "{near}");
        }
    }

    #[test]
    fn a_remote_over_ssh_never_sees_the_token_and_one_without_a_token_gets_none() {
        let dir = tempfile::tempdir().unwrap();
        let with = access(dir.path(), Some("t0ken"));
        for url in ["git@git.example.com:me/ops.git", "ssh://git@git.example.com/me/ops.git"] {
            let env = with.env(url, None).unwrap().unwrap();
            assert_eq!(env, [("GIT_SSH_COMMAND".into(), format!("ssh {SSH_OPTIONS}"))]);
        }
        let none = access(&dir.path().join("none"), None);
        assert_eq!(none.env("https://git.example.com/me/ops.git", None).unwrap(), Ok(vec![]));
    }

    #[test]
    fn the_first_clone_is_whole_or_not_there() {
        let (from, _git) = clone_with(&[("host.json", "{}\n")]);
        let dir = tempfile::tempdir().unwrap();
        let (to, none) = (dir.path().join("repo"), Access::default());
        let url = from.path().to_string_lossy().into_owned();
        let error = clone_to(&url, Some("no-such-branch"), &none, &to).unwrap_err();
        assert!(format!("{error:#}").contains("no-such-branch"), "{error:#}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        std::fs::create_dir(dir.path().join("repo.cloning")).unwrap();
        clone_to(&url, None, &none, &to).unwrap();
        assert!(to.join("host.json").is_file());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        let held = clone_to("https://me:t0ken@git.example.com/ops.git", None, &none, &to);
        assert!(!format!("{:#}", held.unwrap_err()).contains("t0ken"));
    }
}
