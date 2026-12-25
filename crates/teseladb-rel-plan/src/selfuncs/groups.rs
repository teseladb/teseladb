//! Translated from `estimate_num_groups` of utils/adt/selfuncs.c of the reference (see NOTICE): how many groups some
//! expressions make.

use teseladb_rel_core::ids::pg_type::BOOLOID;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::Node;

use super::clamp_row_est;
use super::ndistinct::together;
use super::variable::{VariableStats, examine_variable, num_distinct};
use crate::info::{Planner, RelId, RootId};
use crate::path::ec_join::exprs_known_equal;
use crate::path::functions::set_rows;
use crate::plan::initsplan::ALL_VARS;
use crate::util::clauses::contain_volatile_functions;
use crate::util::expr::expr_type;
use crate::util::manip::remove_nulling_relids;
use crate::util::var::{Pull, PullFlags, pull_var_clause};

/// `GroupVarInfo`.
struct GroupVar {
    var: Node,
    rel: Option<RelId>,
    distinct: f64,
    guessed: bool,
}

/// How many groups `exprs` make of some rows.
pub fn estimate_num_groups(
    p: &mut Planner<'_>,
    root: RootId,
    exprs: &[Node],
    input_rows: f64,
) -> SqlResult<f64> {
    groups_and_guess(p, root, exprs, input_rows).map(|(groups, _)| groups)
}

/// The same, and whether the number of values of some expression was a guess.
pub fn groups_and_guess(
    p: &mut Planner<'_>,
    root: RootId,
    exprs: &[Node],
    input_rows: f64,
) -> SqlResult<(f64, bool)> {
    let input_rows = clamp_row_est(input_rows);
    if exprs.is_empty() {
        return Ok((1.0, false));
    }
    let mut distinct = 1.0;
    // The rows of a function that gives several are as many new groups.
    let mut each = 1.0f64;
    let mut vars = Vec::new();
    for expr in exprs {
        each = each.max(set_rows(p, root, expr)?);
        if expr_type(p.s, expr)? == BOOLOID {
            distinct *= 2.0;
            continue;
        }
        let known = examine_variable(p, root, expr, 0)?;
        if known.stats.is_some() || known.isunique {
            add_var(p, root, &mut vars, expr, &known)?;
            continue;
        }
        // Nothing is known of the expression, so its columns are looked at.
        let inside = pull_var_clause(expr, PullFlags { placeholders: Pull::Recurse, ..ALL_VARS })?;
        if inside.is_empty() && contain_volatile_functions(p.s, expr)? {
            return Ok((input_rows, false));
        }
        for var in inside {
            let known = examine_variable(p, root, &var, 0)?;
            add_var(p, root, &mut vars, &var, &known)?;
        }
    }
    let mut guessed = false;
    while let Some(first) = vars.first().map(|v| v.rel) {
        let (these, others): (Vec<_>, Vec<_>) = vars.into_iter().partition(|v| v.rel == first);
        vars = others;
        distinct *= groups_of(p, root, first, these, &mut guessed)?;
    }
    Ok(((distinct * each).ceil().min(input_rows).max(1.0), guessed))
}

/// The groups the columns of a relation make.
fn groups_of(
    p: &mut Planner<'_>,
    root: RootId,
    rel: Option<RelId>,
    mut vars: Vec<GroupVar>,
    guessed: &mut bool,
) -> SqlResult<f64> {
    let mut each = Vec::new();
    if let Some(rel) = rel {
        while let Some(values) = together(p, root, rel, &mut vars, |v| &v.var)? {
            each.push(values);
        }
    }
    *guessed |= vars.iter().any(|v| v.guessed);
    each.extend(vars.iter().map(|v| v.distinct));
    let rel = rel.map(|r| &p.st[r]).filter(|r| r.tuples > 0.0);
    let Some(rel) = rel else { return Ok(1.0) };
    let mut distinct: f64 = each.iter().product();
    let mut most = rel.tuples;
    if each.len() > 1 {
        // The columns are probably not independent.
        let largest = each.iter().copied().fold(1.0, f64::max);
        most = (most * 0.1).max(largest).min(rel.tuples);
    }
    distinct = distinct.min(most);
    if distinct > 0.0 && rel.rows < rel.tuples {
        let left_out = (rel.tuples - rel.rows) / rel.tuples;
        distinct *= 1.0 - left_out.powf(rel.tuples / distinct);
    }
    Ok(clamp_row_est(distinct))
}

/// `add_unique_group_var`. Of the columns that the query makes equal, only the one with the fewest values counts.
fn add_var(
    p: &mut Planner<'_>,
    root: RootId,
    vars: &mut Vec<GroupVar>,
    var: &Node,
    known: &VariableStats,
) -> SqlResult<()> {
    let (distinct, guessed) = num_distinct(p, known)?;
    let mut var = var.clone();
    remove_nulling_relids(&mut var, &p.st[root].outer_join_rels, &Default::default())?;
    let mut at = 0;
    while let Some(other) = vars.get(at) {
        if other.var == var {
            return Ok(());
        }
        if other.rel != known.rel && exprs_known_equal(p.st, root, &var, &other.var, Oid::INVALID) {
            if other.distinct <= distinct {
                return Ok(());
            }
            vars.remove(at);
        } else {
            at += 1;
        }
    }
    vars.push(GroupVar { var, rel: known.rel, distinct, guessed });
    Ok(())
}
