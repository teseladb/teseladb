//! What the wrapper keeps of each relation while a query is planned: `PgFdwRelationInfo` of its header.

use std::rc::Rc;

use teseladb_rel_catalog::foreign::{Mapping, Server, Table};
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{Bitmapset, JoinType, Node};
use teseladb_rel_plan::info::rel::{RelKind, UpperRel};
use teseladb_rel_plan::info::{Planner, RelId, Relids, RinfoId};
use teseladb_rel_plan::util::cost::QualCost;

use super::shippable::Shippable;

/// The two sides of a join that is done there.
#[derive(Clone, Copy, Debug)]
pub struct Sides {
    /// Its left side.
    pub outer: RelId,
    /// Its right side.
    pub inner: RelId,
    /// Which kind of join it is.
    pub kind: JoinType,
    /// Whether each side is written as a subquery.
    pub subquery: (bool, bool),
}

/// What is kept of a relation.
#[derive(Clone, Debug, Default)]
pub struct Info {
    /// Whether it can be worked out there.
    pub is_safe: bool,
    /// The conditions looked at there and here.
    pub remote_conds: Vec<RinfoId>,
    /// The conditions that have to be looked at here.
    pub local_conds: Vec<RinfoId>,
    /// The conditions that the text of the scan has.
    pub final_remote_exprs: Vec<Node>,
    /// The columns that have to come, counted from the first of the system.
    pub attrs_used: Bitmapset,
    /// Whether the order of the query can be left to the other server.
    pub order_is_safe: bool,
    /// The cost of looking at the local conditions of a row.
    pub local_conds_cost: QualCost,
    /// The part of the rows they keep.
    pub local_conds_sel: f64,
    /// The part of the rows the conditions of the join keep.
    pub joinclause_sel: f64,
    /// The rows it gives.
    pub rows: f64,
    /// How wide they are.
    pub width: i32,
    /// How many nodes are of kinds that are not wanted.
    pub disabled_nodes: i32,
    /// The cost until the first row.
    pub startup_cost: f64,
    /// The cost of all.
    pub total_cost: f64,
    /// The rows that come, and the costs without bringing them; negative when they are not known yet.
    pub retrieved_rows: f64,
    /// The cost there until the first row.
    pub rel_startup_cost: f64,
    /// The cost there of all.
    pub rel_total_cost: f64,
    /// Whether the other server is asked how much a query costs.
    pub use_remote_estimate: bool,
    /// The cost of a connection.
    pub fdw_startup_cost: f64,
    /// The cost of bringing a row.
    pub fdw_tuple_cost: f64,
    /// What the other server has.
    pub shippable: Shippable,
    /// Whether its rows can be waited for while others are read.
    pub async_capable: bool,
    /// The table.
    pub table: Option<Rc<Table>>,
    /// The server.
    pub server: Option<Rc<Server>>,
    /// Who connects, when the other server is asked.
    pub user: Option<Rc<Mapping>>,
    /// How many rows come at a time.
    pub fetch_size: i32,
    /// Its name for `EXPLAIN`; of a table, its number.
    pub name: String,
    /// The sides of a join, or the input of a step above as both of them.
    pub sides: Option<Sides>,
    /// The conditions of a join.
    pub joinclauses: Vec<RinfoId>,
    /// Which step above the joins it is.
    pub stage: Option<UpperRel>,
    /// What a step above the joins gives.
    pub grouped_tlist: Vec<Node>,
    /// The tables inside the subqueries below.
    pub lower_subquery_rels: Relids,
    /// The tables that nothing above can name.
    pub hidden_subquery_rels: Relids,
    /// The number its name has as a subquery.
    pub relation_index: i32,
}

impl Info {
    /// The input of a step above the joins, or the left side of a join.
    pub fn outer(&self) -> SqlResult<RelId> {
        self.sides().map(|s| s.outer)
    }

    /// The sides of a join.
    pub fn sides(&self) -> SqlResult<Sides> {
        self.sides.ok_or_else(|| SqlError::internal("a foreign relation without sides"))
    }
}

/// What is kept of a relation, if the wrapper looked at it.
pub fn known(p: &Planner<'_>, rel: RelId) -> Option<Rc<Info>> {
    p.st[rel].wrapper.as_ref()?.private.clone()?.downcast::<Info>().ok()
}

/// `IS_UPPER_REL`: whether a relation is of a step above the joins, for all the rows or for those of a partition.
pub fn is_upper(p: &Planner<'_>, rel: RelId) -> bool {
    matches!(p.st[rel].kind, RelKind::Upper | RelKind::OtherUpper)
}

/// What is kept of a relation.
pub fn info(p: &Planner<'_>, rel: RelId) -> SqlResult<Rc<Info>> {
    known(p, rel).ok_or_else(|| SqlError::internal("a foreign relation that was not looked at"))
}

/// Keeps something of a relation.
pub fn keep(p: &mut Planner<'_>, rel: RelId, info: Info) {
    if let Some(wrapper) = &mut p.st[rel].wrapper {
        wrapper.private = Some(Rc::new(info));
    }
}

/// Changes something of what is kept of a relation.
pub fn change(p: &mut Planner<'_>, rel: RelId, f: impl FnOnce(&mut Info)) -> SqlResult<()> {
    let mut kept = info(p, rel)?;
    f(Rc::make_mut(&mut kept));
    if let Some(wrapper) = &mut p.st[rel].wrapper {
        wrapper.private = Some(kept);
    }
    Ok(())
}

/// The tables a relation reads: a step above the joins does not have its own.
pub fn scanned(p: &Planner<'_>, rel: RelId) -> SqlResult<Relids> {
    if !is_upper(p, rel) {
        return Ok(p.st[rel].relids.clone());
    }
    Ok(p.st[info(p, rel)?.outer()?].relids.clone())
}
