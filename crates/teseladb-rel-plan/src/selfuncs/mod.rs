//! What part of the rows a condition keeps (utils/adt/selfuncs.c, array_selfuncs.c and their like of the reference; see
//! NOTICE).
//!
//! A function of `oprrest` or `oprjoin` is called as any other, and what in the reference are pointers travels in an
//! [`Estimate`], as the structs of the access methods do.

pub mod array;
pub mod convert;
mod ends;
pub mod generic;
pub mod groups;
pub mod join;
pub mod ndistinct;
pub mod network;
pub mod pattern;
pub mod range;
pub mod scalar;
pub mod text_search;
pub mod variable;

use teseladb_rel_core::index_support::{self, PLACEHOLDER};
use teseladb_rel_core::{Datum, FnCall, Oid, PgFn, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{JoinType, Node};

use crate::info::clause::SpecialJoinInfo;
use crate::info::{Planner, RootId, State};
use pattern::Pattern;

/// The functions of `oprrest` and `oprjoin` that are here.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("areajoinsel", generic::area),
    ("areasel", generic::area),
    ("array_append_support", helper),
    ("array_prepend_support", helper),
    ("array_subscript_handler_support", helper),
    ("array_unnest_support", helper),
    ("arraycontjoinsel", array::arraycontjoinsel),
    ("arraycontsel", array::arraycontsel),
    ("contjoinsel", generic::contained),
    ("contsel", generic::contained),
    ("elem_contained_by_range_support", helper),
    ("eqjoinsel", join::eqjoinsel),
    ("eqsel", scalar::eqsel),
    ("generate_series_int4_support", helper),
    ("generate_series_int8_support", helper),
    ("generate_series_numeric_support", helper),
    ("generate_series_timestamp_support", helper),
    ("iclikejoinsel", pattern::matches),
    ("iclikesel", |s, c| pattern::keeps(s, c, Pattern::LikeNoCase, false)),
    ("icnlikejoinsel", pattern::does_not_match),
    ("icnlikesel", |s, c| pattern::keeps(s, c, Pattern::LikeNoCase, true)),
    ("icregexeqjoinsel", pattern::matches),
    ("icregexeqsel", |s, c| pattern::keeps(s, c, Pattern::RegexNoCase, false)),
    ("icregexnejoinsel", pattern::does_not_match),
    ("icregexnesel", |s, c| pattern::keeps(s, c, Pattern::RegexNoCase, true)),
    ("int8inc_support", helper),
    ("interval_support", helper),
    ("likejoinsel", pattern::matches),
    ("likesel", |s, c| pattern::keeps(s, c, Pattern::Like, false)),
    ("matchingjoinsel", generic::matchingjoinsel),
    ("matchingsel", generic::matchingsel),
    ("multirangesel", range::multirangesel),
    ("neqjoinsel", join::neqjoinsel),
    ("neqsel", scalar::neqsel),
    ("network_subset_support", helper),
    ("networkjoinsel", network::networkjoinsel),
    ("networksel", network::networksel),
    ("nlikejoinsel", pattern::does_not_match),
    ("nlikesel", |s, c| pattern::keeps(s, c, Pattern::Like, true)),
    ("numeric_support", helper),
    ("positionjoinsel", generic::position),
    ("positionsel", generic::position),
    ("prefixjoinsel", pattern::matches),
    ("prefixsel", |s, c| pattern::keeps(s, c, Pattern::Prefix, false)),
    ("range_contains_elem_support", helper),
    ("rangesel", range::rangesel),
    ("regexeqjoinsel", pattern::matches),
    ("regexeqsel", |s, c| pattern::keeps(s, c, Pattern::Regex, false)),
    ("regexnejoinsel", pattern::does_not_match),
    ("regexnesel", |s, c| pattern::keeps(s, c, Pattern::Regex, true)),
    ("scalargejoinsel", join::scalarjoinsel),
    ("scalargesel", scalar::scalargesel),
    ("scalargtjoinsel", join::scalarjoinsel),
    ("scalargtsel", scalar::scalargtsel),
    ("scalarlejoinsel", join::scalarjoinsel),
    ("scalarlesel", scalar::scalarlesel),
    ("scalarltjoinsel", join::scalarjoinsel),
    ("scalarltsel", scalar::scalarltsel),
    ("text_starts_with_support", helper),
    ("texticlike_support", helper),
    ("texticregexeq_support", helper),
    ("textlike_support", helper),
    ("textregexeq_support", helper),
    ("time_support", helper),
    ("timestamp_support", helper),
    ("tsmatchjoinsel", text_search::tsmatchjoinsel),
    ("tsmatchsel", text_search::tsmatchsel),
    ("varbit_support", helper),
    ("varchar_support", helper),
    ("window_cume_dist_support", helper),
    ("window_dense_rank_support", helper),
    ("window_ntile_support", helper),
    ("window_percent_rank_support", helper),
    ("window_rank_support", helper),
    ("window_row_number_support", helper),
];

/// The helper of a function (`prosupport`). The planner answers for each one by its identifier, because what it asks is about nodes
/// and not values; a call from anywhere else gets no answer.
fn helper(_: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(None)
}

/// A probability is from 0 to 1: `CLAMP_PROBABILITY`.
pub fn clamp_probability(p: f64) -> f64 {
    p.clamp(0.0, 1.0)
}

/// `clamp_row_est`: a number of rows is a whole one, at least one and not absurd.
pub fn clamp_row_est(rows: f64) -> f64 {
    const MAXIMUM_ROWCOUNT: f64 = 1e100;
    if rows > MAXIMUM_ROWCOUNT || rows.is_nan() {
        MAXIMUM_ROWCOUNT
    } else if rows <= 1.0 {
        1.0
    } else {
        rows.round_ties_even()
    }
}

/// The arguments of a function that estimates.
#[derive(Clone, Debug)]
pub struct EstimateArgs {
    /// The level of the query.
    pub root: RootId,
    /// The operator of the condition.
    pub operator: Oid,
    /// Its collation.
    pub collation: Oid,
    /// Its arguments.
    pub args: Vec<Node>,
    /// The relation whose columns count as such while the others are values; 0 for all.
    pub var_relid: i32,
    /// The kind of join, for `oprjoin`.
    pub jointype: JoinType,
    /// The join, for `oprjoin`.
    pub sjinfo: Option<Box<SpecialJoinInfo>>,
}

/// What travels to the function: the planner's knowledge, lent for the call, and the arguments.
pub struct Estimate {
    state: State,
    args: EstimateArgs,
}

/// For a function of `oprrest` or `oprjoin`: works out its result with the planner and its arguments.
pub fn estimate(
    s: &mut Session,
    call: &FnCall<'_>,
    run: impl FnOnce(&mut Planner<'_>, &EstimateArgs) -> SqlResult<f64>,
) -> SqlResult<Option<Datum>> {
    let support = index_support::context::<Estimate>(call).map_err(|_| {
        SqlError::internal(format!("{} called outside the planner", call.info.name))
    })?;
    let mut data = support.set();
    let Estimate { state, args } = &mut *data;
    // A function of an extension calls one of these for the operator whose estimate it wants.
    if let Some(operator @ Datum::Oid(_)) = call.arg_opt(1) {
        args.operator = operator.as_oid()?;
    }
    Ok(Some(Datum::Float8(run(&mut Planner { s, st: state }, args)?)))
}

/// Calls a function of `oprrest` or `oprjoin`.
pub fn call_estimator(
    p: &mut Planner<'_>,
    function: Oid,
    args: EstimateArgs,
    kind: &str,
) -> SqlResult<f64> {
    let marks = [PLACEHOLDER; 5].map(Some);
    let count = p.s.function(function)?.arg_types.len().min(marks.len());
    let collation = args.collation;
    let lent = Estimate { state: std::mem::take(p.st), args };
    let (result, back) =
        index_support::call(p.s, function, collation, &marks[..count], &None, lent)?;
    *p.st = back.state;
    let result = result.map(|r| r.as_f64()).transpose()?.unwrap_or_default();
    if (0.0..=1.0).contains(&result) {
        return Ok(result);
    }
    Err(SqlError::internal(format!("invalid {kind} selectivity: {result}")))
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::ids::{pg_operator, pg_proc};
    use teseladb_rel_testkit::Kit;

    use super::*;

    #[test]
    fn every_operator_has_its_estimates() {
        let mut kit = Kit::new(FUNCTIONS);
        let s = &mut kit.session;
        let operators = s.catalog().scan(s, pg_operator::OPERATOR_RELATION_ID, &[]).expect("them");
        assert!(operators.len() > 700);
        let mut wanted = std::collections::BTreeSet::new();
        for row in &operators {
            for column in [pg_operator::OPRREST, pg_operator::OPRJOIN] {
                wanted.insert(row.oid(column).expect("a function").0);
            }
        }
        for function in wanted.into_iter().filter(|f| *f != 0) {
            let row = crate::util::catalog::function_row(s, Oid(function)).expect("a function");
            let name =
                row.need(pg_proc::PRONAME).expect("a name").as_str().expect("a text").to_owned();
            assert!(FUNCTIONS.iter().any(|(known, _)| *known == name), "{name}");
        }
    }
}
