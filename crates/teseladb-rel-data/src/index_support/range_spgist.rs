//! The class of ranges for SP-GiST. Translated from utils/adt/rangetypes_spgist.c of the reference (see NOTICE).
//!
//! A range is a point: its lower bound is on the horizontal axis and its upper bound on the vertical one. The prefix of a
//! tuple is a range, and its nodes have the ranges in each quadrant around it:
//!
//! ```text
//!  4 | 1
//! ---+---
//!  3 | 2
//! ```
//!
//! The empty ranges are in a fifth one, that only the root has. A tuple without prefix has two nodes: the first one for
//! the empty ranges and the other for the rest.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::{ANYRANGEOID, VOIDOID};
use teseladb_rel_core::index_support::{
    Extra, SpgAction, SpgChoose, SpgConfig, SpgInnerConsistent, SpgLeafConsistent, SpgPickSplit,
    SpgVisit, context,
};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use super::range_gist::{strategy as by, unknown};
use super::range_split::sort;
use crate::range::{self, Bound, Range, RangeInfo, ops};

/// Sets of nodes: the bit of a node is its place.
const FIRST: u8 = 0b00001;
const SECOND: u8 = 0b00010;
const THIRD: u8 = 0b00100;
const FOURTH: u8 = 0b01000;
const FIFTH: u8 = 0b10000;
const FULL: u8 = FIRST | SECOND | THIRD | FOURTH;

fn config(_: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<SpgConfig>(call)?;
    let mut data = support.set();
    (data.prefix, data.label) = (ANYRANGEOID, VOIDOID);
    (data.can_return_data, data.long_values_ok) = (true, false);
    Ok(None)
}

/// The node of a range around another.
fn quadrant(s: &mut Session, t: &RangeInfo, center: &Range, range: &Range) -> SqlResult<usize> {
    if range.empty {
        return Ok(4);
    }
    let to_right = t.compare_bounds(s, &range.lower, &center.lower)?.is_ge();
    let above = t.compare_bounds(s, &range.upper, &center.upper)?.is_ge();
    Ok(match (to_right, above) {
        (true, true) => 0,
        (true, false) => 1,
        (false, false) => 2,
        (false, true) => 3,
    })
}

fn choose(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<SpgChoose>(call)?;
    let mut data = support.set();
    let rest = data.datum.clone();
    let (node, level_add) = if data.inner.all_the_same {
        // The method says which node.
        (0, 0)
    } else {
        let (t, range) = range::take_apart(s, &rest)?;
        match &data.inner.prefix {
            None => (usize::from(!range.empty), 1),
            Some(center) => (quadrant(s, &t, &Range::from_datum(center, &t)?, &range)?, 1),
        }
    };
    data.action = Some(SpgAction::Match { node, level_add, rest });
    Ok(None)
}

fn pick_split(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<SpgPickSplit>(call)?;
    let mut data = support.set();
    let Some(first) = data.datums.first() else {
        return Err(SqlError::internal("a split of no ranges"));
    };
    let t = range::take_apart(s, first)?.0;
    let read = |value: &Datum| Range::from_datum(value, &t);
    let ranges = data.datums.iter().map(read).collect::<SqlResult<Vec<_>>>()?;
    data.leaves = data.datums.clone();
    data.labels = Vec::new();
    let full = || ranges.iter().filter(|r| !r.empty);
    let half = full().count() / 2;
    let mut middle = |bound: fn(&Range) -> &Bound| -> SqlResult<Option<Bound>> {
        let mut bounds: Vec<&Bound> = full().map(bound).collect();
        sort(s, &mut bounds, |s, a, b| t.compare_bounds(s, a, b))?;
        Ok(bounds.get(half).map(|b| (*b).clone()))
    };
    let (lower, upper) = (middle(|r| &r.lower)?, middle(|r| &r.upper)?);
    let (Some(lower), Some(upper)) = (lower, upper) else {
        // They are all empty: the rest will have a node of their own.
        (data.nodes, data.prefix) = (2, None);
        data.map = vec![0; ranges.len()];
        return Ok(None);
    };
    let center = t.plain(s, lower, upper)?;
    data.prefix = Some(center.to_datum(&t)?);
    data.nodes = if data.level == 0 { 5 } else { 4 };
    let place = |range| quadrant(s, &t, &center, range);
    data.map = ranges.iter().map(place).collect::<SqlResult<_>>()?;
    Ok(None)
}

fn argument(key: &ScanKey) -> SqlResult<&Datum> {
    key.argument.as_ref().ok_or_else(|| SqlError::internal("a condition on a range has a null"))
}

/// The nodes of a tuple without prefix that a condition leaves.
fn without_prefix(s: &mut Session, key: &ScanKey) -> SqlResult<u8> {
    let strategy = key.strategy as i16;
    let (nobody, empty, full) = (0, FIRST, SECOND);
    if strategy == by::CONTAINS_ELEMENT {
        return Ok(full);
    }
    let with_empty = range::take_apart(s, argument(key)?)?.1.empty;
    Ok(match strategy {
        by::BEFORE..=by::ADJACENT if with_empty => nobody,
        by::BEFORE..=by::ADJACENT => full,
        by::CONTAINS if with_empty => empty | full,
        by::CONTAINS => full,
        by::CONTAINED_BY if with_empty => empty,
        by::CONTAINED_BY => empty | full,
        by::EQUAL if with_empty => empty,
        by::EQUAL => full,
        _ => return Err(unknown(strategy)),
    })
}

/// Whether the bounds next to one are after another of the other side, which is the bound of a prefix.
fn next_is_after(s: &mut Session, t: &RangeInfo, bound: &Bound, center: &Bound) -> SqlResult<bool> {
    let order = t.compare_bounds(s, bound, center)?;
    // The lower bounds next to an upper one go after it, but the upper ones next to a lower one go before.
    Ok(if center.lower {
        order.is_ge() || ops::bounds_adjacent(s, t, bound, center)?
    } else {
        order.is_gt()
    })
}

/// The same, or `None` when the prefix of the tuple above has already left them out.
fn next_to(
    s: &mut Session,
    t: &RangeInfo,
    bound: &Bound,
    center: &Bound,
    above: Option<&Bound>,
) -> SqlResult<Option<bool>> {
    if let Some(above) = above {
        let wanted = next_is_after(s, t, bound, above)?;
        let went = t.compare_bounds(s, center, above)?.is_ge();
        if wanted != went {
            return Ok(None);
        }
    }
    next_is_after(s, t, bound, center).map(Some)
}

/// What the bounds of the ranges looked for are between.
#[derive(Default)]
struct Limits<'a> {
    from_lower: Option<&'a Bound>,
    to_lower: Option<&'a Bound>,
    from_upper: Option<&'a Bound>,
    to_upper: Option<&'a Bound>,
    /// The limits themselves are not looked for.
    exclusive: bool,
}

impl Limits<'_> {
    fn nodes(&self, s: &mut Session, t: &RangeInfo, center: &Range) -> SqlResult<u8> {
        let mut nodes = FULL | FIFTH;
        // A bound of the center that is not before the limit leaves nothing after it, and the other way round.
        let too_far = |s: &mut Session, center: &Bound, limit: &Bound| -> SqlResult<bool> {
            let order = t.compare_bounds(s, center, limit)?;
            Ok(order.is_gt() || self.exclusive && order.is_eq())
        };
        if let Some(limit) = self.from_lower
            && t.compare_bounds(s, &center.lower, limit)?.is_le()
        {
            nodes &= FIRST | SECOND | FIFTH;
        }
        if let Some(limit) = self.to_lower
            && too_far(s, &center.lower, limit)?
        {
            nodes &= THIRD | FOURTH | FIFTH;
        }
        if let Some(limit) = self.from_upper
            && t.compare_bounds(s, &center.upper, limit)?.is_le()
        {
            nodes &= FIRST | FOURTH | FIFTH;
        }
        if let Some(limit) = self.to_upper
            && too_far(s, &center.upper, limit)?
        {
            nodes &= SECOND | THIRD | FIFTH;
        }
        Ok(nodes)
    }
}

/// The nodes around a prefix that a condition leaves.
fn around(
    s: &mut Session,
    t: &RangeInfo,
    key: &ScanKey,
    center: &Range,
    above: Option<&Range>,
) -> SqlResult<u8> {
    let (mut strategy, value) = (key.strategy as i16, argument(key)?);
    let query = if strategy == by::CONTAINS_ELEMENT {
        strategy = by::CONTAINS;
        let bound = |lower| Bound { value: Some(value.clone()), inclusive: true, lower };
        Range { empty: false, lower: bound(true), upper: bound(false), ..Range::empty(t.type_oid) }
    } else {
        Range::from_datum(value, t)?
    };
    let (lower, upper) = (Some(&query.lower), Some(&query.upper));
    let none = Limits::default();
    let limits = match strategy {
        // Only these ones have something to do with the empty ranges.
        by::CONTAINS if query.empty => return Ok(FULL | FIFTH),
        by::CONTAINED_BY if query.empty => return Ok(FIFTH),
        by::EQUAL => return Ok(1 << quadrant(s, t, center, &query)?),
        by::BEFORE..=by::ADJACENT if query.empty => return Ok(0),
        by::BEFORE => Limits { to_upper: lower, exclusive: true, ..none },
        by::OVERLEFT => Limits { to_upper: upper, ..none },
        by::OVERLAPS => Limits { to_lower: upper, from_upper: lower, ..none },
        by::OVERRIGHT => Limits { from_lower: lower, ..none },
        by::AFTER => Limits { from_lower: upper, exclusive: true, ..none },
        by::ADJACENT => {
            let uppers = next_to(s, t, &query.lower, &center.upper, above.map(|r| &r.upper))?;
            let lowers = next_to(s, t, &query.upper, &center.lower, above.map(|r| &r.lower))?;
            let uppers = uppers.map_or(0, |up| if up { FIRST | FOURTH } else { SECOND | THIRD });
            let lowers = lowers.map_or(0, |on| if on { FIRST | SECOND } else { THIRD | FOURTH });
            return Ok(uppers | lowers);
        }
        by::CONTAINS => Limits { to_lower: lower, from_upper: upper, ..none },
        by::CONTAINED_BY => Limits { from_lower: lower, to_upper: upper, ..none },
        _ => return Err(unknown(strategy)),
    };
    let nodes = limits.nodes(s, t, center)?;
    Ok(if strategy == by::CONTAINED_BY { nodes } else { nodes & FULL })
}

fn inner_consistent(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<SpgInnerConsistent>(call)?;
    let mut data = support.set();
    let mut nodes = u8::MAX;
    let mut traversal: Extra = None;
    if data.inner.all_the_same {
        // All of them.
    } else if let Some(prefix) = &data.inner.prefix {
        let (t, center) = range::take_apart(s, prefix)?;
        let above = data.path.traversal.as_ref().and_then(|r| r.downcast_ref::<Range>());
        for key in data.keys.iter() {
            nodes &= around(s, &t, key, &center, above)?;
            if nodes == 0 {
                break;
            }
        }
        if data.keys.iter().any(|key| key.strategy as i16 == by::ADJACENT) {
            traversal = Some(Rc::new(center));
        }
    } else {
        for key in data.keys.iter() {
            nodes &= without_prefix(s, key)?;
            if nodes == 0 {
                break;
            }
        }
    }
    let every = data.inner.all_the_same;
    let is_left = |node: &usize| every || nodes >> node & 1 != 0;
    let visit = |node| SpgVisit { node, traversal: traversal.clone(), ..SpgVisit::default() };
    data.visit = (0..data.inner.labels.len()).filter(is_left).map(visit).collect();
    Ok(None)
}

fn leaf_meets(s: &mut Session, t: &RangeInfo, leaf: &Range, key: &ScanKey) -> SqlResult<bool> {
    let (strategy, value) = (key.strategy as i16, argument(key)?);
    if strategy == by::CONTAINS_ELEMENT {
        return ops::contains_value(s, t, leaf, value);
    }
    let query = Range::from_datum(value, t)?;
    match strategy {
        by::BEFORE => ops::is_before(s, t, leaf, &query),
        by::OVERLEFT => ops::ends_within(s, t, leaf, &query),
        by::OVERLAPS => ops::overlaps(s, t, leaf, &query),
        by::OVERRIGHT => ops::starts_within(s, t, leaf, &query),
        by::AFTER => ops::is_after(s, t, leaf, &query),
        by::ADJACENT => ops::adjacent(s, t, leaf, &query),
        by::CONTAINS => ops::contains(s, t, leaf, &query),
        by::CONTAINED_BY => ops::contains(s, t, &query, leaf),
        by::EQUAL => ops::equal(s, t, leaf, &query),
        _ => Err(unknown(strategy)),
    }
}

fn leaf_consistent(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let support = context::<SpgLeafConsistent>(call)?;
    let mut data = support.set();
    let leaf = data.leaf.clone();
    let leaf = leaf.ok_or_else(|| SqlError::internal("a leaf of ranges has a null"))?;
    let (t, range) = range::take_apart(s, &leaf)?;
    (data.recheck, data.value) = (false, Some(leaf));
    for key in data.keys.iter() {
        if !leaf_meets(s, &t, &range, key)? {
            return Ok(Some(false.into()));
        }
    }
    Ok(Some(true.into()))
}

/// Adds the functions of the class.
pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("spg_range_quad_config", config),
        ("spg_range_quad_choose", choose),
        ("spg_range_quad_picksplit", pick_split),
        ("spg_range_quad_inner_consistent", inner_consistent),
        ("spg_range_quad_leaf_consistent", leaf_consistent),
    ]);
}
