//! The aggregates over ordered sets and hypothetical ones. Translated from utils/adt/orderedsetaggs.c of the reference (see
//! NOTICE).

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions::{F_INTERVAL_MI, F_INTERVAL_MUL, F_INTERVAL_PL};
use teseladb_rel_core::ids::pg_aggregate::AGGKIND_HYPOTHETICAL;
use teseladb_rel_core::ids::pg_type::INT4OID;
use teseladb_rel_core::ids::{pg_aggregate, pg_operator};
use teseladb_rel_core::window::{OrderedSet, RowSort, SortColumn};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states,
};
use teseladb_rel_types::float::percent_g;

use crate::array::{empty, layout_of, take_apart, to_value};
use crate::support::agg::{set_state, state};

/// `=` and `<` of `integer`.
const INT4_EQUAL: Oid = Oid(96);
const INT4_LESS: Oid = Oid(97);

/// The rows of a group.
struct Sorted {
    set: Rc<OrderedSet>,
    sort: Box<dyn RowSort>,
    rows: i64,
    done: bool,
}

impl Sorted {
    fn new(s: &mut Session, call: &FnCall<'_>, whole_rows: bool) -> SqlResult<Sorted> {
        let set = call.ordered_set()?;
        if set.kind == pg_aggregate::AGGKIND_NORMAL {
            let message =
                "ordered-set aggregate support function called for non-ordered-set aggregate";
            return Err(SqlError::internal(message));
        }
        let hypothetical = set.kind == AGGKIND_HYPOTHETICAL;
        if !whole_rows && (set.order.len() != 1 || hypothetical) {
            let message = "ordered-set aggregate support function does not support multiple aggregated columns";
            return Err(SqlError::internal(message));
        }
        let mut order = set.order.clone();
        if hypothetical {
            // A last column says which row is the hypothetical one, and puts it before or after its equals.
            order.push(SortColumn {
                column: set.types.len() as i16 + 1,
                type_oid: INT4OID,
                operator: INT4_LESS,
                equality: INT4_EQUAL,
                collation: Oid::INVALID,
                nulls_first: false,
            });
        }
        let sort = (set.sort)(s, &order)?;
        Ok(Sorted { set, sort, rows: 0, done: false })
    }

    fn push(&mut self, s: &mut Session, row: Vec<Option<Datum>>) -> SqlResult<()> {
        self.rows += 1;
        self.sort.push(s, Row(row))
    }

    /// Gets ready to read from the first row. Aggregates with the same state read it one after the other.
    fn start(&mut self, s: &mut Session) -> SqlResult<()> {
        if self.done {
            return self.sort.rewind(s);
        }
        self.done = true;
        self.sort.finish(s)
    }

    /// The value after some others.
    fn value(&mut self, s: &mut Session, skip: i64, name: &str) -> SqlResult<Option<Datum>> {
        let missing = || SqlError::internal(format!("missing row in {name}"));
        for _ in 0..skip {
            s.check()?;
            self.sort.next(s)?.ok_or_else(missing)?;
        }
        let row = self.sort.next(s)?.ok_or_else(missing)?;
        Ok(row.0.into_iter().next().flatten())
    }

    /// The type of the only column.
    fn type_oid(&self) -> Oid {
        self.set.order[0].type_oid
    }
}

/// The rows of the group, made if this is the first one.
fn sorted<'a>(
    s: &mut Session,
    call: &'a mut FnCall<'_>,
    whole_rows: bool,
) -> SqlResult<&'a mut Sorted> {
    if state::<Sorted>(call)?.is_none() {
        let new = Sorted::new(s, call, whole_rows)?;
        set_state(call, new)?;
    }
    state(call)?.ok_or_else(|| SqlError::internal("an aggregate lost its state"))
}

fn transition(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let value = call.arg_opt(1).cloned();
    let sorted = sorted(s, call, false)?;
    if value.is_some() {
        sorted.push(s, vec![value])?;
    }
    Ok(None)
}

fn transition_of_rows(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut row = call.args[1..].to_vec();
    let sorted = sorted(s, call, true)?;
    if sorted.set.kind == AGGKIND_HYPOTHETICAL {
        row.push(Some(0.into()));
    }
    sorted.push(s, row)?;
    Ok(None)
}

fn check_percentile(p: f64) -> SqlResult<()> {
    if (0.0..=1.0).contains(&p) {
        return Ok(());
    }
    let text = match p {
        p if p.is_nan() => "NaN".into(),
        p if p.is_infinite() => if p > 0.0 { "Infinity" } else { "-Infinity" }.into(),
        p => percent_g(p, 6),
    };
    let message = format!("percentile value {text} is not between 0 and 1");
    Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message))
}

/// The value between two others.
type Between = fn(&mut Session, Datum, Datum, f64) -> SqlResult<Option<Datum>>;

fn between_numbers(_: &mut Session, low: Datum, high: Datum, p: f64) -> SqlResult<Option<Datum>> {
    let (low, high) = (low.as_f64()?, high.as_f64()?);
    Ok(Some((low + p * (high - low)).into()))
}

fn between_intervals(s: &mut Session, low: Datum, high: Datum, p: f64) -> SqlResult<Option<Datum>> {
    let distance = s.call(F_INTERVAL_MI, Oid::INVALID, &[Some(high), Some(low.clone())])?;
    let part = s.call(F_INTERVAL_MUL, Oid::INVALID, &[distance, Some(p.into())])?;
    s.call(F_INTERVAL_PL, Oid::INVALID, &[part, Some(low)])
}

/// The state of a function that ends an aggregate, if there are rows.
fn rows_of<'a>(call: &'a mut FnCall<'_>) -> SqlResult<Option<&'a mut Sorted>> {
    Ok(state::<Sorted>(call)?.filter(|sorted| sorted.rows > 0))
}

fn percentile_disc(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let Some(p) = call.arg_opt(1).map(Datum::as_f64).transpose()? else { return Ok(None) };
    check_percentile(p)?;
    let Some(sorted) = rows_of(call)? else { return Ok(None) };
    sorted.start(s)?;
    let row = (p * sorted.rows as f64).ceil() as i64;
    sorted.value(s, (row - 1).max(0), "percentile_disc")
}

fn percentile_cont(
    s: &mut Session,
    call: &mut FnCall<'_>,
    between: Between,
) -> SqlResult<Option<Datum>> {
    const NAME: &str = "percentile_cont";
    let Some(p) = call.arg_opt(1).map(Datum::as_f64).transpose()? else { return Ok(None) };
    check_percentile(p)?;
    let Some(sorted) = rows_of(call)? else { return Ok(None) };
    sorted.start(s)?;
    let place = p * (sorted.rows - 1) as f64;
    let first = sorted.value(s, place.floor() as i64, NAME)?;
    if place.floor() == place.ceil() {
        return Ok(first);
    }
    let second = sorted.value(s, 0, NAME)?;
    let (Some(first), Some(second)) = (first, second) else { return Ok(None) };
    between(s, first, second, place - place.floor())
}

/// Where a percentile is: between two rows, counted from 1. Both are 0 for a null.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    first: i64,
    second: i64,
    proportion: f64,
    /// Which of the percentiles it is.
    index: usize,
}

/// The places of the percentiles in the order of the rows.
fn places(percentiles: &[Option<Datum>], rows: i64, continuous: bool) -> SqlResult<Vec<Place>> {
    let mut places = Vec::with_capacity(percentiles.len());
    for (index, p) in percentiles.iter().enumerate() {
        let Some(p) = p else {
            places.push(Place { index, ..Place::default() });
            continue;
        };
        let p = p.as_f64()?;
        check_percentile(p)?;
        places.push(if continuous {
            let place = p * (rows - 1) as f64;
            Place {
                first: 1 + place.floor() as i64,
                second: 1 + place.ceil() as i64,
                proportion: place - place.floor(),
                index,
            }
        } else {
            let row = ((p * rows as f64).ceil() as i64).max(1);
            Place { first: row, second: row, proportion: 0.0, index }
        });
    }
    places.sort_by_key(|p| (p.first, p.second));
    Ok(places)
}

/// The array with the value of each percentile of another, or `None` if there are no rows.
fn percentiles(
    s: &mut Session,
    call: &mut FnCall<'_>,
    between: Option<Between>,
) -> SqlResult<Option<Datum>> {
    let name = if between.is_some() { "percentile_cont" } else { "percentile_disc" };
    let given = call.arg_opt(1).cloned();
    let Some(sorted) = rows_of(call)? else { return Ok(None) };
    let Some(given) = given else { return Ok(None) };
    let (given, _) = take_apart(s, &given)?;
    let element = sorted.type_oid();
    let layout = layout_of(s, element)?;
    if given.values.is_empty() {
        return to_value(&empty(element), layout).map(Some);
    }
    let places = places(&given.values, sorted.rows, between.is_some())?;
    let mut values = vec![None; given.values.len()];
    if places.iter().any(|p| p.first > 0) {
        sorted.start(s)?;
    }
    let mut row = 0;
    // The last rows that were read: the one that the last place starts at and the one that it ends at.
    let (mut first, mut second) = (None, None);
    for place in places.iter().filter(|p| p.first > 0) {
        if place.first > row {
            first = sorted.value(s, place.first - row - 1, name)?;
            row = place.first;
            second.clone_from(&first);
        } else if place.first == row {
            first.clone_from(&second);
        }
        if place.second > row {
            second = sorted.value(s, 0, name)?;
            row += 1;
        }
        values[place.index] = match (between, &first, &second) {
            (Some(between), Some(low), Some(high)) if place.second > place.first => {
                between(s, low.clone(), high.clone(), place.proportion)?
            }
            _ => first.clone(),
        };
    }
    to_value(&Array { element, values, ..given }, layout).map(Some)
}

/// The function of an operator.
pub(super) fn function_of(s: &mut Session, operator: Oid) -> SqlResult<Oid> {
    let row = s.lookup(CacheId::Operoid, &[operator.into()])?.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for operator {operator}"))
    })?;
    row.oid(pg_operator::OPRCODE)
}

/// The most common value, the first one of them in the order.
fn mode(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let collation = call.collation;
    let Some(sorted) = rows_of(call)? else { return Ok(None) };
    let equal = function_of(s, sorted.set.order[0].equality)?;
    sorted.start(s)?;
    let (mut best, mut most) = (None, 0);
    let (mut last, mut times) = (None, 0);
    while let Some(row) = sorted.sort.next(s)? {
        s.check()?;
        let Some(value) = row.0.into_iter().next().flatten() else { continue };
        let same = match &last {
            None => false,
            Some(_) => {
                let given = s.call(equal, collation, &[Some(value.clone()), last.clone()])?;
                given.is_some_and(|v| v.as_bool() == Ok(true))
            }
        };
        if same {
            times += 1;
        } else {
            (last, times) = (Some(value), 1);
        }
        if times > most {
            best.clone_from(&last);
            most = times;
        }
    }
    Ok(best)
}

/// The rows with the hypothetical one among them, whose flag is `flag`.
fn with_hypothetical<'a>(
    s: &mut Session,
    call: &'a mut FnCall<'_>,
    flag: i32,
) -> SqlResult<Option<&'a mut Sorted>> {
    let args = &call.args[1..];
    let count = args.len() / 2;
    let mut row = args[..count].to_vec();
    let even = args.len().is_multiple_of(2);
    let types: Vec<Oid> = call.info.arg_types.iter().skip(1).take(count).copied().collect();
    let Some(sorted) = state::<Sorted>(call)? else { return Ok(None) };
    if !even {
        let message = "wrong number of arguments in hypothetical-set function";
        return Err(SqlError::internal(message));
    }
    if types != sorted.set.types {
        return Err(SqlError::internal("type mismatch in hypothetical-set function"));
    }
    row.push(Some(flag.into()));
    sorted.sort.push(s, Row(row))?;
    sorted.start(s)?;
    Ok(Some(sorted))
}

/// Whether a row is the hypothetical one.
fn is_hypothetical(row: &Row) -> SqlResult<bool> {
    let Some(Some(flag)) = row.0.last() else { return Ok(false) };
    Ok(flag.as_i32()? != 0)
}

/// The rank of the hypothetical row, and how many rows there are without it.
fn hypothetical_rank(s: &mut Session, call: &mut FnCall<'_>, flag: i32) -> SqlResult<(i64, i64)> {
    let mut rank = 1;
    let Some(sorted) = with_hypothetical(s, call, flag)? else { return Ok((rank, 0)) };
    while let Some(row) = sorted.sort.next(s)? {
        if is_hypothetical(&row)? {
            break;
        }
        rank += 1;
        s.check()?;
    }
    Ok((rank, sorted.rows))
}

fn rank(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(hypothetical_rank(s, call, -1)?.0.into()))
}

fn percent_rank(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (rank, rows) = hypothetical_rank(s, call, -1)?;
    let result = if rows == 0 { 0.0 } else { (rank - 1) as f64 / rows as f64 };
    Ok(Some(result.into()))
}

fn cume_dist(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (rank, rows) = hypothetical_rank(s, call, 1)?;
    Ok(Some((rank as f64 / (rows + 1) as f64).into()))
}

/// Whether two rows have the same values in the columns of the order.
fn is_same(s: &mut Session, order: &[(SortColumn, Oid)], a: &Row, b: &Row) -> SqlResult<bool> {
    for (column, equal) in order.iter().rev() {
        let (a, b) = (a.get(column.column), b.get(column.column));
        let same = match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                let given =
                    s.call(*equal, column.collation, &[Some(a.clone()), Some(b.clone())])?;
                given.is_some_and(|v| v.as_bool() == Ok(true))
            }
            _ => false,
        };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

fn dense_rank(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let mut rank = 1_i64;
    let Some(sorted) = with_hypothetical(s, call, -1)? else { return Ok(Some(rank.into())) };
    let mut order = Vec::with_capacity(sorted.set.order.len());
    for column in &sorted.set.order {
        order.push((*column, function_of(s, column.equality)?));
    }
    let mut last: Option<Row> = None;
    while let Some(row) = sorted.sort.next(s)? {
        if is_hypothetical(&row)? {
            break;
        }
        let same = match &last {
            Some(last) => is_same(s, &order, &row, last)?,
            None => false,
        };
        rank += i64::from(!same);
        last = Some(row);
        s.check()?;
    }
    Ok(Some(rank.into()))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("ordered_set_transition", transition),
        ("ordered_set_transition_multi", transition_of_rows),
        ("percentile_disc_final", percentile_disc),
        ("percentile_cont_float8_final", |s, c| percentile_cont(s, c, between_numbers)),
        ("percentile_cont_interval_final", |s, c| percentile_cont(s, c, between_intervals)),
        ("percentile_disc_multi_final", |s, c| percentiles(s, c, None)),
        ("percentile_cont_float8_multi_final", |s, c| percentiles(s, c, Some(between_numbers))),
        ("percentile_cont_interval_multi_final", |s, c| percentiles(s, c, Some(between_intervals))),
        ("mode_final", mode),
        ("hypothetical_rank_final", rank),
        ("hypothetical_percent_rank_final", percent_rank),
        ("hypothetical_cume_dist_final", cume_dist),
        ("hypothetical_dense_rank_final", dense_rank),
    ]);
}
