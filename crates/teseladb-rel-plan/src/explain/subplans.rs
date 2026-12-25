//! The subqueries in the expressions of a node, in the order the executor finds them when it gets the node ready.

use std::ops::ControlFlow;

use teseladb_rel_nodes::{
    Aggref, CmdType, Flow, ModifyTable, Node, Plan, PlannedStmt, SubPlan, TableFunc, Visitor,
};

use super::state::Options;

/// Collects the subqueries of the expressions it visits.
#[derive(Default)]
struct Finder {
    found: Vec<Node>,
    /// The aggregates whose arguments the node works out by itself, when it is an `Agg`.
    aggregates: Option<Vec<Aggref>>,
}

impl Finder {
    fn all<'a>(&mut self, nodes: impl IntoIterator<Item = &'a Node>) {
        for node in nodes {
            // It never asks to stop.
            let _ = self.node(node);
        }
    }

    fn subplan(&mut self, sub: &SubPlan) {
        self.all(&sub.args);
        self.all(&sub.testexpr);
        self.found.push(sub.clone().into());
    }

    /// The arguments of the aggregates, by their state (`ExecInitAgg` and `ExecBuildAggTrans`).
    fn arguments(&mut self) {
        let mut aggregates = self.aggregates.take().unwrap_or_default();
        aggregates.sort_by_key(|a| a.aggno);
        aggregates.dedup_by_key(|a| a.aggno);
        for aggregate in &aggregates {
            self.all(&aggregate.aggdirectargs);
        }
        aggregates.sort_by_key(|a| a.aggtransno);
        aggregates.dedup_by_key(|a| a.aggtransno);
        for aggregate in &aggregates {
            self.all(&aggregate.aggfilter);
            self.all(&aggregate.args);
        }
    }

    /// What tells the plans to read while running (`InitExecPartitionPruneContexts`): the steps of the lowest tables first.
    fn pruning(&mut self, prunes: &[Node], index: i32) {
        let info = usize::try_from(index).ok().and_then(|index| prunes.get(index));
        let Some(Node::PartitionPruneInfo(info)) = info else { return };
        for levels in &info.prune_infos {
            let Node::List(levels) = levels else { continue };
            for level in levels.iter().rev() {
                let Node::PartitionedRelPruneInfo(level) = level else { continue };
                for step in &level.exec_pruning_steps {
                    if let Node::PartitionPruneStepOp(step) = step {
                        self.all(&step.exprs);
                    }
                }
            }
        }
    }

    fn table_function(&mut self, of: &TableFunc) {
        self.all(&of.ns_uris);
        self.all(&of.docexpr);
        self.all(&of.rowexpr);
        self.all(&of.colexprs);
        self.all(&of.coldefexprs);
        self.all(&of.colvalexprs);
        self.all(&of.passingvalexprs);
    }

    fn modify(&mut self, n: &ModifyTable, child: Option<&Plan>) {
        let list = child.map_or(&[][..], |p| &p.targetlist);
        let junk = |e: &Node| matches!(e, Node::TargetEntry(e) if e.resjunk);
        if n.operation == CmdType::CmdInsert && list.iter().any(junk) {
            self.all(list.iter().filter(|e| !junk(e)));
        }
        self.all(&n.with_check_option_lists);
        self.all(&n.returning_lists);
        self.all(&n.on_conflict_set);
        self.all(&n.on_conflict_where);
        for (condition, actions) in n.merge_join_conditions.iter().zip(&n.merge_action_lists) {
            self.all([condition, actions]);
        }
    }
}

impl Visitor for Finder {
    fn node(&mut self, node: &Node) -> Flow {
        match (node, &mut self.aggregates) {
            (Node::SubPlan(sub), _) => {
                self.subplan(sub);
                ControlFlow::Continue(())
            }
            (Node::Aggref(aggregate), Some(aggregates)) => {
                aggregates.push((**aggregate).clone());
                ControlFlow::Continue(())
            }
            // Nobody works out its arguments, which only name columns of the groups.
            (Node::GroupingFunc(_), _) => ControlFlow::Continue(()),
            _ => node.visit_children(self),
        }
    }
}

/// What is done with the plan that is shown.
#[derive(Clone, Copy)]
pub(super) struct Ready<'a> {
    /// Whether it runs.
    pub runs: bool,
    /// How each `Append` leaves out some of its plans; nothing when it does not because no parameter has a value.
    pub prunes: &'a [Node],
}

impl<'a> Ready<'a> {
    pub(super) fn new(o: &Options, stmt: &'a PlannedStmt) -> Ready<'a> {
        Ready { runs: o.analyze, prunes: if o.generic { &[] } else { &stmt.part_prune_infos } }
    }
}

/// The subqueries of a node, as nodes. When the plan is only shown, the parts of it that are not made ready have none.
pub(super) fn subplans(node: &Node, Ready { runs, prunes }: Ready<'_>) -> Vec<Node> {
    let Some(plan) = node.plan() else { return Vec::new() };
    let mut finder = Finder::default();
    let own = !matches!(
        node,
        Node::Agg(_)
            | Node::WindowAgg(_)
            | Node::Hash(_)
            | Node::Exchange(_)
            | Node::Append(_)
            | Node::MergeAppend(_)
            | Node::RecursiveUnion(_)
            | Node::Material(_)
            | Node::Memoize(_)
            | Node::Sort(_)
            | Node::IncrementalSort(_)
            | Node::Unique(_)
            | Node::SetOp(_)
            | Node::LockRows(_)
            | Node::Limit(_)
            | Node::ModifyTable(_)
            | Node::BitmapIndexScan(_)
            | Node::BitmapAnd(_)
            | Node::BitmapOr(_)
            | Node::HashJoin(_)
            | Node::FunctionScan(_)
    );
    if own {
        finder.all(&plan.targetlist);
        finder.all(&plan.qual);
    }
    match node {
        Node::IndexScan(n) => {
            finder.all(&n.indexqualorig);
            finder.all(&n.indexorderbyorig);
        }
        Node::IndexOnlyScan(n) => {
            finder.all(&n.recheckqual);
            if runs {
                finder.all(&n.indexqual);
            }
        }
        Node::BitmapIndexScan(n) if runs => finder.all(&n.indexqual),
        Node::BitmapHeapScan(n) => finder.all(&n.bitmapqualorig),
        Node::FunctionScan(n) => {
            finder.all(&n.functions);
            finder.all(&plan.targetlist);
            finder.all(&plan.qual);
        }
        Node::TableFuncScan(n) => {
            if let Some(of) = &n.tablefunc {
                finder.table_function(of);
            }
        }
        Node::ValuesScan(n) => finder.all(&n.values_lists),
        Node::SampleScan(n) => {
            if let Some(of) = &n.tablesample {
                finder.all(&of.args);
                finder.all(&of.repeatable);
            }
        }
        Node::ForeignScan(n) => {
            finder.all(&n.fdw_recheck_quals);
            if runs {
                finder.all(&n.fdw_exprs);
            }
        }
        Node::TidScan(n) => finder.all(&n.tidquals),
        Node::TidRangeScan(n) => finder.all(&n.tidrangequals),
        Node::ResultPlan(n) => finder.all(&n.resconstantqual),
        Node::RemoteScan(n) => finder.all(&n.remotequal),
        Node::NestLoop(n) => finder.all(&n.join.joinqual),
        Node::LookupJoin(n) => finder.all(&n.nest.join.joinqual),
        Node::MergeJoin(n) => {
            finder.all(&n.join.joinqual);
            finder.all(&n.mergeclauses);
        }
        Node::HashJoin(n) => {
            finder.all(&plan.targetlist);
            finder.all(&n.hashkeys);
            finder.all(&plan.qual);
            finder.all(&n.join.joinqual);
            finder.all(&n.hashclauses);
        }
        Node::Hash(n) => finder.all(&n.hashkeys),
        Node::Agg(_) => {
            finder.aggregates = Some(Vec::new());
            finder.all(&plan.targetlist);
            finder.all(&plan.qual);
            finder.arguments();
        }
        Node::WindowAgg(n) => {
            finder.all(&plan.qual);
            finder.all(&n.run_condition);
            finder.all(&plan.targetlist);
            finder.all(&n.start_offset);
            finder.all(&n.end_offset);
        }
        Node::Append(n) => finder.pruning(prunes, n.part_prune_index),
        Node::MergeAppend(n) => finder.pruning(prunes, n.part_prune_index),
        Node::Memoize(n) => finder.all(&n.param_exprs),
        Node::Limit(n) => {
            finder.all(&n.limit_offset);
            finder.all(&n.limit_count);
        }
        Node::ModifyTable(n) => finder.modify(n, plan.lefttree.as_ref().and_then(Node::plan)),
        _ => {}
    }
    finder.found
}
