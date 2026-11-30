//! A project's pool of worktrees (ADR-0033): its dispatches take turns in a few set-up worktrees,
//! so a round starts warm instead of in a new worktree per item.

use serde::{Deserialize, Deserializer, Serialize};

use super::dispatch::WorktreeDispatch;

/// The folder of pool worktree `index`, under the project's worktree root.
pub fn pool_folder(index: u32) -> String {
    format!("pool-{index}")
}

/// An item whose pool worktree went to another item, kept on its project in `projects.json`
/// until it takes a pool worktree again or its work ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParkedDispatch {
    /// The item's local branch, checked out again in the pool worktree it takes next.
    pub branch: String,
    /// The pool worktree it held last, which it takes again when that one is free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<u32>,
    pub dispatch: WorktreeDispatch,
}

/// A pool worktree as a round that looks for one sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolWorktree {
    /// From 1 up; above the pool's size once that went down.
    pub index: u32,
    /// The board item whose dispatch it holds.
    pub holder: Option<String>,
    /// Whether another item may take it: no round of its holder runs, nothing works in its tabs
    /// and it has no uncommitted changes.
    pub free: bool,
}

/// The worktree a round takes in a pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolChoice {
    /// The pool worktree the item holds, whatever its state.
    Held(u32),
    /// A free pool worktree, which another item may hold.
    Take(u32),
    /// A new pool worktree with this number.
    Make(u32),
    /// None yet: every pool worktree is busy and the pool is full.
    Wait,
}

/// The worktree a round of `item_id` takes in `pool`, which holds at most `size` worktrees: the
/// one it holds; else `last`, the one it held last, when that one is free; else the free one
/// with the lowest number; else a new one while there are fewer than `size`. A size of 0 counts
/// as 1.
pub fn choose(item_id: &str, last: Option<u32>, pool: &[PoolWorktree], size: u32) -> PoolChoice {
    if let Some(held) = pool.iter().find(|w| w.holder.as_deref() == Some(item_id)) {
        return PoolChoice::Held(held.index);
    }
    let size = size.max(1);
    let free: Vec<&PoolWorktree> = pool.iter().filter(|w| w.free && w.index <= size).collect();
    let last_one = free.iter().find(|w| Some(w.index) == last);
    if let Some(taken) = last_one.or_else(|| free.iter().min_by_key(|w| w.index)) {
        return PoolChoice::Take(taken.index);
    }
    (1..=size)
        .find(|index| pool.iter().all(|w| w.index != *index))
        .map_or(PoolChoice::Wait, PoolChoice::Make)
}

/// The pool worktree numbered in the folder name `folder`, as [`pool_folder`] makes it.
pub fn pool_index_of(folder: &str) -> Option<u32> {
    let index: u32 = folder.strip_prefix("pool-")?.parse().ok()?;
    (index > 0 && pool_folder(index) == folder).then_some(index)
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

    fn worktree(index: u32, holder: Option<&str>, free: bool) -> PoolWorktree {
        PoolWorktree {
            index,
            holder: holder.map(String::from),
            free,
        }
    }

    #[test]
    fn a_round_goes_on_in_the_pool_worktree_its_item_holds_whatever_its_state() {
        let pool = [worktree(1, Some("A"), false), worktree(2, Some("B"), true)];
        assert_eq!(choose("B", None, &pool, 2), PoolChoice::Held(2));
        assert_eq!(choose("A", Some(2), &pool, 2), PoolChoice::Held(1));
    }

    #[test]
    fn a_round_takes_the_free_pool_worktree_with_the_lowest_number() {
        let pool = [
            worktree(3, Some("C"), true),
            worktree(1, Some("A"), false),
            worktree(2, None, true),
        ];
        assert_eq!(choose("D", None, &pool, 3), PoolChoice::Take(2));
    }

    #[test]
    fn a_round_prefers_the_pool_worktree_its_item_held_last_when_that_one_is_free() {
        let pool = [worktree(1, Some("A"), true), worktree(2, Some("B"), true)];
        assert_eq!(choose("C", Some(2), &pool, 2), PoolChoice::Take(2));
        let busy = [worktree(1, Some("A"), true), worktree(2, Some("B"), false)];
        assert_eq!(choose("C", Some(2), &busy, 2), PoolChoice::Take(1));
    }

    #[test]
    fn a_round_makes_a_new_pool_worktree_only_while_there_are_fewer_than_the_size() {
        assert_eq!(choose("A", None, &[], 2), PoolChoice::Make(1));
        let one = [worktree(1, Some("A"), false)];
        assert_eq!(choose("B", None, &one, 2), PoolChoice::Make(2));
        let gap = [worktree(2, Some("B"), false)];
        assert_eq!(choose("C", None, &gap, 2), PoolChoice::Make(1));
        let full = [worktree(1, Some("A"), false), worktree(2, Some("B"), false)];
        assert_eq!(choose("C", None, &full, 2), PoolChoice::Wait);
        assert_eq!(choose("A", None, &[], 0), PoolChoice::Make(1), "a size of 0 counts as 1");
    }

    #[test]
    fn a_pool_worktree_above_a_lowered_size_is_never_taken() {
        let pool = [worktree(1, Some("A"), false), worktree(3, Some("C"), true)];
        assert_eq!(choose("D", Some(3), &pool, 2), PoolChoice::Make(2));
        let full = [
            worktree(1, Some("A"), false),
            worktree(2, Some("B"), false),
            worktree(3, None, true),
        ];
        assert_eq!(choose("D", None, &full, 2), PoolChoice::Wait);
        assert_eq!(choose("C", None, &pool, 2), PoolChoice::Held(3), "its holder still goes on");
    }

    #[test]
    fn a_pool_folder_is_named_for_its_number() {
        assert_eq!(pool_folder(2), "pool-2");
        assert_eq!(pool_index_of("pool-2"), Some(2));
        for other in ["pool-0", "pool-02", "pool-", "pool-x", "578-pool-2", "Pool-2"] {
            assert_eq!(pool_index_of(other), None, "{other}");
        }
    }

    #[test]
    fn a_parked_dispatch_this_build_can_t_read_is_left_out() {
        #[derive(Deserialize)]
        struct Row {
            #[serde(default, deserialize_with = "parked_or_skipped")]
            parked: Vec<ParkedDispatch>,
        }
        let dispatch = serde_json::json!({
            "boardUrl": "https://github.com/users/maui1911/projects/3",
            "itemId": "PVTI_1",
            "contentId": "I_1",
            "repository": "maui1911/CodeScope",
            "number": 578,
            "title": "Pool",
            "url": "https://github.com/maui1911/CodeScope/issues/578",
            "round": "research",
            "triggerAt": "2026-11-30T09:00:00Z",
        });
        let json = serde_json::json!({
            "parked": [
                { "branch": "578-pool", "pool": 1, "dispatch": dispatch },
                { "branch": "579-other", "dispatch": "unreadable" },
            ]
        });
        let row: Row = serde_json::from_value(json).unwrap();
        assert_eq!(row.parked.len(), 1);
        assert_eq!(row.parked[0].branch, "578-pool");
        assert_eq!(row.parked[0].pool, Some(1));
        let written = serde_json::to_value(&row.parked[0]).unwrap();
        assert_eq!(serde_json::from_value::<ParkedDispatch>(written).unwrap(), row.parked[0]);
        let broken: Row = serde_json::from_value(serde_json::json!({ "parked": 3 })).unwrap();
        assert!(broken.parked.is_empty());
    }
}
