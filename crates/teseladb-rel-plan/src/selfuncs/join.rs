//! Translated from utils/adt/selfuncs.c of the reference (see NOTICE): what part of the pairs of rows a condition of a join
//! keeps, and what the merge and the hash join ask of the statistics.

use teseladb_rel_core::ids::{pg_am, pg_statistic};
use teseladb_rel_core::{Datum, FnCall, HashMap, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{CompareType, JoinType, Node};

use super::scalar::{Bound, DEFAULT_EQ_SEL, DEFAULT_INEQ_SEL, scalarineqsel};
use super::variable::{VariableStats, examine_variable, get_join_variables, num_distinct};
use super::{EstimateArgs, clamp_probability, clamp_row_est, estimate};
use crate::info::clause::{MergeScanSel, PathKey, SpecialJoinInfo};
use crate::info::{Planner, RelId, Relids, RinfoId, RootId, State};
use crate::plan::deconstruct::two_args;
use crate::stats::slot::{SLOT_NUMBERS, SLOT_VALUES, StatsSlot, stats_slot};
use crate::util::catalog::{negator, opcode};
use crate::util::opfamily::{members_of, place_in_family};
use crate::util::typcache::{opfamily_member, opfamily_proc};

/// The function `eqjoinsel`.
pub fn eqjoinsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| equality(p, e, e.operator))
}

/// The function `neqjoinsel`.
pub fn neqjoinsel(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    estimate(s, call, |p, e| {
        if matches!(e.jointype, JoinType::JoinSemi | JoinType::JoinAnti) {
            // Almost every row finds another that is different.
            let (left, right, reversed) = get_join_variables(p, e.root, &e.args, join_of(e)?)?;
            return Ok(1.0 - if reversed { right } else { left }.null_fraction()?);
        }
        let equal = negator(p.s, e.operator)?;
        let part = if equal.is_valid() { equality(p, e, equal)? } else { DEFAULT_EQ_SEL };
        Ok(1.0 - part)
    })
}

/// The functions `scalarltjoinsel`, `scalarlejoinsel`, `scalargtjoinsel` and `scalargejoinsel`.
pub fn scalarjoinsel(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(Datum::Float8(DEFAULT_INEQ_SEL)))
}

fn join_of(e: &EstimateArgs) -> SqlResult<&SpecialJoinInfo> {
    e.sjinfo.as_deref().ok_or_else(|| SqlError::internal("a join estimator called without a join"))
}

/// `find_join_input_rel`: what is known of a side of a join.
fn input_rel(st: &State, root: RootId, relids: &Relids) -> SqlResult<RelId> {
    let found = match relids.single() {
        Some(relid) => Some(st[root].base_rel(relid as i32)?),
        None => st.find_join_rel(root, relids),
    };
    found.ok_or_else(|| SqlError::internal("could not find RelOptInfo for given relids"))
}

/// What is known of a side of an equality.
struct Side {
    distinct: f64,
    guessed: bool,
    nulls: f64,
    rel: Option<RelId>,
    /// The common values, when both sides have them.
    common: StatsSlot,
}

impl Side {
    fn of(p: &Planner<'_>, vardata: &VariableStats, common: StatsSlot) -> SqlResult<Side> {
        let (distinct, guessed) = num_distinct(p, vardata)?;
        let nulls = vardata.null_fraction()?;
        Ok(Side { distinct, guessed, nulls, rel: vardata.rel, common })
    }
}

/// The common values of one side that are among those of the other.
#[derive(Default)]
struct Matches {
    left: Vec<bool>,
    right: Vec<bool>,
    count: usize,
    /// What part of the pairs they are.
    product: f64,
}

fn common_values(p: &mut Planner<'_>, vardata: &VariableStats) -> SqlResult<Option<StatsSlot>> {
    let Some(row) = vardata.stats.clone() else { return Ok(None) };
    stats_slot(p.s, &row, pg_statistic::STATISTIC_KIND_MCV, None, SLOT_VALUES | SLOT_NUMBERS)
}

/// `eqjoinsel`, for an equality.
fn equality(p: &mut Planner<'_>, e: &EstimateArgs, operator: Oid) -> SqlResult<f64> {
    let sj = join_of(e)?;
    let (left, right, reversed) = get_join_variables(p, e.root, &e.args, sj)?;
    let function = opcode(p.s, operator)?;
    let mut both = None;
    if left.may_call(p, function)?
        && right.may_call(p, function)?
        && let (Some(a), Some(b)) = (common_values(p, &left)?, common_values(p, &right)?)
    {
        both = Some((a, b));
    }
    let known = both.is_some();
    let (a, b) = both.unwrap_or_default();
    let (left, right) = (Side::of(p, &left, a)?, Side::of(p, &right, b)?);
    let with = Equality { operator, function, collation: e.collation };
    let count = right.common.values.len();
    let matches = known.then(|| with.matches(p, &left.common, &right.common, count)).transpose()?;
    let inner = selectivity_inner(&left, &right, matches.as_ref());
    let selec = match sj.jointype {
        JoinType::JoinInner | JoinType::JoinLeft | JoinType::JoinFull => inner,
        JoinType::JoinSemi | JoinType::JoinAnti => {
            let rel = input_rel(p.st, e.root, &sj.min_righthand)?;
            let rows = p.st[rel].rows;
            let part = if reversed {
                let turned = matches.map(|m| Matches { left: m.right, right: m.left, ..m });
                selectivity_semi(p, &right, &left, (with, true), turned, rows)?
            } else {
                selectivity_semi(p, &left, &right, (with, false), matches, rows)?
            };
            // It cannot be more than the pairs there are.
            part.min(rows * inner)
        }
        other => return Err(SqlError::internal(format!("unrecognized join type: {other:?}"))),
    };
    Ok(clamp_probability(selec))
}

/// The part of the rows of the common values that match, and of those that do not.
fn frequencies(numbers: &[f32], matched: &[bool]) -> (f64, f64) {
    let (mut with, mut without) = (0.0, 0.0);
    for (number, matched) in numbers.iter().zip(matched) {
        *if *matched { &mut with } else { &mut without } += f64::from(*number);
    }
    (clamp_probability(with), clamp_probability(without))
}

/// `eqjoinsel_inner`.
fn selectivity_inner(left: &Side, right: &Side, matches: Option<&Matches>) -> f64 {
    let Some(m) = matches else {
        return (1.0 - left.nulls) * (1.0 - right.nulls) / left.distinct.max(right.distinct);
    };
    let product = clamp_probability(m.product);
    let (match1, alone1) = frequencies(&left.common.numbers, &m.left);
    let (match2, alone2) = frequencies(&right.common.numbers, &m.right);
    let other1 = clamp_probability(1.0 - left.nulls - match1 - alone1);
    let other2 = clamp_probability(1.0 - right.nulls - match2 - alone2);
    // The values of one side that are not common in it can be any of the others of the second.
    let total = |alone: f64, other: f64, side: &Side, other2: f64, alone2: f64| {
        let values = side.common.values.len() as f64;
        let mut total = product;
        if side.distinct > values {
            total += alone * other2 / (side.distinct - values);
        }
        if side.distinct > m.count as f64 {
            total += other * (other2 + alone2) / (side.distinct - m.count as f64);
        }
        total
    };
    let one = total(alone1, other1, right, other2, alone2);
    one.min(total(alone2, other2, left, other1, alone1))
}

/// `eqjoinsel_semi`: the part of the rows of a side that have some pair in the other.
fn selectivity_semi(
    p: &mut Planner<'_>,
    left: &Side,
    right: &Side,
    (with, turned): (Equality, bool),
    matches: Option<Matches>,
    inner_rows: f64,
) -> SqlResult<f64> {
    let (mut distinct, mut guessed) = (right.distinct, right.guessed);
    // The other side cannot have more values than rows.
    for rows in right.rel.map(|r| p.st[r].rows).into_iter().chain([inner_rows]) {
        if distinct >= rows {
            (distinct, guessed) = (rows, false);
        }
    }
    let known = !left.guessed && !guessed;
    let part = |count: f64| {
        let (one, two) = (left.distinct - count, distinct - count);
        if one <= two || two < 0.0 { 1.0 } else { two / one }
    };
    let Some(mut m) = matches else {
        return Ok(if known { part(0.0) } else { 0.5 } * (1.0 - left.nulls));
    };
    let all = right.common.values.len();
    let count = all.min(distinct as usize);
    if count != all {
        m = if turned {
            with.matches_turned(p, &left.common, &right.common, count)?
        } else {
            with.matches(p, &left.common, &right.common, count)?
        };
    }
    let (matched, _) = frequencies(&left.common.numbers, &m.left);
    let uncertain = clamp_probability(1.0 - matched - left.nulls);
    Ok(matched + if known { part(m.count as f64) } else { 0.5 } * uncertain)
}

/// An operator that says whether two values are equal.
#[derive(Clone, Copy)]
struct Equality {
    operator: Oid,
    function: Oid,
    collation: Oid,
}

impl Equality {
    fn matches_turned(
        self,
        p: &mut Planner<'_>,
        left: &StatsSlot,
        right: &StatsSlot,
        count: usize,
    ) -> SqlResult<Matches> {
        self.find(p, (&left.values, &left.numbers), (&right.values[..count], &right.numbers), true)
    }

    fn matches(
        self,
        p: &mut Planner<'_>,
        left: &StatsSlot,
        right: &StatsSlot,
        count: usize,
    ) -> SqlResult<Matches> {
        self.find(p, (&left.values, &left.numbers), (&right.values[..count], &right.numbers), false)
    }

    /// `eqjoinsel_find_matches`. With many values, only those of the same hash are compared.
    fn find(
        self,
        p: &mut Planner<'_>,
        left: (&[Datum], &[f32]),
        right: (&[Datum], &[f32]),
        turned: bool,
    ) -> SqlResult<Matches> {
        const HASH_THRESHOLD: usize = 200;
        let mut found = Matches {
            left: vec![false; left.0.len()],
            right: vec![false; right.0.len()],
            ..Matches::default()
        };
        let mut hashes = None;
        if left.0.len() + right.0.len() >= HASH_THRESHOLD {
            hashes = self.hash_functions(p.s)?;
        }
        if turned {
            hashes = hashes.map(|(a, b)| (b, a));
        }
        let mut buckets: HashMap<u32, Vec<usize>> = HashMap::default();
        if let Some((_, of_right)) = hashes {
            for (at, value) in right.0.iter().enumerate() {
                buckets.entry(self.hash(p.s, of_right, value)?).or_default().push(at);
            }
        }
        let all: Vec<usize> = (0..right.0.len()).collect();
        for (i, value) in left.0.iter().enumerate() {
            let candidates = match hashes {
                Some((of_left, _)) => {
                    buckets.get(&self.hash(p.s, of_left, value)?).map_or(&[][..], |b| b)
                }
                None => &all,
            };
            for j in candidates.iter().copied() {
                if found.right[j] {
                    continue;
                }
                let (a, b) = if turned { (&right.0[j], value) } else { (value, &right.0[j]) };
                let args = [Some(a.clone()), Some(b.clone())];
                let equal = p.s.call(self.function, self.collation, &args)?;
                if equal.map_or(Ok(false), |e| e.as_bool())? {
                    (found.left[i], found.right[j]) = (true, true);
                    found.product += f64::from(left.1[i] * right.1[j]);
                    found.count += 1;
                    break;
                }
            }
        }
        Ok(found)
    }

    fn hash(self, s: &mut Session, function: Oid, value: &Datum) -> SqlResult<u32> {
        let hash = s.call(function, self.collation, &[Some(value.clone())])?;
        hash.map_or(Ok(0), |h| h.as_i32().map(|h| h as u32))
    }

    /// `get_op_hash_functions`.
    fn hash_functions(self, s: &mut Session) -> SqlResult<Option<(Oid, Oid)>> {
        for m in members_of(s, self.operator)? {
            if m.method != pg_am::HASH_AM_OID || m.strategy != 1 {
                continue;
            }
            let left = opfamily_proc(s, m.family, m.left, m.left, 1)?;
            let right = opfamily_proc(s, m.family, m.right, m.right, 1)?;
            if left.is_valid() && right.is_valid() {
                return Ok(Some((left, right)));
            }
        }
        Ok(None)
    }
}

/// `get_variable_range`: the least and the greatest value of an expression, as far as the statistics say.
fn variable_range(
    p: &mut Planner<'_>,
    vardata: &VariableStats,
    less: Oid,
    collation: Oid,
) -> SqlResult<Option<(Datum, Datum)>> {
    let Some(row) = vardata.stats.clone() else { return Ok(None) };
    let function = opcode(p.s, less)?;
    if !vardata.may_call(p, function)? {
        return Ok(None);
    }
    let mut range = None;
    let kind = pg_statistic::STATISTIC_KIND_HISTOGRAM;
    if let Some(slot) = stats_slot(p.s, &row, kind, Some(less), SLOT_VALUES)?
        && slot.collation == collation
        && let (Some(first), Some(last)) = (slot.values.first(), slot.values.last())
    {
        range = Some((first.clone(), last.clone()));
    }
    let widen = |p: &mut Planner<'_>, values: &[Datum], range: &mut Option<(Datum, Datum)>| {
        let mut below = |a: &Datum, b: &Datum| {
            let result = p.s.call(function, collation, &[Some(a.clone()), Some(b.clone())])?;
            result.map_or(Ok(false), |r| r.as_bool())
        };
        for value in values {
            let Some((least, greatest)) = range else {
                *range = Some((value.clone(), value.clone()));
                continue;
            };
            if below(value, least)? {
                *least = value.clone();
            }
            if below(greatest, value)? {
                *greatest = value.clone();
            }
        }
        SqlResult::Ok(())
    };
    if range.is_none()
        && let Some(slot) = stats_slot(p.s, &row, kind, None, SLOT_VALUES)?
    {
        // It is of another order, so every value is looked at.
        widen(p, &slot.values, &mut range)?;
    }
    let mcv = pg_statistic::STATISTIC_KIND_MCV;
    if let Some(slot) = stats_slot(p.s, &row, mcv, None, SLOT_VALUES | SLOT_NUMBERS)? {
        // The common ones are enough alone only when there are almost no others.
        let all: f64 = slot.numbers.iter().map(|n| f64::from(*n)).sum();
        if range.is_some() || all + vardata.null_fraction()? > 0.99999 {
            widen(p, &slot.values, &mut range)?;
        }
    }
    Ok(range)
}

/// `cached_scansel` and `mergejoinscansel`: what part of each side a merge join has to read, by the values the other has.
pub fn merge_scan_sel(
    p: &mut Planner<'_>,
    root: RootId,
    rinfo: RinfoId,
    key: &PathKey,
) -> SqlResult<MergeScanSel> {
    let collation = p.st[key.ec].collation;
    let same = |c: &&MergeScanSel| {
        c.opfamily == key.opfamily
            && c.collation == collation
            && c.cmptype == key.cmptype
            && c.nulls_first == key.nulls_first
    };
    if let Some(known) = p.st[rinfo].scansel_cache.iter().find(same) {
        return Ok(*known);
    }
    let mut sel = MergeScanSel {
        opfamily: key.opfamily,
        collation,
        cmptype: key.cmptype,
        nulls_first: key.nulls_first,
        leftstartsel: 0.0,
        leftendsel: 1.0,
        rightstartsel: 0.0,
        rightendsel: 1.0,
    };
    let clause = p.st[rinfo].clause.clone();
    find_scan_sel(p, root, &clause, &mut sel)?;
    p.st[rinfo].scansel_cache.push(sel);
    Ok(sel)
}

fn find_scan_sel(
    p: &mut Planner<'_>,
    root: RootId,
    clause: &Node,
    sel: &mut MergeScanSel,
) -> SqlResult<()> {
    const LESS: i16 = 1;
    let Some((op, left, right)) = two_args(clause) else { return Ok(()) };
    let leftvar = examine_variable(p, root, left, 0)?;
    let rightvar = examine_variable(p, root, right, 0)?;
    let family = sel.opfamily;
    let Some(place) = place_in_family(p.s, op.opno, family, false)? else {
        let message = format!("operator {} is not a member of opfamily {family}", op.opno);
        return Err(SqlError::internal(message));
    };
    let greater = sel.cmptype == CompareType::CompareGt;
    let (before, until) = if greater { (5, 4) } else { (LESS, 2) };
    let (l, r) = (place.left, place.right);
    let wanted = [
        (l, r, before),
        (l, r, until),
        (r, l, before),
        (r, l, until),
        (l, l, LESS),
        (r, r, LESS),
        (l, l, before),
        (r, r, before),
    ];
    let mut ops = [Oid::INVALID; 8];
    for (op, (left, right, strategy)) in ops.iter_mut().zip(wanted) {
        *op = opfamily_member(p.s, family, left, right, strategy)?;
        // The family can lack some.
        if !op.is_valid() {
            return Ok(());
        }
    }
    let [lt, le, rev_lt, rev_le, left_less, right_less, ..] = ops;
    let collation = op.inputcollid;
    let Some(of_left) = variable_range(p, &leftvar, left_less, collation)? else { return Ok(()) };
    let Some(of_right) = variable_range(p, &rightvar, right_less, collation)? else {
        return Ok(());
    };
    // From the first one in the order to the last.
    let turn = |(least, most): (Datum, Datum)| if greater { (most, least) } else { (least, most) };
    let ((left_first, left_last), (right_first, right_last)) = (turn(of_left), turn(of_right));
    let part = |p: &mut Planner<'_>, operator, or_equal, var, value: &Datum, of| {
        let bound = Bound { operator, greater, or_equal, collation };
        let selec = scalarineqsel(p, var, bound, (value, of))?;
        SqlResult::Ok((selec != DEFAULT_INEQ_SEL).then_some(selec))
    };
    // A side is read until the last value of the other. Only one of them can end before it is all read.
    let left_end = part(p, le, true, &leftvar, &right_last, r)?.unwrap_or(1.0);
    let right_end = part(p, rev_le, true, &rightvar, &left_last, l)?.unwrap_or(1.0);
    sel.leftendsel = if left_end < right_end { left_end } else { 1.0 };
    sel.rightendsel = if right_end < left_end { right_end } else { 1.0 };
    let left_start = part(p, lt, false, &leftvar, &right_first, r)?.unwrap_or(0.0);
    let right_start = part(p, rev_lt, false, &rightvar, &left_first, l)?.unwrap_or(0.0);
    sel.leftstartsel = if left_start > right_start { left_start } else { 0.0 };
    sel.rightstartsel = if right_start > left_start { right_start } else { 0.0 };
    if sel.nulls_first {
        for (var, start, end) in [
            (&leftvar, &mut sel.leftstartsel, &mut sel.leftendsel),
            (&rightvar, &mut sel.rightstartsel, &mut sel.rightendsel),
        ] {
            let nulls = var.null_fraction()?;
            *start = clamp_probability(*start + nulls);
            *end = clamp_probability(*end + nulls);
        }
    }
    if sel.leftstartsel >= sel.leftendsel {
        (sel.leftstartsel, sel.leftendsel) = (0.0, 1.0);
    }
    if sel.rightstartsel >= sel.rightendsel {
        (sel.rightstartsel, sel.rightendsel) = (0.0, 1.0);
    }
    Ok(())
}

/// `estimate_hash_bucket_stats`: the part of the rows of the most common value, and of an average bucket.
pub fn hash_bucket_stats(
    p: &mut Planner<'_>,
    root: RootId,
    key: &Node,
    buckets: f64,
) -> SqlResult<(f64, f64)> {
    let vardata = examine_variable(p, root, key, 0)?;
    let tuples = vardata.rel.map_or(0.0, |r| p.st[r].tuples);
    let mut common = 0.0;
    if let Some(row) = vardata.stats.clone() {
        let (mcv, histogram) =
            (pg_statistic::STATISTIC_KIND_MCV, pg_statistic::STATISTIC_KIND_HISTOGRAM);
        if let Some(slot) = stats_slot(p.s, &row, mcv, None, SLOT_NUMBERS)? {
            common = slot.numbers.first().copied().map_or(0.0, f64::from);
        } else if tuples > 0.0 && stats_slot(p.s, &row, histogram, None, 0)?.is_some() {
            // No value is common, so each one is of a row.
            common = 1.0 / tuples;
        }
    }
    let (mut distinct, guessed) = num_distinct(p, &vardata)?;
    if guessed {
        return Ok((common, common.max(0.1)));
    }
    if let Some(rel) = vardata.rel.filter(|_| tuples > 0.0) {
        distinct = clamp_row_est(distinct * p.st[rel].rows / tuples);
    }
    Ok((common, (1.0 / distinct.min(buckets)).max(common)))
}
