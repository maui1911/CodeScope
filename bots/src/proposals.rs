//! Proposals: an action with its resolved input, the argv its runner will execute and the commits
//! the run depends on, put on one option of an ask, and approved only by an answer that names the
//! hash of exactly those bytes. See `docs/bots/README.md` §5.4 and `docs/bots/security.md` R4.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::actions::{Action, Effect, Resolved};
use crate::store;
use crate::time::{MINUTE, Millis, rfc3339};

/// How long a proposal may be approved after it was made.
pub fn validity(effect: Effect) -> Millis {
    match effect {
        Effect::Irreversible => 10 * MINUTE,
        _ => 60 * MINUTE,
    }
}

/// A proposal as made, before it is put on an ask.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    /// What the ask shows and the approval covers: everything but the hash.
    pub body: Value,
    /// `sha256:` and the hex digest of `body` as compact JSON, its keys sorted.
    pub hash: String,
    /// How far the action reaches.
    pub effect: Effect,
    /// When it can no longer be approved.
    pub valid_until: Millis,
}

/// Makes the proposal for `option` of an ask: `resolved` of `action`, run from the bots repo at
/// `bots_commit`.
pub fn draft(
    action: &Action,
    resolved: &Resolved,
    option: &str,
    bots_commit: Option<&str>,
    now: Millis,
) -> Draft {
    let valid_until = now + validity(action.effect);
    let mut body = json!({
        "option": option,
        "action": action.id,
        "effect": action.effect,
        "input": resolved.input,
        "argv": resolved.argv,
        "commits": { "bots": bots_commit },
        "valid_until": rfc3339(valid_until),
    });
    if let Some(host) = &resolved.host {
        body["host"] = json!(host);
    }
    if let Some(request) = &resolved.request {
        body["request"] = json!(request);
    }
    Draft {
        hash: hash(&body),
        body,
        effect: action.effect,
        valid_until,
    }
}

/// The most items of a list: its owner has to read them all.
pub const ITEMS_MAX: usize = 20;

/// The most bytes of all the requests of a list together: it goes to CodeScope whole, with every
/// other open ask.
pub const LIST_MAX: usize = 128 * 1024;

/// Makes the proposal for `option` of an ask to carry out `action` for each of `items`, of which
/// the owner approves those they leave ticked.
pub fn draft_list(
    action: &Action,
    items: &[Resolved],
    option: &str,
    bots_commit: Option<&str>,
    now: Millis,
) -> Draft {
    let valid_until = now + validity(action.effect);
    let items: Vec<Value> =
        items.iter().map(|it| json!({ "input": it.input, "request": it.request })).collect();
    let body = json!({
        "option": option,
        "action": action.id,
        "effect": action.effect,
        "items": items,
        "commits": { "bots": bots_commit },
        "valid_until": rfc3339(valid_until),
    });
    Draft { hash: hash(&body), body, effect: action.effect, valid_until }
}

/// How many items the list in `body` has; `None` for a proposal of one thing.
pub fn items_in(body: &Value) -> Option<usize> {
    body["items"].as_array().map(Vec::len)
}

/// What each of the `ticked` items of the list in `body` runs, as if it was proposed by itself.
/// An item goes by its number, from 1.
pub fn runs_of(body: &Value, ticked: &[usize]) -> Vec<Value> {
    let items = body["items"].as_array().map(Vec::as_slice).unwrap_or_default();
    let run = |number: &usize| {
        let item = items.get(number.checked_sub(1)?)?;
        Some(json!({
            "action": body["action"],
            "effect": body["effect"],
            "input": item["input"],
            "request": item["request"],
            "argv": [],
            "commits": body["commits"],
            "list": { "item": number, "of": items.len() },
        }))
    };
    ticked.iter().filter_map(run).collect()
}

/// The hash of a proposal's body: of its [`canonical`] text, so the same body always gives the
/// same hash.
pub fn hash(body: &Value) -> String {
    digest(&canonical(body))
}

/// `value` as compact JSON with the keys of every object sorted. `serde_json` sorts them only
/// while nothing in the build turns on its `preserve_order`, which `gpui` does in a workspace
/// build; then they keep the order they were put in.
pub fn canonical(value: &Value) -> String {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                Value::Object(entries.into_iter().map(|(k, v)| (k.clone(), sorted(v))).collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    sorted(value).to_string()
}

/// `sha256:` and the hex digest of `text`.
pub fn digest(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Opens proposal `id` once its check run is done: the commit of its repository the run pinned,
/// and what the check showed, go into its body, and its hash and its time to be approved are
/// counted from now. A proposal whose ask closed meanwhile stays closed.
pub fn checked(
    conn: &Connection,
    id: i64,
    pinned: &str,
    check: Option<Value>,
    now: Millis,
) -> Result<()> {
    let (body, effect): (String, String) = conn.query_row(
        "SELECT body, effect FROM proposals WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut body: Value = serde_json::from_str(&body)?;
    let effect: Effect = serde_json::from_value(json!(effect))?;
    let name = body["repo"]["name"].as_str().unwrap_or("repo").to_string();
    body["commits"][name] = json!(pinned);
    if let Some(check) = check {
        body["check"] = check;
    }
    let valid_until = now + validity(effect);
    body["valid_until"] = json!(rfc3339(valid_until));
    let hash = hash(&body);
    let opened = conn.execute(
        "UPDATE proposals SET body = ?2, hash = ?3, valid_until = ?4, status = 'open'
         WHERE id = ?1 AND status = 'checking'",
        params![id, body.to_string(), hash, valid_until],
    )?;
    if opened == 1 {
        store::log(
            conn,
            now,
            "proposal.checked",
            json!({ "proposal": proposal_ref(id), "hash": hash, "pinned": pinned }),
        )?;
    }
    Ok(())
}

/// Marks proposal `id` as one that cannot be approved: its check run failed or did not run.
pub fn check_failed(conn: &Connection, id: i64, now: Millis) -> Result<bool> {
    let failed = conn.execute(
        "UPDATE proposals SET status = 'check_failed' WHERE id = ?1 AND status = 'checking'",
        [id],
    )?;
    if failed == 1 {
        store::log(conn, now, "proposal.check_failed", json!({ "proposal": proposal_ref(id) }))?;
    }
    Ok(failed == 1)
}

/// Where the newest proposal on option `option` of ask `ask` stands, when no one can approve it
/// yet or anymore though its ask is open: `checking` or `check_failed`.
pub fn unready(conn: &Connection, ask: i64, option: &str) -> Result<Option<(i64, String)>> {
    Ok(conn
        .query_row(
            "SELECT id, status FROM proposals WHERE ask_id = ?1 AND option = ?2
             ORDER BY id DESC LIMIT 1",
            params![ask, option],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
        .filter(|(_, status)| matches!(status.as_str(), "checking" | "check_failed")))
}

/// Puts `draft` on option `option` of ask `ask`; returns its id.
pub fn insert(
    conn: &Connection,
    ask: i64,
    action: &str,
    draft: &Draft,
    now: Millis,
) -> Result<i64> {
    put(conn, ask, action, draft, "open", now)
}

/// Puts `draft` on its option of ask `ask` as `checking`: no one can approve it until the check
/// run fills in the commit it pins and what the check showed ([`checked`]). Returns its id.
pub fn insert_checking(
    conn: &Connection,
    ask: i64,
    action: &str,
    draft: &Draft,
    now: Millis,
) -> Result<i64> {
    let checking = Draft {
        hash: String::new(),
        ..draft.clone()
    };
    put(conn, ask, action, &checking, "checking", now)
}

fn put(
    conn: &Connection,
    ask: i64,
    action: &str,
    draft: &Draft,
    status: &str,
    now: Millis,
) -> Result<i64> {
    let option = draft.body["option"].as_str().unwrap_or_default();
    conn.execute(
        "INSERT INTO proposals (ask_id, option, action, effect, body, hash, made_at, valid_until,
                                status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            ask,
            option,
            action,
            serde_json::to_value(draft.effect)?.as_str(),
            draft.body.to_string(),
            draft.hash,
            now,
            draft.valid_until,
            status
        ],
    )?;
    let id = conn.last_insert_rowid();
    store::log(
        conn,
        now,
        "proposal.made",
        json!({ "proposal": proposal_ref(id), "ask": store::ask_ref(ask), "action": action,
                "hash": draft.hash }),
    )?;
    Ok(id)
}

/// `p_<id>`.
pub fn proposal_ref(id: i64) -> String {
    format!("p_{id}")
}

/// An open proposal on one option of an ask.
#[derive(Debug, Clone, PartialEq)]
pub struct Open {
    /// Its id.
    pub id: i64,
    /// How far its action reaches.
    pub effect: Effect,
    /// The hash an approval must name.
    pub hash: String,
    /// When it can no longer be approved.
    pub valid_until: Millis,
}

/// The open proposal on option `option` of ask `ask`, if it has one.
pub fn on_option(conn: &Connection, ask: i64, option: &str) -> Result<Option<Open>> {
    let row = conn
        .query_row(
            "SELECT id, effect, hash, valid_until FROM proposals
             WHERE ask_id = ?1 AND option = ?2 AND status = 'open' ORDER BY id DESC LIMIT 1",
            params![ask, option],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Millis>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((id, effect, hash, valid_until)) = row else {
        return Ok(None);
    };
    Ok(Some(Open {
        id,
        effect: serde_json::from_value(json!(effect))?,
        hash,
        valid_until,
    }))
}

/// The newest proposal on ask `ask`, as the ask shows it: its body, its hash and where it stands.
pub fn of_ask(conn: &Connection, ask: i64) -> Result<Option<Value>> {
    let row = conn
        .query_row(
            "SELECT id, body, hash, status FROM proposals WHERE ask_id = ?1
             ORDER BY id DESC LIMIT 1",
            [ask],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((id, body, hash, status)) = row else {
        return Ok(None);
    };
    let mut view: Value = serde_json::from_str(&body)?;
    if view["action"] == crate::character::ACTION
        && !matches!(status.as_str(), "open" | "applying")
    {
        crate::character::shorten(&mut view);
    }
    if crate::connection::is_form(&view["action"])
        && let Some(fields) = view.as_object_mut()
    {
        // What the host writes and tries, which the form shows in its own way.
        fields.remove("connection");
        fields.remove("tries");
        fields.remove("gives");
    }
    view["id"] = json!(proposal_ref(id));
    view["hash"] = json!(hash);
    view["status"] = json!(status);
    Ok(Some(view))
}

/// The body of proposal `id`, as it was approved.
pub fn body(conn: &Connection, id: i64) -> Result<Value> {
    let body: String =
        conn.query_row("SELECT body FROM proposals WHERE id = ?1", [id], |row| row.get(0))?;
    Ok(serde_json::from_str(&body)?)
}

/// Records the approval of `proposal`, whose hash the answer named, through `via` on `channel`.
pub fn approve(
    conn: &Connection,
    proposal: &Open,
    channel: &str,
    via: &str,
    now: Millis,
) -> Result<()> {
    approve_items(conn, proposal, None, channel, via, now)
}

/// [`approve`], for a list of the items with the numbers in `ticked` only, out of so many.
pub fn approve_items(
    conn: &Connection,
    proposal: &Open,
    ticked: Option<(&[usize], usize)>,
    channel: &str,
    via: &str,
    now: Millis,
) -> Result<()> {
    conn.execute(
        "UPDATE proposals SET status = 'approved'
         WHERE id = ?1 AND status IN ('open', 'applying')",
        [proposal.id],
    )?;
    conn.execute(
        "INSERT INTO approvals (proposal_id, hash, channel, via, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![proposal.id, proposal.hash, channel, via, now],
    )?;
    let case: i64 = conn.query_row(
        "SELECT asks.case_id FROM proposals JOIN asks ON asks.id = proposals.ask_id
         WHERE proposals.id = ?1",
        [proposal.id],
        |row| row.get(0),
    )?;
    let mut entry = json!({ "proposal": proposal_ref(proposal.id), "hash": proposal.hash,
                            "channel": channel, "via": via });
    if let Some((ticked, of)) = ticked {
        entry["items"] = json!(ticked);
        entry["of"] = json!(of);
    }
    crate::cases::timeline(conn, case, "approval", entry.clone(), now)?;
    store::log(conn, now, "proposal.approved", entry)?;
    Ok(())
}

/// The newest proposal on ask `ask`: its id, option, action and status.
pub fn newest(conn: &Connection, ask: i64) -> Result<Option<(i64, String, String, String)>> {
    Ok(conn
        .query_row(
            "SELECT id, option, action, status FROM proposals WHERE ask_id = ?1
             ORDER BY id DESC LIMIT 1",
            [ask],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?)
}

/// Marks proposal `id` revised: the owner's edit, proposal `by`, takes its place.
pub fn revise(conn: &Connection, id: i64, by: i64, via: &str, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE proposals SET status = 'revised' WHERE id = ?1
         AND status IN ('open', 'checking', 'check_failed')",
        [id],
    )?;
    store::log(
        conn,
        now,
        "proposal.revised",
        json!({ "proposal": proposal_ref(id), "by": proposal_ref(by), "via": via }),
    )?;
    Ok(())
}

/// Holds the bot's proposal `id` while the host commits what it says: until that is settled its
/// ask takes no other answer.
pub fn start_applying(conn: &Connection, id: i64) -> Result<()> {
    let sql = "UPDATE proposals SET status = 'applying' WHERE id = ?1 AND status = 'open'";
    conn.execute(sql, [id])?;
    Ok(())
}

/// What a proposal goes back to once nothing carries it out: `open`, or `closed` when its ask
/// closed meanwhile.
const AS_ITS_ASK: &str = "UPDATE proposals SET status = iif(
    (SELECT status FROM asks WHERE id = proposals.ask_id) = 'open', 'open', 'closed')
    WHERE status = 'applying'";

/// Lets the bot's proposal `id` go, as the host is done with its commit.
pub fn stop_applying(conn: &Connection, id: i64) -> Result<()> {
    conn.execute(&format!("{AS_ITS_ASK} AND id = ?1"), [id])?;
    Ok(())
}

/// Whether the host is committing what a proposal on ask `ask` says.
pub fn is_applying(conn: &Connection, ask: i64) -> Result<bool> {
    let sql = "SELECT 1 FROM proposals WHERE ask_id = ?1 AND status = 'applying' LIMIT 1";
    Ok(store::optional_i64(conn, sql, [ask])?.is_some())
}

/// After a start: opens every proposal whose commit the last stop cut short. When it was made
/// after all, approving it again finds that.
pub fn recover(conn: &Connection) -> Result<()> {
    conn.execute(AS_ITS_ASK, [])?;
    Ok(())
}

/// Marks `proposal` expired: an answer came after it could be approved.
pub fn expire(conn: &Connection, proposal: &Open, now: Millis) -> Result<()> {
    conn.execute(
        "UPDATE proposals SET status = 'expired' WHERE id = ?1 AND status = 'open'",
        [proposal.id],
    )?;
    store::log(
        conn,
        now,
        "proposal.expired",
        json!({ "proposal": proposal_ref(proposal.id) }),
    )?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;
