//! Translated from `SS_finalize_plan` of optimizer/plan/subselect.c of the reference (see NOTICE): which parameters each node of a
//! plan depends on.

use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{AggStrategy, Bitmapset, Node, ParamKind, SubPlan};

use super::create::base;
use super::min_max::replacement;
use super::subplans::int;
use crate::info::target::entry;
use crate::info::{RootId, State};
use crate::util::walk::{Walk, walk, walk_children, walk_list};

/// `finalize_primnode`: the parameters of an expression.
struct Params<'a> {
    st: &'a State,
    root: RootId,
    found: Bitmapset,
}

/// The parameters the plan of a subquery needs from outside.
fn needed_by<'a>(st: &'a State, sub: &SubPlan) -> SqlResult<&'a Bitmapset> {
    let place = usize::try_from(sub.plan_id - 1).ok();
    let plan = place.and_then(|place| st.glob.subplans.get(place)).and_then(Node::plan);
    let missing = || SqlError::internal(format!("could not find plan {}", sub.plan_id));
    Ok(&plan.ok_or_else(missing)?.ext_param)
}

fn set_of(list: &[Node]) -> Bitmapset {
    list.iter().filter_map(int).filter_map(|id| usize::try_from(id).ok()).collect()
}

impl Walk for Params<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        match node {
            Node::Param(param) => {
                if param.paramkind == ParamKind::ParamExec
                    && let Ok(id) = usize::try_from(param.paramid)
                {
                    self.found.insert(id);
                }
                Ok(false)
            }
            Node::SubPlan(sub) => {
                walk_list(&sub.testexpr, self)?;
                // The columns of the subquery are given here, and so is what it takes from here.
                self.found = self.found.difference(&set_of(&sub.param_ids));
                walk_list(&sub.args, self)?;
                let needed = needed_by(self.st, sub)?.difference(&set_of(&sub.par_param));
                self.found = self.found.union(&needed);
                Ok(false)
            }
            Node::Aggref(agg) => {
                // Its value may be looked for apart.
                let known = replacement(&self.st[self.root].minmax_aggs, agg);
                if let Some(param) = known {
                    self.node(&param)?;
                }
                walk_children(node, self)
            }
            node => walk_children(node, self),
        }
    }
}

/// `finalize_agg_primnode`: the parameters of what is given to the aggregates.
struct AggParams<'a> {
    params: Params<'a>,
}

impl Walk for AggParams<'_> {
    fn node(&mut self, node: &Node) -> SqlResult<bool> {
        let Node::Aggref(agg) = node else { return walk_children(node, self) };
        walk_list(&agg.args, &mut self.params)?;
        walk_list(&agg.aggfilter, &mut self.params)
    }
}

fn params_of(place: Place<'_>, lists: &[&[Node]]) -> SqlResult<Bitmapset> {
    let Place { st, root, .. } = place;
    let mut params = Params { st, root, found: Bitmapset::new() };
    for list in lists {
        walk_list(*list, &mut params)?;
    }
    Ok(params.found)
}

/// The parameters of the expressions only this kind of node has.
fn special_params(place: Place<'_>, node: &mut Node) -> SqlResult<Bitmapset> {
    let Place { st, root, .. } = place;
    let one = |node: &Option<Node>| node.iter().cloned().collect::<Vec<_>>();
    match node {
        Node::IndexScan(n) => params_of(place, &[&n.indexqual, &n.indexorderby]),
        Node::IndexOnlyScan(n) => {
            params_of(place, &[&n.indexqual, &n.recheckqual, &n.indexorderby])
        }
        Node::BitmapIndexScan(n) => params_of(place, &[&n.indexqual]),
        Node::BitmapHeapScan(n) => params_of(place, &[&n.bitmapqualorig]),
        Node::TidScan(n) => params_of(place, &[&n.tidquals]),
        Node::TidRangeScan(n) => params_of(place, &[&n.tidrangequals]),
        Node::ValuesScan(n) => params_of(place, &[&n.values_lists]),
        Node::SampleScan(n) => {
            let sample = n.tablesample.clone().map(Node::TableSampleClause);
            params_of(place, &[&one(&sample)])
        }
        Node::FunctionScan(n) => {
            let mut all = Bitmapset::new();
            for function in &mut n.functions {
                let Node::RangeTblFunction(function) = function else { continue };
                let mut params = Params { st, root, found: Bitmapset::new() };
                walk(function.funcexpr.as_ref().unwrap_or(&Node::Null), &mut params)?;
                all = all.union(&params.found);
                function.funcparams = params.found;
            }
            Ok(all)
        }
        Node::ForeignScan(n) => params_of(place, &[&n.fdw_exprs, &n.fdw_recheck_quals]),
        Node::TableFuncScan(n) => {
            let table = n.tablefunc.clone().map(Node::TableFunc);
            params_of(place, &[&one(&table)])
        }
        Node::CteScan(n) => {
            let place = usize::try_from(n.cte_plan_id - 1).ok();
            let plan = place.and_then(|place| st.glob.subplans.get(place)).and_then(Node::plan);
            let missing = || {
                let id = n.cte_plan_id;
                let message = "could not find plan for CteScan referencing plan ID";
                SqlError::internal(format!("{message} {id}"))
            };
            Ok(plan.ok_or_else(missing)?.ext_param.clone())
        }
        Node::WorkTableScan(n) => Ok(set_of(&[Node::IntItem(n.wt_param)])),
        Node::Agg(n) => {
            if n.aggstrategy == AggStrategy::AggHashed {
                // When one of them changes the table has to be made again.
                let params = Params { st, root, found: Bitmapset::new() };
                let mut inside = AggParams { params };
                walk_list(n.plan.targetlist.iter().chain(&n.plan.qual), &mut inside)?;
                n.agg_params = inside.params.found;
            }
            Ok(Bitmapset::new())
        }
        Node::WindowAgg(n) => params_of(place, &[&one(&n.start_offset), &one(&n.end_offset)]),
        Node::Limit(n) => params_of(place, &[&one(&n.limit_offset), &one(&n.limit_count)]),
        Node::ResultPlan(n) => params_of(place, &[&one(&n.resconstantqual)]),
        Node::Memoize(n) => params_of(place, &[&n.param_exprs]),
        Node::Hash(n) => params_of(place, &[&n.hashkeys]),
        Node::Exchange(n) => params_of(place, &[&n.hashkeys]),
        Node::RemoteScan(n) => params_of(place, &[&n.remotequal]),
        Node::NestLoop(n) => params_of(place, &[&n.join.joinqual]),
        Node::LookupJoin(n) => params_of(place, &[&n.nest.join.joinqual]),
        Node::MergeJoin(n) => params_of(place, &[&n.join.joinqual, &n.mergeclauses]),
        Node::HashJoin(n) => params_of(place, &[&n.join.joinqual, &n.hashclauses]),
        Node::ModifyTable(n) => {
            let condition = one(&n.on_conflict_where);
            params_of(place, &[&n.returning_lists, &n.on_conflict_set, &condition])
        }
        _ => Ok(Bitmapset::new()),
    }
}

/// What is known where a node is.
#[derive(Clone, Copy)]
struct Place<'a> {
    st: &'a State,
    root: RootId,
    /// The parameters somebody gives there.
    valid: &'a Bitmapset,
    /// The parameters every scan depends on.
    scan: &'a Bitmapset,
    /// The parameter of the `Gather` that is over it.
    gather: Option<usize>,
}

/// `SS_finalize_plan`: fills `ext_param` and `all_param` of the plan of a level.
pub fn finalize_plan(st: &State, root: RootId, node: &mut Node) -> SqlResult<()> {
    let (valid, scan) = (&st[root].outer_params, &Bitmapset::new());
    let place = Place { st, root, valid, scan, gather: None };
    finalize(place, node).map(|_| ())
}

fn finalize(place: Place<'_>, node: &mut Node) -> SqlResult<Bitmapset> {
    let Place { st, root, .. } = place;
    // What is worked out once for this node is given below it.
    let (mut init_needs, mut init_gives) = (Bitmapset::new(), Bitmapset::new());
    for init in &base(node)?.init_plan {
        let Node::SubPlan(init) = init else { continue };
        init_needs = init_needs.union(needed_by(st, init)?);
        init_gives = init_gives.union(&set_of(&init.set_param));
    }
    // A parameter the node itself changes for those below.
    let own = match node {
        Node::ModifyTable(n) => Some((n.epq_param, true)),
        Node::LockRows(n) => Some((n.epq_param, true)),
        Node::RecursiveUnion(n) => Some((n.wt_param, false)),
        Node::Gather(n) => Some((n.rescan_param, false)),
        Node::GatherMerge(n) => Some((n.rescan_param, false)),
        _ => None,
    };
    let own = own.and_then(|(id, scans)| usize::try_from(id).ok().map(|id| (id, scans)));
    let mut valid = place.valid.union(&init_gives);
    let mut scan = place.scan.clone();
    if let Some((id, scans)) = own {
        valid.insert(id);
        if scans {
            scan.insert(id);
        }
    }
    let gather = match node {
        Node::Gather(n) => usize::try_from(n.rescan_param).ok(),
        Node::GatherMerge(n) => usize::try_from(n.rescan_param).ok(),
        _ => place.gather,
    };
    let mut params = special_params(place, node)?;
    if base(node)?.parallel_aware {
        // It starts again with the workers.
        let missing = || SqlError::internal("parallel-aware plan node is not below a Gather");
        params.insert(gather.ok_or_else(missing)?);
    }
    if let Node::SubqueryScan(n) = node {
        let relid = n.scan.scanrelid as i32;
        let subroot = st[st[root].base_rel(relid)?].subroot;
        let missing = || SqlError::internal("a subquery that is not planned");
        let subplan = n.subplan.as_mut().ok_or_else(missing)?;
        let subroot = subroot.ok_or_else(missing)?;
        let mut valid = st[subroot].outer_params.clone();
        if let Some(gather) = gather {
            valid.insert(gather);
        }
        finalize(
            Place { st, root: subroot, valid: &valid, scan: &Bitmapset::new(), gather },
            subplan,
        )?;
        params = params.union(&base(subplan)?.ext_param);
    }
    let is_scan = matches!(
        node,
        Node::SeqScan(_)
            | Node::RemoteScan(_)
            | Node::TidScan(_)
            | Node::TidRangeScan(_)
            | Node::IndexScan(_)
            | Node::IndexOnlyScan(_)
            | Node::BitmapHeapScan(_)
            | Node::SampleScan(_)
            | Node::NamedTuplestoreScan(_)
            | Node::ValuesScan(_)
            | Node::SubqueryScan(_)
            | Node::FunctionScan(_)
            | Node::TableFuncScan(_)
            | Node::CteScan(_)
            | Node::WorkTableScan(_)
            | Node::ForeignScan(_)
    );
    // What a loop gives is not asked for outside it.
    let mut given = Bitmapset::new();
    let nest = match node {
        Node::NestLoop(n) => Some(&**n),
        Node::LookupJoin(n) => Some(&n.nest),
        _ => None,
    };
    if let Some(n) = nest {
        let entries = n.nest_params.iter().filter_map(entry);
        given = entries.map(|e| e.ressortgroupref as usize).collect();
    }
    let plan = base(node)?;
    params = params.union(&params_of(place, &[&plan.targetlist, &plan.qual])?);
    if is_scan {
        params = params.union(&scan);
    }
    let below = Place { valid: &valid, scan: &scan, gather, ..place };
    let parts = match node {
        Node::Append(n) => &mut n.appendplans[..],
        Node::MergeAppend(n) => &mut n.mergeplans[..],
        Node::BitmapAnd(n) => &mut n.bitmapplans[..],
        Node::BitmapOr(n) => &mut n.bitmapplans[..],
        _ => &mut [],
    };
    for part in parts {
        params = params.union(&finalize(below, part)?);
    }
    let plan = base(node)?;
    if let Some(left) = &mut plan.lefttree {
        params = params.union(&finalize(below, left)?);
    }
    if let Some(right) = &mut plan.righttree {
        let valid = valid.union(&given);
        let found = finalize(Place { valid: &valid, ..below }, right)?;
        params = params.union(&found.difference(&given));
    }
    if let Some((id, _)) = own {
        params.remove(id);
    }
    if !params.is_subset(&valid) {
        return Err(SqlError::internal("plan should not reference subplan's variable"));
    }
    let needs = params.union(&init_needs);
    plan.all_param = needs.union(&init_gives);
    plan.ext_param = needs.difference(&init_gives);
    Ok(plan.all_param.clone())
}
