//! Translated from access/spgist/spgquadtreeproc.c, spgkdtreeproc.c and spgproc.c of the reference (see NOTICE): the
//! points by the quadrant they are in around a centre, or by the side of a line.

use teseladb_rel_core::ids::pg_type::{FLOAT8OID, POINTOID, VOIDOID};
use teseladb_rel_core::index_support::{
    SpgAction, SpgChoose, SpgConfig, SpgInnerConsistent, SpgLeafConsistent, SpgPath, SpgPickSplit,
    SpgVisit, context,
};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use crate::index::geometry::{Point, Rect, between, less, more, near, order, strategy as by};
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

const X: usize = 0;
const Y: usize = 1;

fn config(c: &FnCall<'_>, prefix: teseladb_rel_core::Oid) -> Result {
    let call = context::<SpgConfig>(c)?;
    let mut call = call.set();
    (call.prefix, call.label, call.can_return_data) = (prefix, VOIDOID, true);
    Ok(None)
}

/// The strategy of a condition, without the numbers it had before.
fn strategy(key: &ScanKey) -> u16 {
    match key.strategy {
        by::OLD_BELOW => by::BELOW,
        by::OLD_ABOVE => by::ABOVE,
        strategy => strategy,
    }
}

fn unrecognized(key: &ScanKey) -> SqlError {
    SqlError::internal(format!("unrecognized strategy number: {}", key.strategy))
}

fn argument(key: &ScanKey) -> SqlResult<&Datum> {
    key.argument.as_ref().ok_or_else(|| SqlError::internal("a condition without a value"))
}

fn prefix(prefix: Option<&Datum>) -> SqlResult<&Datum> {
    prefix.ok_or_else(|| corrupted("a tree of an index"))
}

/// `getAxisSide`.
fn side(at: f64, centre: f64) -> SqlResult<i8> {
    if near(at, centre) {
        Ok(0)
    } else if more(at, centre) {
        Ok(1)
    } else if less(at, centre) {
        Ok(-1)
    } else {
        // The first test rounds a difference, and the others a sum.
        at.partial_cmp(&centre)
            .map(|o| o as i8)
            .ok_or_else(|| SqlError::internal("getQuadrant: impossible case"))
    }
}

/// `getQuadrant`, from 1. Those on an axis are in the first of the two.
fn quadrant(centre: Point, point: Point) -> SqlResult<usize> {
    let (above, below) = (more(point.at[Y], centre.at[Y]), less(point.at[Y], centre.at[Y]));
    let (right, left) = (more(point.at[X], centre.at[X]), less(point.at[X], centre.at[X]));
    let (level, upright) = (near(point.at[Y], centre.at[Y]), near(point.at[X], centre.at[X]));
    if (above || level) && (right || upright) {
        return Ok(1);
    }
    if below && (right || upright) {
        return Ok(2);
    }
    if (below || level) && left {
        return Ok(3);
    }
    if above && left {
        return Ok(4);
    }
    let (x, y) = (side(point.at[X], centre.at[X])?, side(point.at[Y], centre.at[Y])?);
    Ok(match (x >= 0, y) {
        (true, 0..) => 1,
        (true, _) => 2,
        (false, ..=0) => 3,
        (false, _) => 4,
    })
}

/// `getQuadrantArea`.
fn quadrant_area(all: &Rect, centre: Point, quadrant: usize) -> Rect {
    let mut area = *all;
    let right = matches!(quadrant, 1 | 2);
    let above = matches!(quadrant, 1 | 4);
    for (axis, over) in [(X, right), (Y, above)] {
        if over {
            area.low.at[axis] = centre.at[axis]
        } else {
            area.high.at[axis] = centre.at[axis]
        }
    }
    area
}

/// The box a path is in.
fn area(path: &SpgPath) -> Rect {
    let known = path.traversal.as_ref().and_then(|t| t.downcast_ref::<Rect>()).copied();
    let infinite = |n: f64| Point { at: [n; 2] };
    known.unwrap_or(Rect { high: infinite(f64::INFINITY), low: infinite(f64::NEG_INFINITY) })
}

/// `point_box_distance`.
fn to_box(point: Point, area: &Rect) -> f64 {
    if point.at.iter().chain(&area.low.at).any(|n| n.is_nan()) {
        return f64::NAN;
    }
    let beside = |axis: usize| {
        let at = point.at[axis];
        if at < area.low.at[axis] {
            area.low.at[axis] - at
        } else if at > area.high.at[axis] {
            at - area.high.at[axis]
        } else {
            0.0
        }
    };
    beside(X).hypot(beside(Y))
}

/// `spg_key_orderbys_distances` of what is not a leaf.
pub fn distances_to_box(order_by: &[ScanKey], area: &Rect) -> SqlResult<Vec<f64>> {
    order_by.iter().map(|k| Ok(to_box(Point::read(argument(k)?)?, area))).collect()
}

/// A node to go to, with the box it is in when the scan has an order.
fn visit(node: usize, level_add: i32, area: Rect, order_by: &[ScanKey]) -> SqlResult<SpgVisit> {
    let mut visit = SpgVisit { node, level_add, ..SpgVisit::default() };
    if !order_by.is_empty() {
        visit.distances = distances_to_box(order_by, &area)?;
        visit.traversal = Some(std::rc::Rc::new(area));
    }
    Ok(visit)
}

fn quad_choose(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgChoose>(c)?;
    let mut call = call.set();
    let node = if call.inner.all_the_same {
        0
    } else {
        let centre = Point::read(prefix(call.inner.prefix.as_ref())?)?;
        quadrant(centre, Point::read(&call.datum)?)? - 1
    };
    call.action = Some(SpgAction::Match { node, level_add: 0, rest: call.datum.clone() });
    Ok(None)
}

fn quad_pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgPickSplit>(c)?;
    let mut call = call.set();
    let points = call.datums.iter().map(Point::read).collect::<SqlResult<Vec<_>>>()?;
    // The average.
    let of = |axis: usize| points.iter().map(|p| p.at[axis]).sum::<f64>() / points.len() as f64;
    let centre = Point { at: [of(X), of(Y)] };
    let node = |p: &Point| quadrant(centre, *p).map(|q| q - 1);
    call.map = points.iter().map(node).collect::<SqlResult<_>>()?;
    call.prefix = Some(centre.datum());
    call.nodes = 4;
    call.leaves = call.datums.clone();
    Ok(None)
}

/// `box_contain_pt`, which is exact.
fn holds(area: &Rect, point: Point) -> bool {
    (0..2).all(|i| {
        order(area.high.at[i], point.at[i]).is_ge() && order(area.low.at[i], point.at[i]).is_le()
    })
}

fn quad_inner_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgInnerConsistent>(c)?;
    let mut call = call.set();
    let (all, order_by) = (area(&call.path), call.order_by.clone());
    if call.inner.all_the_same {
        let nodes = 0..call.inner.labels.len();
        call.visit = nodes.map(|n| visit(n, 0, all, &order_by)).collect::<SqlResult<_>>()?;
        return Ok(None);
    }
    let centre = Point::read(prefix(call.inner.prefix.as_ref())?)?;
    let mut which = vec![1, 2, 3, 4];
    for key in call.keys.iter() {
        let query = argument(key)?;
        let strategy = strategy(key);
        if strategy == by::CONTAINED {
            let query = Rect::read(query)?;
            if !holds(&query, centre) {
                let mut corners = Vec::new();
                for x in [query.low.at[X], query.high.at[X]] {
                    for y in [query.low.at[Y], query.high.at[Y]] {
                        corners.push(quadrant(centre, Point { at: [x, y] })?);
                    }
                }
                which.retain(|q| corners.contains(q));
            }
            continue;
        }
        let query = Point::read(query)?;
        let keep: [usize; 2] = match strategy {
            by::LEFT if more(centre.at[X], query.at[X]) => [3, 4],
            by::RIGHT if less(centre.at[X], query.at[X]) => [1, 2],
            by::BELOW if more(centre.at[Y], query.at[Y]) => [2, 3],
            by::ABOVE if less(centre.at[Y], query.at[Y]) => [1, 4],
            by::LEFT | by::RIGHT | by::BELOW | by::ABOVE => continue,
            by::SAME => {
                let one = quadrant(centre, query)?;
                which.retain(|q| *q == one);
                continue;
            }
            _ => return Err(unrecognized(key)),
        };
        which.retain(|q| keep.contains(q));
    }
    let to = |q: usize| visit(q - 1, 1, quadrant_area(&all, centre, q), &order_by);
    call.visit = which.into_iter().map(to).collect::<SqlResult<_>>()?;
    Ok(None)
}

/// `point_eq`.
fn same(a: Point, b: Point) -> bool {
    if a.at.iter().chain(&b.at).any(|n| n.is_nan()) {
        return (0..2).all(|i| order(a.at[i], b.at[i]).is_eq());
    }
    (0..2).all(|i| near(a.at[i], b.at[i]))
}

fn leaf_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgLeafConsistent>(c)?;
    let leaf = call.get().leaf.clone().ok_or_else(|| corrupted("a tree of an index"))?;
    let point = Point::read(&leaf)?;
    let (keys, order_by) = (call.get().keys.clone(), call.get().order_by.clone());
    for key in keys.iter() {
        let query = argument(key)?;
        let strategy = strategy(key);
        let met = if strategy == by::CONTAINED {
            holds(&Rect::read(query)?, point)
        } else {
            let query = Point::read(query)?;
            match strategy {
                by::LEFT => less(point.at[X], query.at[X]),
                by::RIGHT => more(point.at[X], query.at[X]),
                by::SAME => same(point, query),
                by::BELOW => less(point.at[Y], query.at[Y]),
                by::ABOVE => more(point.at[Y], query.at[Y]),
                _ => return Err(unrecognized(key)),
            }
        };
        if !met {
            return Ok(Some(false.into()));
        }
    }
    let mut distances = Vec::with_capacity(order_by.len());
    for key in order_by.iter() {
        distances.push(between(s, Point::read(argument(key)?)?, point)?);
    }
    let mut call = call.set();
    (call.recheck, call.value, call.distances) = (false, Some(leaf), distances);
    Ok(Some(true.into()))
}

/// The axis that splits a level of a k-d tree.
fn axis(level: i32) -> usize {
    if level % 2 != 0 { X } else { Y }
}

fn kd_choose(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgChoose>(c)?;
    let mut call = call.set();
    if call.inner.all_the_same {
        return Err(SqlError::internal("allTheSame should not occur for k-d trees"));
    }
    let line = prefix(call.inner.prefix.as_ref())?.as_f64()?;
    let point = Point::read(&call.datum)?;
    let node = usize::from(line <= point.at[axis(call.level)] || line.is_nan());
    call.action = Some(SpgAction::Match { node, level_add: 1, rest: call.datum.clone() });
    Ok(None)
}

fn kd_pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgPickSplit>(c)?;
    let mut call = call.set();
    let axis = axis(call.level);
    let mut sorted = Vec::with_capacity(call.datums.len());
    for (i, datum) in call.datums.iter().enumerate() {
        sorted.push((Point::read(datum)?.at[axis], i));
    }
    sorted.sort_by(|a, b| order(a.0, b.0));
    // Those on the line can be on both sides, which keeps the tree balanced.
    let middle = sorted.len() / 2;
    call.prefix = sorted.get(middle).map(|m| m.0.into());
    call.nodes = 2;
    let mut map = vec![0; sorted.len()];
    sorted[middle..].iter().for_each(|(_, i)| map[*i] = 1);
    call.map = map;
    call.leaves = call.datums.clone();
    Ok(None)
}

fn kd_inner_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgInnerConsistent>(c)?;
    let mut call = call.set();
    if call.inner.all_the_same {
        return Err(SqlError::internal("allTheSame should not occur for k-d trees"));
    }
    let line = prefix(call.inner.prefix.as_ref())?.as_f64()?;
    let (axis, all) = (axis(call.path.level), area(&call.path));
    let (mut low, mut high) = (true, true);
    for key in call.keys.iter() {
        let query = argument(key)?;
        // What the condition says of this axis: the least and the most of the rows that meet it.
        let (least, most) = match strategy(key) {
            by::CONTAINED => {
                let query = Rect::read(query)?;
                (Some(query.low.at[axis]), Some(query.high.at[axis]))
            }
            strategy => {
                let at = Some(Point::read(query)?.at[axis]);
                match strategy {
                    by::SAME => (at, at),
                    by::LEFT | by::BELOW if (strategy == by::LEFT) == (axis == X) => (None, at),
                    by::RIGHT | by::ABOVE if (strategy == by::RIGHT) == (axis == X) => (at, None),
                    by::LEFT | by::RIGHT | by::BELOW | by::ABOVE => (None, None),
                    _ => return Err(unrecognized(key)),
                }
            }
        };
        if most.is_some_and(|m| less(m, line)) {
            high = false;
        } else if least.is_some_and(|l| more(l, line)) {
            low = false;
        }
    }
    let mut areas = [all; 2];
    areas[0].high.at[axis] = line;
    areas[1].low.at[axis] = line;
    let mut to = Vec::new();
    for (node, area) in areas.into_iter().enumerate().filter(|(n, _)| [low, high][*n]) {
        to.push(visit(node, 1, area, &call.order_by)?);
    }
    call.visit = to;
    Ok(None)
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("spg_quad_config", |_, c| config(c, POINTOID)),
        ("spg_quad_choose", quad_choose),
        ("spg_quad_picksplit", quad_pick_split),
        ("spg_quad_inner_consistent", quad_inner_consistent),
        ("spg_quad_leaf_consistent", leaf_consistent),
        ("spg_kd_config", |_, c| config(c, FLOAT8OID)),
        ("spg_kd_choose", kd_choose),
        ("spg_kd_picksplit", kd_pick_split),
        ("spg_kd_inner_consistent", kd_inner_consistent),
    ]);
}
