//! `codescope-bots ctl …`: the owner's commands on the host's own machine. They write the
//! database directly; a running host sends the change to its streams within a second.

use anyhow::{Result, bail};

use crate::devices::{self, CODE_LIFETIME};
use crate::paths::HostPaths;
use crate::store::Store;
use crate::time::{self, MINUTE, rfc3339};

fn open(paths: &HostPaths) -> Result<Store> {
    paths.ensure_dirs()?;
    Store::open_beside_host(&paths.database_file())
}

/// `ctl pair [--device NAME] [--scopes read,chat,approve] [--pin]`: prints a pairing code, and
/// with `--pin` the PIN the device approves `irreversible` actions with.
pub fn pair(paths: &HostPaths, args: &[&str]) -> Result<String> {
    let mut device = None;
    let mut scopes = "read,chat";
    let mut pin = false;
    let mut rest = args.iter();
    while let Some(&flag) = rest.next() {
        if flag == "--pin" {
            pin = true;
            continue;
        }
        if !matches!(flag, "--device" | "--scopes") {
            bail!("ctl pair takes --device, --scopes and --pin, not {flag}");
        }
        let Some(&value) = rest.next() else {
            bail!("{flag} needs a value");
        };
        if flag == "--device" {
            device = Some(value);
        } else {
            scopes = value;
        }
    }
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
                d.name,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Roots;

    #[test]
    fn pair_names_the_flag_it_does_not_take() {
        let dir = tempfile::tempdir().unwrap();
        let paths = HostPaths::resolve(None, &Roots::under(dir.path()));
        let error = pair(&paths, &["--code"]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "ctl pair takes --device, --scopes and --pin, not --code"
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
