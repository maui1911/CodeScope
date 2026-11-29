//! What Claude Code's terminal title says about its turn (#505). Claude Code leads its title with
//! `◐`/`◑` while it works and with `✳` once it stops: at the end of its turn, and while a question
//! or a permission prompt waits for an answer, which its transcript doesn't get until it is
//! answered.

use std::time::{Duration, Instant};

use crate::SessionState;

/// How long the title has to say Claude stopped, while its transcript says the turn goes on,
/// before the session counts as waiting on its user; a shorter stop is the end of the turn that the
/// transcript hasn't been read for yet.
pub const STOPPED_BEFORE_WAITING: Duration = Duration::from_secs(2);

/// Whether Claude Code's title says it works or has stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleActivity {
    Working,
    Stopped,
}

/// The activity the leading glyph of `title` shows; `None` for a title without one, such as the
/// executable's path while Claude Code starts.
pub fn title_activity(title: &str) -> Option<TitleActivity> {
    match title.trim_start().chars().next()? {
        '◐' | '◑' => Some(TitleActivity::Working),
        '✳' => Some(TitleActivity::Stopped),
        _ => None,
    }
}

/// What Claude Code's title said about a turn that its transcript says goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleTurn {
    /// Claude works: it thinks, writes, or runs a tool or a subagent.
    Works,
    /// Claude stopped at this instant, the first read that saw it.
    StoppedAt(Instant),
}

impl TitleTurn {
    /// Since when the session waits on its user at `now`: once Claude has been stopped for
    /// [`STOPPED_BEFORE_WAITING`].
    pub fn waits_since(self, now: Instant) -> Option<Instant> {
        match self {
            TitleTurn::StoppedAt(at)
                if now.saturating_duration_since(at) >= STOPPED_BEFORE_WAITING =>
            {
                Some(at)
            }
            _ => None,
        }
    }
}

/// One Claude Code session's title, watched across reads of its transcript. Its `✳` counts once
/// the title has spun: inside tmux, screen or zellij Claude Code leads with `✳` while it works too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TitleWatch {
    has_spun: bool,
    turn: Option<TitleTurn>,
}

impl TitleWatch {
    /// `state`, read from the transcript at `now`, with the title deciding a turn that goes on: it
    /// waits on the user (`PendingToolUse`) once the title has said for
    /// [`STOPPED_BEFORE_WAITING`] of that turn that Claude stopped, and works (`Busy`) otherwise,
    /// a running tool call included. Any other state, or no `title`, passes through.
    pub fn state_at(
        &mut self,
        state: SessionState,
        title: Option<TitleActivity>,
        now: Instant,
    ) -> SessionState {
        self.has_spun |= title == Some(TitleActivity::Working);
        let turn_goes_on = matches!(state, SessionState::Busy | SessionState::PendingToolUse);
        self.turn = match title {
            Some(TitleActivity::Stopped) if turn_goes_on && self.has_spun => match self.turn {
                Some(TitleTurn::StoppedAt(at)) => Some(TitleTurn::StoppedAt(at)),
                _ => Some(TitleTurn::StoppedAt(now)),
            },
            Some(TitleActivity::Working) if turn_goes_on => Some(TitleTurn::Works),
            _ => None,
        };
        match self.turn {
            Some(turn) if turn.waits_since(now).is_some() => SessionState::PendingToolUse,
            Some(_) => SessionState::Busy,
            None => state,
        }
    }

    /// Whether the last [`Self::state_at`] read the title as Claude having stopped in a turn that
    /// goes on, which is what tells its `PendingToolUse` from a tool call the transcript reports.
    pub fn saw_stop(&self) -> bool {
        matches!(self.turn, Some(TitleTurn::StoppedAt(_)))
    }

    /// What the title said at the last [`Self::state_at`] about a turn that goes on; `None` when
    /// it decided nothing, so the transcript's state stood.
    pub fn turn(&self) -> Option<TitleTurn> {
        self.turn
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionState::{Busy, Idle, PendingToolUse, Unknown};

    const STOPPED: Option<TitleActivity> = Some(TitleActivity::Stopped);
    const WORKING: Option<TitleActivity> = Some(TitleActivity::Working);

    fn secs(start: Instant, secs: u64) -> Instant {
        start + Duration::from_secs(secs)
    }

    fn spun_before(start: Instant) -> TitleWatch {
        let mut watch = TitleWatch::default();
        let earlier = start - Duration::from_secs(60);
        assert_eq!(watch.state_at(Busy, WORKING, earlier), Busy);
        assert_eq!(watch.state_at(Idle, STOPPED, earlier), Idle);
        watch
    }

    #[test]
    fn the_leading_glyph_says_whether_claude_works() {
        assert_eq!(title_activity("◐ Red or blue question"), WORKING);
        assert_eq!(title_activity("◑ Claude Code"), WORKING);
        assert_eq!(title_activity("✳ Create note.txt file"), STOPPED);
        assert_eq!(title_activity("✳ Claude Code"), STOPPED);
        assert_eq!(title_activity("  ✳ Claude Code"), STOPPED);
        assert_eq!(title_activity("C:/Users/me/.local/bin/claude.exe"), None);
        assert_eq!(title_activity("* Claude Code"), None);
        assert_eq!(title_activity("claude"), None);
        assert_eq!(title_activity(""), None);
    }

    #[test]
    fn a_turn_that_goes_on_after_claude_stopped_waits_on_the_user() {
        let start = Instant::now();
        let mut question = spun_before(start);
        assert_eq!(question.state_at(Busy, STOPPED, start), Busy);
        assert_eq!(question.state_at(Busy, STOPPED, secs(start, 2)), PendingToolUse);
        assert_eq!(question.state_at(Busy, STOPPED, secs(start, 60)), PendingToolUse);

        let mut prompt = spun_before(start);
        assert_eq!(prompt.state_at(PendingToolUse, STOPPED, start), Busy);
        assert_eq!(prompt.state_at(PendingToolUse, STOPPED, secs(start, 2)), PendingToolUse);
    }

    #[test]
    fn a_short_stop_is_the_end_of_a_turn_the_transcript_has_not_caught_up_with() {
        let start = Instant::now();
        let mut watch = spun_before(start);
        assert_eq!(watch.state_at(Busy, STOPPED, start), Busy);
        let almost = start + STOPPED_BEFORE_WAITING - Duration::from_millis(1);
        assert_eq!(watch.state_at(Busy, STOPPED, almost), Busy);
        assert_eq!(watch.state_at(Idle, STOPPED, secs(start, 3)), Idle);
    }

    #[test]
    fn the_stop_counts_from_when_the_turn_goes_on_not_from_when_the_title_stopped() {
        let start = Instant::now();
        let mut watch = spun_before(start);
        assert_eq!(watch.state_at(Idle, STOPPED, start), Idle);
        assert_eq!(watch.state_at(Busy, STOPPED, secs(start, 300)), Busy, "a prompt just sent");
        assert_eq!(watch.state_at(Busy, STOPPED, secs(start, 302)), PendingToolUse);
    }

    #[test]
    fn a_tool_that_runs_while_the_title_spins_is_work() {
        let start = Instant::now();
        let mut watch = spun_before(start);
        assert_eq!(watch.state_at(Busy, STOPPED, start), Busy);
        assert_eq!(watch.state_at(PendingToolUse, WORKING, secs(start, 1)), Busy);
        assert_eq!(watch.state_at(PendingToolUse, STOPPED, secs(start, 2)), Busy, "a new stop");
        assert_eq!(watch.state_at(Busy, WORKING, secs(start, 30)), Busy);
    }

    #[test]
    fn an_ended_turn_or_an_unknown_title_keeps_the_transcript_s_state() {
        let start = Instant::now();
        let mut watch = TitleWatch::default();
        assert_eq!(watch.state_at(Idle, STOPPED, start), Idle);
        assert_eq!(watch.state_at(Unknown, STOPPED, secs(start, 5)), Unknown);
        assert_eq!(watch.state_at(PendingToolUse, None, secs(start, 10)), PendingToolUse);
        assert_eq!(watch.state_at(Busy, None, secs(start, 15)), Busy);
        assert_eq!(watch, TitleWatch::default());
    }

    #[test]
    fn only_a_stop_in_a_turn_that_goes_on_is_seen() {
        let start = Instant::now();
        let mut watch = spun_before(start);
        assert!(!watch.saw_stop());
        watch.state_at(Busy, STOPPED, start);
        assert!(watch.saw_stop());
        watch.state_at(PendingToolUse, WORKING, secs(start, 1));
        assert!(!watch.saw_stop(), "a running tool");
        watch.state_at(PendingToolUse, None, secs(start, 2));
        assert!(!watch.saw_stop());
    }

    #[test]
    fn the_watch_keeps_what_the_title_said_about_the_turn() {
        let start = Instant::now();
        let mut watch = spun_before(start);
        assert_eq!(watch.turn(), None, "the turn ended");
        watch.state_at(PendingToolUse, WORKING, start);
        assert_eq!(watch.turn(), Some(TitleTurn::Works), "a subagent or a tool runs");
        watch.state_at(Busy, STOPPED, secs(start, 10));
        watch.state_at(Busy, STOPPED, secs(start, 11));
        let stopped = watch.turn().unwrap();
        assert_eq!(stopped, TitleTurn::StoppedAt(secs(start, 10)));
        assert_eq!(stopped.waits_since(secs(start, 11)), None);
        assert_eq!(stopped.waits_since(secs(start, 12)), Some(secs(start, 10)));
        assert_eq!(TitleTurn::Works.waits_since(secs(start, 60)), None);
        watch.state_at(Busy, None, secs(start, 13));
        assert_eq!(watch.turn(), None, "a title without a glyph");
    }

    #[test]
    fn a_title_that_never_spins_says_nothing_about_the_turn() {
        let start = Instant::now();
        let mut under_tmux = TitleWatch::default();
        under_tmux.state_at(Busy, STOPPED, start);
        assert_eq!(under_tmux.turn(), None);
    }

    #[test]
    fn a_title_that_never_spins_is_not_read() {
        let start = Instant::now();
        let mut under_tmux = TitleWatch::default();
        assert_eq!(under_tmux.state_at(Busy, STOPPED, start), Busy);
        assert_eq!(under_tmux.state_at(Busy, STOPPED, secs(start, 60)), Busy);
        let tool = under_tmux.state_at(PendingToolUse, STOPPED, secs(start, 90));
        assert_eq!(tool, PendingToolUse, "the transcript's state, as without a title");
    }
}
