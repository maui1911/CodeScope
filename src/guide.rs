//! The board guide in `docs/guide/` (#540): where *Learn more* on a card and in the item drawer
//! leads, and which heading of the guide's card states explains each line a card shows.

use codescope_core::board::dispatch::{Hold, Round};
use codescope_core::board::turn::Turn;
use codescope_core::update_check::{REPO_NAME, REPO_OWNER};

const CARD_STATES_PAGE: &str = "docs/guide/reference/card-states.md";

macro_rules! card_states {
    ($($state:ident => $anchor:literal,)+) => {
        /// A line a card can show, named after its heading on the guide's card states page.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(crate) enum CardState {
            $($state,)+
        }

        impl CardState {
            #[cfg(test)]
            const ALL: &[CardState] = &[$(CardState::$state,)+];

            /// The GitHub anchor of its heading, without the `#`.
            pub(crate) fn anchor(self) -> &'static str {
                match self {
                    $(CardState::$state => $anchor,)+
                }
            }
        }
    };
}

card_states! {
    TurnAgent => "agents-turn",
    TurnCi => "cis-turn",
    TurnAssignees => "assignees-turn",
    TurnReviewers => "reviewers-turn",
    TurnNobody => "nobodys-turn",

    Closed => "closed",
    DraftIssue => "draft-issue",
    AssignedToOther => "assigned-to-someone-else",
    NoMove => "no-move-on-its-timeline",
    MoveNotShownYet => "move-not-on-its-timeline-yet",
    MovedBeforeAdded => "moved-before-the-board-was-added",
    MovedBeforeRemap => "moved-before-its-column-was-remapped",
    MovedByWorkflow => "moved-by-a-workflow",
    MovedByOther => "moved-by-someone-else",
    AccessUnknown => "couldnt-check-write-access",
    AlreadyStarted => "already-started",
    NoProject => "no-project-for-its-repository",
    SeveralProjects => "several-projects-for-its-repository",
    NoProgressColumn => "progress-column-missing",
    WaitsForSlot => "waits-for-a-slot",
    WaitsForDiskSpace => "waits-for-disk-space",
    WaitsForFreeWorktree => "waits-for-a-free-worktree",
    PullRequestElsewhere => "pull-request-open-elsewhere",
    MovedWhilePullRequestOpen => "moved-while-a-pull-request-was-open",
    PullRequestUnread => "waits-for-its-pull-request-to-be-read",
    OpenedByDispatch => "opened-by-a-dispatch",
    FromFork => "pull-request-from-a-fork",
    SessionBusy => "session-busy",
    UnsentInput => "unsent-input-in-its-tab",
    SessionStopped => "session-stopped-with-ctrlz",
    OtherProgram => "another-program-in-its-tab",

    Starting => "starting",
    SettingUp => "setting-up-its-worktree",
    CouldntStart => "couldnt-start",
    MovedInSetup => "moved-during-setup",

    ResearchRuns => "research-runs",
    ImplementationRuns => "implementation-runs",
    ReviewRuns => "review-runs",
    WaitingForAnswer => "waiting-for-your-answer",
    MayBeWaiting => "may-be-waiting-for-you",

    PostingFindings => "posting-the-findings",
    FindingsIncomplete => "findings-incomplete",
    CouldntPostFindings => "couldnt-post-the-findings",
    FindingsNotSaved => "findings-posted-not-saved",
    FindingsWritten => "findings-written-tab-busy",
    ResearchStopped => "research-stopped-without-findings",
    FindingsPosted => "findings-posted",
    DecisionPointsPosted => "decision-points-posted",
    DecisionPointsToDecide => "decision-points-to-decide",
    AnsweredMoveToReady => "answered-move-it-to-ready",
    AnsweredStarts => "answered-next-round-starts",

    ImplementationStopped => "implementation-stopped-without-a-pull-request",
    ReportingPullRequest => "reporting-the-pull-request",
    CouldntReportPullRequest => "couldnt-report-the-pull-request",
    CouldntMoveToInReview => "couldnt-move-it-to-in-review",
    PullRequestNotReadYet => "pull-request-reported-not-read-yet",
    DraftTestByHand => "draft-pull-request-to-test-by-hand",
    DraftMovesOnceReady => "draft-pull-request-moves-once-ready",
    MarkingReady => "marking-it-ready-for-review",
    PullRequestOpen => "pull-request-open",
    ChecksFailing => "checks-failing",
    PullRequestMerged => "pull-request-merged",

    ReportingReview => "reporting-the-review",
    CouldntReportReview => "couldnt-report-the-review",
    ReviewAnswered => "review-answered-tab-busy",
    ReviewStopped => "review-stopped-without-a-push-or-a-reply",
    ReplyIncomplete => "reply-incomplete",

    Repairing => "repairing",
    RepairWaits => "repair-waits-for-its-session",
    RepairStopped => "repair-stopped-without-a-push",
    RepairGaveUp => "failed-after-two-repairs",

    CommentWaits => "comment-waits-for-its-session",
    CommentHandedOver => "comment-handed-to-its-session",
    PostingReply => "posting-the-reply",
    CouldntPostReply => "couldnt-post-the-reply",
    CommentStopped => "session-stopped-after-a-comment",

    MovedToTodo => "moved-to-todo",

    CleaningUp => "cleaning-up",
    CloseTabToCleanUp => "close-its-tab-to-clean-up",
    KeptWorktree => "kept-its-worktree",
    CouldntCleanUp => "couldnt-clean-up",
}

/// The guide's entry for `state` on GitHub, at `main` so that fixes to the guide reach every build.
pub(crate) fn learn_more(state: CardState) -> String {
    format!(
        "https://github.com/{REPO_OWNER}/{REPO_NAME}/blob/main/{CARD_STATES_PAGE}#{}",
        state.anchor()
    )
}

/// The line of an item that `hold` keeps from starting.
pub(crate) fn hold_state(hold: &Hold) -> CardState {
    match hold {
        Hold::Closed => CardState::Closed,
        Hold::Draft => CardState::DraftIssue,
        Hold::AssignedToOther(_) => CardState::AssignedToOther,
        Hold::NoMove => CardState::NoMove,
        Hold::MoveNotShownYet => CardState::MoveNotShownYet,
        Hold::MovedBeforeAdded => CardState::MovedBeforeAdded,
        Hold::MovedBeforeRemap => CardState::MovedBeforeRemap,
        Hold::MovedByWorkflow => CardState::MovedByWorkflow,
        Hold::MovedByOther(_) => CardState::MovedByOther,
        Hold::AccessUnknown(_) => CardState::AccessUnknown,
        Hold::Handled => CardState::AlreadyStarted,
        Hold::NoProject(_) => CardState::NoProject,
        Hold::SeveralProjects(_) => CardState::SeveralProjects,
        Hold::NoProgressColumn(_) => CardState::NoProgressColumn,
        Hold::LimitReached(_) => CardState::WaitsForSlot,
        Hold::PullRequestElsewhere(_) => CardState::PullRequestElsewhere,
        Hold::MovedWhilePullRequestOpen(_) => CardState::MovedWhilePullRequestOpen,
        Hold::PullRequestUnread => CardState::PullRequestUnread,
        Hold::OpenedByDispatch(_) => CardState::OpenedByDispatch,
        Hold::FromFork => CardState::FromFork,
        Hold::SessionBusy => CardState::SessionBusy,
        Hold::UnsentInput => CardState::UnsentInput,
        Hold::SessionStopped => CardState::SessionStopped,
        Hold::OtherProgram => CardState::OtherProgram,
        Hold::LowDiskSpace { .. } => CardState::WaitsForDiskSpace,
        Hold::NoFreeWorktree => CardState::WaitsForFreeWorktree,
    }
}

/// The turn line of an item whose turn `turn` is.
pub(crate) fn turn_state(turn: &Turn) -> CardState {
    match turn {
        Turn::Agent => CardState::TurnAgent,
        Turn::Ci => CardState::TurnCi,
        Turn::Assignees => CardState::TurnAssignees,
        Turn::Reviewers(_) => CardState::TurnReviewers,
        Turn::Nobody => CardState::TurnNobody,
    }
}

/// The line of a dispatch while `round` runs and nothing else has a say.
pub(crate) fn round_state(round: Round) -> CardState {
    match round {
        Round::Research => CardState::ResearchRuns,
        Round::Implementation => CardState::ImplementationRuns,
        Round::Review => CardState::ReviewRuns,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use codescope_core::board::attention::Attention;

    use super::*;

    const CARD_STATES: &str = include_str!("../docs/guide/reference/card-states.md");
    const NOTIFICATIONS: &str = include_str!("../docs/guide/reference/notifications.md");
    const NOTIFICATIONS_PAGE: &str = "docs/guide/reference/notifications.md";

    /// The anchor GitHub gives a heading with `text`, before it adds `-1`, `-2` to repeats.
    fn slug(text: &str) -> String {
        text.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect()
    }

    struct Heading {
        level: usize,
        anchor: String,
    }

    fn headings(page: &str) -> Vec<Heading> {
        let mut seen: Vec<String> = Vec::new();
        let mut in_code = false;
        let mut headings = Vec::new();
        for line in page.lines() {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
            }
            let level = line.chars().take_while(|&c| c == '#').count();
            let Some(text) = line[level..].strip_prefix(' ').filter(|_| level > 0 && !in_code)
            else {
                continue;
            };
            let base = slug(text.trim());
            let repeats = seen.iter().filter(|s| **s == base).count();
            seen.push(base.clone());
            let anchor = match repeats {
                0 => base,
                n => format!("{base}-{n}"),
            };
            headings.push(Heading { level, anchor });
        }
        headings
    }

    fn anchors(page: &str) -> Vec<String> {
        headings(page).into_iter().map(|h| h.anchor).collect()
    }

    fn links(page: &str) -> Vec<&str> {
        let mut in_code = false;
        let mut targets = Vec::new();
        for line in page.lines() {
            if line.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            if in_code {
                continue;
            }
            for prose in line.split('`').step_by(2) {
                let mut rest = prose;
                while let Some(start) = rest.find("](") {
                    let after = &rest[start + 2..];
                    let Some(end) = after.find(')') else {
                        break;
                    };
                    targets.push(&after[..end]);
                    rest = &after[end..];
                }
            }
        }
        targets
    }

    fn markdown_pages(folder: &Path) -> Vec<PathBuf> {
        let mut pages = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pages.extend(markdown_pages(&path));
            } else if path.extension().is_some_and(|ext| ext == "md") {
                pages.push(path);
            }
        }
        pages
    }

    fn leads_somewhere(page: &Path, target: &str) -> bool {
        let (file, anchor) = target.split_once('#').unwrap_or((target, ""));
        let linked = match file {
            "" => page.to_path_buf(),
            file => page.parent().unwrap().join(file),
        };
        match anchor {
            "" => linked.exists(),
            anchor => std::fs::read_to_string(&linked)
                .is_ok_and(|text| anchors(&text).iter().any(|a| a == anchor)),
        }
    }

    #[test]
    fn slugs_follow_github() {
        assert_eq!(slug("Waits for a slot"), "waits-for-a-slot");
        assert_eq!(slug("Agent's turn"), "agents-turn");
        assert_eq!(slug("Findings posted, not saved"), "findings-posted-not-saved");
        assert_eq!(slug("Session stopped with Ctrl+Z"), "session-stopped-with-ctrlz");
        assert_eq!(slug("Couldn't move it to In review"), "couldnt-move-it-to-in-review");
        let page = "# Guide\n\n## Repeats\n\n```md\n## Not a heading\n```\n\n## Repeats\n";
        assert_eq!(anchors(page), ["guide", "repeats", "repeats-1"]);
    }

    #[test]
    fn every_card_state_has_a_heading_in_the_reference() {
        let anchors = anchors(CARD_STATES);
        let missing: Vec<_> = CardState::ALL
            .iter()
            .filter(|state| !anchors.iter().any(|a| a == state.anchor()))
            .map(|state| format!("{state:?} (#{})", state.anchor()))
            .collect();
        assert!(missing.is_empty(), "{CARD_STATES_PAGE} has no heading for {missing:?}");
    }

    #[test]
    fn every_entry_in_the_reference_is_a_card_state() {
        let stale: Vec<_> = headings(CARD_STATES)
            .into_iter()
            .filter(|h| h.level == 3)
            .filter(|h| !CardState::ALL.iter().any(|state| state.anchor() == h.anchor))
            .map(|h| h.anchor)
            .collect();
        assert!(stale.is_empty(), "{CARD_STATES_PAGE} explains no card state at {stale:?}");
    }

    #[test]
    fn each_card_state_has_an_anchor_of_its_own() {
        let all = CardState::ALL;
        let twice: Vec<_> = all
            .iter()
            .enumerate()
            .filter(|(i, state)| all[..*i].iter().any(|s| s.anchor() == state.anchor()))
            .map(|(_, state)| state.anchor())
            .collect();
        assert!(twice.is_empty(), "anchors used twice: {twice:?}");
    }

    #[test]
    fn every_bell_has_a_heading_named_after_its_setting() {
        let anchors = anchors(NOTIFICATIONS);
        let missing: Vec<_> = Attention::ALL
            .iter()
            .map(|&attention| crate::dialogs::settings::boards::notify_text(attention).0)
            .filter(|label| !anchors.contains(&slug(label)))
            .collect();
        assert!(missing.is_empty(), "{NOTIFICATIONS_PAGE} has no heading for {missing:?}");
    }

    #[test]
    fn links_are_read_outside_code() {
        let page = "See [Columns](reference/columns.md#kinds), not `[code](a.md)`.\n\n\
                    ```md\n[Nor](this.md)\n```\n\n[Up](#top) and [web](https://example.com).\n";
        assert_eq!(links(page), ["reference/columns.md#kinds", "#top", "https://example.com"]);
    }

    #[test]
    fn a_link_leads_somewhere_only_when_its_page_and_heading_exist() {
        let readme = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/guide/README.md");
        assert!(leads_somewhere(&readme, "how-to/add-a-board.md#add-the-board"));
        assert!(leads_somewhere(&readme, "#where-to-start"));
        assert!(leads_somewhere(&readme, "../../GLOSSARY.md"));
        assert!(!leads_somewhere(&readme, "how-to/add-a-board.md#no-such-heading"));
        assert!(!leads_somewhere(&readme, "how-to/no-such-page.md"));
        assert!(!leads_somewhere(&readme, "#nowhere"));
    }

    #[test]
    fn every_link_in_the_guide_leads_to_a_page_and_its_heading() {
        let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs").join("guide");
        let mut broken = Vec::new();
        for page in markdown_pages(&guide) {
            let text = std::fs::read_to_string(&page).unwrap();
            let local = links(&text)
                .into_iter()
                .filter(|target| !target.contains("://") && !target.starts_with("mailto:"));
            for target in local {
                if !leads_somewhere(&page, target) {
                    let from = page.strip_prefix(&guide).unwrap().display().to_string();
                    broken.push(format!("{from}: {target}"));
                }
            }
        }
        assert!(broken.is_empty(), "links that lead nowhere: {broken:#?}");
    }

    #[test]
    fn learn_more_opens_the_heading_on_main() {
        assert_eq!(
            learn_more(CardState::WaitsForSlot),
            "https://github.com/maui1911/CodeScope/blob/main/docs/guide/reference/card-states.md\
             #waits-for-a-slot"
        );
    }
}
