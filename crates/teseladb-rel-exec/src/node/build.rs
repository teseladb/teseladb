//! From a plan to its nodes.

use std::rc::Rc;

use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::Node;

use super::agg::AggNode;
use super::append::{AppendNode, MergeAppendNode};
use super::exchange::ExchangeNode;
use super::function::ProjectSetNode;
use super::gather::{GatherMergeNode, GatherNode};
use super::group::{GroupNode, UniqueNode};
use super::hash_join::{HashJoinNode, HashNode};
use super::limit::LimitNode;
use super::memoize::MemoizeNode;
use super::merge_join::MergeJoinNode;
use super::nest_loop::NestLoopNode;
use super::result::ResultNode;
use super::set_op::SetOpNode;
use super::sort::{IncrementalNode, MaterialNode, SortNode};
use super::window::WindowNode;
use super::{
    ExecNode, PlanNode, bitmap, cte, function, index_scan, mark_pending, remote_scan, subquery,
    table_func, table_scan, unrecognized, values,
};
use crate::expr::Env;
use crate::instrument::Stats;
use crate::modify::{LockRowsNode, ModifyNode};
use crate::state::EState;
use crate::typing::target_desc;
use crate::vector::VectorNode;

/// The node of a plan, with its children.
pub(crate) fn build(s: &mut Session, es: &Rc<EState>, node: &Node) -> SqlResult<PlanNode> {
    s.check_stack()?;
    let plan = node.plan().ok_or_else(|| unrecognized(node.tag()))?;
    let mut init_plans = Vec::with_capacity(plan.init_plan.len());
    for init in &plan.init_plan {
        let Node::SubPlan(init) = init else {
            return Err(SqlError::internal("an initial plan is not a subplan"));
        };
        let init = Rc::new((**init).clone());
        mark_pending(es, &init)?;
        init_plans.push(init);
    }
    let kind: Box<dyn ExecNode> = match node {
        Node::ResultPlan(n) => Box::new(ResultNode::new(s, es, n)?),
        Node::SeqScan(n) => table_scan::sequential(s, es, n)?,
        Node::RemoteScan(n) => remote_scan::remote(s, es, n)?,
        Node::SampleScan(n) => table_scan::sample(s, es, n)?,
        Node::TidScan(n) => table_scan::at_places(s, es, n)?,
        Node::TidRangeScan(n) => table_scan::place_range(s, es, n)?,
        Node::IndexScan(n) => index_scan::by_index(s, es, n)?,
        Node::IndexOnlyScan(n) => index_scan::index_only(s, es, n)?,
        Node::BitmapHeapScan(n) => bitmap::at_bitmap(s, es, n)?,
        Node::SubqueryScan(n) => subquery::subquery(s, es, n)?,
        Node::ValuesScan(n) => values::values(s, es, n)?,
        Node::CteScan(n) => cte::cte(s, es, n)?,
        Node::WorkTableScan(n) => cte::work_table(s, es, n)?,
        Node::NamedTuplestoreScan(n) => cte::transition(s, es, n)?,
        Node::FunctionScan(n) => function::functions(s, es, n)?,
        Node::ForeignScan(n) => super::foreign_scan::foreign(s, es, n)?,
        Node::TableFuncScan(n) => table_func::table_func(s, es, n)?,
        Node::ProjectSet(n) => Box::new(ProjectSetNode::new(s, es, n)?),
        Node::Limit(n) => Box::new(LimitNode::new(s, es, n)?),
        Node::Sort(n) => Box::new(SortNode::new(s, es, n)?),
        Node::IncrementalSort(n) => Box::new(IncrementalNode::new(s, es, n)?),
        Node::Material(n) => Box::new(MaterialNode::new(s, es, n)?),
        Node::Hash(n) => Box::new(HashNode::new(s, es, n)?),
        Node::HashJoin(n) => Box::new(HashJoinNode::new(s, es, n)?),
        Node::NestLoop(n) => Box::new(NestLoopNode::new(s, es, n, 1)?),
        Node::LookupJoin(n) => Box::new(NestLoopNode::new(s, es, &n.nest, n.batchrows)?),
        Node::MergeJoin(n) => Box::new(MergeJoinNode::new(s, es, n)?),
        Node::Agg(n) => Box::new(AggNode::new(s, es, n)?),
        Node::WindowAgg(n) => Box::new(WindowNode::new(s, es, n)?),
        Node::Group(n) => Box::new(GroupNode::new(s, es, n)?),
        Node::Unique(n) => Box::new(UniqueNode::new(s, es, n)?),
        Node::SetOp(n) => Box::new(SetOpNode::new(s, es, n)?),
        Node::Memoize(n) => Box::new(MemoizeNode::new(s, es, n)?),
        Node::Append(n) => Box::new(AppendNode::new(s, es, n)?),
        Node::MergeAppend(n) => Box::new(MergeAppendNode::new(s, es, n)?),
        Node::Exchange(n) => Box::new(ExchangeNode::new(s, es, n)?),
        Node::Gather(n) => Box::new(GatherNode::new(s, es, n)?),
        Node::GatherMerge(n) => Box::new(GatherMergeNode::new(s, es, n)?),
        Node::CustomScan(n) => Box::new(VectorNode::new(s, es, n)?),
        Node::ModifyTable(n) => Box::new(ModifyNode::new(s, es, n)?),
        Node::LockRows(n) => Box::new(LockRowsNode::new(s, es, n)?),
        Node::RecursiveUnion(n) => Box::new(cte::Recursive::new(s, es, n)?),
        other => return Err(unrecognized(other.tag())),
    };
    Ok(PlanNode {
        kind,
        id: plan.plan_node_id,
        stats: Stats::new(es.measure),
        by_parent: matches!(node, Node::Hash(_)),
        desc: Rc::new(target_desc(s, &plan.targetlist, false)?),
        all_param: plan.all_param.clone(),
        init_plans,
        started: false,
        clock: 0,
    })
}

/// The child on the left of a node, when it has one.
pub(super) fn left(
    s: &mut Session,
    es: &Rc<EState>,
    plan: &teseladb_rel_nodes::Plan,
) -> SqlResult<Option<PlanNode>> {
    plan.lefttree.as_ref().map(|n| build(s, es, n)).transpose()
}

/// What the expressions of a node with one child read.
pub(super) fn over<'a>(es: &'a Rc<EState>, child: Option<&PlanNode>) -> Env<'a> {
    match child {
        Some(child) => Env::joined(es, child.desc.clone(), None),
        None => Env::new(es),
    }
}
