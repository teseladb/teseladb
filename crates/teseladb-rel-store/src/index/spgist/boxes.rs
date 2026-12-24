//! Translated from utils/adt/geo_spgist.c of the reference (see NOTICE): the boxes as points of four dimensions, and the
//! polygons by the box around each.

use std::rc::Rc;

use teseladb_rel_core::functions::F_DIST_POLYP;
use teseladb_rel_core::ids::pg_type::{BOXOID, POLYGONOID, VOIDOID};
use teseladb_rel_core::index_support::{
    SpgAction, SpgChoose, SpgConfig, SpgInnerConsistent, SpgLeafConsistent, SpgPickSplit, SpgVisit,
    context,
};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult};

use super::points::distances_to_box;
use crate::index::geometry::{Point, Rect, at_least, at_most, less, more, order, strategy as by};
use crate::index::gist::boxes::leaf_consistent as compare;
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// The parts of the space of the boxes that a centre makes.
const QUADRANTS: usize = 16;

/// Where the low and the high ends of an axis of some boxes can be.
#[derive(Clone, Copy)]
struct Ends {
    /// The least and the most of the low ends.
    low: [f64; 2],
    /// The least and the most of the high ends.
    high: [f64; 2],
}

/// Where some boxes can be (`RectBox`).
type Space = [Ends; 2];

const EVERYWHERE: Ends =
    Ends { low: [f64::NEG_INFINITY, f64::INFINITY], high: [f64::NEG_INFINITY, f64::INFINITY] };

/// `getQuadrant`: a bit for each end of the box that is over that of the centre.
fn quadrant(centre: &Rect, new: &Rect) -> usize {
    let ends = |b: &Rect| [b.low.at[0], b.high.at[0], b.low.at[1], b.high.at[1]];
    let over = ends(new).into_iter().zip(ends(centre)).map(|(new, centre)| new > centre);
    over.fold(0, |all, over| all << 1 | usize::from(over))
}

/// `nextRectBox`.
fn below(space: &Space, centre: &Rect, quadrant: usize) -> Space {
    let mut next = *space;
    for (axis, ends) in next.iter_mut().enumerate() {
        let bits = quadrant >> (2 - 2 * axis);
        ends.low[usize::from(bits & 2 == 0)] = centre.low.at[axis];
        ends.high[usize::from(bits & 1 == 0)] = centre.high.at[axis];
    }
    next
}

/// Whether a box in a space can meet a condition.
fn can_meet(space: &Space, query: &Rect, strategy: u16) -> SqlResult<bool> {
    let both = |test: fn(&Ends, f64, f64) -> bool| {
        (0..2).all(|i| test(&space[i], query.low.at[i], query.high.at[i]))
    };
    let on = |axis: usize, test: fn(&Ends, f64, f64) -> bool| {
        test(&space[axis], query.low.at[axis], query.high.at[axis])
    };
    // `lower2D`, `overLower2D`, `higher2D` and `overHigher2D`.
    let lower = |e: &Ends, low, _| less(e.low[0], low) && less(e.high[0], low);
    let over_lower = |e: &Ends, _, high| at_most(e.low[0], high) && at_most(e.high[0], high);
    let higher = |e: &Ends, _, high| more(e.low[1], high) && more(e.high[1], high);
    let over_higher = |e: &Ends, low, _| at_least(e.low[1], low) && at_least(e.high[1], low);
    Ok(match strategy {
        by::OVERLAP => both(|e, low, high| at_least(e.high[1], low) && at_most(e.low[0], high)),
        by::CONTAINS => both(|e, low, high| at_least(e.high[1], high) && at_most(e.low[0], low)),
        by::SAME | by::CONTAINED => both(|e, low, high| {
            at_most(e.low[0], high)
                && at_least(e.low[1], low)
                && at_most(e.high[0], high)
                && at_least(e.high[1], low)
        }),
        by::LEFT => on(0, lower),
        by::OVER_LEFT => on(0, over_lower),
        by::RIGHT => on(0, higher),
        by::OVER_RIGHT => on(0, over_higher),
        by::BELOW => on(1, lower),
        by::OVER_BELOW => on(1, over_lower),
        by::ABOVE => on(1, higher),
        by::OVER_ABOVE => on(1, over_higher),
        _ => return Err(SqlError::internal(format!("unrecognized strategy: {strategy}"))),
    })
}

/// The box that holds every one of a space, to which the distances are measured.
fn around(space: &Space) -> Rect {
    Rect {
        low: Point { at: [space[0].low[0], space[1].low[0]] },
        high: Point { at: [space[0].high[1], space[1].high[1]] },
    }
}

/// `spg_box_quad_get_scankey_bbox`: the box of a condition, and whether the row has to be looked at too.
fn query(key: &ScanKey) -> SqlResult<(Rect, bool)> {
    let value = key.argument.as_ref();
    let value = value.ok_or_else(|| SqlError::internal("a condition without a value"))?;
    match key.subtype {
        BOXOID => Ok((Rect::read(value)?, false)),
        POLYGONOID => {
            let exact =
                !matches!(key.strategy, by::OVERLAP | by::SAME | by::CONTAINS | by::CONTAINED);
            Ok((Rect::of_polygon(value)?, !exact))
        }
        other => Err(SqlError::internal(format!("unrecognized scankey subtype: {other}"))),
    }
}

fn config(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgConfig>(c)?;
    let mut call = call.set();
    (call.prefix, call.label, call.can_return_data) = (BOXOID, VOIDOID, true);
    Ok(None)
}

fn config_around(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgConfig>(c)?;
    let mut call = call.set();
    (call.prefix, call.label, call.leaf) = (BOXOID, VOIDOID, BOXOID);
    Ok(None)
}

fn compress(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    Ok(Some(Rect::of_polygon(c.arg(0)?)?.datum()))
}

fn centre(prefix: Option<&Datum>) -> SqlResult<Rect> {
    Rect::read(prefix.ok_or_else(|| corrupted("a tree of an index"))?)
}

fn choose(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgChoose>(c)?;
    let mut call = call.set();
    let node = if call.inner.all_the_same {
        0
    } else {
        quadrant(&centre(call.inner.prefix.as_ref())?, &Rect::read(&call.leaf)?)
    };
    call.action = Some(SpgAction::Match { node, level_add: 0, rest: call.leaf.clone() });
    Ok(None)
}

fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgPickSplit>(c)?;
    let mut call = call.set();
    let boxes = call.datums.iter().map(Rect::read).collect::<SqlResult<Vec<_>>>()?;
    let median = |end: &dyn Fn(&Rect) -> f64| {
        let mut ends: Vec<f64> = boxes.iter().map(end).collect();
        ends.sort_by(|a, b| order(*a, *b));
        ends[ends.len() / 2]
    };
    let centre = Rect {
        low: Point { at: [median(&|b| b.low.at[0]), median(&|b| b.low.at[1])] },
        high: Point { at: [median(&|b| b.high.at[0]), median(&|b| b.high.at[1])] },
    };
    call.map = boxes.iter().map(|b| quadrant(&centre, b)).collect();
    call.prefix = Some(centre.datum());
    call.nodes = QUADRANTS;
    call.leaves = call.datums.clone();
    Ok(None)
}

fn inner_consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgInnerConsistent>(c)?;
    let mut call = call.set();
    let known = call.path.traversal.as_ref().and_then(|t| t.downcast_ref::<Space>()).copied();
    let space = known.unwrap_or([EVERYWHERE; 2]);
    let order_by = call.order_by.clone();
    let count = call.inner.labels.len();
    let visit = |node: usize, space: Space| -> SqlResult<SpgVisit> {
        Ok(SpgVisit {
            node,
            traversal: Some(Rc::new(space)),
            distances: distances_to_box(&order_by, &around(&space))?,
            ..SpgVisit::default()
        })
    };
    let mut to = Vec::new();
    if call.inner.all_the_same {
        for node in 0..count {
            to.push(visit(node, space)?);
        }
        call.visit = to;
        return Ok(None);
    }
    let centre = centre(call.inner.prefix.as_ref())?;
    let queries = call.keys.iter().map(|k| Ok((query(k)?.0, k.strategy)));
    let queries = queries.collect::<SqlResult<Vec<_>>>()?;
    for node in 0..count {
        let next = below(&space, &centre, node);
        let mut met = true;
        for (query, strategy) in &queries {
            met = met && can_meet(&next, query, *strategy)?;
        }
        if met {
            to.push(visit(node, next)?);
        }
    }
    call.visit = to;
    Ok(None)
}

fn leaf_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<SpgLeafConsistent>(c)?;
    let data = call.get().clone();
    let leaf = Rect::read(data.leaf.as_ref().ok_or_else(|| corrupted("a tree of an index"))?)?;
    let mut recheck = false;
    for key in data.keys.iter() {
        let (query, again) = query(key)?;
        recheck |= again;
        if !compare(s, &leaf, &query, key.strategy)? {
            return Ok(Some(false.into()));
        }
    }
    let mut call = call.set();
    call.recheck = recheck;
    call.value = data.leaf.filter(|_| data.return_data);
    call.distances = distances_to_box(&data.order_by, &leaf)?;
    call.recheck_distances = data.order_by.first().is_some_and(|k| k.function == F_DIST_POLYP);
    Ok(Some(true.into()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("spg_box_quad_config", config),
        ("spg_box_quad_choose", choose),
        ("spg_box_quad_picksplit", pick_split),
        ("spg_box_quad_inner_consistent", inner_consistent),
        ("spg_box_quad_leaf_consistent", leaf_consistent),
        ("spg_bbox_quad_config", config_around),
        ("spg_poly_quad_compress", compress),
    ]);
}
