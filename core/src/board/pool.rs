//! A project's pool (ADR-0036): worktrees it already has, which its dispatches take turns in, so
//! a round starts warm instead of in a new worktree per item.

use serde::{Deserialize, Deserializer, Serialize};

use super::dispatch::WorktreeDispatch;
use crate::projects::normalise_project_path;

/// An item whose pool worktree went to another item, kept on its project in `projects.json`
/// until it takes a pool worktree again or its work ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParkedDispatch {
    /// The item's local branch, checked out again in the pool worktree it takes next.
    pub branch: String,
    /// The folder of the pool worktree it held last, which it takes again when that one is free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    pub dispatch: WorktreeDispatch,
}

/// A pool worktree as a round that looks for one sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolWorktree {
    /// Its folder, as the project's settings name it.
    pub path: String,
    /// The board item whose dispatch it holds.
    pub holder: Option<String>,
    /// Whether another item may take it, as [`is_free`] tells.
    pub free: bool,
}

/// The pool worktree a round takes, by its place in the project's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolChoice {
    /// The pool worktree the item holds, whatever its state.
    Held(usize),
    /// A free pool worktree, which another item may hold.
    Take(usize),
    /// None yet: every pool worktree is busy.
    Wait,
}

/// The worktree a round of `item_id` takes in `pool`, in the project's order: the one it holds;
/// else `last`, the folder it held last, when that one is free; else the first free one.
pub fn choose(item_id: &str, last: Option<&str>, pool: &[PoolWorktree]) -> PoolChoice {
    if let Some(held) = pool.iter().position(|w| w.holder.as_deref() == Some(item_id)) {
        return PoolChoice::Held(held);
    }
    let last = last.map(normalise_project_path);
    let last_one = pool
        .iter()
        .position(|w| w.free && Some(normalise_project_path(&w.path)) == last);
    last_one
        .or_else(|| pool.iter().position(|w| w.free))
        .map_or(PoolChoice::Wait, PoolChoice::Take)
}

/// What a round sees of a pool worktree when it asks whether another item may take it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeSeen {
    /// Whether its folder is there.
    pub exists: bool,
    /// Whether a start takes it, or another round of this pass chose it.
    pub taken: bool,
    /// Whether a round of the item that holds it may still run.
    pub round_runs: bool,
    /// Whether the last poll saw changes in it, or files git doesn't ignore.
    pub changed: bool,
    /// The tabs open on it.
    pub tabs: Vec<PoolTab>,
    /// How many Claude Code sessions run in it that no tab started.
    pub outside_sessions: usize,
}

/// A tab on a pool worktree, as [`is_free`] sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolTab {
    /// The board item whose dispatch opened it; `None` for a tab a person opened.
    pub item: Option<String>,
    /// Its session's row id in `projects.json`.
    pub session: Option<String>,
    /// Whether nothing works in it: a shell, or an agent whose turn ended.
    pub free: bool,
}

/// Whether another item may take a pool worktree that `holder` holds: its folder is there, no
/// start takes it, no round of its holder runs, it has no changes, every tab on it is one its
/// holder's dispatch opened and is free, and no Claude Code session runs in it from outside.
pub fn is_free(holder: Option<&WorktreeDispatch>, seen: &WorktreeSeen) -> bool {
    seen.exists
        && !seen.taken
        && !seen.round_runs
        && !seen.changed
        && seen.outside_sessions == 0
        && seen.tabs.iter().all(|tab| tab.free && holder.is_some_and(|h| opened_by(tab, h)))
}

/// Whether the dispatch of `record` opened `tab`.
pub fn opened_by(tab: &PoolTab, record: &WorktreeDispatch) -> bool {
    tab.item.as_deref() == Some(record.item_id.as_str())
        || (tab.session.is_some() && tab.session == record.session)
}

pub(crate) fn parked_or_skipped<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<ParkedDispatch>, D::Error> {
    let values = Vec::<serde_json::Value>::deserialize(deserializer).unwrap_or_default();
    Ok(values.into_iter().filter_map(|value| serde_json::from_value(value).ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worktree(path: &str, holder: Option<&str>, free: bool) -> PoolWorktree {
        PoolWorktree {
            path: path.into(),
            holder: holder.map(String::from),
            free,
        }
    }

    #[test]
    fn a_round_goes_on_in_the_pool_worktree_its_item_holds_whatever_its_state() {
        let pool = [worktree("D:/a", Some("A"), false), worktree("D:/b", Some("B"), true)];
        assert_eq!(choose("B", None, &pool), PoolChoice::Held(1));
        assert_eq!(choose("A", Some("D:/b"), &pool), PoolChoice::Held(0));
    }

    #[test]
    fn a_round_takes_the_first_free_pool_worktree_in_the_project_s_order() {
        let pool = [
            worktree("D:/c", Some("A"), false),
            worktree("D:/a", None, true),
            worktree("D:/b", Some("C"), true),
        ];
        assert_eq!(choose("D", None, &pool), PoolChoice::Take(1));
    }

    #[test]
    fn a_round_prefers_the_pool_worktree_its_item_held_last_when_that_one_is_free() {
        let pool = [worktree("D:/a", Some("A"), true), worktree("D:/tool/B", Some("B"), true)];
        assert_eq!(choose("C", Some("D:/tool/B"), &pool), PoolChoice::Take(1));
        let spelled = if cfg!(windows) { r"d:\tool\b\" } else { "D:/tool/B/" };
        assert_eq!(choose("C", Some(spelled), &pool), PoolChoice::Take(1));
        let busy = [worktree("D:/a", Some("A"), true), worktree("D:/tool/B", Some("B"), false)];
        assert_eq!(choose("C", Some("D:/tool/B"), &busy), PoolChoice::Take(0));
    }

    #[test]
    fn a_round_waits_while_every_pool_worktree_is_busy() {
        assert_eq!(choose("A", None, &[]), PoolChoice::Wait);
        let full = [worktree("D:/a", Some("A"), false), worktree("D:/b", None, false)];
        assert_eq!(choose("C", Some("D:/b"), &full), PoolChoice::Wait);
    }

    fn holder() -> WorktreeDispatch {
        serde_json::from_value(serde_json::json!({
            "boardUrl": "https://github.com/users/maui1911/projects/3",
            "itemId": "PVTI_1",
            "contentId": "I_1",
            "repository": "maui1911/CodeScope",
            "number": 589,
            "title": "Named worktrees",
            "url": "https://github.com/maui1911/CodeScope/issues/589",
            "round": "research",
            "triggerAt": "2026-11-30T09:00:00Z",
            "session": "s-research",
        }))
        .unwrap()
    }

    fn quiet() -> WorktreeSeen {
        WorktreeSeen {
            exists: true,
            ..WorktreeSeen::default()
        }
    }

    fn tab(item: Option<&str>, session: &str, free: bool) -> PoolTab {
        PoolTab {
            item: item.map(String::from),
            session: Some(session.into()),
            free,
        }
    }

    #[test]
    fn a_pool_worktree_is_free_once_nothing_of_its_holder_works_there() {
        let holder = holder();
        assert!(is_free(Some(&holder), &quiet()));
        assert!(is_free(None, &quiet()));
        let idle_own_tabs = WorktreeSeen {
            tabs: vec![tab(Some("PVTI_1"), "s-impl", true), tab(None, "s-research", true)],
            ..quiet()
        };
        assert!(is_free(Some(&holder), &idle_own_tabs), "its own idle tabs, marked or last");
        for busy in [
            WorktreeSeen { exists: false, ..quiet() },
            WorktreeSeen { taken: true, ..quiet() },
            WorktreeSeen { round_runs: true, ..quiet() },
            WorktreeSeen { changed: true, ..quiet() },
            WorktreeSeen { tabs: vec![tab(Some("PVTI_1"), "s-impl", false)], ..quiet() },
        ] {
            assert!(!is_free(Some(&holder), &busy), "{busy:?}");
        }
    }

    #[test]
    fn a_tab_a_person_opened_or_a_session_from_outside_keeps_a_pool_worktree() {
        let holder = holder();
        let shell = WorktreeSeen {
            tabs: vec![tab(None, "s-mine", true)],
            ..quiet()
        };
        assert!(!is_free(Some(&holder), &shell), "an idle shell of the person's");
        assert!(!is_free(None, &shell), "a tab on a worktree nobody holds");
        let other_item = WorktreeSeen {
            tabs: vec![tab(Some("PVTI_2"), "s-other", true)],
            ..quiet()
        };
        assert!(!is_free(Some(&holder), &other_item));
        let outside = WorktreeSeen {
            outside_sessions: 1,
            ..quiet()
        };
        assert!(!is_free(Some(&holder), &outside), "Claude Code started from a terminal");
    }

    #[test]
    fn a_parked_dispatch_this_build_can_t_read_is_left_out() {
        #[derive(Deserialize)]
        struct Row {
            #[serde(default, deserialize_with = "parked_or_skipped")]
            parked: Vec<ParkedDispatch>,
        }
        let dispatch = serde_json::to_value(holder()).unwrap();
        let json = serde_json::json!({
            "parked": [
                { "branch": "589-named", "worktree": "D:/tool/a", "dispatch": dispatch },
                { "branch": "578-pool", "pool": 1, "dispatch": dispatch },
                { "branch": "579-other", "dispatch": "unreadable" },
            ]
        });
        let row: Row = serde_json::from_value(json).unwrap();
        assert_eq!(row.parked.len(), 2);
        assert_eq!(row.parked[0].worktree.as_deref(), Some("D:/tool/a"));
        assert_eq!(row.parked[1].worktree, None, "a numbered pool worktree from 0.9.1");
        let written = serde_json::to_value(&row.parked[0]).unwrap();
        assert_eq!(serde_json::from_value::<ParkedDispatch>(written).unwrap(), row.parked[0]);
        let broken: Row = serde_json::from_value(serde_json::json!({ "parked": 3 })).unwrap();
        assert!(broken.parked.is_empty());
    }
}
