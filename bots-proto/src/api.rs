//! The host API's requests and answers. See `docs/bots/host-api.md` §2 to §5.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AskOption, AskStatus, CaseKind, CaseStatus, Priority};

/// What a paired device may do; each adds to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// See bots, cases, asks, wakes and the log.
    Read,
    /// Write on cases, start conversations, answer asks without a proposal, pause bots.
    Chat,
    /// Approve proposals and change bots and memory.
    Approve,
}

impl Scope {
    /// The name used in JSON, on `ctl pair --scopes` and in the host's database.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Chat => "chat",
            Scope::Approve => "approve",
        }
    }

    /// Reads the name `as_str` writes.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "read" => Some(Scope::Read),
            "chat" => Some(Scope::Chat),
            "approve" => Some(Scope::Approve),
            _ => None,
        }
    }
}

/// `POST /v1/pair`: a device redeems the code `ctl pair` printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRequest {
    /// The code as typed; case, spaces and dashes do not matter.
    pub code: String,
    /// The device's own name; the host keeps the one given to `ctl pair` when there was one.
    #[serde(default)]
    pub device: String,
    /// `windows`, `macos`, `linux`, `ios`, `android`.
    #[serde(default)]
    pub platform: String,
    /// The app's version, for the device list.
    #[serde(default)]
    pub app_version: String,
}

/// The answer to a pairing: the token is shown this once and the host keeps only its hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paired {
    /// Stays the same for the host's database; tells a client it paired with this host before.
    pub host_id: String,
    /// `name` from `host.json`.
    pub host_name: String,
    /// `d_…`; what `ctl devices revoke` takes.
    pub device_id: String,
    /// Sent as `Authorization: Bearer csb_…`.
    pub token: String,
    /// What the device may do.
    pub scopes: Vec<Scope>,
}

/// `POST /v1/phones/code`: a link that pairs a phone, once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhoneCodeRequest {
    /// What the phone is called; the phone's own name for itself when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The asking device's PIN: a phone approves `irreversible` actions with its passkey.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

/// The link, which is as good as the code in it: for a QR code, and for no log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneCode {
    /// `https://bots.example.ts.net:8443/#pair=7KQ-4HX-29P`.
    pub link: String,
    /// RFC 3339, UTC.
    pub expires_at: String,
}

/// `GET /v1/phones`: the phones that are signed in, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneList {
    /// The phones.
    pub phones: Vec<PhoneView>,
}

/// One paired phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneView {
    /// `d_…`; what `/v1/phones/{id}/sign-out` takes.
    pub id: String,
    /// The name it was paired under.
    pub name: String,
    /// What it said it runs on; empty when it said nothing.
    pub platform: String,
    /// RFC 3339, UTC.
    pub paired_at: String,
    /// When it last asked the host something, to the minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
}

/// `GET /v1/host`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    /// `name` from `host.json`.
    pub name: String,
    /// The host binary's version.
    pub version: String,
    /// [`crate::API_VERSION`] of the host.
    pub api_version: u32,
    /// What this host offers; a client hides the rest instead of failing on it.
    pub features: Vec<String>,
    /// The backends `host.json` lists.
    pub backends: Vec<String>,
}

/// A bot in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotView {
    /// The folder name.
    pub id: String,
    /// The display name from `bot.json`.
    pub name: String,
    /// One line from `bot.json`.
    pub purpose: String,
    /// Whether its wakes are paused; running wakes still finish.
    pub paused: bool,
    /// Whether a wake of it runs now.
    #[serde(default)]
    pub working: bool,
    /// Whether it has no soul yet: its interview is not finished.
    #[serde(default)]
    pub new: bool,
    /// Whether it takes what the owner sends to no other bot: `default_bot` of `owner.json`.
    #[serde(default)]
    pub by_default: bool,
    /// Cases that are open or need you.
    pub open_cases: u32,
    /// Of those, the cases with an open ask.
    pub needs_you: u32,
}

/// `GET /v1/bots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotList {
    /// In id order.
    pub bots: Vec<BotView>,
}

/// `POST /v1/bots`: make a bot, which then speaks first in a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewBot {
    /// Its name, one line of at most 40 characters.
    pub name: String,
    /// What the owner wants of it, if they said; their first message in the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The client's own ID for the request; sending it again with the same one makes no second
    /// bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Whether it takes what the owner sends to no other bot. Only for a host with the feature
    /// `default-bot`, whose `owner.json` names none yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_default: bool,
}

/// A bot that was made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotMade {
    /// Its id.
    pub bot: String,
    /// Its first chat.
    pub case: String,
}

/// `GET /v1/connectors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorList {
    /// In name order.
    pub connectors: Vec<ConnectorView>,
}

/// One connector of `connectors.json`, and what the host knows of its health since it started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorView {
    /// Its name, the prefix of its subjects.
    pub name: String,
    /// Its `type` in `connectors.json`: `kuma`, `webhook` or `repo-push`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Whether the host knows of no problem with it.
    pub ok: bool,
    /// Each problem by the part it is on, `hook` or `reconcile`.
    #[serde(default)]
    pub problems: std::collections::BTreeMap<String, String>,
    /// When its last event arrived; none before the first.
    #[serde(default)]
    pub last_event_at: Option<String>,
    /// When its last reconcile finished; none for a connector that does not reconcile.
    #[serde(default)]
    pub reconciled_at: Option<String>,
}

/// `GET /v1/usage`: the usage governor's view of the plan the bots share.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Usage {
    /// The 5-hour session window, as last read.
    #[serde(default)]
    pub five_hour: Option<UsageWindow>,
    /// The 7-day window, as last read.
    #[serde(default)]
    pub seven_day: Option<UsageWindow>,
    /// When the plan was last read; none before the first reading.
    #[serde(default)]
    pub read_at: Option<String>,
    /// Whether that reading is recent enough to go by.
    #[serde(default)]
    pub fresh: bool,
    /// Why the last read failed, if it did.
    #[serde(default)]
    pub unread: Option<String>,
    /// Until when the plan is used up: every wake on it waits.
    #[serde(default)]
    pub limit_until: Option<String>,
    /// Since when the subscription is signed out: every wake on it waits.
    #[serde(default)]
    pub signed_out: Option<String>,
    /// Whether `host.json` lets background work run without a reading of the plan.
    #[serde(default)]
    pub background_without_reading: bool,
    /// Until when a wake's warning that the plan is near a limit holds such background work.
    #[serde(default)]
    pub warned_until: Option<String>,
    /// Each bot's estimated share of the windows, in name order.
    #[serde(default)]
    pub bots: Vec<UsageShare>,
    /// The queued wakes the governor holds back, oldest first.
    #[serde(default)]
    pub held: Vec<HeldWake>,
}

/// One plan window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// How much is used, `0` to `100`, more when over.
    pub percent: f64,
    /// When it resets, if the plan said.
    #[serde(default)]
    pub resets_at: Option<String>,
}

/// A bot's estimated share: what the windows rose by over its wakes since each window began.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageShare {
    /// The bot's id.
    pub bot: String,
    /// Points of the 5-hour window.
    pub five_hour: f64,
    /// Points of the 7-day window.
    pub seven_day: f64,
}

/// A queued wake the usage governor holds back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldWake {
    /// `w_<id>`.
    pub wake: String,
    /// `c_<id>`.
    pub case: String,
    /// The bot's id.
    pub bot: String,
    /// Its priority.
    pub priority: crate::Priority,
    /// `no_reading`, `ceiling`, `plan_limit`, `signed_out` or `warned`.
    pub why: String,
}

/// `GET /v1/schedules`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScheduleList {
    /// Every watch with a schedule, by bot, then in file order.
    pub schedules: Vec<ScheduleView>,
}

/// One watch with a schedule, and where the host is with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleView {
    /// The bot's id.
    pub bot: String,
    /// The watch's id.
    pub watch: String,
    /// Its five-field cron.
    pub cron: String,
    /// The IANA time zone the cron is read in.
    pub tz: String,
    /// Whether the watch is paused in the bots repo.
    pub paused: bool,
    /// Its precheck's kind, `http`, `tcp` or `command`; none without one.
    pub precheck: Option<String>,
    /// When it comes due next, RFC 3339; none while paused or when it never does.
    pub next_due: Option<String>,
    /// The latest occurrence the host settled, RFC 3339.
    pub last_due: Option<String>,
    /// How: `woke`, `skipped` (its precheck found nothing wrong) or `missed` (past its grace).
    pub last_outcome: Option<String>,
}

/// `GET /v1/bots/{bot}`: one bot as the host loaded it, defaults filled in, and its last wakes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BotDetail {
    /// The same as in the list.
    #[serde(flatten)]
    pub bot: BotView,
    /// `bot.json`, with the defaults the host applied.
    pub config: Value,
    /// `watches.json`, in file order; an empty list when the bot has none.
    pub watches: Value,
    /// The last 20 wakes, newest first.
    pub wakes: Vec<WakeView>,
}

/// A case, without its timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseView {
    /// `c_41`.
    pub id: String,
    /// The bot that holds it, or `host`.
    pub bot: String,
    /// What evidence closes it.
    pub kind: CaseKind,
    /// One line.
    pub title: String,
    /// Open, needs you, or resolved.
    pub status: CaseStatus,
    /// The highest priority of what came in on it.
    pub priority: Priority,
    /// Whether outside text ever reached it.
    pub tainted: bool,
    /// Whether it is work the host gave the bot by itself, such as a memory tidy-up or a
    /// connection to work out, and so no conversation, whatever its kind says.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// The subjects it holds now.
    pub subjects: Vec<String>,
    /// The bot's summary; empty until a wake writes one.
    pub summary: String,
    /// The older case of the same subject this one follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<String>,
    /// RFC 3339, UTC.
    pub opened_at: String,
    /// RFC 3339, UTC; the last change of any kind.
    pub updated_at: String,
    /// RFC 3339, UTC; absent while open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    /// The agent sessions its wakes resume, one per bot and backend that worked on it.
    #[serde(default)]
    pub sessions: Vec<CaseSession>,
    /// The open asks on it, oldest first.
    pub open_asks: Vec<String>,
}

/// One agent session on a case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseSession {
    /// The bot whose wakes resume it.
    pub bot: String,
    /// The agent backend, `claude` for Claude Code.
    pub backend: String,
    /// The backend's own session id.
    pub id: String,
}

/// `GET /v1/cases/{case}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaseDetail {
    /// The case.
    #[serde(flatten)]
    pub case: CaseView,
    /// What happened on it, oldest first: the newest `limit` entries before `before`.
    pub timeline: Vec<TimelineEntry>,
    /// Pass as `before` for the entries before these; absent when there are none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<i64>,
}

/// `GET /v1/cases`: newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CasePage {
    /// At most `limit` cases.
    pub cases: Vec<CaseView>,
    /// Pass as `before` for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// One entry of a case's timeline. An `event` entry also carries the event's `body`, `actor`
/// and `occurred_at`: an owner's message is an event from their channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineEntry {
    /// Increases along the timeline.
    pub id: i64,
    /// RFC 3339, UTC.
    pub at: String,
    /// `event`, `message`, `ask`, `answer`, `status`, `device`, …
    pub kind: String,
    /// The entry; its shape follows `kind`.
    pub data: Value,
}

/// An ask, open or closed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskView {
    /// `a_77`.
    pub id: String,
    /// The case it is on.
    pub case: String,
    /// The bot that asked, or `host`.
    pub asker: String,
    /// The question.
    pub question: String,
    /// Lettered options.
    pub options: Vec<AskOption>,
    /// Where it stands.
    pub status: AskStatus,
    /// `{"option": "A"}` or `{"text": …}`; absent while open or after a withdrawal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
    /// RFC 3339, UTC.
    pub opened_at: String,
    /// RFC 3339, UTC; when `on_expiry` counts as the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// The option that counts after `expires_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_expiry: Option<String>,
    /// The action on one of its options: `option`, `action`, `effect`, `input`, `host`, `argv`,
    /// `commits`, `valid_until`, a list's `items` in place of `input` and `argv`, then `id`, `hash`
    /// and `status` (`open`, `approved`, `expired`, `closed`). See `docs/bots/host-api.md` §5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Value>,
}

/// `GET /v1/asks`: newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AskList {
    /// At most `limit` asks.
    pub asks: Vec<AskView>,
    /// Pass as `before` for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// A wake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeView {
    /// `w_9`.
    pub id: String,
    /// The case it works on.
    pub case: String,
    /// The bot it wakes.
    pub bot: String,
    /// How soon it should run.
    pub priority: Priority,
    /// `queued`, `running`, `finished`, `failed` or `dropped`; a client shows others as they are.
    pub status: String,
    /// How often it started.
    pub attempts: u32,
    /// How often it failed since the last *wake it again*.
    pub failures: u32,
    /// RFC 3339, UTC.
    pub queued_at: String,
    /// RFC 3339, UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// RFC 3339, UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// `done`, or what ended it in the host's words: `failed: …`, `overran its budget`, …
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The events it carries, or carried.
    pub events: Vec<i64>,
}

/// One change, as the stream sends it and the log pages hold it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    /// The position in the host's log; pass the last one applied as `after`.
    pub seq: i64,
    /// RFC 3339, UTC.
    pub at: String,
    /// `case.opened`, `wake.queued`, `resync`, … A client skips types it does not know.
    #[serde(rename = "type")]
    pub kind: String,
    /// The change's detail; its shape follows `type`.
    pub data: Value,
}

/// `GET /v1/log`: oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogPage {
    /// At most `limit` changes.
    pub entries: Vec<Change>,
    /// Pass as `after` for the next page; absent on the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<i64>,
}

/// The most characters a message, or a written answer, may hold once trimmed.
pub const MESSAGE_MAX: usize = 20_000;

/// `POST /v1/cases`: start a conversation with a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewChat {
    /// The bot's id.
    pub bot: String,
    /// The first message.
    pub text: String,
    /// The client's own ID for the message; sending it again with the same one changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// `POST /v1/cases/{case}/messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMessage {
    /// The message.
    pub text: String,
    /// The client's own ID for the message; sending it again with the same one changes nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// What a message did: the case that took it, which may be a new one when the old was resolved
/// long ago, and the wake it queued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posted {
    /// The case.
    pub case: String,
    /// Absent when the message landed on the host case, or came again with the same
    /// `client_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
}

/// `POST /v1/asks/{ask}/revise`: the owner's edit of the proposal on an ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviseRequest {
    /// The proposal's input as the owner edited it.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub input: serde_json::Value,
    /// For a `mail.send`: the text of the draft it sends, as the owner edited it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// `POST /v1/asks/{ask}/answer`: exactly one of the two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnswerRequest {
    /// One of the ask's option keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    /// Free text instead of an option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// For an option that carries a proposal: the hash shown, so an approval is only ever of
    /// what was shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// For an option on which a bot proposes itself: the `key` of each right the owner ticked, so
    /// an empty list gives none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rights: Option<Vec<String>>,
    /// For an option that carries a list: the number of each item the owner left ticked, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<usize>>,
    /// For an `irreversible` proposal: the PIN set when the device was paired.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
    /// For a form that connects a service: the key the owner typed. Without one, the host tries
    /// the key it was given for the form before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<Typed>,
}

/// A secret the owner typed; printed for debugging, it hides itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Typed(pub String);

impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(typed)")
    }
}

/// The close code that ends the stream of a device the host signed out.
pub const STREAM_SIGNED_OUT: u16 = 4401;

/// The symbols of a pairing code: Crockford's base32, without `I`, `L`, `O` and `U`.
pub const PAIRING_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// How many symbols a pairing code has.
pub const PAIRING_CODE_LENGTH: usize = 9;

/// A pairing code as typed, as its symbols: case, spaces and dashes do not matter, and `O`, `I`
/// and `L` read as `0`, `1`, `1`. `None` for text that can't be a code.
pub fn pairing_code(typed: &str) -> Option<String> {
    let symbols: String = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            other => other,
        })
        .collect();
    let known = symbols.bytes().all(|b| PAIRING_ALPHABET.contains(&b));
    (known && symbols.len() == PAIRING_CODE_LENGTH).then_some(symbols)
}

/// Every error the API answers with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// The error.
    pub error: ErrorBody,
}

/// What went wrong.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Stable: `unauthorized`, `revoked`, `scope`, `not_found`, `bad_request`, `conflict`, …
    pub code: String,
    /// One sentence for the owner.
    pub message: String,
}

/// `GET /v1/bots/{bot}/memory`: a bot's memory files at the bots repo's `HEAD`, and the changes
/// held for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryView {
    /// `MEMORY.md` first, then the topics of `memory/` in name order.
    pub files: Vec<MemoryFile>,
    /// The changes waiting for the owner, oldest first.
    pub pending: Vec<PendingChange>,
}

/// One memory file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFile {
    /// `MEMORY.md` or `memory/<topic>.md`, in the bot's folder.
    pub file: String,
    /// Its facts, in file order.
    pub facts: Vec<MemoryFact>,
    /// How many lines it has, of the most it may hold.
    pub lines: usize,
}

/// One fact of a memory file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryFact {
    /// What it says.
    pub text: String,
    /// The day it was remembered, `2026-12-11`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// `owner`, or the case that taught it, `c_41`; absent on a bare line the owner wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A change of memory a wake on a tainted case left for the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingChange {
    /// `m_3`.
    pub id: String,
    /// `remember` or `forget`.
    pub change: String,
    /// The file it goes to.
    pub file: String,
    /// The fact.
    pub fact: String,
    /// The case that taught it.
    pub case: String,
    /// The wake that made it.
    pub wake: String,
    /// RFC 3339, UTC.
    pub at: String,
}

/// `GET /v1/bots/{bot}/memory/history`: the commits that changed a bot's memory, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHistory {
    /// At most 50.
    pub commits: Vec<MemoryCommit>,
}

/// One commit of a bot's memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryCommit {
    /// Its full id.
    pub commit: String,
    /// RFC 3339, UTC.
    pub at: String,
    /// Its author: the bot's name, `Owner`, or whoever committed it to the bots repo.
    pub author: String,
    /// Its message's first line.
    pub subject: String,
    /// The case that taught it, for a bot's commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
    /// The wake that made it, for a bot's commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<String>,
    /// The device that accepted or reverted it, `codescope:d_1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The commit it reverts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverts: Option<String>,
    /// The commit that reverted it, among those listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_by: Option<String>,
    /// Whether `/memory/revert` takes it: it has one parent and changes this bot's memory alone.
    #[serde(default)]
    pub revertible: bool,
    /// Its lines added (`+`) and removed (`-`), in its memory files.
    pub diff: Vec<String>,
}

/// `POST /v1/bots/{bot}/memory/revert`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevertRequest {
    /// The commit to revert, as the history lists it.
    pub commit: String,
}

/// `POST /v1/bots/{bot}/memory/accept` and `/reject`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingRequest {
    /// The changes, `m_3`.
    pub pending: Vec<String>,
}

/// What became of each change an accept or reject named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingResults {
    /// In the order asked.
    pub results: Vec<PendingResult>,
}

/// What became of one change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingResult {
    /// `m_3`.
    pub id: String,
    /// `committed`, `unchanged`, `rejected`, `refused` (it stays pending, with `why`) or
    /// `gone` (no change of this bot waits under that id).
    pub outcome: String,
    /// The commit, for `committed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Why, for `refused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_round_trip_and_order() {
        for s in [Scope::Read, Scope::Chat, Scope::Approve] {
            assert_eq!(Scope::parse(s.as_str()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
        assert!(Scope::Read < Scope::Chat && Scope::Chat < Scope::Approve);
    }

    #[test]
    fn a_change_names_its_type() {
        let change = Change {
            seq: 3,
            at: "2026-12-09T03:12:41Z".into(),
            kind: "case.opened".into(),
            data: serde_json::json!({}),
        };
        let json = serde_json::to_value(&change).unwrap();
        assert_eq!(json["type"], "case.opened");
        assert_eq!(serde_json::from_value::<Change>(json).unwrap(), change);
    }

    #[test]
    fn requests_refuse_fields_they_do_not_know() {
        let error = serde_json::from_str::<NewMessage>(r#"{"text":"hi","txet":"x"}"#).unwrap_err();
        assert!(error.to_string().contains("txet"), "{error}");
    }

    #[test]
    fn a_pairing_code_reads_without_case_spaces_or_dashes_and_nothing_else_is_one() {
        assert_eq!(pairing_code("7kq-4hx-29p").as_deref(), Some("7KQ4HX29P"));
        assert_eq!(pairing_code(" 7KQ 4HX 29P ").as_deref(), Some("7KQ4HX29P"));
        assert_eq!(pairing_code("OIL-000-000").as_deref(), Some("011000000"));
        for wrong in [
            "",
            "7KQ-4HX-29",
            "7KQ-4HX-29PP",
            "7KQ-4HX-29U",
            "Pairing code: 7KQ-4HX-29P   (valid 10 minutes, once)",
        ] {
            assert_eq!(pairing_code(wrong), None, "{wrong}");
        }
        let all_one = |b: &u8| char::from(*b).to_string().repeat(PAIRING_CODE_LENGTH);
        assert!(PAIRING_ALPHABET.iter().all(|b| pairing_code(&all_one(b)).is_some()));
    }
}
