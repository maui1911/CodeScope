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
    Draft {
        hash: hash(&body),
        body,
        effect: action.effect,
        valid_until,
    }
}

/// The hash of a proposal's body. `serde_json` keeps an object's keys sorted, so the same bytes
/// always give the same text.
pub fn hash(body: &Value) -> String {
    let digest = Sha256::digest(body.to_string().as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// Puts `draft` on option `option` of ask `ask`; returns its id.
pub fn insert(
    conn: &Connection,
    ask: i64,
    action: &str,
    draft: &Draft,
    now: Millis,
) -> Result<i64> {
    let option = draft.body["option"].as_str().unwrap_or_default();
    conn.execute(
        "INSERT INTO proposals (ask_id, option, action, effect, body, hash, made_at, valid_until,
                                status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open')",
        params![
            ask,
            option,
            action,
            serde_json::to_value(draft.effect)?.as_str(),
            draft.body.to_string(),
            draft.hash,
            now,
            draft.valid_until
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
    conn.execute(
        "UPDATE proposals SET status = 'approved' WHERE id = ?1 AND status = 'open'",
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
    crate::cases::timeline(
        conn,
        case,
        "approval",
        json!({ "proposal": proposal_ref(proposal.id), "hash": proposal.hash,
                "channel": channel, "via": via }),
        now,
    )?;
    store::log(
        conn,
        now,
        "proposal.approved",
        json!({ "proposal": proposal_ref(proposal.id), "hash": proposal.hash,
                "channel": channel, "via": via }),
    )?;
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
