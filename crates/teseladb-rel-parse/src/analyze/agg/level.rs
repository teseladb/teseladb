//! Translated from check_agglevels_and_constraints and check_agg_arguments of parser/parse_agg.c of the reference (see
//! NOTICE): the query an aggregate is of, which is the innermost one with a column in its arguments.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, RTEKind, Visit, expr_location};

use crate::analyze::kind::ExprKind;
use crate::analyze::state::ParseState;
use crate::analyze::walk::{Step, locate_agg_of_level, locate_var_of_level, look};

/// What an aggregate or a `GROUPING` has.
#[derive(Clone, Copy)]
pub(super) struct Parts<'a> {
    /// The direct arguments.
    pub direct: &'a [Node],
    /// The arguments.
    pub args: &'a Vec<Node>,
    /// The condition.
    pub filter: Option<&'a Node>,
    /// Where it was written.
    pub location: i32,
    /// Whether it is an aggregate.
    pub aggregate: bool,
}

/// The innermost queries found in the arguments.
#[derive(Default)]
struct Innermost {
    var: Option<u32>,
    aggregate: Option<u32>,
    cte: Option<(u32, String)>,
}

fn nearest(found: &mut Option<u32>, up: u32, level: u32) {
    let Some(up) = up.checked_sub(level) else { return };
    *found = Some(found.map_or(up, |known| known.min(up)));
}

impl Innermost {
    fn search(&mut self, p: &ParseState<'_>, tree: &impl Visit) -> SqlResult<()> {
        let mut error = None;
        look(tree, &mut |node, level| {
            match node {
                Node::Var(v) => {
                    nearest(&mut self.var, v.varlevelsup, level);
                    return Step::Over;
                }
                Node::Aggref(a) => nearest(&mut self.aggregate, a.agglevelsup, level),
                Node::GroupingFunc(g) => nearest(&mut self.aggregate, g.agglevelsup, level),
                Node::RangeTblEntry(entry) if entry.rtekind == RTEKind::RteCte => {
                    let known = self.cte.as_ref().map(|(up, _)| *up);
                    if let Some(up) = entry.ctelevelsup.checked_sub(level)
                        && known.is_none_or(|known| known > up)
                    {
                        let name = entry.eref.as_deref().and_then(|a| a.aliasname.clone());
                        self.cte = Some((up, name.unwrap_or_default()));
                    }
                }
                _ => {}
            }
            if level > 0 {
                return Step::Into;
            }
            error = match node {
                Node::FuncExpr(f) if f.funcretset => Some(gives_rows(p, node)),
                Node::OpExpr(o) if o.opretset => Some(gives_rows(p, node)),
                Node::WindowFunc(w) => {
                    let message = "aggregate function calls cannot contain window function calls";
                    Some(p.error(states::GROUPING_ERROR, message, w.location))
                }
                _ => return Step::Into,
            };
            Step::Stop
        });
        error.map_or(Ok(()), Err)
    }

    fn check_cte(&self, p: &ParseState<'_>, level: u32, location: i32) -> SqlResult<()> {
        let Some((_, name)) = self.cte.as_ref().filter(|(up, _)| *up < level) else {
            return Ok(());
        };
        let message = "outer-level aggregate cannot use a nested CTE";
        let error = p.error(states::FEATURE_NOT_SUPPORTED, message, location);
        Err(error.detail(format!("CTE \"{name}\" is below the aggregate's semantic level.")))
    }
}

fn gives_rows(p: &ParseState<'_>, node: &Node) -> SqlError {
    let message = "aggregate function calls cannot contain set-returning function calls";
    let error = p.error(states::FEATURE_NOT_SUPPORTED, message, expr_location(node));
    error.hint("You might be able to move the set-returning function into a LATERAL FROM item.")
}

fn nested(p: &ParseState<'_>, location: i32) -> SqlError {
    p.error(states::GROUPING_ERROR, "aggregate function calls cannot be nested", location)
}

fn level_of(p: &ParseState<'_>, parts: Parts<'_>) -> SqlResult<u32> {
    let mut found = Innermost::default();
    found.search(p, parts.args)?;
    let filter = parts.filter.cloned();
    found.search(p, &filter)?;
    let level = match (found.var, found.aggregate) {
        (Some(var), Some(aggregate)) => var.min(aggregate),
        (var, aggregate) => var.or(aggregate).unwrap_or(0),
    };
    if found.aggregate == Some(level) {
        let mut location = locate_agg_of_level(parts.args, level);
        if location < 0 {
            location = locate_agg_of_level(&filter, level);
        }
        return Err(nested(p, location));
    }
    found.check_cte(p, level, parts.location)?;
    if parts.direct.is_empty() {
        return Ok(level);
    }
    // The direct arguments are evaluated once for each group, so they can only use what is outside it.
    let direct = parts.direct.to_vec();
    let mut found = Innermost::default();
    found.search(p, &direct)?;
    if let Some(var) = found.var.filter(|var| *var < level) {
        let message =
            "outer-level aggregate cannot contain a lower-level variable in its direct arguments";
        return Err(p.error(states::GROUPING_ERROR, message, locate_var_of_level(&direct, var)));
    }
    if let Some(aggregate) = found.aggregate.filter(|aggregate| *aggregate <= level) {
        return Err(nested(p, locate_agg_of_level(&direct, aggregate)));
    }
    found.check_cte(p, level, parts.location)?;
    Ok(level)
}

/// Where an aggregate cannot be, by the name the messages give it.
fn forbidden(kind: ExprKind) -> Option<&'static str> {
    match kind {
        ExprKind::None
        | ExprKind::Other
        | ExprKind::Having
        | ExprKind::WindowPartition
        | ExprKind::WindowOrder
        | ExprKind::SelectTarget
        | ExprKind::OrderBy
        | ExprKind::DistinctOn => None,
        ExprKind::FromSubselect => Some("FROM clause of their own query level"),
        kind => Some(kind.place()),
    }
}

/// The query an aggregate is of, after checking that it can be there.
pub(super) fn check_levels(p: &mut ParseState<'_>, parts: Parts<'_>) -> SqlResult<u32> {
    let up = level_of(p, parts)?;
    let level = p.level_mut(up)?;
    level.has_aggs = true;
    let Some(place) = forbidden(level.expr_kind) else { return Ok(up) };
    let what = if parts.aggregate { "aggregate functions" } else { "grouping operations" };
    let message = format!("{what} are not allowed in {place}");
    Err(p.error(states::GROUPING_ERROR, message, parts.location))
}
