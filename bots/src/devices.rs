//! Paired devices: pairing codes, tokens and their scopes. See `docs/bots/host-api.md` §2.

use std::collections::HashSet;

use anyhow::{Result, anyhow, bail};
use codescope_bots_proto::api::{
    PAIRING_ALPHABET, PAIRING_CODE_LENGTH, PairRequest, Paired, Scope, pairing_code,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::cases;
use crate::passkey::Passkey;
use crate::store;
use crate::time::{MINUTE, Millis, rfc3339};

/// How long a pairing code can be redeemed, once.
pub const CODE_LIFETIME: Millis = 10 * MINUTE;

/// Wrong codes in a row after which every open code is withdrawn; a new code starts the count.
pub const WRONG_CODES: i64 = 5;

/// Wrong PINs in a row after which a device approves nothing irreversible until it is paired
/// again.
pub const WRONG_PINS: i64 = 5;

/// How many digits a PIN has.
pub const PIN_DIGITS: usize = 6;

/// The most characters the host keeps of a device's name, platform or app version.
pub const LABEL_LENGTH: usize = 64;

/// What a device is, and so which of the host's addresses its token works on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A CodeScope, on the API.
    CodeScope,
    /// A phone, on the phone page's address.
    Phone,
}

impl Kind {
    /// As the database has it.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::CodeScope => "codescope",
            Kind::Phone => "phone",
        }
    }

    fn token_prefix(self) -> &'static str {
        match self {
            Kind::CodeScope => "csb_",
            Kind::Phone => "csp_",
        }
    }

    /// Where the wrong codes in a row are counted: one kind's never withdraw the other's.
    fn wrong_codes(self) -> &'static str {
        match self {
            Kind::CodeScope => "wrong_codes",
            Kind::Phone => "wrong_phone_codes",
        }
    }
}

/// Reads `read,chat,approve`. Scopes build on each other: `read` always, `approve` with `chat`.
pub fn parse_scopes(text: &str) -> Result<Vec<Scope>> {
    let mut scopes = Vec::new();
    for name in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(scope) = Scope::parse(name) else {
            bail!("{name:?} is not a scope; there are read, chat and approve");
        };
        scopes.push(scope);
    }
    scopes.sort();
    scopes.dedup();
    if !scopes.contains(&Scope::Read) {
        bail!("a device always needs the read scope");
    }
    if scopes.contains(&Scope::Approve) && !scopes.contains(&Scope::Chat) {
        bail!("the approve scope needs the chat scope too");
    }
    Ok(scopes)
}

fn join_scopes(scopes: &[Scope]) -> String {
    scopes
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// Makes a code that pairs one device with `scopes`; returns it as `7KQ-4HX-29P`.
pub fn create_code(
    conn: &Connection,
    device: Option<&str>,
    scopes: &str,
    now: Millis,
) -> Result<String> {
    put_code(conn, Kind::CodeScope, device, scopes, None, now)
}

/// Makes a code that pairs one phone, and nothing but a phone. A phone does what CodeScope does.
pub fn create_phone_code(conn: &Connection, device: Option<&str>, now: Millis) -> Result<String> {
    put_code(conn, Kind::Phone, device, "read,chat,approve", None, now)
}

/// Makes a code as [`create_code`] does, for a device that also gets a PIN for `irreversible`
/// approvals; returns the code and the PIN, which the host keeps only as a salted hash.
pub fn create_code_with_pin(
    conn: &Connection,
    device: Option<&str>,
    scopes: &str,
    now: Millis,
) -> Result<(String, String)> {
    if !parse_scopes(scopes)?.contains(&Scope::Approve) {
        bail!("--pin guards approvals, so it needs the approve scope");
    }
    let pin = new_pin()?;
    let salt = random_hex(16)?;
    let stored = format!("{salt}:{}", sha256(&format!("{salt}{pin}")));
    Ok((put_code(conn, Kind::CodeScope, device, scopes, Some(&stored), now)?, pin))
}

fn new_pin() -> Result<String> {
    const SPAN: u32 = 10u32.pow(PIN_DIGITS as u32);
    loop {
        let bytes = random_bytes(4)?;
        let value = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        // Below the largest multiple of SPAN, so every PIN is as likely.
        if value < u32::MAX - u32::MAX % SPAN {
            return Ok(format!("{:0width$}", value % SPAN, width = PIN_DIGITS));
        }
    }
}

fn put_code(
    conn: &Connection,
    kind: Kind,
    device: Option<&str>,
    scopes: &str,
    pin_hash: Option<&str>,
    now: Millis,
) -> Result<String> {
    let scopes = parse_scopes(scopes)?;
    let device = device.map(label).filter(|d| !d.is_empty());
    set_wrong_codes(conn, kind, 0)?;
    let symbols: String = random_bytes(PAIRING_CODE_LENGTH)?
        .iter()
        .map(|b| char::from(PAIRING_ALPHABET[usize::from(b & 31)]))
        .collect();
    conn.execute(
        "INSERT INTO pairing_codes (code_hash, device, scopes, created_at, expires_at, pin_hash,
                                    kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            sha256(&symbols),
            device,
            join_scopes(&scopes),
            now,
            now + CODE_LIFETIME,
            pin_hash,
            kind.as_str()
        ],
    )?;
    store::log(
        conn,
        now,
        "pair.code",
        json!({ "kind": kind.as_str(), "device": device, "scopes": scopes,
                "pin": pin_hash.is_some(),
                "expires_at": rfc3339(now + CODE_LIFETIME) }),
    )?;
    Ok(format!(
        "{}-{}-{}",
        &symbols[0..3],
        &symbols[3..6],
        &symbols[6..9]
    ))
}

/// Redeems a CodeScope's pairing code: the device is paired and its token returned, this once.
/// `None` for a code that is wrong, used, burned, expired or a phone's; the [`WRONG_CODES`]th in
/// a row burns the rest.
pub fn redeem(
    conn: &Connection,
    request: &PairRequest,
    host_name: &str,
    now: Millis,
) -> Result<Option<Paired>> {
    redeem_as(conn, Kind::CodeScope, request, host_name, now)
}

/// Redeems a phone's pairing code as [`redeem`] does a CodeScope's. The token is its session's.
pub fn redeem_phone(
    conn: &Connection,
    request: &PairRequest,
    host_name: &str,
    now: Millis,
) -> Result<Option<Paired>> {
    redeem_as(conn, Kind::Phone, request, host_name, now)
}

fn redeem_as(
    conn: &Connection,
    kind: Kind,
    request: &PairRequest,
    host_name: &str,
    now: Millis,
) -> Result<Option<Paired>> {
    let Some(code) = pairing_code(&request.code) else {
        return refuse(conn, kind, now);
    };
    let hash = sha256(&code);
    let row = conn
        .query_row(
            "SELECT device, scopes, pin_hash FROM pairing_codes
             WHERE code_hash = ?1 AND used_at IS NULL AND burned_at IS NULL AND expires_at > ?2
               AND kind = ?3",
            params![hash, now, kind.as_str()],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((named, scopes, pin_hash)) = row else {
        return refuse(conn, kind, now);
    };
    set_wrong_codes(conn, kind, 0)?;
    conn.execute(
        "UPDATE pairing_codes SET used_at = ?2 WHERE code_hash = ?1",
        params![hash, now],
    )?;
    let scopes = decode_scopes(&scopes)?;
    let name = named
        .map(|n| label(&n))
        .filter(|n| !n.is_empty())
        .or_else(|| Some(label(&request.device)).filter(|n| !n.is_empty()))
        .unwrap_or_else(|| match kind {
            Kind::CodeScope => "A device".to_string(),
            Kind::Phone => "A phone".to_string(),
        });
    let (platform, app_version) = (label(&request.platform), label(&request.app_version));
    let device_id = format!("d_{}", hex(&random_bytes(6)?));
    let token = format!("{}{}", kind.token_prefix(), hex(&random_bytes(32)?));
    conn.execute(
        "INSERT INTO devices (id, name, platform, app_version, scopes, token_hash, paired_at,
                              pin_hash, kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            device_id,
            name,
            platform,
            app_version,
            join_scopes(&scopes),
            sha256(&token),
            now,
            pin_hash,
            kind.as_str()
        ],
    )?;
    let host_case = cases::host_case(conn, now)?;
    cases::timeline(
        conn,
        host_case,
        "device",
        json!({ "device": device_id, "name": name, "paired": true, "scopes": scopes,
                "platform": platform, "kind": kind.as_str() }),
        now,
    )?;
    store::log(
        conn,
        now,
        "device.paired",
        json!({ "device": device_id, "name": name, "scopes": scopes, "kind": kind.as_str() }),
    )?;
    Ok(Some(Paired {
        host_id: host_id(conn)?,
        host_name: host_name.to_string(),
        device_id,
        token,
        scopes,
    }))
}

fn refuse(conn: &Connection, kind: Kind, now: Millis) -> Result<Option<Paired>> {
    let wrong = store::optional_i64(
        conn,
        "SELECT CAST(value AS INTEGER) FROM host_meta WHERE key = ?1",
        [kind.wrong_codes()],
    )?
    .unwrap_or(0)
        + 1;
    if wrong >= WRONG_CODES {
        burn_codes(conn, kind, now)?;
        set_wrong_codes(conn, kind, 0)?;
    } else {
        set_wrong_codes(conn, kind, wrong)?;
    }
    Ok(None)
}

fn set_wrong_codes(conn: &Connection, kind: Kind, count: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO host_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = ?2",
        [kind.wrong_codes(), &count.to_string()],
    )?;
    Ok(())
}

/// Text from a device, as the host keeps it: no control characters, none that hide or turn the
/// text around them, at most [`LABEL_LENGTH`].
pub fn label(text: &str) -> String {
    let shows = |c: &char| !c.is_control() && !crate::written::hides(*c);
    let visible: String = text.chars().filter(shows).collect();
    visible.trim().chars().take(LABEL_LENGTH).collect()
}

/// Withdraws every code of a kind not yet redeemed; returns how many there were.
pub fn burn_codes(conn: &Connection, kind: Kind, now: Millis) -> Result<usize> {
    let burned = conn.execute(
        "UPDATE pairing_codes SET burned_at = ?1
         WHERE used_at IS NULL AND burned_at IS NULL AND expires_at > ?1 AND kind = ?2",
        params![now, kind.as_str()],
    )?;
    if burned > 0 {
        let what = json!({ "codes": burned, "kind": kind.as_str() });
        store::log(conn, now, "pair.burned", what)?;
    }
    Ok(burned)
}

/// A paired device, as its token shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// `d_…`.
    pub id: String,
    /// The name it was paired under.
    pub name: String,
    /// What it may do.
    pub scopes: Vec<Scope>,
    /// Whether `ctl devices revoke` ended it.
    pub revoked: bool,
    /// When it last made a request, to the minute.
    pub last_used_at: Option<Millis>,
    /// What it is.
    pub kind: Kind,
    /// For a phone: whether this very request came with a fingerprint.
    pub fingerprint: bool,
}

/// A phone's lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    /// The passkey it was paired with; `None` for one paired before phones had one.
    pub passkey: Option<Passkey>,
    /// Until when its last fingerprint keeps the page open.
    pub open_until: Option<Millis>,
}

impl Lock {
    /// Whether the page is open at `now`.
    pub fn is_open(&self, now: Millis) -> bool {
        self.open_until.is_some_and(|until| now < until)
    }
}

/// The lock of phone `id`; `None` when the host signed it out, or never knew it.
pub fn lock(conn: &Connection, id: &str) -> Result<Option<Lock>> {
    Ok(conn
        .query_row(
            "SELECT passkey_id, passkey_key, passkey_count, open_until FROM devices
             WHERE id = ?1 AND kind = 'phone' AND revoked_at IS NULL",
            [id],
            |row| {
                let key = row.get::<_, Option<String>>(0)?.zip(row.get::<_, Option<Vec<u8>>>(1)?);
                let count = row.get(2)?;
                Ok(Lock {
                    passkey: key.map(|(id, key)| Passkey { id, key, count }),
                    open_until: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Gives a phone the passkey it made while it paired.
pub fn keep_passkey(conn: &Connection, id: &str, passkey: &Passkey) -> Result<()> {
    conn.execute(
        "UPDATE devices SET passkey_id = ?2, passkey_key = ?3, passkey_count = ?4 WHERE id = ?1",
        params![id, passkey.id, passkey.key, passkey.count],
    )?;
    Ok(())
}

/// Keeps how often a phone's passkey signed.
pub fn count_passkey(conn: &Connection, id: &str, count: u32) -> Result<()> {
    conn.execute("UPDATE devices SET passkey_count = ?2 WHERE id = ?1", params![id, count])?;
    Ok(())
}

/// Opens the page on phone `id` until `until`.
pub fn open_phone(conn: &Connection, id: &str, until: Millis, now: Millis) -> Result<()> {
    conn.execute("UPDATE devices SET open_until = ?2 WHERE id = ?1", params![id, until])?;
    store::log(conn, now, "phone.opened", json!({ "device": id, "until": rfc3339(until) }))?;
    Ok(())
}

/// Closes the page on phone `id`; nothing happens when it is closed.
pub fn close_phone(conn: &Connection, id: &str, now: Millis) -> Result<()> {
    let open = "UPDATE devices SET open_until = NULL WHERE id = ?1 AND open_until > ?2";
    if conn.execute(open, params![id, now])? > 0 {
        store::log(conn, now, "phone.closed", json!({ "device": id }))?;
    }
    Ok(())
}

/// The CodeScope a bearer token belongs to, revoked or not. A phone's session is none.
pub fn by_token(conn: &Connection, token: &str) -> Result<Option<Device>> {
    find(conn, Kind::CodeScope, token)
}

/// The phone a session belongs to, revoked or not. A CodeScope's token is none.
pub fn by_session(conn: &Connection, session: &str) -> Result<Option<Device>> {
    find(conn, Kind::Phone, session)
}

/// The hashes of the sessions of every phone that is signed in, as [`session_hash`] makes them.
pub fn phone_sessions(conn: &Connection) -> Result<HashSet<String>> {
    let sql = "SELECT token_hash FROM devices WHERE kind = ?1 AND revoked_at IS NULL";
    let mut read = conn.prepare(sql)?;
    let hashes = read.query_map([Kind::Phone.as_str()], |row| row.get(0))?;
    Ok(hashes.collect::<rusqlite::Result<_>>()?)
}

/// What the host keeps of a session.
pub fn session_hash(session: &str) -> String {
    sha256(session)
}

fn find(conn: &Connection, kind: Kind, token: &str) -> Result<Option<Device>> {
    if !token.starts_with(kind.token_prefix()) {
        return Ok(None);
    }
    let row = conn
        .query_row(
            "SELECT id, name, scopes, revoked_at, last_used_at FROM devices
             WHERE token_hash = ?1 AND kind = ?2",
            [sha256(token).as_str(), kind.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<Millis>>(3)?,
                    row.get::<_, Option<Millis>>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((id, name, scopes, revoked_at, last_used_at)) = row else {
        return Ok(None);
    };
    Ok(Some(Device {
        id,
        name,
        scopes: decode_scopes(&scopes)?,
        revoked: revoked_at.is_some(),
        last_used_at,
        kind,
        fingerprint: false,
    }))
}

/// What a PIN given for an `irreversible` approval was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    /// The device's own.
    Right,
    /// The device was paired without one.
    NotSet,
    /// Missing or wrong; this many tries are left.
    Wrong(i64),
    /// [`WRONG_PINS`] wrong in a row: the device approves nothing irreversible any more.
    Locked,
    /// The host signed the device out since its request came in.
    SignedOut,
}

/// Checks `given` against the PIN device `id` was paired with, and counts a wrong one.
pub fn check_pin(conn: &Connection, id: &str, given: Option<&str>, now: Millis) -> Result<Pin> {
    let (stored, wrong, out): (Option<String>, i64, bool) = conn.query_row(
        "SELECT pin_hash, wrong_pins, revoked_at IS NOT NULL FROM devices WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    // A request is let in before its body is read, which can take as long as its sender likes.
    if out {
        return Ok(Pin::SignedOut);
    }
    let Some(stored) = stored else {
        return Ok(Pin::NotSet);
    };
    if wrong >= WRONG_PINS {
        return Ok(Pin::Locked);
    }
    let (salt, hash) = stored.split_once(':').unwrap_or_default();
    if given.is_some_and(|pin| sha256(&format!("{salt}{pin}")) == hash) {
        conn.execute("UPDATE devices SET wrong_pins = 0 WHERE id = ?1", [id])?;
        return Ok(Pin::Right);
    }
    let wrong = wrong + 1;
    conn.execute("UPDATE devices SET wrong_pins = ?2 WHERE id = ?1", params![id, wrong])?;
    store::log(conn, now, "device.wrong_pin", json!({ "device": id, "in_a_row": wrong }))?;
    Ok(if wrong >= WRONG_PINS {
        Pin::Locked
    } else {
        Pin::Wrong(WRONG_PINS - wrong)
    })
}

/// Notes when a device was last used.
pub fn touch(conn: &Connection, id: &str, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE devices SET last_used_at = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

/// One line of `ctl devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    /// `d_…`.
    pub id: String,
    /// The name it was paired under.
    pub name: String,
    /// `codescope` or `phone`.
    pub kind: String,
    /// What the device said it runs on.
    pub platform: String,
    /// `read,chat`.
    pub scopes: String,
    /// When it paired.
    pub paired_at: Millis,
    /// When it last made a request, to the minute.
    pub last_used_at: Option<Millis>,
    /// When it was revoked.
    pub revoked_at: Option<Millis>,
}

/// Every device ever paired, oldest first.
pub fn list(conn: &Connection) -> Result<Vec<DeviceRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, platform, scopes, paired_at, last_used_at, revoked_at, kind
         FROM devices ORDER BY paired_at, id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(DeviceRow {
            id: row.get(0)?,
            name: row.get(1)?,
            platform: row.get(2)?,
            scopes: row.get(3)?,
            paired_at: row.get(4)?,
            last_used_at: row.get(5)?,
            revoked_at: row.get(6)?,
            kind: row.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Ends a device's token at once; `false` when there is no such device, or it was revoked before.
pub fn revoke(conn: &Connection, id: &str, now: Millis) -> Result<bool> {
    let changed = conn.execute(
        "UPDATE devices SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
        params![id, now],
    )? > 0;
    if changed {
        conn.execute("DELETE FROM pushes WHERE device_id = ?1", [id])?;
        let host_case = cases::host_case(conn, now)?;
        cases::timeline(
            conn,
            host_case,
            "device",
            json!({ "device": id, "revoked": true }),
            now,
        )?;
        store::log(conn, now, "device.revoked", json!({ "device": id }))?;
    }
    Ok(changed)
}

/// The host's ID, made the first time it is asked for; it lives as long as the database.
pub fn host_id(conn: &Connection) -> Result<String> {
    conn.execute(
        "INSERT OR IGNORE INTO host_meta (key, value) VALUES ('host_id', ?1)",
        [format!("h_{}", hex(&random_bytes(8)?))],
    )?;
    Ok(conn.query_row(
        "SELECT value FROM host_meta WHERE key = 'host_id'",
        [],
        |row| row.get(0),
    )?)
}

fn decode_scopes(text: &str) -> Result<Vec<Scope>> {
    text.split(',')
        .map(|name| store::decode(name, Scope::parse, "scope"))
        .collect()
}

/// `count` random bytes, written as hex.
pub(crate) fn random_hex(count: usize) -> Result<String> {
    Ok(hex(&random_bytes(count)?))
}

pub(crate) fn random_bytes(count: usize) -> Result<Vec<u8>> {
    let mut bytes = vec![0; count];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("the system gave no randomness: {e}"))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn sha256(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn a_pin_comes_only_with_approve_and_counts_wrong_tries_till_it_locks() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let refused = create_code_with_pin(&tx, None, "read,chat", 0).unwrap_err();
        assert!(refused.to_string().contains("needs the approve scope"), "{refused}");
        let (code, pin) = create_code_with_pin(&tx, None, "read,chat,approve", 0).unwrap();
        let request = PairRequest {
            code,
            device: "Desk".into(),
            platform: String::new(),
            app_version: String::new(),
        };
        let device = redeem(&tx, &request, "ops", 1).unwrap().unwrap().device_id;
        let stored: String = tx
            .query_row("SELECT pin_hash FROM devices WHERE id = ?1", [&device], |r| r.get(0))
            .unwrap();
        assert!(!stored.contains(&pin), "only a salted hash is kept");
        let wrong = if pin == "000000" { "111111" } else { "000000" };
        assert_eq!(check_pin(&tx, &device, Some(wrong), 2).unwrap(), Pin::Wrong(4));
        assert_eq!(check_pin(&tx, &device, None, 2).unwrap(), Pin::Wrong(3));
        assert_eq!(check_pin(&tx, &device, Some(&pin), 2).unwrap(), Pin::Right);
        tx.execute("UPDATE devices SET revoked_at = 2 WHERE id = ?1", [&device]).unwrap();
        assert_eq!(check_pin(&tx, &device, Some(&pin), 2).unwrap(), Pin::SignedOut);
        tx.execute("UPDATE devices SET revoked_at = NULL WHERE id = ?1", [&device]).unwrap();
        for left in [4, 3, 2, 1] {
            assert_eq!(check_pin(&tx, &device, Some(wrong), 2).unwrap(), Pin::Wrong(left));
        }
        assert_eq!(check_pin(&tx, &device, Some(wrong), 2).unwrap(), Pin::Locked);
        assert_eq!(check_pin(&tx, &device, Some(&pin), 2).unwrap(), Pin::Locked);

        let code = create_code(&tx, None, "read,chat,approve", 3).unwrap();
        let plain = PairRequest {
            code,
            ..request
        };
        let without = redeem(&tx, &plain, "ops", 4).unwrap().unwrap().device_id;
        assert_eq!(check_pin(&tx, &without, Some(&pin), 5).unwrap(), Pin::NotSet);
    }

    #[test]
    fn a_device_paired_before_there_were_phones_is_a_codescope() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        tx.execute(
            "INSERT INTO devices (id, name, platform, app_version, scopes, token_hash, paired_at)
             VALUES ('d_1', 'Desk', '', '', 'read', ?1, 0)",
            [sha256("csb_old")],
        )
        .unwrap();
        assert_eq!(by_token(&tx, "csb_old").unwrap().unwrap().id, "d_1");
        assert_eq!(by_session(&tx, "csb_old").unwrap(), None);
        assert_eq!(list(&tx).unwrap()[0].kind, "codescope");
    }

    fn request(code: &str) -> PairRequest {
        PairRequest {
            code: code.into(),
            device: "laptop".into(),
            platform: "windows".into(),
            app_version: "0.10.0".into(),
        }
    }

    #[test]
    fn a_code_pairs_one_device_once() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let code = create_code(&tx, Some("Desk"), "read,chat", 1_000).unwrap();
        assert_eq!(code.len(), 11);
        let typed = code.to_lowercase().replace('-', " ");
        let paired = redeem(&tx, &request(&typed), "ops", 2_000)
            .unwrap()
            .unwrap();
        assert_eq!(paired.scopes, [Scope::Read, Scope::Chat]);
        assert_eq!(paired.host_name, "ops");
        assert!(
            redeem(&tx, &request(&code), "ops", 2_001)
                .unwrap()
                .is_none()
        );
        let device = by_token(&tx, &paired.token).unwrap().unwrap();
        assert_eq!(device.name, "Desk", "the owner's name for it wins");
        assert_eq!(device.id, paired.device_id);
        assert!(!device.revoked);
        assert_eq!(host_id(&tx).unwrap(), paired.host_id);
    }

    #[test]
    fn a_code_expires_and_burns() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let late = create_code(&tx, None, "read", 0).unwrap();
        assert!(
            redeem(&tx, &request(&late), "ops", CODE_LIFETIME)
                .unwrap()
                .is_none()
        );
        let later = CODE_LIFETIME;
        let burned = create_code(&tx, None, "read", later).unwrap();
        assert_eq!(
            burn_codes(&tx, Kind::CodeScope, later + 1).unwrap(),
            1,
            "the expired code is not counted"
        );
        assert!(
            redeem(&tx, &request(&burned), "ops", later + 2)
                .unwrap()
                .is_none()
        );
        let fresh = create_code(&tx, None, "read", later + 3).unwrap();
        let paired = redeem(&tx, &request(&fresh), "ops", later + 4)
            .unwrap()
            .unwrap();
        let device = by_token(&tx, &paired.token).unwrap().unwrap();
        assert_eq!(
            device.name, "laptop",
            "the device's own name without one from ctl"
        );
    }

    #[test]
    fn the_fifth_wrong_code_in_a_row_burns_the_open_one_and_a_new_code_starts_over() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let code = create_code(&tx, None, "read", 0).unwrap();
        for _ in 0..WRONG_CODES {
            assert!(
                redeem(&tx, &request("000-000-000"), "ops", 1)
                    .unwrap()
                    .is_none()
            );
        }
        assert!(redeem(&tx, &request(&code), "ops", 2).unwrap().is_none());
        for _ in 0..WRONG_CODES - 1 {
            redeem(&tx, &request("nonsense"), "ops", 3).unwrap();
        }
        let fresh = create_code(&tx, None, "read", 4).unwrap();
        redeem(&tx, &request("000-000-000"), "ops", 5).unwrap();
        assert!(redeem(&tx, &request(&fresh), "ops", 6).unwrap().is_some());
    }

    #[test]
    fn what_a_device_says_about_itself_is_kept_short_and_printable() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let code = create_code(&tx, Some(" \u{1b}[2KDesk\n"), "read", 0).unwrap();
        let mut sent = request(&code);
        sent.platform = "\u{1b}[2K\rwin\ndows".into();
        sent.app_version = "9".repeat(500);
        redeem(&tx, &sent, "ops", 1).unwrap().unwrap();
        let device = &list(&tx).unwrap()[0];
        assert_eq!(device.name, "[2KDesk");
        assert_eq!(device.platform, "[2Kwindows");
        assert_eq!(label(&sent.app_version).chars().count(), LABEL_LENGTH);
    }

    #[test]
    fn scopes_build_on_each_other() {
        assert_eq!(
            parse_scopes("approve, chat,read,chat").unwrap(),
            [Scope::Read, Scope::Chat, Scope::Approve]
        );
        for bad in ["chat", "read,approve", "read,admin", ""] {
            assert!(parse_scopes(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_revoked_token_still_names_its_device() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let code = create_code(&tx, None, "read", 0).unwrap();
        let paired = redeem(&tx, &request(&code), "ops", 1).unwrap().unwrap();
        assert!(revoke(&tx, &paired.device_id, 2).unwrap());
        assert!(!revoke(&tx, &paired.device_id, 3).unwrap());
        assert!(by_token(&tx, &paired.token).unwrap().unwrap().revoked);
        assert!(by_token(&tx, "csb_0000").unwrap().is_none());
        assert!(by_token(&tx, "Bearer nonsense").unwrap().is_none());
        let kinds: Vec<String> = store::log_after(&tx, 0, 100)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert!(kinds.contains(&"device.paired".to_string()));
        assert!(kinds.contains(&"device.revoked".to_string()));
    }
}
