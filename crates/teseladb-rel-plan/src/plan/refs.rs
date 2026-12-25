//! Translated from optimizer/plan/setrefs.c of the reference (see NOTICE): the last pass over a plan. The columns of a node
//! that reads another one point to the columns the other gives, the operators know their functions, and what the plan depends
//! on is noted.

use teseladb_rel_core::ids::pg_type::{OIDOID, REGCLASSOID};
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{
    AggSplit, Bitmapset, INNER_VAR, Join, JoinType, NestLoop, NestLoopParam, Node, OUTER_VAR,
    ParamKind, PlaceHolderVar, Plan, SubPlan, Var, VarReturningType, WindowAgg,
};

use self::modify::fix_modify;
use self::parts::{Parts, fix_no_rows, moved_set, moved_sets, register_prune_info, set_parts};
use self::scans::{fix_foreign, fix_index_only, fix_subquery};
use super::create_gather::given_by;
use super::flat_rtable::add_entries;
use super::min_max::replacement;
use crate::distributed::aggregate::Combine;
use crate::info::target::entry;
use crate::info::{Planner, RootId};
use crate::util::catalog::set_opfuncid;
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::manip::remove_nulling_relids;
use crate::util::walk::{Mutate, mutate, mutate_children, mutate_list};

mod modify;
mod parts;
pub(super) mod scans;

/// What the references of a node need to know of where it is.
#[derive(Clone, Copy)]
struct At {
    root: RootId,
    /// How many entries of the range table are of other levels.
    offset: i32,
    /// How many times the expressions in course are worked out, about.
    times: f64,
}

impl At {
    fn times(self, times: f64) -> At {
        At { times, ..self }
    }

    /// The `varnosyn` of a column in the range table of the whole plan. That of an expression of an index is `INDEX_VAR`,
    /// a negative number, and goes over the end of the unsigned ones.
    fn written(self, varnosyn: u32) -> u32 {
        varnosyn.wrapping_add_signed(self.offset)
    }

    /// `NUM_EXEC_TLIST`: once for each row that comes out.
    fn tlist(self, rows: f64) -> At {
        self.times(rows)
    }

    /// `NUM_EXEC_QUAL`: as if the conditions left half of the rows. It is so for what does not say another thing.
    fn qual(self, rows: f64) -> At {
        self.times(rows * 2.0)
    }

    /// Once for each time the node starts.
    fn once(self) -> At {
        self.times(1.0)
    }
}

/// `set_plan_references`: finishes the plan of a level of the query.
pub fn set_plan_references(p: &mut Planner<'_>, root: RootId, plan: &mut Node) -> SqlResult<()> {
    let offset = p.st.glob.finalrtable.len() as i32;
    add_entries(p, root, false)?;
    for mark in p.st[root].row_marks.clone() {
        let mut mark = mark;
        mark.rti += offset as u32;
        mark.prti += offset as u32;
        p.st.glob.finalrowmarks.push(mark.into());
    }
    for info in p.st[root].append_rel_list.clone() {
        let mut info = info;
        info.parent_relid += offset as u32;
        info.child_relid += offset as u32;
        info.translated_vars = Vec::new();
        p.st.glob.append_relations.push(info.into());
    }
    if !matches!(plan, Node::Null) {
        set_refs(p, plan, At { root, offset, times: 1.0 })?;
    }
    // Of the plans that do the same, only the one that was chosen stays.
    let unused = p.st[root].alternative_plans.difference(&p.st[root].used_plans);
    for id in unused.iter() {
        if let Some(plan) = p.st.glob.subplans.get_mut(id - 1) {
            *plan = Node::Null;
        }
    }
    Ok(())
}

/// What the columns of an expression become.
#[derive(Clone, Copy)]
enum Vars<'a> {
    /// They are of the relation the node reads: `fix_scan_expr`.
    Scan,
    /// They are of the target list below, which has them under a number: `fix_upper_expr`.
    Below { tlist: &'a [Node], varno: i32, nulling: Nulling },
    /// Those of the relation are of the row that is written, and the others of the target list below: `fix_join_expr` of a
    /// `RETURNING`.
    Written { tlist: &'a [Node], varno: i32, relation: i32 },
    /// They are of the target lists of the two sides of a join: `fix_join_expr`.
    Sides { outer: &'a [Node], inner: &'a [Node], nulling: Nulling },
}

/// `NullingRelsMatch`: how the outer joins that can make null a column go with those of the column below.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Nulling {
    Equal,
    /// The column can be null by fewer of them.
    Subset,
    /// The column can be null by more of them.
    Superset,
}

impl Nulling {
    fn holds(self, above: &Bitmapset, below: &Bitmapset) -> bool {
        match self {
            Nulling::Equal => above == below,
            Nulling::Subset => above.is_subset(below),
            Nulling::Superset => below.is_subset(above),
        }
    }
}

struct Fix<'a, 'p> {
    p: &'a mut Planner<'p>,
    at: At,
    vars: Vars<'a>,
}

impl Fix<'_, '_> {
    fn moved(&self, v: &Var) -> Var {
        let mut v = v.clone();
        if v.varno >= 0 {
            v.varno += self.at.offset;
        }
        if v.varnosyn > 0 {
            v.varnosyn = self.at.written(v.varnosyn);
        }
        v
    }

    /// `search_indexed_tlist_for_var`.
    fn below(
        &self,
        v: &Var,
        (tlist, varno): (&[Node], i32),
        nulling: Nulling,
    ) -> SqlResult<Option<Node>> {
        let found = tlist.iter().filter_map(entry).find_map(|e| match &e.expr {
            Some(Node::Var(b)) if (b.varno, b.varattno) == (v.varno, v.varattno) => {
                Some((e.resno, b))
            }
            _ => None,
        });
        let Some((resno, there)) = found else { return Ok(None) };
        if v.varattno > 0 && !nulling.holds(&v.varnullingrels, &there.varnullingrels) {
            return Err(SqlError::internal(format!(
                "wrong varnullingrels {:?} (expected {:?}) for Var {}/{}",
                v.varnullingrels, there.varnullingrels, v.varno, v.varattno
            )));
        }
        let mut v = self.moved(v);
        (v.varno, v.varattno) = (varno, resno);
        Ok(Some(v.into()))
    }

    fn var(&self, v: &Var) -> SqlResult<Node> {
        let missing = || SqlError::internal("variable not found in subplan target list");
        match self.vars {
            Vars::Scan => Ok(self.moved(v).into()),
            Vars::Below { tlist, varno, nulling } => {
                self.below(v, (tlist, varno), nulling)?.ok_or_else(missing)
            }
            Vars::Sides { outer, inner, nulling } => {
                let missing = || SqlError::internal("variable not found in subplan target lists");
                match self.below(v, (outer, OUTER_VAR), nulling)? {
                    Some(found) => Ok(found),
                    None => self.below(v, (inner, INNER_VAR), nulling)?.ok_or_else(missing),
                }
            }
            Vars::Written { tlist, varno, relation } => {
                if v.varreturningtype != VarReturningType::VarReturningDefault {
                    if varno != OUTER_VAR {
                        return Err(SqlError::internal(
                            "variable returning old/new found outside RETURNING list",
                        ));
                    }
                    if v.varno != relation {
                        return Err(SqlError::internal(format!(
                            "wrong varno {} (expected {relation}) for variable returning old/new",
                            v.varno
                        )));
                    }
                }
                let is_own = v.varno == relation;
                // A `RETURNING` never takes a column of the relation from the rows below, which have it as it was.
                if (!is_own || varno != OUTER_VAR)
                    && let Some(found) = self.below(v, (tlist, varno), Nulling::Equal)?
                {
                    return Ok(found);
                }
                let missing = || SqlError::internal("variable not found in subplan target lists");
                is_own.then(|| self.moved(v).into()).ok_or_else(missing)
            }
        }
    }

    /// The target lists below, and the number the columns of each one have.
    fn lists(&self) -> [Option<(&[Node], i32)>; 2] {
        match self.vars {
            Vars::Below { tlist, varno, .. } | Vars::Written { tlist, varno, .. } => {
                [Some((tlist, varno)), None]
            }
            Vars::Sides { outer, inner, .. } => {
                [Some((outer, OUTER_VAR)), Some((inner, INNER_VAR))]
            }
            Vars::Scan => [None, None],
        }
    }

    /// `search_indexed_tlist_for_phv`.
    fn placeholder(&mut self, phv: &PlaceHolderVar) -> SqlResult<Option<Node>> {
        let nulling = match self.vars {
            Vars::Below { nulling, .. } | Vars::Sides { nulling, .. } => nulling,
            _ => Nulling::Equal,
        };
        let mut found = None;
        for (tlist, varno) in self.lists().into_iter().flatten() {
            let there = tlist.iter().filter_map(entry).find_map(|e| match &e.expr {
                Some(Node::PlaceHolderVar(b)) if b.phid == phv.phid => Some((e.resno, b)),
                _ => None,
            });
            let Some((resno, there)) = there else { continue };
            if !nulling.holds(&phv.phnullingrels, &there.phnullingrels) {
                return Err(SqlError::internal(format!(
                    "wrong phnullingrels {:?} (expected {:?}) for PlaceHolderVar {}",
                    phv.phnullingrels, there.phnullingrels, phv.phid
                )));
            }
            found = Some((varno, resno, Node::PlaceHolderVar(there.clone())));
            break;
        }
        let Some((varno, resno, expr)) = found else { return Ok(None) };
        Ok(Some(column(self.p, varno, resno, &expr)?.into()))
    }

    /// `search_indexed_tlist_for_non_var`: an expression the node below worked out already.
    fn known(&mut self, node: &Node) -> SqlResult<Option<Node>> {
        // An expression of a `RETURNING` is over the row that was written, and the rows below have the one there was.
        let is_returning = matches!(self.vars, Vars::Written { varno: OUTER_VAR, .. });
        if is_returning
            || matches!(
                node,
                Node::Const(_)
                    | Node::Var(_)
                    | Node::PlaceHolderVar(_)
                    | Node::List(_)
                    | Node::TargetEntry(_)
            )
        {
            return Ok(None);
        }
        let found = self.lists().into_iter().flatten().find_map(|(tlist, varno)| {
            let e = tlist.iter().filter_map(entry).find(|e| e.expr.as_ref() == Some(node))?;
            Some((varno, e.resno))
        });
        match found {
            Some((varno, resno)) => Ok(Some(column(self.p, varno, resno, node)?.into())),
            None => Ok(None),
        }
    }

    /// `fix_param_node`: a column of the subquery that gives several columns of an `UPDATE`.
    fn assigned(&self, id: i32) -> SqlResult<Node> {
        let place = |n: i32| usize::try_from(n - 1).ok();
        let params = place(id >> 16).and_then(|i| self.p.st[self.at.root].multiexpr_params.get(i));
        let param = place(id & 0xffff).and_then(|i| params?.get(i));
        param
            .cloned()
            .ok_or_else(|| SqlError::internal(format!("unexpected PARAM_MULTIEXPR ID: {id}")))
    }

    /// `fix_alternative_subplan`: the cheapest of the plans of a subquery, for the times it is asked here.
    fn choose(&mut self, plans: Vec<Node>) -> SqlResult<Node> {
        let root = &mut self.p.st[self.at.root];
        let mut best: Option<(i32, f64, Box<SubPlan>)> = None;
        for plan in plans {
            let Node::SubPlan(plan) = plan else { continue };
            root.alternative_plans.insert(plan.plan_id as usize);
            let cost = plan.startup_cost + self.at.times * plan.per_call_cost;
            let is_better = best.as_ref().is_none_or(|(disabled, known, _)| {
                plan.disabled_nodes < *disabled
                    || (plan.disabled_nodes == *disabled && cost <= *known)
            });
            if is_better {
                best = Some((plan.disabled_nodes, cost, plan));
            }
        }
        let (_, _, best) = best.ok_or_else(|| SqlError::internal("a subquery without plans"))?;
        root.used_plans.insert(best.plan_id as usize);
        Ok(Node::SubPlan(best))
    }

    /// `fix_expr_common`: the functions of the operators and what the plan depends on.
    fn common(&mut self, node: &mut Node) -> SqlResult<()> {
        let s = &mut *self.p.s;
        let mut functions = [Oid::INVALID; 3];
        match node {
            Node::Aggref(e) => functions[0] = e.aggfnoid,
            Node::WindowFunc(e) => functions[0] = e.winfnoid,
            Node::FuncExpr(e) => functions[0] = e.funcid,
            Node::OpExpr(e) => {
                set_opfuncid(s, e.opno, &mut e.opfuncid)?;
                functions[0] = e.opfuncid;
            }
            Node::DistinctExpr(e) => {
                set_opfuncid(s, e.opno, &mut e.opfuncid)?;
                functions[0] = e.opfuncid;
            }
            Node::NullIfExpr(e) => {
                set_opfuncid(s, e.opno, &mut e.opfuncid)?;
                functions[0] = e.opfuncid;
            }
            Node::ScalarArrayOpExpr(e) => {
                set_opfuncid(s, e.opno, &mut e.opfuncid)?;
                functions = [e.opfuncid, e.hashfuncid, e.negfuncid];
            }
            Node::GroupingFunc(g) => {
                let map = &self.p.st[self.at.root].grouping_map;
                if !map.is_empty() && g.cols.is_empty() {
                    let column = |r: &Node| match r {
                        Node::IntItem(r) => map.get(*r as usize).copied().unwrap_or(0).into(),
                        _ => 0,
                    };
                    g.cols = g.refs.iter().map(|r| Node::IntItem(column(r))).collect();
                }
            }
            Node::Const(c) if matches!(c.consttype, REGCLASSOID | OIDOID) => {
                // `ISREGCLASSCONST`: it may be a table that has to be there, as that of a sequence.
                if let Some(value) = &c.constvalue {
                    self.p.st.glob.relation_oids.push(value.as_oid()?);
                }
            }
            _ => {}
        }
        let cache = teseladb_rel_core::ids::CacheId::Procoid as i32;
        for function in functions.into_iter().filter(|f| f.is_valid()) {
            self.p.st.glob.record_plan_dependency(cache, function);
        }
        Ok(())
    }
}

impl Mutate for Fix<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        if let Some(known) = self.known(node)? {
            *node = known;
            return Ok(());
        }
        match node {
            Node::Var(v) => {
                *node = self.var(v)?;
                return Ok(());
            }
            Node::PlaceHolderVar(phv) => {
                if let Some(found) = self.placeholder(phv)? {
                    *node = found;
                    return Ok(());
                }
                *node = phv.phexpr.take().unwrap_or_default();
                return self.node(node);
            }
            Node::Aggref(e) => {
                if let Some(param) = replacement(&self.p.st[self.at.root].minmax_aggs, e) {
                    *node = param;
                    return Ok(());
                }
            }
            Node::CurrentOfExpr(e) => e.cvarno += self.at.offset as u32,
            Node::Param(param) if param.paramkind == ParamKind::ParamMultiexpr => {
                *node = self.assigned(param.paramid)?;
                return Ok(());
            }
            Node::AlternativeSubPlan(plans) => {
                *node = self.choose(std::mem::take(&mut plans.subplans))?;
                return self.node(node);
            }
            _ => {}
        }
        self.common(node)?;
        mutate_children(node, self)
    }
}

/// `makeVarFromTargetEntry`, without the names of the query.
fn column(p: &mut Planner<'_>, varno: i32, resno: i16, expr: &Node) -> SqlResult<Var> {
    Ok(Var {
        varno,
        varattno: resno,
        vartype: expr_type(p.s, expr)?,
        vartypmod: expr_typmod(p.s, expr)?,
        varcollid: expr_collation(expr)?,
        location: -1,
        ..Var::default()
    })
}

fn fix_list(p: &mut Planner<'_>, nodes: &mut [Node], at: At, vars: Vars<'_>) -> SqlResult<()> {
    mutate_list(nodes, &mut Fix { p, at, vars })
}

fn fix_one(p: &mut Planner<'_>, node: &mut Option<Node>, at: At) -> SqlResult<()> {
    node.as_mut().map_or(Ok(()), |n| mutate(n, &mut Fix { p, at, vars: Vars::Scan }))
}

/// The columns and the conditions of a node that reads a relation.
fn fix_scan(p: &mut Planner<'_>, plan: &mut Plan, at: At) -> SqlResult<()> {
    fix_list(p, &mut plan.targetlist, at.tlist(plan.plan_rows), Vars::Scan)?;
    fix_list(p, &mut plan.qual, at, Vars::Scan)
}

/// `set_upper_references`.
fn fix_upper(p: &mut Planner<'_>, plan: &mut Plan, at: At) -> SqlResult<()> {
    let tlist = tlist_below(plan);
    let each = at.tlist(plan.plan_rows);
    for node in &mut plan.targetlist {
        let Node::TargetEntry(e) = node else { continue };
        let Some(expr) = &mut e.expr else { continue };
        // One that is there twice is the one with the same reference.
        let same = |b: &&teseladb_rel_nodes::TargetEntry| {
            b.ressortgroupref == e.ressortgroupref && b.expr.as_ref() == Some(&*expr)
        };
        let found = tlist.iter().filter_map(entry).find(same).map(|b| b.resno);
        match found.filter(|_| e.ressortgroupref != 0) {
            Some(resno) => *expr = column(p, OUTER_VAR, resno, expr)?.into(),
            None => {
                let vars = Vars::Below { tlist: &tlist, varno: OUTER_VAR, nulling: Nulling::Equal };
                mutate(expr, &mut Fix { p, at: each, vars })?;
            }
        }
    }
    fix_list(
        p,
        &mut plan.qual,
        at,
        Vars::Below { tlist: &tlist, varno: OUTER_VAR, nulling: Nulling::Equal },
    )
}

fn tlist_below(plan: &Plan) -> Vec<Node> {
    plan.lefttree.as_ref().and_then(Node::plan).map(|b| b.targetlist.clone()).unwrap_or_default()
}

/// `set_dummy_tlist_references`: a node that gives the rows it reads as they are.
fn fix_dummy(p: &mut Planner<'_>, plan: &mut Plan, at: At) -> SqlResult<()> {
    for node in &mut plan.targetlist {
        let Node::TargetEntry(e) = node else { continue };
        let resno = e.resno;
        let Some(expr) = e.expr.as_mut().filter(|x| !matches!(x, Node::Const(_))) else { continue };
        let mut var = column(p, OUTER_VAR, resno, expr)?;
        if let Node::Var(old) = &*expr
            && old.varnosyn > 0
        {
            var.varnosyn = at.written(old.varnosyn);
            var.varattnosyn = old.varattnosyn;
        }
        *expr = var.into();
    }
    Ok(())
}

fn fix_each(p: &mut Planner<'_>, plans: &mut [Node], at: At) -> SqlResult<()> {
    plans.iter_mut().try_for_each(|plan| set_refs(p, plan, at))
}

/// `set_plan_refs`.
fn set_refs(p: &mut Planner<'_>, node: &mut Node, at: At) -> SqlResult<()> {
    p.s.check_stack()?;
    let id = p.st.glob.last_plan_node_id;
    p.st.glob.last_plan_node_id += 1;
    let tag = node.tag();
    let up = at.offset as u32;
    let Some(rows) = node.plan().map(|plan| plan.plan_rows) else {
        return Err(SqlError::internal(format!("unrecognized node type: {tag}")));
    };
    let at = at.qual(rows);
    match node {
        Node::SubqueryScan(n) => {
            if let Some(left) = fix_subquery(p, n, at)? {
                *node = left;
                return Ok(());
            }
        }
        Node::FunctionScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            fix_list(p, &mut n.functions, at.once(), Vars::Scan)?;
        }
        Node::TableFuncScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            let mut table = n.tablefunc.take().map(Node::TableFunc);
            fix_one(p, &mut table, at.once())?;
            if let Some(Node::TableFunc(table)) = table {
                n.tablefunc = Some(table);
            }
        }
        Node::CteScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
        }
        Node::WorkTableScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
        }
        Node::NamedTuplestoreScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
        }
        Node::SampleScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            let mut sample: Vec<_> =
                n.tablesample.take().map(Node::TableSampleClause).into_iter().collect();
            fix_list(p, &mut sample, at.once(), Vars::Scan)?;
            if let Some(Node::TableSampleClause(sample)) = sample.pop() {
                n.tablesample = Some(sample);
            }
        }
        Node::SeqScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
        }
        Node::RemoteScan(n) => {
            n.scan.scanrelid += up;
            if n.scan.plan.lefttree.is_some() {
                fix_dummy(p, &mut n.scan.plan, at)?;
            } else {
                fix_scan(p, &mut n.scan.plan, at)?;
                fix_list(p, &mut n.remotequal, at, Vars::Scan)?;
            }
        }
        Node::TidScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            fix_list(p, &mut n.tidquals, at.once(), Vars::Scan)?;
        }
        Node::TidRangeScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            fix_list(p, &mut n.tidrangequals, at.once(), Vars::Scan)?;
        }
        Node::ValuesScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            fix_list(p, &mut n.values_lists, at.once(), Vars::Scan)?;
        }
        Node::IndexScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            for list in [&mut n.indexqual, &mut n.indexorderby] {
                fix_list(p, list, at.once(), Vars::Scan)?;
            }
            for list in [&mut n.indexqualorig, &mut n.indexorderbyorig] {
                fix_list(p, list, at, Vars::Scan)?;
            }
        }
        Node::IndexOnlyScan(n) => fix_index_only(p, n, at)?,
        Node::BitmapIndexScan(n) => {
            n.scan.scanrelid += up;
            fix_list(p, &mut n.indexqual, at.once(), Vars::Scan)?;
            fix_list(p, &mut n.indexqualorig, at, Vars::Scan)?;
        }
        Node::BitmapHeapScan(n) => {
            n.scan.scanrelid += up;
            fix_scan(p, &mut n.scan.plan, at)?;
            fix_list(p, &mut n.bitmapqualorig, at, Vars::Scan)?;
        }
        Node::BitmapAnd(n) => fix_each(p, &mut n.bitmapplans, at)?,
        Node::BitmapOr(n) => fix_each(p, &mut n.bitmapplans, at)?,
        Node::ProjectSet(n) => fix_upper(p, &mut n.plan, at)?,
        Node::Agg(n) => {
            let group = p.st[at.root].group_rtindex;
            if group > 0 && !n.grouping_sets.is_empty() {
                // What comes from below is not null by the sets yet.
                let group = Bitmapset::singleton(group as usize);
                for node in n.plan.targetlist.iter_mut().chain(&mut n.plan.qual) {
                    remove_nulling_relids(node, &group, &Bitmapset::new())?;
                }
            }
            if n.aggsplit == AggSplit::AggsplitFinalDeserial {
                mutate_list(n.plan.targetlist.iter_mut().chain(&mut n.plan.qual), &mut Combine)?;
            }
            fix_upper(p, &mut n.plan, at)?;
        }
        Node::Gather(n) => {
            fix_upper(p, &mut n.plan, at)?;
            n.init_param = given_by(p, at.root, &n.plan);
        }
        Node::GatherMerge(n) => {
            fix_upper(p, &mut n.plan, at)?;
            n.init_param = given_by(p, at.root, &n.plan);
        }
        Node::ForeignScan(n) => fix_foreign(p, n, at)?,
        Node::Group(n) => fix_upper(p, &mut n.plan, at)?,
        Node::WindowAgg(n) => fix_window(p, n, at)?,
        Node::Unique(n) => fix_dummy(p, &mut n.plan, at)?,
        Node::SetOp(n) => fix_dummy(p, &mut n.plan, at)?,
        Node::RecursiveUnion(n) => fix_dummy(p, &mut n.plan, at)?,
        Node::Material(n) => fix_dummy(p, &mut n.plan, at)?,
        Node::Sort(n) => fix_dummy(p, &mut n.plan, at)?,
        Node::IncrementalSort(n) => fix_dummy(p, &mut n.sort.plan, at)?,
        Node::Memoize(n) => {
            fix_dummy(p, &mut n.plan, at)?;
            fix_list(p, &mut n.param_exprs, at.tlist(rows), Vars::Scan)?;
        }
        Node::Hash(n) => {
            let tlist = tlist_below(&n.plan);
            let vars = Vars::Below { tlist: &tlist, varno: OUTER_VAR, nulling: Nulling::Equal };
            fix_list(p, &mut n.hashkeys, at, vars)?;
            fix_dummy(p, &mut n.plan, at)?;
        }
        Node::Exchange(n) => {
            let tlist = tlist_below(&n.plan);
            let vars = Vars::Below { tlist: &tlist, varno: OUTER_VAR, nulling: Nulling::Equal };
            fix_list(p, &mut n.hashkeys, at, vars)?;
            fix_dummy(p, &mut n.plan, at)?;
        }
        Node::NestLoop(n) => fix_nest(p, n, at)?,
        Node::LookupJoin(n) => fix_nest(p, &mut n.nest, at)?,
        Node::MergeJoin(n) => {
            let clauses = &mut n.mergeclauses;
            fix_join(p, &mut n.join, at, |p, _, sides| fix_list(p, clauses, at, sides))?;
        }
        Node::HashJoin(n) => {
            let (clauses, keys) = (&mut n.hashclauses, &mut n.hashkeys);
            fix_join(p, &mut n.join, at, |p, tlist, sides| {
                fix_list(p, clauses, at, sides)?;
                let vars = Vars::Below { tlist, varno: OUTER_VAR, nulling: Nulling::Equal };
                fix_list(p, keys, at, vars)
            })?;
        }
        Node::LockRows(n) => {
            fix_dummy(p, &mut n.plan, at)?;
            move_marks(&mut n.row_marks, up);
        }
        Node::Limit(n) => {
            fix_dummy(p, &mut n.plan, at)?;
            fix_one(p, &mut n.limit_offset, at.once())?;
            fix_one(p, &mut n.limit_count, at.once())?;
        }
        Node::ResultPlan(n) => {
            if n.plan.lefttree.is_some() {
                fix_upper(p, &mut n.plan, at)?;
            } else {
                let first = n.relids.iter().next();
                n.plan.targetlist.iter_mut().try_for_each(|node| fix_no_rows(p, node, first))?;
                fix_scan(p, &mut n.plan, at)?;
            }
            fix_one(p, &mut n.resconstantqual, at.once())?;
            n.relids = moved_set(&n.relids, at.offset);
        }
        Node::ModifyTable(n) => fix_modify(p, n, at)?,
        Node::Append(n) => {
            let list = std::mem::take(&mut n.appendplans);
            match set_parts(p, &mut n.plan, list, (&n.apprelids, &n.child_append_relid_sets), at)? {
                Parts::Only(only) => {
                    *node = only;
                    return Ok(());
                }
                Parts::All(parts) => n.appendplans = parts,
            }
            fix_dummy(p, &mut n.plan, at)?;
            n.apprelids = moved_set(&n.apprelids, at.offset);
            n.child_append_relid_sets = moved_sets(&n.child_append_relid_sets, at.offset);
            n.part_prune_index = register_prune_info(p, n.part_prune_index, at)?;
        }
        Node::MergeAppend(n) => {
            let list = std::mem::take(&mut n.mergeplans);
            match set_parts(p, &mut n.plan, list, (&n.apprelids, &n.child_append_relid_sets), at)? {
                Parts::Only(only) => {
                    *node = only;
                    return Ok(());
                }
                Parts::All(parts) => n.mergeplans = parts,
            }
            fix_dummy(p, &mut n.plan, at)?;
            n.apprelids = moved_set(&n.apprelids, at.offset);
            n.child_append_relid_sets = moved_sets(&n.child_append_relid_sets, at.offset);
            n.part_prune_index = register_prune_info(p, n.part_prune_index, at)?;
        }
        _ => return Err(SqlError::internal(format!("unrecognized node type: {tag}"))),
    }
    let plan = node
        .plan_mut()
        .ok_or_else(|| SqlError::internal(format!("unrecognized node type: {tag}")))?;
    plan.plan_node_id = id;
    for child in [&mut plan.lefttree, &mut plan.righttree].into_iter().flatten() {
        set_refs(p, child, at)?;
    }
    Ok(())
}

/// The functions of a window as the columns that come out of it, for the conditions that stop it.
struct Worked<'a, 'p> {
    p: &'a mut Planner<'p>,
    tlist: &'a [Node],
}

impl Mutate for Worked<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        if !matches!(node, Node::WindowFunc(_)) {
            return mutate_children(node, self);
        }
        let found = self.tlist.iter().filter_map(entry).find(|e| e.expr.as_ref() == Some(node));
        let missing = || SqlError::internal("WindowFunc not found in subplan target lists");
        let resno = found.ok_or_else(missing)?.resno;
        *node = column(self.p, 0, resno, node)?.into();
        Ok(())
    }
}

fn fix_window(p: &mut Planner<'_>, n: &mut WindowAgg, at: At) -> SqlResult<()> {
    let mut worked = Worked { p, tlist: &n.plan.targetlist };
    mutate_list(&mut n.run_condition, &mut worked)?;
    fix_upper(p, &mut n.plan, at)?;
    fix_one(p, &mut n.start_offset, at.once())?;
    fix_one(p, &mut n.end_offset, at.once())?;
    let each = at.tlist(n.plan.plan_rows);
    fix_list(p, &mut n.run_condition, each, Vars::Scan)?;
    fix_list(p, &mut n.run_condition_orig, each, Vars::Scan)
}

/// `set_join_references`. `own` is for what the kind of join has by itself, with the columns of the outer side and those of
/// both.
fn fix_join(
    p: &mut Planner<'_>,
    join: &mut Join,
    at: At,
    own: impl FnOnce(&mut Planner<'_>, &[Node], Vars<'_>) -> SqlResult<()>,
) -> SqlResult<()> {
    let outer = tlist_below(&join.plan);
    let inner = join.plan.righttree.as_ref().and_then(Node::plan);
    let inner = inner.map(|b| b.targetlist.clone()).unwrap_or_default();
    let vars = |nulling| Vars::Sides { outer: &outer, inner: &inner, nulling };
    fix_list(p, &mut join.joinqual, at, vars(Nulling::Equal))?;
    own(p, &outer, vars(Nulling::Equal))?;
    // What comes out can be null also by this join.
    let after =
        if join.jointype == JoinType::JoinInner { Nulling::Equal } else { Nulling::Superset };
    let each = at.tlist(join.plan.plan_rows);
    fix_list(p, &mut join.plan.targetlist, each, vars(after))?;
    fix_list(p, &mut join.plan.qual, at, vars(after))
}

fn fix_nest(p: &mut Planner<'_>, n: &mut NestLoop, at: At) -> SqlResult<()> {
    let given = n.join.plan.lefttree.as_ref().and_then(Node::plan);
    let each = at.tlist(given.map_or(0.0, |plan| plan.plan_rows));
    let params = &mut n.nest_params;
    fix_join(p, &mut n.join, at, |p, outer, _| {
        for param in params {
            *param = fix_nest_param(p, param, outer, each)?;
        }
        Ok(())
    })
}

/// A parameter of a nested loop as the plan has it: the column of the outer side with its value.
fn fix_nest_param(p: &mut Planner<'_>, param: &Node, outer: &[Node], at: At) -> SqlResult<Node> {
    let reduced = || SqlError::internal("NestLoopParam was not reduced to a simple Var");
    let given = entry(param).ok_or_else(reduced)?;
    let mut value = given.expr.clone().unwrap_or_default();
    let vars = Vars::Below { tlist: outer, varno: OUTER_VAR, nulling: Nulling::Subset };
    mutate(&mut value, &mut Fix { p, at, vars })?;
    match value {
        Node::Var(paramval) if paramval.varno == OUTER_VAR => {
            let paramno = given.ressortgroupref as i32;
            Ok(NestLoopParam { paramno, paramval: Some(paramval) }.into())
        }
        _ => Err(reduced()),
    }
}

fn move_marks(marks: &mut [Node], up: u32) {
    for mark in marks {
        if let Node::PlanRowMark(mark) = mark {
            mark.rti += up;
            mark.prti += up;
        }
    }
}
