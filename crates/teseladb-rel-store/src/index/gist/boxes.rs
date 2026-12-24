//! Translated from access/gist/gistproc.c of the reference (see NOTICE): the classes of operators of the boxes, the
//! points, the polygons and the circles, whose keys are boxes.

use teseladb_rel_core::functions as f;
use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult};

use crate::index::geometry::{
    Point, Rect, at_least, at_most, between, less, minus, more, near, order, strategy as by,
};
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// The least part of the entries that goes to each side of a split.
const LIMIT_RATIO: f64 = 0.3;
/// `GeoStrategyNumberOffset`: each type on the right has its strategies after so many.
const GROUP: u16 = 20;

fn unrecognized(strategy: u16) -> SqlError {
    SqlError::internal(format!("unrecognized strategy number: {strategy}"))
}

/// `box_penalty`: how much a box grows to hold another.
fn growth(original: &Rect, new: &Rect) -> SqlResult<f64> {
    minus(original.with(new).size()?, original.size()?)
}

fn ask(s: &mut Session, function: Oid, a: Datum, b: Datum) -> SqlResult<bool> {
    let answer = s.call(function, Oid::INVALID, &[Some(a), Some(b)])?;
    answer.map_or(Ok(false), |a| a.as_bool())
}

/// `gist_box_leaf_consistent`.
pub fn leaf_consistent(
    s: &mut Session,
    key: &Rect,
    query: &Rect,
    strategy: u16,
) -> SqlResult<bool> {
    let function = match strategy {
        by::LEFT => f::F_BOX_LEFT,
        by::OVER_LEFT => f::F_BOX_OVERLEFT,
        by::OVERLAP => f::F_BOX_OVERLAP,
        by::OVER_RIGHT => f::F_BOX_OVERRIGHT,
        by::RIGHT => f::F_BOX_RIGHT,
        by::SAME => f::F_BOX_SAME,
        by::CONTAINS => f::F_BOX_CONTAIN,
        by::CONTAINED => f::F_BOX_CONTAINED,
        by::OVER_BELOW => f::F_BOX_OVERBELOW,
        by::BELOW => f::F_BOX_BELOW,
        by::ABOVE => f::F_BOX_ABOVE,
        by::OVER_ABOVE => f::F_BOX_OVERABOVE,
        _ => return Err(unrecognized(strategy)),
    };
    ask(s, function, key.datum(), query.datum())
}

/// `rtree_internal_consistent`: whether a box inside `key` can meet the condition.
pub fn internal_consistent(
    s: &mut Session,
    key: &Rect,
    query: &Rect,
    strategy: u16,
) -> SqlResult<bool> {
    let (function, wanted) = match strategy {
        by::LEFT => (f::F_BOX_OVERRIGHT, false),
        by::OVER_LEFT => (f::F_BOX_RIGHT, false),
        by::OVERLAP | by::CONTAINED => (f::F_BOX_OVERLAP, true),
        by::OVER_RIGHT => (f::F_BOX_LEFT, false),
        by::RIGHT => (f::F_BOX_OVERLEFT, false),
        by::SAME | by::CONTAINS => (f::F_BOX_CONTAIN, true),
        by::OVER_BELOW => (f::F_BOX_ABOVE, false),
        by::BELOW => (f::F_BOX_OVERABOVE, false),
        by::ABOVE => (f::F_BOX_OVERBELOW, false),
        by::OVER_ABOVE => (f::F_BOX_BELOW, false),
        _ => return Err(unrecognized(strategy)),
    };
    Ok(ask(s, function, key.datum(), query.datum())? == wanted)
}

fn strategy(c: &FnCall<'_>) -> SqlResult<u16> {
    Ok(c.arg(2)?.as_i16()? as u16)
}

/// The box of the entry and whether it is of a row.
fn entry(c: &FnCall<'_>) -> SqlResult<(Rect, bool)> {
    let call = context::<GistConsistent>(c)?;
    let call = call.get();
    Ok((Rect::read(&call.key)?, call.leaf))
}

fn answer(c: &FnCall<'_>, answer: bool, recheck: bool) -> Result {
    context::<GistConsistent>(c)?.set().recheck = recheck;
    Ok(Some(answer.into()))
}

fn box_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let ((key, leaf), query, strategy) = (entry(c)?, Rect::read(c.arg(1)?)?, strategy(c)?);
    let met = if leaf {
        leaf_consistent(s, &key, &query, strategy)?
    } else {
        internal_consistent(s, &key, &query, strategy)?
    };
    answer(c, met, false)
}

fn poly_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let ((key, _), query, strategy) = (entry(c)?, Rect::of_polygon(c.arg(1)?)?, strategy(c)?);
    let met = internal_consistent(s, &key, &query, strategy)?;
    answer(c, met, true)
}

fn circle_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let ((key, _), query, strategy) = (entry(c)?, Rect::of_circle(c.arg(1)?)?, strategy(c)?);
    let met = internal_consistent(s, &key, &query, strategy)?;
    answer(c, met, true)
}

/// Changes the key of a row for the box around it.
fn compress(c: &FnCall<'_>, of: fn(&Datum) -> SqlResult<Rect>) -> Result {
    let call = context::<GistEntry>(c)?;
    let mut call = call.set();
    if call.leaf {
        call.key = of(&call.key)?.datum();
    }
    Ok(None)
}

fn point_fetch(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistEntry>(c)?;
    let mut call = call.set();
    call.key = Rect::read(&call.key)?.high.datum();
    Ok(None)
}

fn boxes(entries: &[Datum]) -> SqlResult<Vec<Rect>> {
    entries.iter().map(Rect::read).collect()
}

/// The box that holds some, which are one at least.
fn around<'a>(mut boxes: impl Iterator<Item = &'a Rect>) -> SqlResult<Rect> {
    let first = *boxes.next().ok_or_else(|| corrupted("a tree of an index"))?;
    Ok(boxes.fold(first, |all, b| all.with(b)))
}

fn union(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let boxes = boxes(&context::<GistUnion>(c)?.get().entries)?;
    Ok(Some(around(boxes.iter())?.datum()))
}

fn penalty(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistPenalty>(c)?;
    let mut call = call.set();
    call.penalty = growth(&Rect::read(&call.original)?, &Rect::read(&call.new)?)? as f32;
    Ok(None)
}

fn same(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (a, b) = (Rect::read(c.arg(0)?)?, Rect::read(c.arg(1)?)?);
    let mut each = [(a.low, b.low), (a.high, b.high)].into_iter();
    let same = each.all(|(a, b)| (0..2).all(|i| order(a.at[i], b.at[i]).is_eq()));
    context::<GistSame>(c)?.set().same = same;
    Ok(None)
}

/// The best split found so far (`ConsiderSplitContext`).
struct Best {
    left_upper: f64,
    right_lower: f64,
    ratio: f32,
    overlap: f32,
    side: usize,
    range: f64,
}

/// `g_box_consider_split`.
fn consider(
    best: &mut Option<Best>,
    all: &Rect,
    (side, count): (usize, usize),
    (right_lower, least_left): (f64, usize),
    (left_upper, most_left): (f64, usize),
) -> SqlResult<()> {
    // As even as it can be: the entries that go in either side make it up.
    let left = if least_left >= count.div_ceil(2) { least_left } else { most_left.min(count / 2) };
    let ratio = left.min(count - left) as f32 / count as f32;
    if f64::from(ratio) <= LIMIT_RATIO {
        return Ok(());
    }
    let range = minus(all.high.at[side], all.low.at[side])?;
    let shared = minus(left_upper, right_lower)?;
    if range == 0.0 && !shared.is_nan() {
        return Err(SqlError::new(teseladb_rel_core::states::DIVISION_BY_ZERO, "division by zero"));
    }
    let overlap = (shared / range) as f32;
    let better = match best {
        None => true,
        Some(b) if b.side == side => overlap < b.overlap || overlap == b.overlap && ratio > b.ratio,
        Some(b) => {
            let (now, then) = (overlap.max(0.0), b.overlap.max(0.0));
            now < then || range > b.range && now <= then
        }
    };
    if better {
        *best = Some(Best { left_upper, right_lower, ratio, overlap, side, range });
    }
    Ok(())
}

/// The best split along a side.
fn consider_side(
    best: &mut Option<Best>,
    all: &Rect,
    boxes: &[Rect],
    side: usize,
) -> SqlResult<()> {
    let count = boxes.len();
    let mut lower: Vec<(f64, f64)> =
        boxes.iter().map(|b| (b.low.at[side], b.high.at[side])).collect();
    let mut upper = lower.clone();
    lower.sort_by(|a, b| order(a.0, b.0));
    upper.sort_by(|a, b| order(a.1, b.1));
    // The lower end of the right side goes up, and the upper end of the left one is the least it can be.
    let (mut i, mut j) = (0, 0);
    let (mut right_lower, mut left_upper) = (lower[0].0, upper[0].0);
    loop {
        while i < count && order(right_lower, lower[i].0).is_eq() {
            if order(left_upper, lower[i].1).is_lt() {
                left_upper = lower[i].1;
            }
            i += 1;
        }
        if i >= count {
            break;
        }
        right_lower = lower[i].0;
        while j < count && order(upper[j].1, left_upper).is_le() {
            j += 1;
        }
        consider(best, all, (side, count), (right_lower, i), (left_upper, j))?;
    }
    // The upper end of the left side goes down. `i` and `j` are how many are left.
    let (mut i, mut j) = (count, count);
    let (mut right_lower, mut left_upper) = (lower[count - 1].1, upper[count - 1].1);
    loop {
        while j > 0 && order(left_upper, upper[j - 1].1).is_eq() {
            if order(right_lower, upper[j - 1].0).is_gt() {
                right_lower = upper[j - 1].0;
            }
            j -= 1;
        }
        if j == 0 {
            break;
        }
        left_upper = upper[j - 1].1;
        while i > 0 && order(lower[i - 1].0, right_lower).is_ge() {
            i -= 1;
        }
        consider(best, all, (side, count), (right_lower, i), (left_upper, j))?;
    }
    Ok(())
}

/// A side of a split as it fills.
#[derive(Default)]
struct Half {
    places: Vec<usize>,
    all: Option<Rect>,
}

impl Half {
    fn place(&mut self, at: usize, new: &Rect) {
        self.places.push(at);
        self.all = Some(self.all.map_or(*new, |all| all.with(new)));
    }

    fn growth(&self, new: &Rect) -> SqlResult<f64> {
        growth(&self.all.unwrap_or_default(), new)
    }
}

/// `gist_box_picksplit`.
fn split(boxes: &[Rect]) -> SqlResult<(Half, Half)> {
    let (mut left, mut right) = (Half::default(), Half::default());
    let all = around(boxes.iter())?;
    let mut best = None;
    for side in 0..2 {
        consider_side(&mut best, &all, boxes, side)?;
    }
    let Some(best) = best else {
        // `fallbackSplit`.
        for (i, new) in boxes.iter().enumerate() {
            if i < boxes.len() / 2 { left.place(i, new) } else { right.place(i, new) }
        }
        return Ok((left, right));
    };
    let mut either = Vec::new();
    for (i, new) in boxes.iter().enumerate() {
        if order(new.high.at[best.side], best.left_upper).is_gt() {
            right.place(i, new);
        } else if order(new.low.at[best.side], best.right_lower).is_ge() {
            either.push(i);
        } else {
            left.place(i, new);
        }
    }
    // Those that go in either side, the ones that matter the least first.
    let least = (LIMIT_RATIO * boxes.len() as f64).ceil() as usize;
    let mut costs = Vec::with_capacity(either.len());
    for i in either {
        let difference = minus(left.growth(&boxes[i])?, right.growth(&boxes[i])?)?;
        costs.push((difference.abs(), i));
    }
    costs.sort_by(|a, b| order(a.0, b.0));
    for (done, (_, i)) in costs.iter().enumerate() {
        let (new, rest) = (&boxes[*i], costs.len() - done);
        let to_left = if left.places.len() + rest <= least {
            true
        } else if right.places.len() + rest <= least {
            false
        } else {
            left.growth(new)? < right.growth(new)?
        };
        if to_left { left.place(*i, new) } else { right.place(*i, new) }
    }
    Ok((left, right))
}

fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistSplit>(c)?;
    let mut call = call.set();
    let (left, right) = split(&boxes(&call.entries)?)?;
    call.left_key = left.all.map(|b| b.datum());
    call.right_key = right.all.map(|b| b.datum());
    (call.left, call.right) = (left.places, right.places);
    Ok(None)
}

/// `gist_point_consistent_internal`.
fn point_consistent_internal(
    strategy: u16,
    leaf: bool,
    key: &Rect,
    query: Point,
) -> SqlResult<bool> {
    let ([x, y], [left, bottom], [right, top]) = (query.at, key.low.at, key.high.at);
    Ok(match strategy {
        by::LEFT => less(left, x),
        by::RIGHT => more(right, x),
        by::ABOVE => more(top, y),
        by::BELOW => less(bottom, y),
        by::SAME if leaf => near(left, x) && near(bottom, y),
        by::SAME => {
            at_most(x, right) && at_least(x, left) && at_most(y, top) && at_least(y, bottom)
        }
        _ => return Err(unrecognized(strategy)),
    })
}

fn point_consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let (key, leaf) = entry(c)?;
    let strategy = match strategy(c)? {
        by::OLD_BELOW => by::BELOW,
        by::OLD_ABOVE => by::ABOVE,
        strategy => strategy,
    };
    let query = c.arg(1)?;
    match strategy / GROUP {
        0 => {
            let query = Point::read(query)?;
            answer(c, point_consistent_internal(strategy, leaf, &key, query)?, false)
        }
        1 => {
            // Without tolerance, as the operator of the point and the box.
            let query = Rect::read(query)?;
            let within =
                |i: usize| key.high.at[i] >= query.low.at[i] && key.low.at[i] <= query.high.at[i];
            answer(c, within(0) && within(1), false)
        }
        group @ (2 | 3) => {
            let (around, contains) = if group == 2 {
                (Rect::of_polygon(query)?, f::F_POLY_CONTAIN_PT)
            } else {
                (Rect::of_circle(query)?, f::F_CIRCLE_CONTAIN_PT)
            };
            let query = query.clone();
            let mut met = internal_consistent(s, &key, &around, by::OVERLAP)?;
            if met && leaf {
                met = ask(s, contains, query, key.high.datum())?;
            }
            answer(c, met, !(met && leaf))
        }
        _ => Err(unrecognized(strategy)),
    }
}

/// `computeDistance`: from a point to a box, or to the point that the box of a row is.
fn distance(s: &mut Session, leaf: bool, key: &Rect, point: Point) -> SqlResult<f64> {
    if leaf {
        return between(s, point, key.low);
    }
    let inside = |i: usize| point.at[i] <= key.high.at[i] && point.at[i] >= key.low.at[i];
    let beside = |i: usize| {
        if point.at[i] > key.high.at[i] {
            minus(point.at[i], key.high.at[i])
        } else if point.at[i] < key.low.at[i] {
            minus(key.low.at[i], point.at[i])
        } else {
            Err(SqlError::internal("inconsistent point values"))
        }
    };
    match (inside(0), inside(1)) {
        (true, true) => Ok(0.0),
        (true, false) => beside(1),
        (false, true) => beside(0),
        (false, false) => {
            let ([left, bottom], [right, top]) = (key.low.at, key.high.at);
            let mut least = between(s, point, key.low)?;
            for corner in [[right, top], [left, top], [right, bottom]] {
                let to = between(s, point, Point { at: corner })?;
                if least > to {
                    least = to;
                }
            }
            Ok(least)
        }
    }
}

fn distance_to(s: &mut Session, c: &FnCall<'_>, exact: bool) -> Result {
    let ((key, leaf), strategy) = (entry(c)?, strategy(c)?);
    if strategy / GROUP != 0 {
        return Err(unrecognized(strategy));
    }
    Ok(Some(distance(s, leaf && exact, &key, Point::read(c.arg(1)?)?)?.into()))
}

/// The distance to a value that is less than its box.
fn distance_around(s: &mut Session, c: &FnCall<'_>) -> Result {
    let distance = distance_to(s, c, false)?;
    context::<GistConsistent>(c)?.set().recheck = true;
    Ok(distance)
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("gist_box_consistent", box_consistent),
        ("gist_box_union", union),
        ("gist_box_penalty", penalty),
        ("gist_box_picksplit", pick_split),
        ("gist_box_same", same),
        ("gist_box_distance", |s, c| distance_to(s, c, false)),
        ("gist_poly_compress", |_, c| compress(c, Rect::of_polygon)),
        ("gist_poly_consistent", poly_consistent),
        ("gist_poly_distance", |s, c| distance_around(s, c)),
        ("gist_circle_compress", |_, c| compress(c, Rect::of_circle)),
        ("gist_circle_consistent", circle_consistent),
        ("gist_circle_distance", |s, c| distance_around(s, c)),
        ("gist_point_compress", |_, c| {
            compress(c, |value| Point::read(value).map(|p| Rect { high: p, low: p }))
        }),
        ("gist_point_fetch", point_fetch),
        ("gist_point_consistent", point_consistent),
        ("gist_point_distance", |s, c| distance_to(s, c, true)),
    ]);
}
