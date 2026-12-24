//! Translated from `examine_variable` and its like of utils/adt/selfuncs.c of the reference (see NOTICE): what the
//! statistics say of an expression.

use std::rc::Rc;

use teseladb_rel_core::ids::{CacheId, pg_statistic, pg_type};
use teseladb_rel_core::{Datum, Oid, Row, SqlError, SqlResult};
use teseladb_rel_nodes::{
    Bitmapset, Node, PlaceHolderVar, Query, RTEKind, RTEPermissionInfo, RangeTblEntry, TargetEntry,
    Var,
};

use super::clamp_row_est;
use crate::info::clause::SpecialJoinInfo;
use crate::info::rel::{IndexOptInfo, RelOptInfo, StatisticExtInfo};
use crate::info::target::entry;
use crate::info::{Planner, RelId, RootId, Seen};
use crate::plan::ctes::cte_plan;
use crate::stats::slot::{SLOT_NUMBERS, stats_slot};
use crate::util::acl;
use crate::util::catalog::func_leakproof;
use crate::util::const_fold::estimate_expression_value;
use crate::util::expr::{expr_type, expr_typmod};
use crate::util::manip::remove_nulling_relids;
use crate::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varnos};
use crate::util::walk::{Mutate, Walk, mutate, mutate_children, walk, walk_children};

/// How many different values there are when nothing is known.
pub const DEFAULT_NUM_DISTINCT: f64 = 200.0;

/// The columns of the system that say where a row is and which table it is of.
pub const SELF_ITEM_POINTER: i16 = -1;
/// `tableoid`.
pub const TABLE_OID: i16 = -6;

/// What is known of an expression: `VariableStatData`.
#[derive(Clone, Debug)]
pub struct VariableStats {
    /// The expression.
    pub var: Node,
    /// The relation it is of; `None` when it is of none, or of several and there is no relation of them.
    pub rel: Option<RelId>,
    /// Its row of `pg_statistic`.
    pub stats: Option<Rc<Row>>,
    /// The type it shows.
    pub vartype: Oid,
    /// The type of what is under a change of name.
    pub atttype: Oid,
    /// The modifier of what is under it.
    pub atttypmod: i32,
    /// Whether an index or a `DISTINCT` says that no two rows have the same.
    pub isunique: bool,
    /// Whether the user can read the rows the statistics are of.
    pub acl_ok: bool,
}

impl VariableStats {
    /// The part of the rows where it is null.
    pub fn null_fraction(&self) -> SqlResult<f64> {
        match &self.stats {
            Some(row) => Ok(f64::from(row.need(pg_statistic::STANULLFRAC)?.as_f32()?)),
            None => Ok(0.0),
        }
    }

    /// `statistic_proc_security_check`: whether a function can be given the values of the statistics.
    pub fn may_call(&self, p: &mut Planner<'_>, function: Oid) -> SqlResult<bool> {
        Ok(self.acl_ok || (function.is_valid() && func_leakproof(p.s, function)?))
    }
}

/// An expression compared with another: what `get_restriction_variable` finds.
#[derive(Clone, Debug)]
pub struct Restriction {
    /// The expression with columns of the relation.
    pub vardata: VariableStats,
    /// The other one, worked out if it can be.
    pub other: Node,
    /// Whether the first is on the left.
    pub varonleft: bool,
}

/// Which argument of a condition has the columns and which the value. `None` when there are not one of each.
pub fn get_restriction_variable(
    p: &mut Planner<'_>,
    root: RootId,
    args: &[Node],
    var_relid: i32,
) -> SqlResult<Option<Restriction>> {
    let [left, right] = args else { return Ok(None) };
    let left = examine_variable(p, root, left, var_relid)?;
    let right = examine_variable(p, root, right, var_relid)?;
    let (vardata, other, varonleft) = match (left.rel, right.rel) {
        (Some(_), None) => (left, right.var, true),
        (None, Some(_)) => (right, left.var, false),
        _ => return Ok(None),
    };
    let params = p.st.glob.bound_params.clone();
    let other = estimate_expression_value(p.s, params.as_ref(), other)?;
    Ok(Some(Restriction { vardata, other, varonleft }))
}

/// `get_join_variables`: the two sides of a condition of a join, and whether the first is of the right side of the join.
pub fn get_join_variables(
    p: &mut Planner<'_>,
    root: RootId,
    args: &[Node],
    sjinfo: &SpecialJoinInfo,
) -> SqlResult<(VariableStats, VariableStats, bool)> {
    let [left, right] = args else {
        return Err(SqlError::internal("join operator should take two arguments"));
    };
    let left = examine_variable(p, root, left, 0)?;
    let right = examine_variable(p, root, right, 0)?;
    let within = |v: &VariableStats, side: &Bitmapset| {
        v.rel.is_some_and(|rel| p.st[rel].relids.is_subset(side))
    };
    let reversed = within(&left, &sjinfo.syn_righthand) || within(&right, &sjinfo.syn_lefthand);
    Ok((left, right, reversed))
}

/// What is known of an expression. With `var_relid` the columns of the other relations are values.
pub fn examine_variable(
    p: &mut Planner<'_>,
    root: RootId,
    node: &Node,
    var_relid: i32,
) -> SqlResult<VariableStats> {
    let mut vardata = VariableStats {
        var: node.clone(),
        rel: None,
        stats: None,
        vartype: expr_type(p.s, node)?,
        atttype: Oid::INVALID,
        atttypmod: -1,
        isunique: false,
        acl_ok: false,
    };
    let stripped = strip_all_phvs_deep(p, node)?;
    let mut base = &stripped;
    while let Node::RelabelType(r) = base {
        base = r.arg.as_ref().unwrap_or(&Node::Null);
    }
    if let Node::Var(var) = base
        && (var_relid == 0 || var_relid == var.varno)
    {
        let rel = p[root].base_rel(var.varno)?;
        vardata.var = base.clone();
        vardata.rel = Some(rel);
        vardata.atttype = var.vartype;
        vardata.atttypmod = var.vartypmod;
        vardata.isunique = has_unique_index(&p[rel], var.varattno);
        examine_simple_variable(p, root, var, &mut vardata)?;
        return Ok(vardata);
    }
    // The outer joins only say whether it can be null, which here does not matter.
    let varnos = pull_varnos(Some(&Seen { st: p.st, root }), base)?;
    let basevarnos = p[root].without_outer_joins(&varnos);
    let mut onerel = None;
    if let Some(relid) = basevarnos.single() {
        if var_relid == 0 || var_relid as usize == relid {
            onerel = Some(p[root].base_rel(relid as i32)?);
            vardata.rel = onerel;
            vardata.var = base.clone();
        }
    } else if !basevarnos.is_empty() {
        if var_relid == 0 {
            vardata.rel = p.find_join_rel(root, &varnos);
            vardata.var = base.clone();
        } else if usize::try_from(var_relid).is_ok_and(|v| varnos.contains(v)) {
            vardata.rel = Some(p[root].base_rel(var_relid)?);
            vardata.var = base.clone();
        }
    }
    vardata.atttype = expr_type(p.s, &vardata.var)?;
    vardata.atttypmod = expr_typmod(p.s, &vardata.var)?;
    if let Some(rel) = onerel {
        let mut node = vardata.var.clone();
        if varnos.overlaps(&p[root].outer_join_rels) {
            remove_nulling_relids(&mut node, &p[root].outer_join_rels, &Bitmapset::new())?;
        }
        examine_expression(p, root, rel, &node, &mut vardata)?;
    }
    Ok(vardata)
}

fn without_relabel(node: &Node) -> &Node {
    match node {
        Node::RelabelType(r) => r.arg.as_ref().unwrap_or(&Node::Null),
        node => node,
    }
}

/// The statistics of an index over the expression, or of `CREATE STATISTICS`.
fn examine_expression(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    node: &Node,
    vardata: &mut VariableStats,
) -> SqlResult<()> {
    let relid = p[rel].relid;
    let indexes = p[rel].indexlist.clone();
    for index in indexes.iter().filter(|i| !i.indexprs.is_empty()) {
        let mut exprs = index.indexprs.iter();
        for (pos, key) in index.indexkeys.iter().enumerate() {
            if *key != 0 {
                continue;
            }
            let expr = exprs
                .next()
                .ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
            if without_relabel(expr) != node {
                continue;
            }
            if index.nkeycolumns == 1 && pos == 0 && unique_for_all(index) {
                vardata.isunique = true;
            }
            if index.indpred.is_empty() {
                let keys = [index.indexoid.into(), Datum::Int2(pos as i16 + 1), false.into()];
                vardata.stats = p.s.lookup(CacheId::Statrelattinh, &keys)?;
                vardata.acl_ok = vardata.stats.is_none()
                    || all_rows_selectable(p, root, relid, &Bitmapset::new())?;
            }
            if vardata.stats.is_some() {
                return Ok(());
            }
        }
    }
    let inh = p[root].rte(relid)?.inh;
    let statlist = p[rel].statlist.clone();
    let of_exprs = |i: &&Rc<StatisticExtInfo>| {
        i.kind == teseladb_rel_core::ids::pg_statistic_ext::STATS_EXT_EXPRESSIONS
            && i.inherit == inh
    };
    for info in statlist.iter().filter(of_exprs) {
        if vardata.stats.is_some() {
            break;
        }
        let Some(pos) = info.exprs.iter().position(|e| without_relabel(e) == node) else {
            continue;
        };
        vardata.stats = crate::stats::extended::expression_stats(p.s, info.stat_oid, inh, pos)?;
        vardata.acl_ok = all_rows_selectable(p, root, relid, &Bitmapset::new())?;
    }
    Ok(())
}

/// Whether an index says that no two rows of the query have the same key.
fn unique_for_all(index: &IndexOptInfo) -> bool {
    index.unique && (index.indpred.is_empty() || index.pred_ok)
}

/// `has_unique_index`: whether there is a unique index of a column alone.
pub fn has_unique_index(rel: &RelOptInfo, attno: i16) -> bool {
    rel.indexlist.iter().any(|index| {
        index.nkeycolumns == 1 && index.indexkeys.first() == Some(&attno) && unique_for_all(index)
    })
}

/// An expression without any placeholder, however deep.
fn strip_all_phvs_deep(p: &Planner<'_>, node: &Node) -> SqlResult<Node> {
    struct Contain;
    impl Walk for Contain {
        fn node(&mut self, node: &Node) -> SqlResult<bool> {
            Ok(matches!(node, Node::PlaceHolderVar(_)) || walk_children(node, self)?)
        }
    }
    struct Strip;
    impl Mutate for Strip {
        fn node(&mut self, node: &mut Node) -> SqlResult<()> {
            while let Node::PlaceHolderVar(phv) = node {
                let PlaceHolderVar { phexpr, .. } = &mut **phv;
                *node = phexpr.take().unwrap_or_default();
            }
            mutate_children(node, self)
        }
    }
    let mut node = node.clone();
    if p.glob.last_ph_id != 0 && walk(&node, &mut Contain)? {
        mutate(&mut node, &mut Strip)?;
    }
    Ok(node)
}

/// The columns a subquery gives.
fn output_list(query: &Query) -> &[Node] {
    if query.returning_list.is_empty() { &query.target_list } else { &query.returning_list }
}

/// Whether the only clause of a list is of this entry; `None` when the list is empty.
fn is_only(entry: &TargetEntry, clauses: &[Node]) -> Option<bool> {
    let first = clauses.first()?;
    let of_entry = matches!(first, Node::SortGroupClause(c)
        if entry.ressortgroupref > 0 && c.tle_sort_group_ref == entry.ressortgroupref);
    Some(clauses.len() == 1 && of_entry)
}

fn examine_simple_variable(
    p: &mut Planner<'_>,
    root: RootId,
    var: &Var,
    vardata: &mut VariableStats,
) -> SqlResult<()> {
    p.s.check_stack()?;
    let rte = p.st[root].rte(var.varno)?;
    let subroot = match rte.rtekind {
        RTEKind::RteRelation => {
            let keys = [rte.relid.into(), Datum::Int2(var.varattno), rte.inh.into()];
            vardata.stats = p.s.lookup(CacheId::Statrelattinh, &keys)?;
            let column = i32::from(var.varattno) - FIRST_LOW_INVALID_ATTRIBUTE;
            let column = Bitmapset::singleton(usize::try_from(column).unwrap_or(0));
            vardata.acl_ok =
                vardata.stats.is_none() || all_rows_selectable(p, root, var.varno, &column)?;
            return Ok(());
        }
        RTEKind::RteSubquery if !rte.inh && var.varattno != 0 => {
            p.st[p.st[root].base_rel(var.varno)?].subroot
        }
        RTEKind::RteCte if !rte.self_reference && var.varattno != 0 => {
            Some(p.st.glob.subroots[cte_plan(p.st, root, rte)?])
        }
        _ => return Ok(()),
    };
    // A subquery not planned yet, or one that turned out to give nothing.
    let Some(subroot) = subroot else { return Ok(()) };
    let query = &p.st[subroot].parse;
    if query.set_operations.is_some() || !query.grouping_sets.is_empty() {
        return Ok(());
    }
    let column = output_list(query).iter().filter_map(entry).find(|e| e.resno == var.varattno);
    let Some(column) = column.filter(|e| !e.resjunk) else {
        let name = rte.eref.as_ref().and_then(|a| a.aliasname.as_deref()).unwrap_or("");
        return Err(SqlError::internal(format!(
            "subquery {name} does not have attribute {}",
            var.varattno
        )));
    };
    let grouped =
        is_only(column, &query.distinct_clause).or_else(|| is_only(column, &query.group_clause));
    if let Some(alone) = grouped {
        vardata.isunique |= alone;
        return Ok(());
    }
    if rte.security_barrier {
        return Ok(());
    }
    match &column.expr {
        Some(Node::Var(inner)) if inner.varlevelsup == 0 => {
            let inner = inner.clone();
            examine_simple_variable(p, subroot, &inner, vardata)
        }
        _ => Ok(()),
    }
}

/// Whether the user can read all the rows of a table, at least these columns (numbered from
/// `FIRST_LOW_INVALID_ATTRIBUTE`); none means every one.
pub fn all_rows_selectable(
    p: &mut Planner<'_>,
    root: RootId,
    mut varno: i32,
    columns: &Bitmapset,
) -> SqlResult<bool> {
    let r = &p.st[root];
    let mut userid = match r.base_rel_opt(varno) {
        Some(rel) => p.st[rel].userid,
        None => permission_info(&r.parse.rteperminfos, r.rte(varno)?)?.check_as_user,
    };
    if !userid.is_valid() {
        userid = p.s.user;
    }
    let mut columns = columns.clone();
    // The permissions are those of the table the query names.
    while let Some(child) = r.append_rels.get(varno as usize).and_then(Option::as_ref) {
        let parent = child.parent_relid as i32;
        if r.rte(parent)?.rtekind != RTEKind::RteRelation {
            break;
        }
        let Some(mapped) = parent_columns(child, &columns) else { return Ok(false) };
        columns = mapped;
        varno = parent;
    }
    let rte = r.rte(varno)?;
    if !rte.security_quals.is_empty() {
        return Ok(false);
    }
    if acl::can_select(p.s, rte.relid, userid)? {
        return Ok(true);
    }
    if columns.is_empty() {
        return Ok(false);
    }
    for column in columns.iter() {
        let attno = (column as i32 + FIRST_LOW_INVALID_ATTRIBUTE) as i16;
        if !acl::can_select_column(p.s, rte.relid, attno, userid)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The columns of the parent of a child, or `None` if one is only of the child.
fn parent_columns(
    child: &teseladb_rel_nodes::AppendRelInfo,
    columns: &Bitmapset,
) -> Option<Bitmapset> {
    let parent = |attno: i32| match attno {
        ..0 => Some(attno),
        _ => {
            let column = child.parent_colnos.get(attno as usize - 1);
            column.map(|a| i32::from(*a)).filter(|a| *a != 0)
        }
    };
    let mut mapped = Bitmapset::new();
    let mut add = |attno: i32| -> Option<()> {
        mapped.insert((parent(attno)? - FIRST_LOW_INVALID_ATTRIBUTE) as usize);
        Some(())
    };
    for column in columns.iter() {
        match column as i32 + FIRST_LOW_INVALID_ATTRIBUTE {
            0 => (1..=child.num_child_cols).try_for_each(&mut add)?,
            attno => add(attno)?,
        }
    }
    Some(mapped)
}

/// `getRTEPermissionInfo`.
pub fn permission_info<'a>(
    infos: &'a [Node],
    rte: &RangeTblEntry,
) -> SqlResult<&'a RTEPermissionInfo> {
    let place = (rte.perminfoindex as usize).checked_sub(1);
    match place.and_then(|n| infos.get(n)) {
        Some(Node::RTEPermissionInfo(info)) if info.relid == rte.relid => Ok(info),
        Some(Node::RTEPermissionInfo(info)) => Err(SqlError::internal(format!(
            "permission info at index {} (with relid={}) does not match provided RTE (with relid={})",
            rte.perminfoindex, info.relid, rte.relid
        ))),
        _ => Err(SqlError::internal(format!(
            "invalid perminfoindex {} in RTE with relid {}",
            rte.perminfoindex, rte.relid
        ))),
    }
}

/// `get_variable_numdistinct`: how many different values an expression has, and whether that is a guess.
pub fn num_distinct(p: &Planner<'_>, vardata: &VariableStats) -> SqlResult<(f64, bool)> {
    let rel = vardata.rel.map(|r| &p[r]);
    let mut distinct = match &vardata.stats {
        Some(row) => f64::from(row.need(pg_statistic::STADISTINCT)?.as_f32()?),
        None if vardata.vartype == pg_type::BOOLOID => 2.0,
        None if rel.is_some_and(|r| r.rtekind == RTEKind::RteValues) => -1.0,
        None => match &vardata.var {
            Node::Var(v) if v.varattno == SELF_ITEM_POINTER => -1.0,
            Node::Var(v) if v.varattno == TABLE_OID => 1.0,
            _ => 0.0,
        },
    };
    if vardata.isunique {
        distinct = -(1.0 - vardata.null_fraction()?);
    }
    if distinct > 0.0 {
        return Ok((clamp_row_est(distinct), false));
    }
    let tuples = rel.map_or(0.0, |r| r.tuples);
    if tuples <= 0.0 {
        return Ok((DEFAULT_NUM_DISTINCT, true));
    }
    if distinct < 0.0 {
        return Ok((clamp_row_est(-distinct * tuples), false));
    }
    if tuples < DEFAULT_NUM_DISTINCT {
        return Ok((clamp_row_est(tuples), false));
    }
    Ok((DEFAULT_NUM_DISTINCT, true))
}

/// The mean length of the arrays of an expression, if there are statistics of it.
pub fn array_length(p: &mut Planner<'_>, root: RootId, node: &Node) -> SqlResult<Option<f64>> {
    let vardata = examine_variable(p, root, node, 0)?;
    let Some(row) = &vardata.stats else { return Ok(None) };
    let slot = stats_slot(p.s, row, pg_statistic::STATISTIC_KIND_DECHIST, None, SLOT_NUMBERS)?;
    Ok(slot.and_then(|s| s.numbers.last().map(|n| clamp_row_est(f64::from(*n)))))
}
