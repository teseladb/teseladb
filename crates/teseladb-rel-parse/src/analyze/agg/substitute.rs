//! Translated from substitute_grouped_columns and finalize_grouping_exprs of parser/parse_agg.c of the reference (see
//! NOTICE).

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    GroupingFunc, Node, RTEKind, RangeTblEntry, TargetEntry, Var, Visit, expr_location,
};

use super::check::{flatten_joins, functional_key};
use crate::analyze::relation::attribute_name;
use crate::analyze::state::ParseState;
use crate::analyze::walk::{Step, change};
use crate::rewrite::increment_levels;

/// What a query is grouped by.
pub(super) struct Groups {
    /// The columns.
    pub columns: Vec<TargetEntry>,
    /// Those that are columns of a table and in all the sets.
    pub common_vars: Vec<Node>,
    /// The numbers of the columns in all the sets.
    pub common: Vec<i32>,
    /// Whether some of them is not a column of a table.
    pub has_expressions: bool,
    /// Whether there are grouping sets.
    pub has_sets: bool,
    /// The range table, when it has joins.
    pub rtable: Vec<RangeTblEntry>,
}

impl Groups {
    /// The column a node is, seen from some queries inside.
    fn position(&self, node: &Node, level: u32) -> SqlResult<Option<usize>> {
        if level == 0 {
            return Ok(self.columns.iter().position(|c| c.expr.as_ref() == Some(node)));
        }
        for (n, column) in self.columns.iter().enumerate() {
            let mut expr = column.expr.clone();
            increment_levels(&mut expr, level, 0)?;
            if expr.as_ref() == Some(node) {
                return Ok(Some(n));
            }
        }
        Ok(None)
    }

    /// The column of a table a node of the same query is.
    fn position_of_var(&self, var: &Var) -> Option<usize> {
        let is = |c: &TargetEntry| {
            matches!(&c.expr, Some(Node::Var(v)) if v.varno == var.varno
                && v.varattno == var.varattno && v.varlevelsup == 0)
        };
        self.columns.iter().position(is)
    }
}

/// Puts the columns of the entry of the groups in the place of the expressions grouped by.
pub(super) struct Substitute<'g> {
    groups: &'g Groups,
    /// The tables whose columns depend on those grouped by.
    dependent: Vec<i32>,
    /// The primary keys that make it so.
    pub keys: Vec<Oid>,
    direct: bool,
    error: Option<SqlError>,
}

impl<'g> Substitute<'g> {
    pub fn new(groups: &'g Groups) -> Substitute<'g> {
        Substitute { groups, dependent: Vec::new(), keys: Vec::new(), direct: false, error: None }
    }

    pub fn run(
        &mut self,
        s: &mut Session,
        p: &ParseState<'_>,
        tree: &mut impl Visit,
    ) -> SqlResult<()> {
        self.apply(s, p, tree, 0);
        self.error.take().map_or(Ok(()), Err)
    }

    fn apply(
        &mut self,
        s: &mut Session,
        p: &ParseState<'_>,
        tree: &mut impl Visit,
        base: u32,
    ) -> bool {
        change(tree, &mut |node, level| {
            let step = self.see(s, p, node, base + level);
            step.unwrap_or_else(|error| {
                self.error = Some(error);
                Step::Stop
            })
        })
    }

    fn see(
        &mut self,
        s: &mut Session,
        p: &ParseState<'_>,
        node: &mut Node,
        level: u32,
    ) -> SqlResult<Step> {
        match node {
            // The arguments of an aggregate are of the rows, and its direct arguments of the groups.
            Node::Aggref(a) if a.agglevelsup == level => {
                self.direct = true;
                let stopped = self.apply(s, p, &mut a.aggdirectargs, level);
                self.direct = false;
                return Ok(if stopped { Step::Stop } else { Step::Over });
            }
            Node::Aggref(a) if a.agglevelsup > level => return Ok(Step::Over),
            Node::GroupingFunc(g) if g.agglevelsup >= level => return Ok(Step::Over),
            _ => {}
        }
        let groups = self.groups;
        if groups.has_expressions
            && let Some(n) = groups.position(node, level)?
        {
            *node = grouped_var(p, groups, n, level)?.into();
            return Ok(Step::Over);
        }
        let var = match node {
            Node::Const(_) | Node::Param(_) => return Ok(Step::Over),
            Node::Var(var) if var.varlevelsup == level => var,
            Node::Var(_) => return Ok(Step::Over),
            _ => return Ok(Step::Into),
        };
        if !groups.has_expressions
            && let Some(n) = groups.position_of_var(var)
        {
            *node = grouped_var(p, groups, n, level)?.into();
            return Ok(Step::Over);
        }
        if self.dependent.contains(&var.varno) {
            return Ok(Step::Over);
        }
        let entry = p.top.entry(var.varno)?;
        if entry.rtekind == RTEKind::RteRelation
            && let Some(key) = functional_key(s, entry.relid, var.varno, &groups.common_vars)?
        {
            self.dependent.push(var.varno);
            self.keys.push(key);
            return Ok(Step::Over);
        }
        let table = entry.eref.as_deref().and_then(|a| a.aliasname.clone()).unwrap_or_default();
        let column = attribute_name(s, entry, var.varattno)?;
        if level > 0 {
            let message =
                format!("subquery uses ungrouped column \"{table}.{column}\" from outer query");
            return Err(p.error(states::GROUPING_ERROR, message, var.location));
        }
        let message = format!(
            "column \"{table}.{column}\" must appear in the GROUP BY clause or be used in an aggregate function"
        );
        let error = p.error(states::GROUPING_ERROR, message, var.location);
        Err(match self.direct {
            true => error.detail(
                "Direct arguments of an ordered-set aggregate must use only grouped columns.",
            ),
            false => error,
        })
    }
}

fn grouped_var(p: &ParseState<'_>, groups: &Groups, n: usize, level: u32) -> SqlResult<Var> {
    let item = p.top.grouping_item.as_ref();
    let item = item.ok_or_else(|| SqlError::internal("the groups have no entry"))?;
    let column = item.columns.get(n);
    let column = column.ok_or_else(|| SqlError::internal("the groups lack a column"))?;
    let mut var = Var { varlevelsup: level, ..column.var() };
    // It is null in the rows of the sets it is not in.
    let number = groups.columns[n].ressortgroupref as i32;
    if groups.has_sets && !groups.common.contains(&number) {
        var.varnullingrels.insert(item.rtindex as usize);
    }
    Ok(var)
}

/// Leaves in each `GROUPING` of a query the numbers of the columns it names.
pub(super) fn finalize_grouping(
    p: &ParseState<'_>,
    groups: &Groups,
    tree: &mut impl Visit,
) -> SqlResult<()> {
    let mut error = None;
    finalize(p, groups, tree, 0, &mut error);
    error.map_or(Ok(()), Err)
}

fn finalize(
    p: &ParseState<'_>,
    groups: &Groups,
    tree: &mut impl Visit,
    base: u32,
    error: &mut Option<SqlError>,
) -> bool {
    change(tree, &mut |node, level| {
        let level = base + level;
        match node {
            Node::Const(_) | Node::Param(_) => Step::Over,
            Node::Aggref(a) if a.agglevelsup == level => {
                match finalize(p, groups, &mut a.aggdirectargs, level, error) {
                    true => Step::Stop,
                    false => Step::Over,
                }
            }
            Node::Aggref(a) if a.agglevelsup > level => Step::Over,
            Node::GroupingFunc(g) if g.agglevelsup > level => Step::Over,
            Node::GroupingFunc(g) if g.agglevelsup == level => {
                match references(p, groups, g, level) {
                    Ok(refs) => {
                        g.refs = refs;
                        Step::Into
                    }
                    Err(e) => {
                        *error = Some(e);
                        Step::Stop
                    }
                }
            }
            _ => Step::Into,
        }
    })
}

fn references(
    p: &ParseState<'_>,
    groups: &Groups,
    call: &GroupingFunc,
    level: u32,
) -> SqlResult<Vec<Node>> {
    let mut refs = Vec::with_capacity(call.args.len());
    for arg in &call.args {
        let mut arg = arg.clone();
        if !groups.rtable.is_empty() {
            flatten_joins(&groups.rtable, &mut arg, level)?;
        }
        let place = match &arg {
            Node::Var(var) if var.varlevelsup == level => groups.position_of_var(var),
            Node::Var(_) => None,
            arg if groups.has_expressions => groups.position(arg, level)?,
            _ => None,
        };
        let Some(place) = place else {
            let message =
                "arguments to GROUPING must be grouping expressions of the associated query level";
            return Err(p.error(states::GROUPING_ERROR, message, expr_location(&arg)));
        };
        refs.push(Node::IntItem(groups.columns[place].ressortgroupref as i32));
    }
    Ok(refs)
}
