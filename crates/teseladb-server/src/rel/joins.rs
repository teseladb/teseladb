//! The ranges that were cut inside what a dropped table left are joined (007 FR-009, 032 FR-018). The catalog of SQL is in
//! its tables, so no core knows that the keys of a table are gone: whoever frees them asks Group 0 for it, and comes back
//! until none of those cuts is left.

use std::collections::{BTreeMap, BTreeSet};

use teseladb_meta::command::Group0Command;
use teseladb_types::{GroupId, NodeId};

use crate::routes::SharedRoutes;

/// A range as the routes of the node have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) group: GroupId,
    pub(crate) start: Vec<u8>,
    /// Where it ends; empty for the last one.
    pub(crate) end: Vec<u8>,
    pub(crate) core: u16,
    /// Its replicas in order: two ranges join only with the same ones.
    pub(crate) replicas: Vec<NodeId>,
}

/// The ranges that touch `[start, end)` as the routes of the node have them, in the order of their keys.
pub(crate) fn pieces(routes: &SharedRoutes, (start, end): (&[u8], &[u8])) -> Vec<Piece> {
    let mut found = Vec::new();
    let mut at = start.to_vec();
    while let Some(entry) = routes.lookup(&at) {
        let mut replicas = [entry.voters, routes.learners(entry.group)].concat();
        replicas.sort_unstable();
        // The routes change under whoever reads them: one that does not go on ends the walk.
        let last = entry.end.as_slice() <= at.as_slice()
            || (!end.is_empty() && entry.end.as_slice() >= end);
        at.clone_from(&entry.end);
        let (group, core) = (entry.group, entry.core);
        found.push(Piece { group, start: entry.start, end: entry.end, core, replicas });
        if last {
            break;
        }
    }
    found
}

/// What to ask Group 0 for so that the cuts strictly inside `[start, end)` go, and how many of them whoever freed the
/// interval comes back for. `pieces` are the ranges that touch the interval, in the order of their keys.
///
/// Two neighbours on the same core join. Group 0 takes one join of a range at a time, so of a row of cuts every other one
/// is asked for and the next pass asks for the rest. A neighbour on another core moves first, if it lies whole inside
/// the interval and so holds nothing: the right one to the core its left neighbour is on or goes to, as each range of a
/// row then follows the one before it, or else the left one to the core of the right one. A cut whose two sides reach
/// out of the interval on different cores, or with different replicas, is not counted: the rule of the small and cold
/// neighbours has it.
pub(crate) fn plan(pieces: &[Piece], (start, end): (&[u8], &[u8])) -> (Vec<Group0Command>, usize) {
    let before_end = |key: &[u8]| end.is_empty() || key < end;
    let whole = |p: &Piece| {
        p.start.as_slice() >= start
            && !p.end.is_empty()
            && (end.is_empty() || p.end.as_slice() <= end)
    };
    let (mut asks, mut left) = (Vec::new(), 0);
    // The ranges an ask of this pass already has, and where the ones that move go.
    let mut taken = BTreeSet::new();
    let mut going = BTreeMap::new();
    for pair in pieces.windows(2) {
        let [l, r] = pair else { continue };
        let cut = r.start.as_slice();
        if l.end != r.start || cut <= start || !before_end(cut) || l.replicas != r.replicas {
            continue;
        }
        let core = going.get(&l.group).copied().unwrap_or(l.core);
        let free = !taken.contains(&l.group);
        if core == r.core {
            left += 1;
            if free {
                asks.push(Group0Command::MergeRanges { left: l.group, right: r.group });
                taken.extend([l.group, r.group]);
            }
        } else if whole(r) {
            left += 1;
            asks.push(Group0Command::RelocateRange { group: r.group, core });
            taken.insert(r.group);
            going.insert(r.group, core);
        } else if whole(l) {
            left += 1;
            if free {
                asks.push(Group0Command::RelocateRange { group: l.group, core: r.core });
                taken.insert(l.group);
            }
        }
    }
    (asks, left)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A range `[start, end)` of one-byte keys on a core, with the replicas of node 1; 0 is no end.
    fn piece(group: u64, (start, end): (u8, u8), core: u16) -> Piece {
        let end = if end == 0 { Vec::new() } else { vec![end] };
        Piece { group: GroupId(group), start: vec![start], end, core, replicas: vec![NodeId(1)] }
    }

    fn merge(left: u64, right: u64) -> Group0Command {
        Group0Command::MergeRanges { left: GroupId(left), right: GroupId(right) }
    }

    fn relocate(group: u64, core: u16) -> Group0Command {
        Group0Command::RelocateRange { group: GroupId(group), core }
    }

    /// The table that went had the keys from 20 to 60.
    const GONE: (&[u8], &[u8]) = (&[20], &[60]);

    #[test]
    fn a_span_that_no_range_is_cut_inside_asks_for_nothing() {
        // Cut where it starts and where it ends: those are of its neighbours.
        let pieces = [piece(1, (1, 20), 0), piece(2, (20, 60), 0), piece(3, (60, 0), 0)];
        assert_eq!(plan(&pieces, GONE), (Vec::new(), 0));
        assert_eq!(plan(&[piece(1, (1, 0), 0)], GONE), (Vec::new(), 0));
    }

    #[test]
    fn of_a_row_of_cuts_every_other_one_is_asked_for_and_all_are_counted() {
        let pieces = [
            piece(1, (1, 30), 0),
            piece(2, (30, 40), 0),
            piece(3, (40, 50), 0),
            piece(4, (50, 55), 0),
            piece(5, (55, 0), 0),
        ];
        assert_eq!(plan(&pieces, GONE), (vec![merge(1, 2), merge(3, 4)], 4));
        // What is left after those two.
        let pieces = [piece(1, (1, 40), 0), piece(3, (40, 55), 0), piece(5, (55, 0), 0)];
        assert_eq!(plan(&pieces, GONE), (vec![merge(1, 3)], 2));
    }

    #[test]
    fn a_range_whole_inside_on_another_core_goes_where_its_left_neighbour_is_or_goes() {
        let pieces = [
            piece(1, (1, 30), 0),
            piece(2, (30, 40), 1),
            piece(3, (40, 50), 0),
            piece(4, (50, 60), 2),
            piece(5, (60, 0), 2),
        ];
        // 2 goes to the core of 1; 3 is there, and waits for 2 to come; 4 follows them, and does not stay with 5.
        assert_eq!(plan(&pieces, GONE), (vec![relocate(2, 0), relocate(4, 0)], 3));
    }

    #[test]
    fn a_range_whole_inside_goes_to_the_right_when_that_one_reaches_out_on_another_core() {
        // Cut at its start too, which is not of this span: 2 is whole inside and 3 is not.
        let pieces = [piece(1, (1, 20), 0), piece(2, (20, 40), 0), piece(3, (40, 0), 1)];
        assert_eq!(plan(&pieces, GONE), (vec![relocate(2, 1)], 1));
    }

    #[test]
    fn a_cut_between_two_that_reach_out_on_other_cores_or_with_other_replicas_is_left_alone() {
        let pieces = [piece(1, (1, 40), 0), piece(2, (40, 0), 1)];
        assert_eq!(plan(&pieces, GONE), (Vec::new(), 0));
        let other = Piece { replicas: vec![NodeId(2)], ..piece(2, (40, 0), 0) };
        assert_eq!(plan(&[piece(1, (1, 40), 0), other], GONE), (Vec::new(), 0));
    }

    #[test]
    fn a_range_that_is_already_to_join_its_left_neighbour_does_not_move_to_the_right() {
        // 2 joins 1, so it is not sent after 3, which reaches out on another core: the next pass sees what is left.
        let pieces = [
            piece(9, (1, 20), 0),
            piece(1, (20, 30), 0),
            piece(2, (30, 40), 0),
            piece(3, (40, 0), 1),
        ];
        assert_eq!(plan(&pieces, GONE), (vec![merge(1, 2)], 2));
    }
}
