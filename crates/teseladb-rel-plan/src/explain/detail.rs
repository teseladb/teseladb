//! What each kind of node says of itself: its conditions, its keys and what it did. Translated from commands/explain.c of the
//! reference (see NOTICE).
//!
//! `IO` adds nothing: no scan reads ahead (032), and the reference says nothing either of a scan that did not.

use teseladb_rel_catalog::lsyscache::get_func_name;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::{ForeignExplain, ForeignFact, access_of};
use teseladb_rel_nodes::instrument::{Detail, NodeReport};
use teseladb_rel_nodes::{
    CmdType, ForeignScan, Join, Node, RTEKind, ResultPlan, ResultType, TableSampleClause,
};

use super::node::{Spot, Writer};
use crate::util::make::{and_clause, ands_explicit, or_clause};

/// The label of the rows a condition of a node leaves out.
const BY_FILTER: &str = "Rows Removed by Filter";
const BY_JOIN: &str = "Rows Removed by Join Filter";
const BY_RECHECK: &str = "Rows Removed by Index Recheck";

/// Which count of [`teseladb_rel_nodes::instrument::Facts::filtered`] a label is of.
#[derive(Clone, Copy)]
enum Count {
    First,
    Second,
}

/// The conditions of a field that has them as one node.
pub(super) fn conditions(node: Option<&Node>) -> Vec<Node> {
    match node {
        None => Vec::new(),
        Some(Node::List(all)) => all.clone(),
        Some(one) => vec![one.clone()],
    }
}

impl Writer<'_> {
    fn expression(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        label: &str,
        expr: &Node,
        prefix: bool,
    ) -> SqlResult<()> {
        let text = self.text(s, spot, expr, prefix, false)?;
        self.out.string(label, &text);
        Ok(())
    }

    /// A list of conditions that have to be true together: `show_qual`.
    fn qual(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        label: &str,
        qual: &[Node],
        prefix: bool,
    ) -> SqlResult<()> {
        if qual.is_empty() {
            return Ok(());
        }
        self.expression(s, spot, label, &ands_explicit(qual.to_vec()), prefix)
    }

    fn scan_qual(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        label: &str,
        qual: &[Node],
    ) -> SqlResult<()> {
        let prefix = matches!(spot.node, Node::SubqueryScan(_)) || self.o.verbose;
        self.qual(s, spot, label, qual, prefix)
    }

    pub(super) fn upper_qual(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        label: &str,
        qual: &[Node],
    ) -> SqlResult<()> {
        let prefix = self.prefixes();
        self.qual(s, spot, label, qual, prefix)
    }

    /// The rows left out by a condition each time the node ran: `show_instrumentation_count`.
    fn removed(&mut self, label: &str, count: Count, did: &NodeReport) {
        if !self.o.analyze {
            return;
        }
        let count = did.facts.filtered[count as usize] as f64;
        if count > 0.0 || !self.out.is_text() {
            let each = if did.loops > 0 { count / did.loops as f64 } else { 0.0 };
            self.out.float(label, None, each, 0);
        }
    }

    pub(super) fn removed_by_conflict(&mut self, did: &NodeReport) {
        self.removed("Rows Removed by Conflict Filter", Count::First, did);
    }

    /// The condition of a scan, with the rows it left out.
    fn scan_filter(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        let qual = &spot.plan.qual;
        self.scan_qual(s, spot, "Filter", qual)?;
        if !qual.is_empty() {
            self.removed(BY_FILTER, Count::First, spot.did);
        }
        Ok(())
    }

    fn upper_filter(&mut self, s: &mut Session, spot: Spot<'_>, count: Count) -> SqlResult<()> {
        let qual = &spot.plan.qual;
        self.upper_qual(s, spot, "Filter", qual)?;
        if !qual.is_empty() {
            self.removed(BY_FILTER, count, spot.did);
        }
        Ok(())
    }

    fn join_filter(&mut self, s: &mut Session, spot: Spot<'_>, join: &Join) -> SqlResult<()> {
        self.upper_qual(s, spot, "Join Filter", &join.joinqual)?;
        if !join.joinqual.is_empty() {
            self.removed(BY_JOIN, Count::First, spot.did);
        }
        self.upper_filter(s, spot, Count::Second)
    }

    fn index_searches(&mut self, did: &NodeReport) {
        if self.o.analyze {
            self.out.number("Index Searches", None, did.facts.searches);
        }
    }

    /// `show_plan_tlist`. The list of a node that gives the rows of others as they are says nothing.
    fn output(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        let list = &spot.plan.targetlist;
        let silent = match spot.node {
            Node::Append(_) | Node::MergeAppend(_) | Node::RecursiveUnion(_) => true,
            Node::ForeignScan(n) => n.operation != CmdType::CmdSelect,
            _ => false,
        };
        if silent || list.is_empty() {
            return Ok(());
        }
        let mut texts = Vec::with_capacity(list.len());
        for entry in list {
            let expr = match entry {
                Node::TargetEntry(entry) => entry.expr.as_ref(),
                other => Some(other),
            };
            let expr = expr.ok_or_else(|| SqlError::internal("a column has no expression"))?;
            texts.push(self.text(s, spot, expr, self.many, false)?);
        }
        self.out.list("Output", &texts);
        Ok(())
    }

    /// `show_tablesample`.
    fn sample(&mut self, s: &mut Session, spot: Spot<'_>, of: &TableSampleClause) -> SqlResult<()> {
        let method = get_func_name(s, of.tsmhandler)?.unwrap_or_default();
        let mut args = Vec::with_capacity(of.args.len());
        for arg in &of.args {
            args.push(self.text(s, spot, arg, self.many, false)?);
        }
        let seed = match &of.repeatable {
            Some(seed) => Some(self.text(s, spot, seed, self.many, false)?),
            None => None,
        };
        if self.out.is_text() {
            let seed = seed.map_or_else(String::new, |seed| format!(" REPEATABLE ({seed})"));
            self.out.indent_text();
            self.out.push(&format!("Sampling: {method} ({}){seed}\n", args.join(", ")));
            return Ok(());
        }
        self.out.string("Sampling Method", &method);
        self.out.list("Sampling Parameters", &args);
        if let Some(seed) = seed {
            self.out.string("Repeatable Seed", &seed);
        }
        Ok(())
    }

    fn gather(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        planned: i32,
        single_copy: Option<bool>,
    ) -> SqlResult<()> {
        self.scan_filter(s, spot)?;
        self.out.number("Workers Planned", None, planned);
        if self.o.analyze {
            let launched = match spot.did.facts.detail {
                Detail::Launched(count) => count,
                _ => 0,
            };
            self.out.number("Workers Launched", None, launched);
        }
        if let Some(single) = single_copy
            && (single || !self.out.is_text())
        {
            self.out.boolean("Single Copy", single);
        }
        Ok(())
    }

    /// What a node without a child is in the place of: `show_result_replacement_info`.
    fn replaces(&mut self, n: &ResultPlan) -> SqlResult<()> {
        if n.plan.lefttree.is_some() {
            return Ok(());
        }
        let kind = match n.result_type {
            ResultType::ResultTypeGating => "Gating",
            ResultType::ResultTypeScan => "Scan",
            ResultType::ResultTypeJoin => "Join",
            ResultType::ResultTypeUpper => "Aggregate",
            ResultType::ResultTypeMinmax => "MinMaxAggregate",
        };
        let mut names = Vec::new();
        let mut only_results = true;
        for at in n.relids.iter() {
            let (entry, name) = self.table(at as u32)?;
            if entry.rtekind != RTEKind::RteJoin {
                names.push(name.to_owned());
                only_results &= entry.rtekind == RTEKind::RteResult;
            }
        }
        // A row of nothing by itself does not replace anything.
        if names.len() <= 1 && only_results && n.result_type == ResultType::ResultTypeScan {
            return Ok(());
        }
        // The names of the reference can be empty, and then there is nothing after the kind.
        let names = names.join(", ");
        let text = if names.is_empty() { kind.to_owned() } else { format!("{kind} on {names}") };
        self.out.string("Replaces", &text);
        Ok(())
    }

    /// What a node says between its first line and what it read.
    pub(super) fn details(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        if self.o.verbose {
            self.output(s, spot)?;
        }
        let join = match spot.node {
            Node::NestLoop(n) => Some(&n.join),
            Node::LookupJoin(n) => Some(&n.nest.join),
            Node::MergeJoin(n) => Some(&n.join),
            Node::HashJoin(n) => Some(&n.join),
            _ => None,
        };
        if let Some(join) = join {
            if !self.out.is_text() || (self.o.verbose && join.inner_unique) {
                self.out.boolean("Inner Unique", join.inner_unique);
            }
            return self.join_details(s, spot, join);
        }
        match spot.node {
            Node::FunctionScan(_)
            | Node::TableFuncScan(_)
            | Node::TidScan(_)
            | Node::TidRangeScan(_)
            | Node::IndexScan(_)
            | Node::IndexOnlyScan(_)
            | Node::BitmapIndexScan(_)
            | Node::BitmapHeapScan(_)
            | Node::SampleScan(_)
            | Node::SeqScan(_)
            | Node::RemoteScan(_)
            | Node::ValuesScan(_)
            | Node::CteScan(_)
            | Node::NamedTuplestoreScan(_)
            | Node::WorkTableScan(_)
            | Node::SubqueryScan(_)
            | Node::ForeignScan(_)
            | Node::CustomScan(_) => self.scan_details(s, spot),
            _ => self.upper_details(s, spot),
        }
    }

    fn join_details(&mut self, s: &mut Session, spot: Spot<'_>, join: &Join) -> SqlResult<()> {
        match spot.node {
            Node::MergeJoin(n) => self.upper_qual(s, spot, "Merge Cond", &n.mergeclauses)?,
            Node::HashJoin(n) => self.upper_qual(s, spot, "Hash Cond", &n.hashclauses)?,
            _ => {}
        }
        self.join_filter(s, spot, join)
    }

    fn rechecked(&mut self, qual: &[Node], did: &NodeReport) {
        if !qual.is_empty() {
            self.removed(BY_RECHECK, Count::Second, did);
        }
    }

    fn scan_details(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        let did = spot.did;
        match spot.node {
            Node::IndexScan(n) => {
                self.scan_qual(s, spot, "Index Cond", &n.indexqualorig)?;
                self.rechecked(&n.indexqualorig, did);
                self.scan_qual(s, spot, "Order By", &n.indexorderbyorig)?;
                self.scan_filter(s, spot)?;
                self.index_searches(did);
            }
            Node::IndexOnlyScan(n) => {
                self.scan_qual(s, spot, "Index Cond", &n.indexqual)?;
                self.rechecked(&n.recheckqual, did);
                self.scan_qual(s, spot, "Order By", &n.indexorderby)?;
                self.scan_filter(s, spot)?;
                if self.o.analyze {
                    self.out.number("Heap Fetches", None, did.facts.second);
                }
                self.index_searches(did);
            }
            Node::BitmapIndexScan(n) => {
                self.scan_qual(s, spot, "Index Cond", &n.indexqualorig)?;
                self.index_searches(did);
            }
            Node::BitmapHeapScan(n) => {
                self.scan_qual(s, spot, "Recheck Cond", &n.bitmapqualorig)?;
                self.rechecked(&n.bitmapqualorig, did);
                self.scan_filter(s, spot)?;
                self.blocks(did);
            }
            Node::FunctionScan(n) => {
                if self.o.verbose {
                    let calls = n.functions.iter().filter_map(|f| match f {
                        Node::RangeTblFunction(f) => f.funcexpr.clone(),
                        _ => None,
                    });
                    let calls = Node::List(calls.collect());
                    self.expression(s, spot, "Function Call", &calls, true)?;
                }
                self.scan_filter(s, spot)?;
            }
            Node::TableFuncScan(n) => {
                if let Some(of) = n.tablefunc.as_deref().filter(|_| self.o.verbose) {
                    let call = of.clone().into();
                    self.expression(s, spot, "Table Function Call", &call, true)?;
                }
                self.scan_filter(s, spot)?;
                self.storage(did);
            }
            Node::TidScan(n) => {
                // One of them is enough.
                let any = match &n.tidquals[..] {
                    many @ [_, _, ..] => vec![or_clause(many.to_vec())],
                    few => few.to_vec(),
                };
                self.scan_qual(s, spot, "TID Cond", &any)?;
                self.scan_filter(s, spot)?;
            }
            Node::TidRangeScan(n) => {
                let all = match &n.tidrangequals[..] {
                    many @ [_, _, ..] => vec![and_clause(many.to_vec())],
                    few => few.to_vec(),
                };
                self.scan_qual(s, spot, "TID Cond", &all)?;
                self.scan_filter(s, spot)?;
            }
            Node::SampleScan(n) => {
                if let Some(of) = &n.tablesample {
                    self.sample(s, spot, of)?;
                }
                self.scan_filter(s, spot)?;
            }
            Node::RemoteScan(n) => {
                self.scan_qual(s, spot, "Remote Filter", &n.remotequal)?;
                self.rechecked(&n.remotequal, did);
                self.scan_filter(s, spot)?;
            }
            Node::CteScan(_) => {
                self.scan_filter(s, spot)?;
                self.storage(did);
            }
            Node::ForeignScan(n) => {
                self.scan_filter(s, spot)?;
                self.foreign(s, n)?;
            }
            _ => self.scan_filter(s, spot)?,
        }
        Ok(())
    }

    /// What the wrapper of a foreign table says of a scan: `show_foreignscan_info`.
    fn foreign(&mut self, s: &mut Session, n: &ForeignScan) -> SqlResult<()> {
        let relation = match n.scan.scanrelid {
            0 => None,
            at => Some(s.relation(self.table(at)?.0.relid)?),
        };
        let access = access_of(s, relation.as_ref().map(|r| r.oid), n.fs_server)?;
        let (verbose, costs) = (self.o.verbose, self.o.costs);
        let (range, names) = (&self.stmt.rtable[..], self.texts.names());
        let relation = relation.as_ref();
        let asked = ForeignExplain { plan: n, relation, range, names, verbose, costs };
        let facts = access.explain(s, &asked)?;
        self.foreign_facts(&facts);
        Ok(())
    }

    /// Writes what a wrapper says.
    pub(super) fn foreign_facts(&mut self, facts: &[(String, ForeignFact)]) {
        for (label, fact) in facts {
            match fact {
                ForeignFact::Text(text) => self.out.string(label, text),
                ForeignFact::Integer(n, "") => self.out.number(label, None, n),
                ForeignFact::Integer(n, unit) => self.out.number(label, Some(unit), n),
            }
        }
    }

    fn upper_details(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        let did = spot.did;
        match spot.node {
            Node::Gather(n) => self.gather(s, spot, n.num_workers, Some(n.single_copy))?,
            Node::GatherMerge(n) => self.gather(s, spot, n.num_workers, None)?,
            Node::Agg(n) => {
                self.aggregate(s, spot, n)?;
                self.upper_qual(s, spot, "Filter", &spot.plan.qual)?;
                self.hashed_groups(n.aggstrategy, did);
                if !spot.plan.qual.is_empty() {
                    self.removed(BY_FILTER, Count::First, did);
                }
            }
            Node::WindowAgg(n) => {
                self.window(s, spot, n)?;
                self.upper_qual(s, spot, "Run Condition", &n.run_condition_orig)?;
                self.upper_filter(s, spot, Count::First)?;
                self.storage(did);
            }
            Node::Group(n) => {
                self.group(s, spot, n)?;
                self.upper_filter(s, spot, Count::First)?;
            }
            Node::Sort(n) => {
                self.sort(s, spot, n, 0)?;
                self.sorted(did);
            }
            Node::IncrementalSort(n) => {
                self.sort(s, spot, &n.sort, n.n_presorted_cols)?;
                self.sorted_by_groups(did);
            }
            Node::MergeAppend(n) => self.merge_keys(s, spot, n)?,
            Node::ResultPlan(n) => {
                self.replaces(n)?;
                let once = conditions(n.resconstantqual.as_ref());
                self.upper_qual(s, spot, "One-Time Filter", &once)?;
                self.upper_filter(s, spot, Count::First)?;
            }
            Node::ModifyTable(n) => self.modify(s, spot, n)?,
            Node::Hash(_) => self.hashed(did),
            Node::Material(_) | Node::RecursiveUnion(_) => self.storage(did),
            Node::Exchange(n) => {
                let mut keys = Vec::with_capacity(n.hashkeys.len());
                for expr in &n.hashkeys {
                    keys.push(self.text(s, spot, expr, self.prefixes(), false)?);
                }
                self.out.list("Hash Key", &keys);
            }
            Node::Memoize(n) => {
                let mut keys = Vec::with_capacity(n.param_exprs.len());
                for expr in &n.param_exprs {
                    keys.push(self.text(s, spot, expr, self.prefixes(), false)?);
                }
                self.memoize(n, &keys, did);
            }
            _ => {}
        }
        Ok(())
    }
}
