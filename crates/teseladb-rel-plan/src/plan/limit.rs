//! Translated from the parts of optimizer/plan/planner.c of the reference (see NOTICE) about `LIMIT` and `OFFSET`.

use crate::info::{Planner, RootId};
use crate::util::const_fold::estimate_expression_value;
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{Node, Query};

/// A part of the rows for a limit that is not known.
const UNKNOWN_LIMIT: f64 = 0.10;

/// The value of a limit that is known: 0 when there is none and -1 when it is not known.
pub fn limit_estimate(p: &mut Planner<'_>, clause: Option<Node>, least: i64) -> SqlResult<i64> {
    let Some(clause) = clause else { return Ok(0) };
    let params = p.st.glob.bound_params.clone();
    match estimate_expression_value(p.s, params.as_ref(), clause)? {
        Node::Const(c) => match &c.constvalue {
            Some(value) => Ok(value.as_i64()?.max(least)),
            None => Ok(0),
        },
        _ => Ok(-1),
    }
}

/// `preprocess_limit`: the part of the rows wanted once the limits are looked at, the offset and the count.
pub fn preprocess_limit(
    p: &mut Planner<'_>,
    root: RootId,
    fraction: f64,
) -> SqlResult<(f64, i64, i64)> {
    let count = limit_estimate(p, p.st[root].parse.limit_count.clone(), 1)?;
    let offset = limit_estimate(p, p.st[root].parse.limit_offset.clone(), 0)?;
    Ok((limit_fraction(fraction, offset, count), offset, count))
}

/// The arithmetic of `preprocess_limit`: from 1 on it is a number of rows, and under it a part of them.
pub fn limit_fraction(fraction: f64, offset: i64, count: i64) -> f64 {
    if count != 0 {
        let limit =
            if count < 0 || offset < 0 { UNKNOWN_LIMIT } else { count as f64 + offset as f64 };
        return match (fraction >= 1.0, limit >= 1.0) {
            (true, true) => fraction.min(limit),
            (true, false) => fraction,
            (false, true) => limit,
            (false, false) if fraction > 0.0 => fraction.min(limit),
            (false, false) => limit,
        };
    }
    if offset == 0 || fraction <= 0.0 {
        return fraction;
    }
    let limit = if offset < 0 { UNKNOWN_LIMIT } else { offset as f64 };
    match (fraction >= 1.0, limit >= 1.0) {
        (true, true) => fraction + limit,
        (true, false) => limit,
        (false, true) => fraction,
        // All of them.
        (false, false) if fraction + limit >= 1.0 => 0.0,
        (false, false) => fraction + limit,
    }
}

/// `limit_needed`: whether the limits leave anything out.
pub fn limit_needed(query: &Query) -> SqlResult<bool> {
    let counts = match &query.limit_count {
        Some(Node::Const(c)) => c.constvalue.is_some(),
        count => count.is_some(),
    };
    let offsets = match &query.limit_offset {
        Some(Node::Const(c)) => {
            c.constvalue.as_ref().map_or(Ok(false), |v| v.as_i64().map(|n| n != 0))?
        }
        offset => offset.is_some(),
    };
    Ok(counts || offsets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_says_which_part_of_the_rows_is_wanted() {
        // All the rows, and 10 of them.
        assert_eq!(limit_fraction(0.0, 0, 10), 10.0);
        assert_eq!(limit_fraction(0.0, 5, 10), 15.0);
        assert_eq!(limit_fraction(0.0, -1, 10), UNKNOWN_LIMIT);
        assert_eq!(limit_fraction(0.0, 5, 0), 0.0);
        // A cursor, with a part of them or with some.
        assert_eq!(limit_fraction(0.05, 0, -1), 0.05);
        assert_eq!(limit_fraction(3.0, 0, 10), 3.0);
        assert_eq!(limit_fraction(3.0, 0, -1), 3.0);
        assert_eq!(limit_fraction(3.0, 4, 0), 7.0);
        assert_eq!(limit_fraction(0.95, -1, 0), 0.0);
        assert_eq!(limit_fraction(0.5, 7, 0), 0.5);
    }
}
