//! Translated from the scans of optimizer/plan/createplan.c of the reference (see NOTICE): the nodes that read a relation.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    CteScan, FunctionScan, INDEX_VAR, IndexOnlyScan, IndexScan, NamedTuplestoreScan, Node, Plan,
    RangeTblEntry, RemoteScan, SampleScan, Scan, SeqScan, SubqueryScan, TableFuncScan, TargetEntry,
    TidRangeScan, TidScan, ValuesScan, Var, WorkTableScan,
};

use super::create::{
    EXACT, IGNORE, LABEL, SMALL, create_plan, gating_plan, one_row, path_tlist, plan_of,
};
use super::create_bitmap::bitmap_plan;
use super::create_sort::key_operator;
use super::ctes::{cte_plan, recursive_root};
use super::outer_params::{ancestor, process_subquery_params};
use super::params::replace_params;
use crate::distributed::remote;
use crate::foreign;
use crate::info::path::{IndexClause, IndexPath, Path, PathKind, PlainScan};
use crate::info::rel::{IndexOptInfo, RelKind};
use crate::info::target::{PathTarget, entry, make_entry};
use crate::info::{Planner, RelId, RinfoId, RootId, State};
use crate::path::ec_join::is_redundant_derived;
use crate::path::index_match::other_conditions;
use crate::util::clauses::contain_mutable_functions;
use crate::util::cost::cpu_operator_cost;
use crate::util::expr::{expr_collation, expr_type, expr_typmod};
use crate::util::make::or_clause;
use crate::util::opfamily::LESS;
use crate::util::placeholder::strip_noop;
use crate::util::predtest::implied_by;
use crate::util::replace::{column_of, expand};
use crate::util::restrict::{extract_actual_clauses, rinfo_cost};

/// The order `order_qual_clauses` gives: the cheap ones first, without telling anything of the rows security hides.
fn in_order<T>(mut items: Vec<(u32, f64, T)>) -> Vec<T> {
    items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    items.into_iter().map(|(_, _, item)| item).collect()
}

/// `order_qual_clauses`.
pub(super) fn order_quals(
    p: &mut Planner<'_>,
    root: RootId,
    quals: Vec<RinfoId>,
) -> SqlResult<Vec<RinfoId>> {
    let mut items = Vec::with_capacity(quals.len());
    for qual in quals {
        let cost = rinfo_cost(p, root, qual)?.per_tuple;
        let r = &p.st[qual];
        // One that tells nothing goes where its cost says, if it is cheap.
        let free = r.leakproof && cost < 10.0 * cpu_operator_cost(p.s);
        items.push((if free { 0 } else { r.security_level }, cost, qual));
    }
    Ok(in_order(items))
}

/// The same for conditions that are not of a relation.
pub(super) fn order_plain(
    p: &mut Planner<'_>,
    root: RootId,
    quals: Vec<Node>,
) -> SqlResult<Vec<Node>> {
    let mut items = Vec::with_capacity(quals.len());
    for qual in quals {
        let view = &mut p.st.view(root);
        let cost = crate::util::cost::cost_qual_eval(p.s, Some(view), [&qual])?;
        items.push((0, cost.per_tuple, qual));
    }
    Ok(in_order(items))
}

/// `get_gating_quals`: the conditions that do not depend on the rows, of some in order.
pub(super) fn gating_quals(st: &State, root: RootId, quals: &[RinfoId]) -> Vec<Node> {
    if st[root].has_pseudo_constant_quals {
        extract_actual_clauses(st, quals, true)
    } else {
        Vec::new()
    }
}

/// `create_scan_plan`.
pub(super) fn scan_plan(
    p: &mut Planner<'_>,
    root: RootId,
    path: &Path,
    mut flags: u32,
) -> SqlResult<Node> {
    let mut quals = match &path.kind {
        PathKind::Index(index) => index.index.indrestrictinfo.clone(),
        _ => p.st[path.parent].baserestrictinfo.clone(),
    };
    if let Some(info) = &path.param_info {
        quals.extend(&info.clauses);
    }
    let quals = order_quals(p, root, quals)?;
    let gating = match &path.kind {
        PathKind::Foreign(kept) if p.st[path.parent].is_join() => {
            gating_quals(p.st, root, &kept.restrictinfo)
        }
        _ => gating_quals(p.st, root, &quals),
    };
    if !gating.is_empty() {
        // The node above gives the columns.
        flags = 0;
    }
    let tlist = scan_tlist(p, root, path, flags)?;
    if let PathKind::Foreign(kept) = &path.kind {
        let node = foreign::scan_plan(p, root, path, kept, tlist, quals)?;
        return if gating.is_empty() { Ok(node) } else { gating_plan(p, root, path, node, gating) };
    }
    let relid = p.st[path.parent].relid;
    let (mut qual, mut remotequal) = (Vec::new(), Vec::new());
    let own_quals = matches!(
        path.kind,
        PathKind::Index(_)
            | PathKind::BitmapHeap { .. }
            | PathKind::Tid { .. }
            | PathKind::TidRange { .. }
    );
    let mut subplan = None;
    if let PathKind::SubqueryScan { subpath } = &path.kind {
        let missing = || SqlError::internal("a subquery that is not planned");
        let subroot = p.st[path.parent].subroot.ok_or_else(missing)?;
        subplan = Some(create_plan(p, subroot, *subpath)?);
    }
    if !own_quals {
        let mut here = quals.clone();
        if matches!(path.kind, PathKind::Scan(PlainScan::Remote)) {
            let there = remote::sent(p, relid, &quals)?;
            here.retain(|qual| !there.contains(qual));
            remotequal = extract_actual_clauses(p.st, &there, false);
        }
        qual = extract_actual_clauses(p.st, &here, false);
        if path.param_info.is_some() {
            let given = p.st[path.parent].subplan_params.clone();
            process_subquery_params(p, root, &given)?;
            replace_params(p, root, &mut qual)?;
        }
    }
    if matches!(path.kind, PathKind::Scan(PlainScan::Result)) {
        let node = one_row(p.st, path, tlist, qual);
        return if gating.is_empty() { Ok(node) } else { gating_plan(p, root, path, node, gating) };
    }
    let scan = Scan { plan: Plan { qual, ..plan_of(path, tlist) }, scanrelid: relid as u32 };
    let node: Node = match &path.kind {
        PathKind::Scan(PlainScan::Seq) => SeqScan { scan }.into(),
        PathKind::Scan(PlainScan::Remote) => RemoteScan { scan, remotequal }.into(),
        PathKind::Scan(PlainScan::Values) => {
            let mut values_lists = p.st[root].rte(relid)?.values_lists.clone();
            if path.param_info.is_some() {
                replace_params(p, root, &mut values_lists)?;
            }
            ValuesScan { scan, values_lists }.into()
        }
        PathKind::Scan(PlainScan::Function) => {
            let rte = p.st[root].rte(relid)?;
            let (mut functions, funcordinality) = (rte.functions.clone(), rte.funcordinality);
            if path.param_info.is_some() {
                replace_params(p, root, &mut functions)?;
            }
            FunctionScan { scan, functions, funcordinality }.into()
        }
        PathKind::Scan(PlainScan::TableFunc) => {
            let mut table = p.st[root].rte(relid)?.tablefunc.clone().map(Node::TableFunc);
            if path.param_info.is_some() {
                replace_params(p, root, table.as_mut_slice())?;
            }
            let Some(Node::TableFunc(table)) = table else {
                return Err(SqlError::internal("a table function without its description"));
            };
            TableFuncScan { scan, tablefunc: Some(table) }.into()
        }
        PathKind::Scan(PlainScan::Cte) => {
            let rte = p.st[root].rte(relid)?.clone();
            let cte_plan_id = cte_plan(p.st, root, &rte)? as i32 + 1;
            let owner = ancestor(p.st, root, rte.ctelevelsup)?;
            let given = p.st[owner].init_plans.iter().find_map(|node| match node {
                Node::SubPlan(plan) if plan.plan_id == cte_plan_id => plan.set_param.first(),
                _ => None,
            });
            let Some(Node::IntItem(cte_param)) = given else {
                let name = rte.ctename.as_deref().unwrap_or("");
                let message = format!("could not find plan for CTE \"{name}\"");
                return Err(SqlError::internal(message));
            };
            CteScan { scan, cte_plan_id, cte_param: *cte_param }.into()
        }
        PathKind::Scan(PlainScan::Sample) => {
            let sample = p.st[root].rte(relid)?.tablesample.clone().map(Node::TableSampleClause);
            let mut sample = sample.into_iter().collect::<Vec<_>>();
            if path.param_info.is_some() {
                replace_params(p, root, &mut sample)?;
            }
            let Some(Node::TableSampleClause(sample)) = sample.pop() else {
                return Err(SqlError::internal("a table without its sample"));
            };
            SampleScan { scan, tablesample: Some(sample) }.into()
        }
        PathKind::Scan(PlainScan::NamedTuplestore) => {
            let enrname = p.st[root].rte(relid)?.enrname.clone();
            NamedTuplestoreScan { scan, enrname }.into()
        }
        PathKind::Scan(PlainScan::WorkTable) => {
            let rte = p.st[root].rte(relid)?.clone();
            let owner = recursive_root(p.st, root, &rte)?;
            let wt_param = p.st[owner].wt_param_id;
            if wt_param < 0 {
                let name = rte.ctename.as_deref().unwrap_or("");
                let message = format!("could not find param ID for CTE \"{name}\"");
                return Err(SqlError::internal(message));
            }
            WorkTableScan { scan, wt_param }.into()
        }
        PathKind::SubqueryScan { .. } => {
            SubqueryScan { scan, subplan, ..SubqueryScan::default() }.into()
        }
        PathKind::Tid { quals: own } => tid_plan(p, root, scan, path, own, &quals)?,
        PathKind::TidRange { quals: own } => tid_range_plan(p, root, scan, path, own, &quals)?,
        PathKind::Index(index) => index_plan(p, root, scan, path, index, &quals)?,
        PathKind::BitmapHeap { qual } => bitmap_plan(p, root, scan, path, *qual, &quals)?,
        _ => return Err(SqlError::unsupported("a scan of that kind has no plan yet")),
    };
    if gating.is_empty() {
        return Ok(node);
    }
    gating_plan(p, root, path, node, gating)
}

fn scan_tlist(p: &mut Planner<'_>, root: RootId, path: &Path, flags: u32) -> SqlResult<Vec<Node>> {
    if flags == IGNORE {
        return Ok(Vec::new());
    }
    if takes_any_tlist(p, root, path, flags)
        && let Some(mut tlist) = physical_tlist(p, root, path)?.filter(|tlist| !tlist.is_empty())
    {
        if flags & LABEL != 0 {
            label_groups(&mut tlist, &path.target)?;
        }
        return Ok(tlist);
    }
    path_tlist(p, root, path)
}

/// `use_physical_tlist`: whether nobody minds that the scan gives every column as the table has them, which is a row it does not
/// have to make.
pub(super) fn takes_any_tlist(p: &Planner<'_>, root: RootId, path: &Path, flags: u32) -> bool {
    use teseladb_rel_nodes::RTEKind;
    let rel = &p.st[path.parent];
    let is_known = matches!(
        rel.rtekind,
        RTEKind::RteRelation
            | RTEKind::RteSubquery
            | RTEKind::RteFunction
            | RTEKind::RteTablefunc
            | RTEKind::RteValues
            | RTEKind::RteCte
    );
    if flags & (EXACT | SMALL) != 0 || !is_known {
        return false;
    }
    // A bitmap that does not have to look at the rows again does not read them when nothing is wanted of them.
    if matches!(path.kind, PathKind::BitmapHeap { .. }) && path.target.exprs.is_empty() {
        return false;
    }
    // The system columns, and the row whole, have to be made.
    let special = usize::try_from(1 - i32::from(rel.min_attr)).unwrap_or(0);
    if rel.kind != RelKind::Base || rel.attr_needed.iter().take(special).any(|a| !a.is_empty()) {
        return false;
    }
    let evaluates = |i: &crate::info::clause::PlaceHolderInfo| {
        !i.ph_needed.is_subset(&rel.relids) && i.ph_eval_at.is_subset(&rel.relids)
    };
    if p.st[root].placeholder_list.iter().any(evaluates) || !can_label(&path.target, flags) {
        return false;
    }
    // An index has to be able to give back all its columns.
    !matches!(&path.kind, PathKind::Index(i) if i.only && !i.index.canreturn.iter().all(|c| *c))
}

/// `build_physical_tlist`: the columns of what a path scans; `None` when the row has something else in one of its places.
fn physical_tlist(p: &mut Planner<'_>, root: RootId, path: &Path) -> SqlResult<Option<Vec<Node>>> {
    use teseladb_rel_nodes::RTEKind;
    if let PathKind::Index(index) = &path.kind
        && index.only
    {
        return Ok(Some(index.index.indextlist.clone()));
    }
    let varno = p.st[path.parent].relid;
    let rte = p.st[root].rte(varno)?;
    if rte.rtekind != RTEKind::RteRelation {
        let rte = rte.clone();
        return physical_columns(p, varno, &rte);
    }
    let relid = rte.relid;
    let relation = p.s.relation(relid)?;
    let columns = &relation.desc.attributes;
    if columns.iter().any(|c| c.dropped || c.missing.is_some()) {
        return Ok(None);
    }
    let column = |(i, c): (usize, &teseladb_rel_core::Attribute)| {
        let var = Var {
            varno,
            varattno: i as i16 + 1,
            vartype: c.type_oid,
            vartypmod: c.type_mod,
            varcollid: c.collation,
            varnosyn: varno as u32,
            varattnosyn: i as i16 + 1,
            location: -1,
            ..Var::default()
        };
        make_entry(var.into(), i + 1, None, false).into()
    };
    Ok(Some(columns.iter().enumerate().map(column).collect()))
}

/// The same for what is not a table; `None` when one of its columns is not there any more.
fn physical_columns(
    p: &mut Planner<'_>,
    varno: i32,
    rte: &RangeTblEntry,
) -> SqlResult<Option<Vec<Node>>> {
    let mut tlist = Vec::new();
    if let Some(query) = &rte.subquery {
        for column in query.target_list.iter().filter_map(entry) {
            let expr = column.expr.as_ref().unwrap_or(&Node::Null);
            let of = (expr_type(p.s, expr)?, expr_typmod(p.s, expr)?, expr_collation(expr)?);
            let var = column_of(varno, column.resno as usize, of);
            tlist.push(make_entry(var, column.resno as usize, None, column.resjunk).into());
        }
        return Ok(Some(tlist));
    }
    let (_, columns) = expand(p.s, varno, rte)?;
    for (i, column) in columns.into_iter().enumerate() {
        if !matches!(column, Node::Var(_)) {
            return Ok(None);
        }
        tlist.push(make_entry(column, i + 1, None, false).into());
    }
    Ok(Some(tlist))
}

/// Whether the columns to sort by are columns of the table, each one once.
fn can_label(target: &PathTarget, flags: u32) -> bool {
    if flags & LABEL == 0 {
        return true;
    }
    let mut seen = Vec::new();
    target.exprs.iter().enumerate().filter(|(i, _)| target.sortgroupref(*i) != 0).all(
        |(_, expr)| {
            let Node::Var(v) = expr else { return false };
            let new = !seen.contains(&v.varattno);
            seen.push(v.varattno);
            new
        },
    )
}

/// `apply_pathtarget_labeling_to_tlist`.
pub(super) fn label_groups(tlist: &mut [Node], target: &PathTarget) -> SqlResult<()> {
    for (i, expr) in target.exprs.iter().enumerate() {
        let sortref = target.sortgroupref(i);
        if sortref == 0 {
            continue;
        }
        let same = |e: &TargetEntry| match (&e.expr, expr) {
            (Some(Node::Var(a)), Node::Var(b)) => {
                (a.varno, a.varattno, a.varlevelsup, a.vartype)
                    == (b.varno, b.varattno, b.varlevelsup, b.vartype)
            }
            (found, _) => found.as_ref() == Some(expr),
        };
        let found = tlist.iter_mut().find_map(|node| match node {
            Node::TargetEntry(e) if same(e) => Some(e),
            _ => None,
        });
        let found = found.ok_or_else(|| {
            SqlError::internal("ORDER/GROUP BY expression not found in targetlist")
        })?;
        if found.ressortgroupref != 0 && found.ressortgroupref != sortref {
            return Err(SqlError::internal("targetlist item has multiple sortgroupref labels"));
        }
        found.ressortgroupref = sortref;
    }
    Ok(())
}

/// `create_tidscan_plan`. The conditions that say which rows are of the scan, and it looks at the others.
fn tid_plan(
    p: &mut Planner<'_>,
    root: RootId,
    mut scan: Scan,
    path: &Path,
    own: &[RinfoId],
    quals: &[RinfoId],
) -> SqlResult<Node> {
    let mut tidquals = extract_actual_clauses(p.st, own, false);
    let mut qual = if own.len() == 1 {
        let left = |r: &&RinfoId| !own.contains(r) && !is_redundant_derived(p.st, **r, own);
        let others: Vec<_> = quals.iter().filter(left).copied().collect();
        extract_actual_clauses(p.st, &others, false)
    } else {
        // Their `OR` is one of the conditions, unless each arm of it had more to say.
        let whole = or_clause(tidquals.clone());
        let mut all = extract_actual_clauses(p.st, quals, false);
        all.retain(|q| *q != whole);
        all
    };
    if path.param_info.is_some() {
        replace_params(p, root, &mut tidquals)?;
        replace_params(p, root, &mut qual)?;
    }
    scan.plan.qual = qual;
    Ok(TidScan { scan, tidquals }.into())
}

/// `create_tidrangescan_plan`.
fn tid_range_plan(
    p: &mut Planner<'_>,
    root: RootId,
    mut scan: Scan,
    path: &Path,
    own: &[RinfoId],
    quals: &[RinfoId],
) -> SqlResult<Node> {
    let others: Vec<_> = quals.iter().filter(|r| !own.contains(r)).copied().collect();
    let mut tidrangequals = extract_actual_clauses(p.st, own, false);
    let mut qual = extract_actual_clauses(p.st, &others, false);
    if path.param_info.is_some() {
        replace_params(p, root, &mut tidrangequals)?;
        replace_params(p, root, &mut qual)?;
    }
    scan.plan.qual = qual;
    Ok(TidRangeScan { scan, tidrangequals }.into())
}

/// `fix_indexqual_references`: the conditions of a scan of an index over its columns, as they were, and as they were before the
/// columns of others are parameters.
pub(super) fn index_quals(
    p: &mut Planner<'_>,
    root: RootId,
    whole: &Path,
    path: &IndexPath,
) -> SqlResult<(Vec<Node>, Vec<Node>, Vec<Node>)> {
    let mut known = Vec::new();
    let mut fixed = Vec::new();
    for clause in &path.clauses {
        for qual in &clause.indexquals {
            let qual = p.st[*qual].clause.clone();
            fixed.push(fix_indexqual(p, whole.parent, &path.index, clause, qual.clone())?);
            known.push(qual);
        }
    }
    let mut original = known.clone();
    if whole.param_info.is_some() {
        replace_params(p, root, &mut fixed)?;
        replace_params(p, root, &mut original)?;
    }
    Ok((fixed, original, known))
}

/// The conditions that those an index looks at do not say.
pub(super) fn not_implied(
    p: &mut Planner<'_>,
    quals: Vec<RinfoId>,
    known: &[Node],
) -> SqlResult<Vec<RinfoId>> {
    let mut left = Vec::with_capacity(quals.len());
    for rinfo in quals {
        let clause = p.st[rinfo].clause.clone();
        if contain_mutable_functions(p.s, &clause)? || !implied_by(p.s, &[clause], known, false)? {
            left.push(rinfo);
        }
    }
    Ok(left)
}

/// The operators a scan of an index is ordered by.
struct OrderNodes {
    /// Over the columns of the index.
    fixed: Vec<Node>,
    original: Vec<Node>,
    /// The operators that sort what each one gives.
    operators: Vec<Node>,
}

/// `fix_indexorderby_references`, with the operators that sort the distances.
fn order_by(
    p: &mut Planner<'_>,
    root: RootId,
    whole: &Path,
    path: &IndexPath,
) -> SqlResult<OrderNodes> {
    let (mut fixed, mut operators) = (Vec::new(), Vec::new());
    for ((node, column), key) in path.orderbys.iter().zip(&path.orderbycols).zip(&whole.pathkeys) {
        let mut inside = node.clone();
        if let Node::OpExpr(e) = &mut inside
            && let Some(operand) = e.args.first_mut()
        {
            fix_operand(p, whole.parent, &path.index, *column, operand)?;
        }
        fixed.push(inside);
        let of = expr_type(p.s, node)?;
        operators.push(Node::OidItem(key_operator(p.s, key, of, LESS)?));
    }
    let mut original = path.orderbys.clone();
    if whole.param_info.is_some() {
        replace_params(p, root, &mut fixed)?;
        replace_params(p, root, &mut original)?;
    }
    Ok(OrderNodes { fixed, original, operators })
}

/// `create_indexscan_plan`.
fn index_plan(
    p: &mut Planner<'_>,
    root: RootId,
    scan: Scan,
    whole: &Path,
    path: &IndexPath,
    quals: &[RinfoId],
) -> SqlResult<Node> {
    let index = &path.index;
    let (fixed, original, known) = index_quals(p, root, whole, path)?;
    let order = order_by(p, root, whole, path)?;
    let others = other_conditions(p.st, quals, &path.clauses);
    let others = not_implied(p, others, &known)?;
    let mut qual = extract_actual_clauses(p.st, &others, false);
    if whole.param_info.is_some() {
        replace_params(p, root, &mut qual)?;
    }
    let scan = Scan { plan: Plan { qual, ..scan.plan }, ..scan };
    if !path.only {
        return Ok(IndexScan {
            scan,
            indexid: index.indexoid,
            indexqual: fixed,
            indexqualorig: original,
            indexorderby: order.fixed,
            indexorderbyorig: order.original,
            indexorderbyops: order.operators,
            indexorderdir: path.direction,
        }
        .into());
    }
    let mut columns = index.indextlist.clone();
    for (node, can) in columns.iter_mut().zip(&index.canreturn) {
        if let Node::TargetEntry(e) = node {
            e.resjunk = !can;
        }
    }
    Ok(IndexOnlyScan {
        scan,
        indexid: index.indexoid,
        indexqual: fixed,
        recheckqual: original,
        indexorderby: order.fixed,
        indextlist: columns,
        indexorderdir: path.direction,
    }
    .into())
}

/// `fix_indexqual_clause`: the condition with the column of the index in place of what it is of.
fn fix_indexqual(
    p: &mut Planner<'_>,
    rel: RelId,
    index: &IndexOptInfo,
    clause: &IndexClause,
    mut qual: Node,
) -> SqlResult<Node> {
    let column = clause.indexcol;
    let operand = match &mut qual {
        Node::RowCompareExpr(e) => {
            for (operand, column) in e.largs.iter_mut().zip(&clause.indexcols) {
                fix_operand(p, rel, index, *column, operand)?;
            }
            return Ok(qual);
        }
        Node::OpExpr(e) => e.args.first_mut(),
        Node::ScalarArrayOpExpr(e) => e.args.first_mut(),
        Node::NullTest(e) => e.arg.as_mut(),
        other => {
            let message = format!("unsupported indexqual type: {}", other.tag());
            return Err(SqlError::internal(message));
        }
    };
    fix_operand(p, rel, index, column, operand.ok_or_else(mismatch)?)?;
    Ok(qual)
}

fn mismatch() -> SqlError {
    SqlError::internal("index key does not match expected index column")
}

/// `fix_indexqual_operand`.
fn fix_operand(
    p: &mut Planner<'_>,
    rel: RelId,
    index: &IndexOptInfo,
    column: usize,
    operand: &mut Node,
) -> SqlResult<()> {
    strip_noop(operand)?;
    let mut inside = &*operand;
    while let Node::RelabelType(e) = inside {
        inside = e.arg.as_ref().ok_or_else(mismatch)?;
    }
    let place = column as i16 + 1;
    let key = index.indexkeys[column];
    let fixed = if key != 0 {
        match inside {
            Node::Var(v) if v.varno == p.st[rel].relid && v.varattno == key => {
                Var { varno: INDEX_VAR, varattno: place, ..(**v).clone() }
            }
            _ => return Err(mismatch()),
        }
    } else {
        let before = index.indexkeys[..column].iter().filter(|k| **k == 0).count();
        let few = || SqlError::internal("too few entries in indexprs list");
        let expr = index.indexprs.get(before).ok_or_else(few)?;
        let key = match expr {
            Node::RelabelType(e) => e.arg.as_ref(),
            expr => Some(expr),
        };
        if key != Some(inside) {
            return Err(mismatch());
        }
        Var {
            varno: INDEX_VAR,
            varattno: place,
            vartype: expr_type(p.s, expr)?,
            vartypmod: -1,
            varcollid: expr_collation(expr)?,
            varnosyn: INDEX_VAR as u32,
            varattnosyn: place,
            location: -1,
            ..Var::default()
        }
    };
    *operand = fixed.into();
    Ok(())
}
