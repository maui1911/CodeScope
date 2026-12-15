//! Web push: the notifications of the phone page, as the channel `phone` of the owner's reach. Each
//! message is encrypted to the phone's own key (RFC 8291) and signed with the host's (RFC 8292).
//! See `docs/bots/phone.md` §5.

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures_util::future::join_all;
use codescope_bots_proto::Priority;
use reqwest::{StatusCode, Url};
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::api::AppState;
use crate::config::Repo;
use crate::devices;
use crate::passkey::{decode, encode};
use crate::reach::{self, Channel, Notice};
use crate::store::{self, ask_ref};
use crate::time::{HOUR, Millis};
use crate::written::hides;

/// The channel's name in `reach.order`.
pub const PHONE: &str = "phone";

/// The push services the host sends to: Chrome's two, Firefox's and Safari's. A subscription
/// names its own address, so without this list a phone could point the host at any other.
const SERVICES: [&str; 4] = [
    "fcm.googleapis.com",
    "jmt17.google.com",
    "updates.push.services.mozilla.com",
    "web.push.apple.com",
];
/// Edge's has a name for each region.
const EDGE: &str = ".notify.windows.com";

/// Who sends, for the push service to turn to. It is the project and not this host: the page's
/// address names the owner's tailnet.
const CONTACT: &str = "https://github.com/maui1911/CodeScope";

/// How long a push service keeps a message for a phone that is off, in seconds: a week.
const KEPT_FOR: u32 = 7 * 24 * 60 * 60;
/// How long a signature for a push service is good; a day is the most they take.
const SIGNED_FOR: Millis = 12 * HOUR;
const PATIENCE: Duration = Duration::from_secs(15);
const TICK: Duration = Duration::from_secs(15);
/// The longest wait after a round that failed.
const SLOWEST: Duration = Duration::from_secs(60);

const LONGEST_ENDPOINT: usize = 2048;
/// The most characters of a question on a locked screen, and of a name. With them a message stays
/// far under the 4 KB a push service takes.
const PREVIEW: usize = 180;
const NAME: usize = 64;
/// The record size a message names; one record holds all of it.
const RECORD: u32 = 4096;

/// A browser's subscription, as the page sends it.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscription {
    /// The address at the push service that stands for this browser.
    endpoint: String,
    /// The phone the page subscribes for: its session can have become another one's meanwhile.
    device: String,
    /// The browser's public key, base64url.
    p256dh: String,
    /// The secret it shares with the host, base64url.
    auth: String,
}

/// Where one phone's messages go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Line {
    device: String,
    endpoint: String,
    key: Vec<u8>,
    auth: Vec<u8>,
}

impl Subscription {
    /// The line to `device`, when it goes to a push service the host knows and its keys do.
    pub(super) fn check(self, device: &str) -> Result<Line, String> {
        if self.device != device {
            return Err("This browser was paired again meanwhile.".into());
        }
        if self.endpoint.len() > LONGEST_ENDPOINT {
            return Err("That subscription's address is too long.".into());
        }
        let url = Url::parse(&self.endpoint)
            .map_err(|_| "That subscription has no address the host can read.".to_string())?;
        if !is_service(&url) {
            return Err(format!(
                "The host does not know this browser's push service ({}), so it sends nothing \
                 there.",
                url.host_str().unwrap_or("no name")
            ));
        }
        let odd = |_| "That subscription's keys do not do.".to_string();
        let line = Line {
            device: device.to_string(),
            // As it was checked, so that it is read the same way when it is sent to.
            endpoint: url.to_string(),
            key: decode(&self.p256dh).map_err(odd)?,
            auth: decode(&self.auth).map_err(odd)?,
        };
        // A key that is no point on the curve shows only once it is used.
        seal(b"", &line.key, &line.auth).map_err(|_| odd(""))?;
        Ok(line)
    }
}

/// Whether `url` is of a push service the host sends to.
fn is_service(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && (SERVICES.contains(&host) || host.strip_suffix(EDGE).is_some_and(|at| !at.is_empty()))
}

struct Bytes(usize);

impl KeyType for Bytes {
    fn len(&self) -> usize {
        self.0
    }
}

/// `length` bytes of HKDF-SHA256.
fn derive(salt: &[u8], secret: &[u8], info: &[&[u8]], length: usize) -> Result<Vec<u8>> {
    let mut out = vec![0; length];
    Salt::new(HKDF_SHA256, salt)
        .extract(secret)
        .expand(info, Bytes(length))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| anyhow!("deriving a key failed"))?;
    Ok(out)
}

/// `text` encrypted to a browser's key, as the body of a push message.
fn seal(text: &[u8], key: &[u8], auth: &[u8]) -> Result<Vec<u8>> {
    if auth.len() != 16 {
        bail!("the browser's secret is not 16 bytes");
    }
    let rng = SystemRandom::new();
    let mine = EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(|_| anyhow!("no key"))?;
    let public = mine.compute_public_key().map_err(|_| anyhow!("no key"))?;
    let salt = devices::random_bytes(16)?;
    let theirs = UnparsedPublicKey::new(&ECDH_P256, key);
    agree_ephemeral(mine, &theirs, |shared| {
        seal_with(text, shared, &salt, public.as_ref(), key, auth)
    })
    .map_err(|_| anyhow!("the browser's key is no point on the curve"))?
}

/// The rest of [`seal`], from what the two keys `shared` on.
fn seal_with(
    text: &[u8],
    shared: &[u8],
    salt: &[u8],
    public: &[u8],
    key: &[u8],
    auth: &[u8],
) -> Result<Vec<u8>> {
    let input = derive(auth, shared, &[b"WebPush: info\0", key, public], 32)?;
    let content = derive(salt, &input, &[b"Content-Encoding: aes128gcm\0"], 16)?;
    let nonce = derive(salt, &input, &[b"Content-Encoding: nonce\0"], 12)?;
    let mut record = text.to_vec();
    // The mark of the last record.
    record.push(2);
    let cipher = UnboundKey::new(&AES_128_GCM, &content).map_err(|_| anyhow!("no cipher"))?;
    let nonce = Nonce::try_assume_unique_for_key(&nonce).map_err(|_| anyhow!("no nonce"))?;
    LessSafeKey::new(cipher)
        .seal_in_place_append_tag(nonce, Aad::empty(), &mut record)
        .map_err(|_| anyhow!("the message does not encrypt"))?;
    let mut body = salt.to_vec();
    body.extend(RECORD.to_be_bytes());
    body.push(u8::try_from(public.len())?);
    body.extend(public);
    body.extend(record);
    Ok(body)
}

/// The host's key for the push services, made the first time it is asked for. A subscription is
/// bound to it, so it lives as long as the database.
fn own_key(conn: &Connection) -> Result<EcdsaKeyPair> {
    const KEY: &str = "SELECT value FROM host_meta WHERE key = 'push_key'";
    let rng = SystemRandom::new();
    let read = || conn.query_row(KEY, [], |row| row.get::<_, String>(0)).optional();
    let kept = match read()? {
        Some(kept) => kept,
        None => {
            let made = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                .map_err(|_| anyhow!("making the key for push failed"))?;
            let made = encode(made.as_ref());
            conn.execute("INSERT INTO host_meta (key, value) VALUES ('push_key', ?1)", [&made])?;
            made
        }
    };
    let bytes = decode(&kept).map_err(|why| anyhow!("the key for push: {why}"))?;
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &bytes, &rng)
        .map_err(|_| anyhow!("the key for push in the database is damaged"))
}

/// The `Authorization` with which the host shows the service at `url` who sends.
fn authorization(key: &EcdsaKeyPair, url: &Url, now: Millis) -> Result<String> {
    let claims = json!({
        "aud": url.origin().ascii_serialization(),
        "exp": (now + SIGNED_FOR) / 1000,
        "sub": CONTACT,
    });
    let head = encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let signed = format!("{head}.{}", encode(claims.to_string().as_bytes()));
    let signature = key
        .sign(&SystemRandom::new(), signed.as_bytes())
        .map_err(|_| anyhow!("signing for the push service failed"))?;
    let public = encode(key.public_key().as_ref());
    Ok(format!("vapid t={signed}.{}, k={public}", encode(signature.as_ref())))
}

/// Keeps `line` as the one to its phone. Nothing is kept of a phone that was signed out while it
/// asked.
fn keep(conn: &Connection, line: &Line, now: Millis) -> Result<()> {
    let paired = "SELECT 1 FROM devices WHERE id = ?1 AND revoked_at IS NULL";
    if store::optional_i64(conn, paired, [&line.device])?.is_none() {
        return Ok(());
    }
    let before: Option<String> = conn
        .query_row("SELECT endpoint FROM pushes WHERE device_id = ?1", [&line.device], |row| {
            row.get(0)
        })
        .optional()?;
    conn.execute(
        "INSERT INTO pushes (device_id, endpoint, key, auth, since, heard)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)
         ON CONFLICT (device_id) DO UPDATE SET endpoint = ?2, key = ?3, auth = ?4, gone = 0,
             problem = NULL",
        params![line.device, line.endpoint, line.key, line.auth, now],
    )?;
    if before.is_none() {
        store::log(conn, now, "phone.push_on", json!({ "device": line.device }))?;
    }
    Ok(())
}

/// Stops the notifications of `device`.
pub(super) fn drop_line(conn: &Connection, device: &str, now: Millis) -> Result<()> {
    if conn.execute("DELETE FROM pushes WHERE device_id = ?1", [device])? > 0 {
        store::log(conn, now, "phone.push_off", json!({ "device": device }))?;
    }
    Ok(())
}

/// The lines to the phones that are still paired and that their service still knows; the second is
/// since when each has them.
fn lines(conn: &Connection) -> Result<Vec<(Line, Millis)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT p.device_id, p.endpoint, p.key, p.auth, p.since
         FROM pushes p JOIN devices d ON d.id = p.device_id
         WHERE d.revoked_at IS NULL AND NOT p.gone ORDER BY p.device_id",
    )?;
    let rows = stmt.query_map([], |row| {
        let line = Line {
            device: row.get(0)?,
            endpoint: row.get(1)?,
            key: row.get(2)?,
            auth: row.get(3)?,
        };
        Ok((line, row.get(4)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// How the notifications of one phone are, as the page shows it.
#[derive(Debug, Serialize)]
pub(super) struct Standing {
    /// The host's public key, which the browser subscribes under.
    key: String,
    /// The address the host has for this phone.
    endpoint: Option<String>,
    /// The push service no longer knows that address: the browser has to subscribe again.
    gone: bool,
    /// Why the last message did not go.
    problem: Option<String>,
    /// Whether `reach.order` in `owner.json` names the phone; without it no ask is sent.
    in_reach: bool,
}

/// How the notifications of `device` are.
pub(super) fn standing(conn: &Connection, repo: &Repo, device: &str) -> Result<Standing> {
    let key = encode(own_key(conn)?.public_key().as_ref());
    let sql = "SELECT endpoint, gone, problem FROM pushes WHERE device_id = ?1";
    let kept = conn
        .query_row(sql, [device], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    let (endpoint, gone, problem) = kept.unwrap_or((None, false, None));
    let in_reach = repo.owner.reach.order.iter().any(|name| name == PHONE);
    Ok(Standing { key, endpoint, gone, problem, in_reach })
}

/// What a phone shows. One with the same `tag` takes the place of the one before.
#[derive(Debug, Clone, Serialize)]
struct Message {
    tag: String,
    title: String,
    body: String,
    silent: bool,
    #[serde(skip)]
    urgent: bool,
}

/// What became of a message to one phone.
#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Taken,
    /// The service does not know the phone any more.
    Gone,
    /// The service answered, and did not take it.
    Refused(String),
    /// No answer came.
    Lost(String),
}

impl Sent {
    fn problem(&self) -> Option<&str> {
        match self {
            Sent::Taken => None,
            Sent::Gone => Some("the push service no longer knows this phone"),
            Sent::Refused(why) | Sent::Lost(why) => Some(why),
        }
    }
}

/// The phones, as a channel of the owner's reach.
#[derive(Clone)]
pub struct Push {
    state: AppState,
    client: reqwest::Client,
    /// [`is_service`]; the tests have a service of their own.
    sends_to: fn(&Url) -> bool,
}

impl Push {
    /// The phones of the host `state` is of.
    pub fn new(state: AppState) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(PATIENCE)
            // A known service could send the host on to an address that is not.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Push { state, client, sends_to: is_service })
    }

    /// Keeps `line`, and from then on sends there.
    pub(super) async fn keep(&self, line: Line) -> Result<()> {
        let now = self.state.now();
        self.state.db.write(move |tx| keep(tx, &line, now)).await
    }

    /// Sends this phone a notification that says it works; the error says why it did not go.
    pub(super) async fn test(&self, device: &str) -> Result<Result<(), String>> {
        let all = self.state.db.read(lines).await?;
        let Some((line, _)) = all.into_iter().find(|(line, _)| line.device == device) else {
            return Ok(Err("This phone has no notifications on.".into()));
        };
        let message = Message {
            tag: "test".into(),
            title: "Notifications work".into(),
            body: format!("{} can reach this phone.", cut(&self.state.repo().host.name, NAME)),
            silent: false,
            urgent: true,
        };
        let sent = self.send(&line, &message).await?;
        Ok(sent.problem().map_or(Ok(()), |why| Err(format!("It did not go: {why}."))))
    }

    /// Tells each phone of the devices that were paired after it, whatever the reach and the hour:
    /// someone who paired one at night without the owner is what it is for. A phone hears of one
    /// until its service takes it, and holds up no other phone.
    async fn paired(&self) -> Result<()> {
        let all = self.state.db.read(lines).await?;
        let each = all.into_iter().map(|(line, _)| self.paired_on(line));
        join_all(each).await.into_iter().collect()
    }

    async fn paired_on(&self, line: Line) -> Result<()> {
        let next = |line: &Line| {
            let line = line.clone();
            self.state.db.read(move |conn| newcomer(conn, &line))
        };
        // Looked up again for each: the phone can be signed out meanwhile.
        while let Some(new) = next(&line).await? {
            let message = Message {
                tag: new.id,
                title: "A device was paired".into(),
                body: format!(
                    "“{}” can now use {}. Not you? Sign it out in CodeScope.",
                    cut(&new.name, NAME),
                    cut(&self.state.repo().host.name, NAME)
                ),
                silent: false,
                urgent: true,
            };
            if let Some(why) = self.send(&line, &message).await?.problem() {
                bail!("{} was not told of a new device: {why}", line.device);
            }
            let (device, at) = (line.device.clone(), new.paired_at);
            let heard = self.state.db.write(move |tx| {
                // Never back: the phone can have turned them off and on meanwhile.
                let sql = "UPDATE pushes SET heard = max(heard, ?2) WHERE device_id = ?1";
                Ok(tx.execute(sql, params![device, at])?)
            });
            heard.await?;
        }
        Ok(())
    }

    async fn post(&self, line: &Line, message: &Message) -> Result<Sent> {
        let url = Url::parse(&line.endpoint)?;
        if !(self.sends_to)(&url) {
            return Ok(Sent::Refused("its address is of no push service the host knows".into()));
        }
        let body = seal(&serde_json::to_vec(message)?, &line.key, &line.auth)?;
        let key = self.state.db.write(|tx| own_key(tx)).await?;
        let request = self
            .client
            .post(url.clone())
            .header("authorization", authorization(&key, &url, self.state.now())?)
            .header("content-type", "application/octet-stream")
            .header("content-encoding", "aes128gcm")
            .header("ttl", KEPT_FOR)
            .header("urgency", if message.urgent { "high" } else { "normal" })
            // One the phone did not get yet is replaced at the service.
            .header("topic", &message.tag)
            .body(body);
        let service = url.host_str().unwrap_or_default();
        Ok(match request.send().await {
            Ok(answer) if answer.status().is_success() => Sent::Taken,
            Ok(answer) => match answer.status() {
                StatusCode::NOT_FOUND | StatusCode::GONE => Sent::Gone,
                status => Sent::Refused(format!("{service} answered {}", status.as_u16())),
            },
            // The error itself would name the phone's address, which is a secret of sorts.
            Err(error) if error.is_timeout() => Sent::Lost(format!("{service} did not answer")),
            Err(_) => Sent::Lost(format!("{service} cannot be reached")),
        })
    }

    /// Sends `message` on `line`, and keeps how that went.
    async fn send(&self, line: &Line, message: &Message) -> Result<Sent> {
        let sent = self.post(line, message).await?;
        let (line, now) = (line.clone(), self.state.now());
        let (gone, problem) = (sent == Sent::Gone, sent.problem().map(str::to_string));
        let kept = self.state.db.write(move |tx| {
            // Not on a subscription that took this one's place meanwhile.
            let changed = tx.execute(
                "UPDATE pushes SET gone = ?3, problem = ?4
                 WHERE device_id = ?1 AND endpoint = ?2 AND problem IS NOT ?4",
                params![line.device, line.endpoint, gone, problem],
            )?;
            if let Some(why) = problem.filter(|_| changed > 0) {
                let data = json!({ "device": line.device, "why": why });
                store::log(tx, now, "phone.push_failed", data)?;
            }
            Ok(())
        });
        kept.await?;
        Ok(sent)
    }
}

/// A bot's name, or the host itself.
fn name_of(repo: &Repo, asker: &str) -> String {
    match repo.bots.get(asker) {
        Some(bot) => bot.config.name.clone(),
        None if asker == "host" => "The host".into(),
        None => asker.into(),
    }
}

/// `text` on one line of at most `most` characters, without those that hide or turn the rest.
fn cut(text: &str, most: usize) -> String {
    let shown: String = text.chars().filter(|c| c.is_whitespace() || !hides(*c)).collect();
    let line = shown.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line,
    }
}

impl Channel for Push {
    fn name(&self) -> &'static str {
        PHONE
    }

    async fn ready(&self) -> Result<bool> {
        Ok(!self.state.db.read(lines).await?.is_empty())
    }

    /// Told once one phone's service took it. The other phones' trouble is on their own line, as
    /// telling again would ring the first twice.
    async fn tell(&self, notice: &Notice) -> Result<()> {
        let repo = self.state.repo();
        let message = Message {
            tag: ask_ref(notice.ask),
            title: format!("{} needs you", cut(&name_of(&repo, &notice.asker), NAME)),
            body: match repo.owner.reach.preview {
                true => cut(&notice.question, PREVIEW),
                false => "Open CodeScope to read it.".into(),
            },
            silent: false,
            urgent: notice.priority == Priority::Urgent,
        };
        // To all at once: a slow service would make the next phone ring for what is settled.
        let all = self.state.db.read(lines).await?;
        let (mut taken, mut why) = (false, None);
        for sent in join_all(all.iter().map(|(line, _)| self.send(line, &message))).await {
            let sent = sent?;
            taken |= sent == Sent::Taken;
            why = why.or(sent.problem().map(str::to_string));
        }
        if !taken {
            bail!("no phone was told of {}: {}", message.tag, why.as_deref().unwrap_or("none"));
        }
        Ok(())
    }

    /// Takes the notification back on the phones that could have it, but not on the one that gave
    /// the answer: that page did it itself. A service that says no has the last word; one that
    /// cannot be reached is asked again.
    async fn over(&self, ask: i64) -> Result<()> {
        let (told_at, via, all) = self
            .state
            .db
            .read(move |conn| Ok((told_at(conn, ask)?, answered_via(conn, ask)?, lines(conn)?)))
            .await?;
        let message = Message {
            tag: ask_ref(ask),
            title: "Settled".into(),
            body: "This needs you no more.".into(),
            silent: true,
            urgent: false,
        };
        let has_it = |(line, since): &&(Line, Millis)| {
            *since <= told_at && via.as_deref() != Some(&format!("phone:{}", line.device))
        };
        let each = all.iter().filter(has_it).map(|(line, _)| self.send(line, &message));
        let (mut answered, mut lost) = (false, None);
        for sent in join_all(each).await {
            match sent? {
                Sent::Lost(why) => lost = Some(why),
                _ => answered = true,
            }
        }
        match lost {
            Some(why) if !answered => bail!("no phone was told {} is over: {why}", message.tag),
            _ => Ok(()),
        }
    }
}

/// A device that a phone has not heard of.
struct Newcomer {
    id: String,
    name: String,
    paired_at: Millis,
}

/// The first device paired since the phone on `line` last heard of one; none once that line is no
/// more.
fn newcomer(conn: &Connection, line: &Line) -> Result<Option<Newcomer>> {
    let sql = "SELECT d.id, d.name, d.paired_at FROM devices d
               JOIN pushes p ON p.device_id = ?1 AND p.endpoint = ?2
               WHERE d.id <> ?1 AND d.paired_at > p.heard ORDER BY d.paired_at LIMIT 1";
    let read = |row: &rusqlite::Row| {
        Ok(Newcomer { id: row.get(0)?, name: row.get(1)?, paired_at: row.get(2)? })
    };
    Ok(conn.query_row(sql, [&line.device, &line.endpoint], read).optional()?)
}

/// When the phones were told of `ask`.
fn told_at(conn: &Connection, ask: i64) -> Result<Millis> {
    let sql = "SELECT told_at FROM notices WHERE ask_id = ?1 AND channel = ?2";
    Ok(conn.query_row(sql, params![ask, PHONE], |row| row.get(0)).optional()?.unwrap_or(0))
}

/// The device that answered `ask`, as `kind:id`; none when it closed another way.
fn answered_via(conn: &Connection, ask: i64) -> Result<Option<String>> {
    let sql = "SELECT json_extract(t.data, '$.via') FROM timeline t
               JOIN asks a ON a.case_id = t.case_id
               WHERE a.id = ?1 AND t.kind = 'answer' AND json_extract(t.data, '$.ask') = ?2";
    let via = conn.query_row(sql, params![ask, ask_ref(ask)], |row| row.get(0)).optional()?;
    Ok(via.flatten())
}

/// Tells the phones what is due, until the host stops. The one loop of this channel.
pub async fn serve(push: Push) {
    let mut stopping = push.state.stopping();
    let mut wait = TICK;
    loop {
        tokio::select! {
            _ = stopping.wait_for(|stop| *stop) => return,
            () = tokio::time::sleep(wait) => {}
        }
        // A send is not cut off half way: whether it went would stay unknown.
        let devices = push.paired().await;
        let asks = reach::round(&push.state, &[PHONE], &push).await;
        match devices.and(asks) {
            Ok(()) => wait = TICK,
            Err(error) => {
                if wait == TICK {
                    eprintln!("codescope-bots: notifications: {error:#}");
                }
                wait = (wait * 2).min(SLOWEST);
            }
        }
    }
}

#[cfg(test)]
#[path = "push/tests.rs"]
mod tests;
