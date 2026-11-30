//! Which of a group's tabs its strip shows. A hidden tab keeps its place in the group and its
//! terminal keeps running; `hidden[i]` tells whether tab `i` is out of view.

/// The shown tab that takes the place of tab `at`: the first at or after it, else the last
/// before it. `None` when the group shows no tab.
pub fn nearest_shown(hidden: &[bool], at: usize) -> Option<usize> {
    let after = hidden.iter().enumerate().skip(at).find(|&(_, &h)| !h).map(|(i, _)| i);
    after.or_else(|| hidden[..at.min(hidden.len())].iter().rposition(|&h| !h))
}

/// The shown tab after `from`, wrapping around; `from` itself when it's the only one shown.
pub fn next_shown(hidden: &[bool], from: usize) -> Option<usize> {
    let len = hidden.len();
    let from = from.min(len.checked_sub(1)?);
    (1..=len).map(|step| (from + step) % len).find(|&i| !hidden[i])
}

/// The shown tab before `from`, wrapping around; `from` itself when it's the only one shown.
pub fn prev_shown(hidden: &[bool], from: usize) -> Option<usize> {
    let len = hidden.len();
    let from = from.min(len.checked_sub(1)?);
    (1..=len).map(|step| (from + len - step) % len).find(|&i| !hidden[i])
}

/// The `n`th shown tab, counted from 0, as Ctrl+Shift+1..9 picks it.
pub fn nth_shown(hidden: &[bool], n: usize) -> Option<usize> {
    hidden.iter().enumerate().filter(|&(_, &h)| !h).nth(n).map(|(i, _)| i)
}

/// Where a tab dropped in gap `slot` of the strip lands in the group: before the `slot`th shown
/// tab, or at the end past the last one.
pub fn insert_index(hidden: &[bool], slot: usize) -> usize {
    nth_shown(hidden, slot).unwrap_or(hidden.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOWN: bool = false;
    const HIDDEN: bool = true;

    #[test]
    fn a_tab_is_its_own_nearest_when_shown() {
        assert_eq!(nearest_shown(&[SHOWN, SHOWN, SHOWN], 1), Some(1));
    }

    #[test]
    fn the_nearest_shown_tab_is_the_next_one_to_the_right() {
        assert_eq!(nearest_shown(&[SHOWN, HIDDEN, HIDDEN, SHOWN], 1), Some(3));
    }

    #[test]
    fn the_nearest_shown_tab_is_to_the_left_when_none_is_right() {
        assert_eq!(nearest_shown(&[SHOWN, SHOWN, HIDDEN, HIDDEN], 2), Some(1));
    }

    #[test]
    fn past_the_end_the_nearest_is_the_last_shown_tab() {
        assert_eq!(nearest_shown(&[SHOWN, HIDDEN], 2), Some(0));
    }

    #[test]
    fn a_group_with_every_tab_hidden_has_no_nearest() {
        assert_eq!(nearest_shown(&[HIDDEN, HIDDEN], 0), None);
        assert_eq!(nearest_shown(&[], 0), None);
    }

    #[test]
    fn next_skips_hidden_tabs_and_wraps() {
        let tabs = [SHOWN, HIDDEN, SHOWN, HIDDEN];
        assert_eq!(next_shown(&tabs, 0), Some(2));
        assert_eq!(next_shown(&tabs, 2), Some(0));
    }

    #[test]
    fn prev_skips_hidden_tabs_and_wraps() {
        let tabs = [HIDDEN, SHOWN, HIDDEN, SHOWN];
        assert_eq!(prev_shown(&tabs, 3), Some(1));
        assert_eq!(prev_shown(&tabs, 1), Some(3));
    }

    #[test]
    fn the_only_shown_tab_cycles_to_itself() {
        let tabs = [HIDDEN, SHOWN, HIDDEN];
        assert_eq!(next_shown(&tabs, 1), Some(1));
        assert_eq!(prev_shown(&tabs, 1), Some(1));
    }

    #[test]
    fn cycling_a_group_without_shown_tabs_goes_nowhere() {
        assert_eq!(next_shown(&[HIDDEN], 0), None);
        assert_eq!(prev_shown(&[], 0), None);
    }

    #[test]
    fn the_nth_shown_tab_counts_only_shown_ones() {
        let tabs = [HIDDEN, SHOWN, HIDDEN, SHOWN];
        assert_eq!(nth_shown(&tabs, 0), Some(1));
        assert_eq!(nth_shown(&tabs, 1), Some(3));
        assert_eq!(nth_shown(&tabs, 2), None);
    }

    #[test]
    fn a_drop_lands_before_the_shown_tab_of_its_gap() {
        let tabs = [SHOWN, HIDDEN, SHOWN, HIDDEN];
        assert_eq!(insert_index(&tabs, 0), 0);
        assert_eq!(insert_index(&tabs, 1), 2);
    }

    #[test]
    fn a_drop_past_the_last_shown_tab_lands_at_the_end() {
        let tabs = [SHOWN, HIDDEN, SHOWN, HIDDEN];
        assert_eq!(insert_index(&tabs, 2), 4);
        assert_eq!(insert_index(&tabs, usize::MAX), 4);
        assert_eq!(insert_index(&[HIDDEN], 0), 1);
    }
}
