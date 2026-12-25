//! Translated from the `SupportRequestSimplify` and `SupportRequestSimplifyAggref` parts of utils/adt/varchar.c, numeric.c,
//! varbit.c, datetime.c, timestamp.c and int8.c of the reference (see NOTICE): the calls that a simpler expression replaces;
//! and from the parts of int8.c and windowfuncs.c that say how the functions of a window go.
//!
//! They are found by the `prosupport` of the function, and called directly because what they are given is not a value.

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, functions};
use teseladb_rel_nodes::{
    Aggref, CoercionForm, FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
    FRAMEOPTION_EXCLUDE_CURRENT_ROW, FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES,
    FRAMEOPTION_NONDEFAULT, FRAMEOPTION_RANGE, FRAMEOPTION_ROWS,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING, Node, RelabelType, WindowClause, WindowFunc,
};

use super::expr::{apply_relabel_type, expr_collation, expr_type, expr_typmod};
use super::nonnull::{NotNull, expr_is_nonnullable};
use super::range_support::value_in_range;

/// The bytes a length counts besides the characters.
const HEADER: i32 = 4;
const MAX_TIME_PRECISION: i32 = 6;
const INTERVAL_FULL_PRECISION: i32 = 0xFFFF;
const INTERVAL_FULL_RANGE: i32 = 0x7FFF;

/// Whether the change of length that a call makes, from the modifier of its argument to another, changes no value.
type Keeps = fn(old: i32, new: i32) -> SqlResult<bool>;

/// The expression that gives the same as a call, if the support function of the function knows one.
pub fn simplify_call(s: &mut Session, support: Oid, args: &[Node]) -> SqlResult<Option<Node>> {
    if let [left, right] = args {
        match support {
            functions::F_ELEM_CONTAINED_BY_RANGE_SUPPORT => return value_in_range(s, right, left),
            functions::F_RANGE_CONTAINS_ELEM_SUPPORT => return value_in_range(s, left, right),
            _ => {}
        }
    }
    let keeps: Keeps = match support {
        functions::F_VARCHAR_SUPPORT => varchar_keeps,
        functions::F_NUMERIC_SUPPORT => numeric_keeps,
        functions::F_VARBIT_SUPPORT => varbit_keeps,
        functions::F_TIMESTAMP_SUPPORT | functions::F_TIME_SUPPORT => time_keeps,
        functions::F_INTERVAL_SUPPORT => interval_keeps,
        _ => return Ok(None),
    };
    let [source, Node::Const(typmod), ..] = args else { return Ok(None) };
    let Some(new) = &typmod.constvalue else { return Ok(None) };
    let new = new.as_i32()?;
    if !keeps(expr_typmod(s, source)?, new)? {
        return Ok(None);
    }
    let to = RelabelType {
        arg: None,
        resulttype: expr_type(s, source)?,
        resulttypmod: new,
        resultcollid: expr_collation(source)?,
        relabelformat: CoercionForm::CoerceExplicitCast,
        location: -1,
    };
    apply_relabel_type(s, source.clone(), to).map(Some)
}

fn varchar_keeps(old: i32, new: i32) -> SqlResult<bool> {
    Ok(new < 0 || (old >= 0 && old - HEADER <= new - HEADER))
}

/// The digits and the scale of a modifier of `numeric`, if it says them.
fn numeric_parts(typmod: i32) -> Option<(i32, i32)> {
    let bits = typmod - HEADER;
    (typmod >= HEADER).then_some(((bits >> 16) & 0xffff, ((bits & 0x7ff) ^ 1024) - 1024))
}

fn numeric_keeps(old: i32, new: i32) -> SqlResult<bool> {
    Ok(match (numeric_parts(old), numeric_parts(new)) {
        (_, None) => true,
        (Some((old_digits, old_scale)), Some((digits, scale))) => {
            scale == old_scale && digits >= old_digits
        }
        (None, Some(_)) => false,
    })
}

fn varbit_keeps(old: i32, new: i32) -> SqlResult<bool> {
    Ok(new <= 0 || (old > 0 && old <= new))
}

fn time_keeps(old: i32, new: i32) -> SqlResult<bool> {
    Ok(new < 0 || new == MAX_TIME_PRECISION || (old >= 0 && new >= old))
}

fn interval_keeps(old: i32, new: i32) -> SqlResult<bool> {
    if new < 0 {
        return Ok(true);
    }
    let (old_least, new_least) = (interval_least_field(old)?, interval_least_field(new)?);
    let precision = |typmod: i32| typmod & INTERVAL_FULL_PRECISION;
    let old_precision = if old < 0 { INTERVAL_FULL_PRECISION } else { precision(old) };
    Ok(new_least <= old_least
        && (old_least > 0
            || precision(new) >= MAX_TIME_PRECISION
            || precision(new) >= old_precision))
}

/// The smallest field an interval keeps: 0 for the seconds, 5 for the years.
fn interval_least_field(typmod: i32) -> SqlResult<i32> {
    const MONTH: i32 = 1 << 1;
    const YEAR: i32 = 1 << 2;
    const DAY: i32 = 1 << 3;
    const HOUR: i32 = 1 << 10;
    const MINUTE: i32 = 1 << 11;
    const SECOND: i32 = 1 << 12;
    if typmod < 0 {
        return Ok(0);
    }
    let range = (typmod >> 16) & INTERVAL_FULL_RANGE;
    let ends_in = |field: i32, wholes: &[i32]| wholes.iter().any(|w| range == w | field);
    Ok(
        if range == INTERVAL_FULL_RANGE
            || ends_in(SECOND, &[0, DAY | HOUR | MINUTE, HOUR | MINUTE, MINUTE])
        {
            0
        } else if ends_in(MINUTE, &[0, DAY | HOUR, HOUR]) {
            1
        } else if ends_in(HOUR, &[0, DAY]) {
            2
        } else if range == DAY {
            3
        } else if ends_in(MONTH, &[0, YEAR]) {
            4
        } else if range == YEAR {
            5
        } else {
            return Err(SqlError::internal(format!("invalid INTERVAL typmod: 0x{typmod:x}")));
        },
    )
}

/// `count(x)` is `count(*)` when `x` is never null.
pub fn simplify_aggref(
    s: &mut Session,
    root: &mut dyn NotNull,
    support: Oid,
    mut agg: Box<Aggref>,
) -> SqlResult<Node> {
    if support == functions::F_INT8INC_SUPPORT
        && agg.aggfnoid == functions::F_COUNT_ANY
        && agg.aggdistinct.is_empty()
        && agg.aggorder.is_empty()
        && agg.agglevelsup == 0
        && let [Node::TargetEntry(entry)] = &agg.args[..]
        && let Some(arg) = &entry.expr
        && expr_is_nonnullable(s, Some(root), arg)?
    {
        agg.aggfnoid = functions::F_COUNT_;
        agg.aggargtypes.clear();
        agg.args.clear();
        agg.aggstar = true;
        agg.location = -1;
    }
    Ok(Node::Aggref(agg))
}

/// Whether what a function of a window gives never goes down, and never goes up, while its partition is read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Monotonic {
    pub increasing: bool,
    pub decreasing: bool,
}

/// Whether a support function is that of `row_number`, `rank` and their like.
fn is_ranking(support: Oid) -> bool {
    matches!(
        support,
        functions::F_WINDOW_ROW_NUMBER_SUPPORT
            | functions::F_WINDOW_RANK_SUPPORT
            | functions::F_WINDOW_DENSE_RANK_SUPPORT
            | functions::F_WINDOW_PERCENT_RANK_SUPPORT
            | functions::F_WINDOW_CUME_DIST_SUPPORT
            | functions::F_WINDOW_NTILE_SUPPORT
    )
}

/// `SupportRequestWFuncMonotonic`.
pub fn monotonic(support: Oid, function: &WindowFunc, window: &WindowClause) -> Monotonic {
    const EXCLUSION: i32 =
        FRAMEOPTION_EXCLUDE_CURRENT_ROW | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES;
    if is_ranking(support) {
        return Monotonic { increasing: true, decreasing: false };
    }
    if support != functions::F_INT8INC_SUPPORT {
        return Monotonic::default();
    }
    let has = |option: i32| window.frame_options & option != 0;
    // Without the current row a `count(*)` still goes one way; the others can go back.
    let counts_all = function.winfnoid == functions::F_COUNT_ && function.aggfilter.is_none();
    if has(EXCLUSION) && !(has(FRAMEOPTION_EXCLUDE_CURRENT_ROW) && counts_all) {
        return Monotonic::default();
    }
    // Without an order all the rows of a range are peers.
    let same = window.order_clause.is_empty() && has(FRAMEOPTION_RANGE);
    Monotonic {
        increasing: same || has(FRAMEOPTION_START_UNBOUNDED_PRECEDING),
        decreasing: same || has(FRAMEOPTION_END_UNBOUNDED_FOLLOWING),
    }
}

/// `SupportRequestOptimizeWindowClause`: the cheapest frame for a function that gives the same with any.
pub fn best_frame(support: Oid) -> Option<i32> {
    is_ranking(support).then_some(
        FRAMEOPTION_NONDEFAULT
            | FRAMEOPTION_ROWS
            | FRAMEOPTION_START_UNBOUNDED_PRECEDING
            | FRAMEOPTION_END_CURRENT_ROW,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each modifier is what `format_type` of the reference shows as the type named, taken from `pg_attribute.atttypmod`.
    const VARCHAR_10: i32 = 14;
    const VARCHAR_20: i32 = 24;
    const NUMERIC_5_2: i32 = 327_686;
    const NUMERIC_7_2: i32 = 458_758;
    const NUMERIC_7_3: i32 = 458_759;
    const INTERVAL_DAY: i32 = 589_823;
    const INTERVAL_HOUR: i32 = 67_174_399;
    const INTERVAL_3: i32 = 2_147_418_115;

    #[test]
    fn a_longer_length_changes_nothing() {
        assert_eq!(varchar_keeps(VARCHAR_10, VARCHAR_20), Ok(true));
        assert_eq!(varchar_keeps(VARCHAR_20, VARCHAR_10), Ok(false));
        assert_eq!(varchar_keeps(-1, VARCHAR_10), Ok(false));
        assert_eq!(varchar_keeps(VARCHAR_20, -1), Ok(true));
        assert_eq!((varbit_keeps(5, 8), varbit_keeps(-1, 8)), (Ok(true), Ok(false)));
    }

    #[test]
    fn a_number_keeps_its_scale() {
        assert_eq!(numeric_parts(NUMERIC_7_3), Some((7, 3)));
        assert_eq!(numeric_keeps(NUMERIC_5_2, NUMERIC_7_2), Ok(true));
        assert_eq!(numeric_keeps(NUMERIC_5_2, NUMERIC_7_3), Ok(false));
        assert_eq!(numeric_keeps(-1, NUMERIC_7_2), Ok(false));
    }

    #[test]
    fn a_time_keeps_its_fields_and_its_precision() {
        assert_eq!((time_keeps(-1, 6), time_keeps(3, 2)), (Ok(true), Ok(false)));
        assert_eq!(interval_keeps(INTERVAL_DAY, INTERVAL_HOUR), Ok(true));
        assert_eq!(interval_keeps(INTERVAL_HOUR, INTERVAL_DAY), Ok(false));
        assert_eq!(interval_keeps(-1, INTERVAL_3), Ok(false));
        assert_eq!(interval_keeps(INTERVAL_DAY, INTERVAL_3), Ok(true));
        assert!(interval_least_field(0x0002_0000 | 0x0008_0000).is_err());
    }
}
