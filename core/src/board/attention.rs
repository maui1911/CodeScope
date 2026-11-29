//! When a dispatched session waits, or may be waiting, for the user (ADR-0027). Claude Code's
//! terminal title says it at once: a title that stopped in a turn that goes on waits on the user,
//! and one that spins works, on a subagent or a long tool call too (ADR-0028). Without that, the
//! session may be waiting once it is mid-turn with nothing new for [`MAY_BE_WAITING_AFTER`]: in
//! its transcript, or in one of its subagents' transcripts for Claude Code. Claude Code writes a
//! question or a permission prompt to its transcript only once it is answered, so the session
//! shows as busy while it waits, and a long tool call or a long think looks the same.

use std::time::{Duration, Instant, SystemTime};

use crate::agents::claude::title::TitleTurn;
use crate::telemetry::{SessionState, TelemetrySnapshot};

/// How long a session without a title to read goes mid-turn without anything new before it may be
/// waiting.
pub const MAY_BE_WAITING_AFTER: Duration = Duration::from_secs(3 * 60);

/// What a board event that rings for the user is about; each can be turned off in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attention {
    /// A research round posted its findings.
    Findings,
    /// A dispatch can't go on without the user.
    NeedsYou,
    /// A dispatched session waits, or may be waiting, for the user mid-turn.
    MayBeWaiting,
}

impl Attention {
    /// Every kind, in the order Settings lists them.
    pub const ALL: [Attention; 3] =
        [Attention::Findings, Attention::NeedsYou, Attention::MayBeWaiting];
}

/// Why a dispatched session counts as waiting for the user, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// Claude Code's title says it stopped in a turn that goes on: a question or a permission
    /// prompt, which its tab's own *Needs attention* rings for too, with an OS notification.
    Certainly(Instant),
    /// Mid-turn with nothing new for [`MAY_BE_WAITING_AFTER`]: a question, or a long tool call or
    /// think.
    Maybe(Instant),
}

impl Waiting {
    /// When the title stopped, or when the quiet began.
    pub fn since(self) -> Instant {
        match self {
            Waiting::Certainly(since) | Waiting::Maybe(since) => since,
        }
    }
}

/// One look at a dispatched session.
#[derive(Debug, Clone, Copy, Default)]
pub struct Look<'a> {
    /// Its telemetry; `None` when it has no session.
    pub snapshot: Option<&'a TelemetrySnapshot>,
    /// What Claude Code's terminal title says about its turn; `None` when it says nothing, as for
    /// other CLIs or inside tmux.
    pub title: Option<TitleTurn>,
    /// When one of its subagents last wrote to its transcript.
    pub subagents_written: Option<SystemTime>,
}

/// One session's time mid-turn, as its looks show it over time.
#[derive(Debug, Default)]
pub struct Stall {
    quiet_since: Option<(Seen, Instant)>,
    title: Option<TitleTurn>,
    rang_for: Option<Waiting>,
}

type Seen = (TelemetrySnapshot, Option<SystemTime>);

impl Stall {
    /// Take the session's latest look at `now`.
    pub fn observe(&mut self, look: Look<'_>, now: Instant) {
        let latest = look.snapshot.and_then(mid_turn);
        self.title = look.title.filter(|_| latest.is_some());
        let seen = latest
            .filter(|_| self.title.is_none())
            .map(|snapshot| (snapshot, look.subagents_written));
        match (seen, &self.quiet_since) {
            (Some(seen), Some((before, _))) if seen == *before => {}
            (Some(seen), _) => self.quiet_since = Some((seen, now)),
            (None, _) => self.quiet_since = None,
        }
    }

    /// Whether the session waits for the user at `now`, or has been quiet long enough that it may.
    pub fn waiting(&self, now: Instant) -> Option<Waiting> {
        if let Some(since) = self.title.and_then(|title| title.waits_since(now)) {
            return Some(Waiting::Certainly(since));
        }
        let (_, since) = self.quiet_since.as_ref()?;
        (now.saturating_duration_since(*since) >= MAY_BE_WAITING_AFTER)
            .then_some(Waiting::Maybe(*since))
    }

    /// The wait to ring the bell for: once per wait, from when it counts.
    pub fn ring(&mut self, now: Instant) -> Option<Waiting> {
        let waiting = self.waiting(now)?;
        (self.rang_for.replace(waiting) != Some(waiting)).then_some(waiting)
    }
}

/// Whether the session is busy or in a tool call; a busy session that went quiet past its timeout
/// still is.
pub fn is_mid_turn(snapshot: &TelemetrySnapshot) -> bool {
    matches!(turn_state(snapshot), SessionState::Busy | SessionState::PendingToolUse)
}

fn turn_state(snapshot: &TelemetrySnapshot) -> SessionState {
    if snapshot.quiet_timeout { SessionState::Busy } else { snapshot.state }
}

/// The snapshot as a stall compares it, when the session is mid-turn.
fn mid_turn(snapshot: &TelemetrySnapshot) -> Option<TelemetrySnapshot> {
    is_mid_turn(snapshot).then(|| TelemetrySnapshot {
        state: turn_state(snapshot),
        quiet_timeout: false,
        busy_in_background: false,
        awaiting_answer: false,
        ..snapshot.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_attention_is_listed_once() {
        let all = Attention::ALL;
        assert_eq!(all.len(), 3);
        assert!(all.iter().enumerate().all(|(i, a)| !all[..i].contains(a)));
    }

    fn snapshot(state: SessionState, tokens_used: u64) -> TelemetrySnapshot {
        TelemetrySnapshot {
            model: Some("claude-opus-5-5".into()),
            tokens_used,
            context_pct: None,
            turn_count: 2,
            last_turn_duration: None,
            state,
            quiet_timeout: false,
            busy_in_background: false,
            awaiting_answer: false,
            title: None,
        }
    }

    const MINUTE: Duration = Duration::from_secs(60);

    fn look(snapshot: &TelemetrySnapshot) -> Look<'_> {
        Look { snapshot: Some(snapshot), ..Look::default() }
    }

    fn titled(snapshot: &TelemetrySnapshot, title: TitleTurn) -> Look<'_> {
        Look { title: Some(title), ..look(snapshot) }
    }

    fn subagents_wrote(snapshot: &TelemetrySnapshot, at: Instant, start: Instant) -> Look<'_> {
        let written = SystemTime::UNIX_EPOCH + at.duration_since(start);
        Look { subagents_written: Some(written), ..look(snapshot) }
    }

    #[test]
    fn another_cli_with_nothing_new_may_be_waiting_after_three_minutes() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let pending = snapshot(SessionState::PendingToolUse, 1_000);
        stall.observe(look(&pending), start);
        stall.observe(look(&pending), start + 2 * MINUTE);
        assert_eq!(stall.waiting(start + 3 * MINUTE - Duration::from_secs(1)), None);
        assert_eq!(stall.waiting(start + 3 * MINUTE), Some(Waiting::Maybe(start)));
        assert_eq!(stall.ring(start + 3 * MINUTE), Some(Waiting::Maybe(start)));
    }

    #[test]
    fn a_busy_session_with_nothing_new_may_be_waiting_through_its_quiet_timeout() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let busy = snapshot(SessionState::Busy, 1_000);
        stall.observe(look(&busy), start);
        let waiting = Some(Waiting::Maybe(start));
        assert_eq!(stall.waiting(start + 3 * MINUTE), waiting, "an unwritten prompt");
        let quiet = TelemetrySnapshot {
            quiet_timeout: true,
            ..snapshot(SessionState::Idle, 1_000)
        };
        stall.observe(look(&quiet), start + 10 * MINUTE);
        assert_eq!(stall.waiting(start + 11 * MINUTE), waiting, "the same quiet");
    }

    #[test]
    fn something_new_in_the_transcript_or_a_finished_turn_starts_over() {
        let start = Instant::now();
        let mut stall = Stall::default();
        stall.observe(look(&snapshot(SessionState::PendingToolUse, 1_000)), start);
        let next_call = start + 2 * MINUTE;
        stall.observe(look(&snapshot(SessionState::PendingToolUse, 1_400)), next_call);
        assert_eq!(stall.waiting(start + 4 * MINUTE), None, "a later tool call");
        assert_eq!(stall.waiting(next_call + 3 * MINUTE), Some(Waiting::Maybe(next_call)));

        let result = next_call + 3 * MINUTE;
        stall.observe(look(&snapshot(SessionState::Busy, 1_400)), result);
        assert_eq!(stall.waiting(result + 2 * MINUTE), None, "its result came in");

        stall.observe(look(&snapshot(SessionState::Idle, 1_900)), result + 3 * MINUTE);
        assert_eq!(stall.waiting(result + 9 * MINUTE), None, "the turn ended");

        stall.observe(look(&snapshot(SessionState::PendingToolUse, 1_800)), start);
        stall.observe(Look::default(), start + MINUTE);
        assert_eq!(stall.waiting(start + 9 * MINUTE), None, "its tab closed");
    }

    #[test]
    fn the_bell_rings_once_per_stall() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let pending = snapshot(SessionState::PendingToolUse, 1_000);
        stall.observe(look(&pending), start);
        assert_eq!(stall.ring(start + 2 * MINUTE), None);
        assert_eq!(stall.ring(start + 3 * MINUTE), Some(Waiting::Maybe(start)));
        assert_eq!(stall.ring(start + 4 * MINUTE), None, "rang for this stall");

        let next = start + 5 * MINUTE;
        stall.observe(look(&snapshot(SessionState::PendingToolUse, 1_500)), next);
        assert_eq!(stall.ring(next + MINUTE), None);
        assert_eq!(stall.ring(next + 3 * MINUTE), Some(Waiting::Maybe(next)), "a stall of its own");
    }

    #[test]
    fn a_spinning_title_works_however_quiet_the_transcript() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let subagent = snapshot(SessionState::PendingToolUse, 1_000);
        for minute in 0..20 {
            stall.observe(titled(&subagent, TitleTurn::Works), start + minute * MINUTE);
            assert_eq!(stall.ring(start + minute * MINUTE), None);
        }
        assert_eq!(stall.waiting(start + 20 * MINUTE), None);

        let lost = start + 20 * MINUTE;
        stall.observe(look(&subagent), lost);
        assert_eq!(stall.waiting(lost + 3 * MINUTE), Some(Waiting::Maybe(lost)), "no title now");
    }

    #[test]
    fn a_stopped_title_in_a_turn_that_goes_on_waits_at_once_and_rings_once() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let busy = snapshot(SessionState::Busy, 1_000);
        let stopped = TitleTurn::StoppedAt(start);
        stall.observe(titled(&busy, stopped), start + Duration::from_secs(1));
        assert_eq!(stall.ring(start + Duration::from_secs(1)), None, "maybe the turn's end");
        let asks = Some(Waiting::Certainly(start));
        stall.observe(titled(&busy, stopped), start + Duration::from_secs(5));
        assert_eq!(stall.waiting(start + Duration::from_secs(5)), asks);
        assert_eq!(stall.ring(start + Duration::from_secs(5)), asks);
        stall.observe(titled(&busy, stopped), start + 10 * MINUTE);
        assert_eq!(stall.ring(start + 10 * MINUTE), None, "rang for this stop");
        assert_eq!(stall.waiting(start + 10 * MINUTE), asks);

        let answered = start + 11 * MINUTE;
        stall.observe(titled(&busy, TitleTurn::Works), answered);
        assert_eq!(stall.waiting(answered), None);
        let again = answered + MINUTE;
        stall.observe(titled(&busy, TitleTurn::StoppedAt(again)), again + 2 * MINUTE);
        let asks_again = Some(Waiting::Certainly(again));
        assert_eq!(stall.ring(again + 2 * MINUTE), asks_again, "a stop of its own");
    }

    #[test]
    fn a_stopped_title_after_the_turn_ended_does_not_wait() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let idle = snapshot(SessionState::Idle, 1_000);
        stall.observe(titled(&idle, TitleTurn::StoppedAt(start)), start + MINUTE);
        assert_eq!(stall.ring(start + MINUTE), None);
    }

    #[test]
    fn a_subagent_writing_its_transcript_is_something_new() {
        let start = Instant::now();
        let mut stall = Stall::default();
        let subagent = snapshot(SessionState::PendingToolUse, 1_000);
        for minute in 0..10 {
            let now = start + minute * MINUTE;
            stall.observe(subagents_wrote(&subagent, now, start), now);
            assert_eq!(stall.ring(now), None);
        }
        let last = start + 9 * MINUTE;
        stall.observe(subagents_wrote(&subagent, last, start), last + 2 * MINUTE);
        assert_eq!(stall.waiting(last + 3 * MINUTE - Duration::from_secs(1)), None);
        assert_eq!(stall.ring(last + 3 * MINUTE), Some(Waiting::Maybe(last)));
    }
}
