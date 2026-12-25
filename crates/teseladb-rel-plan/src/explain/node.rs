//! A node of a plan with everything below it. Translated from `ExplainNode` of commands/explain.c of the reference (see
//! NOTICE). The nodes of the plan are read, with the numbers the execution leaves for each one, and not those in execution.

use teseladb_rel_core::{HashSet, Session, SqlError, SqlResult};
use teseladb_rel_nodes::explain::{PlanPlace, PlanStyle, PlanTexts};
use teseladb_rel_nodes::instrument::{NodeReport, Report};
use teseladb_rel_nodes::{Node, Plan, PlannedStmt, SubLinkType, SubPlan};

use super::format::Output;
use super::state::Options;
use super::subplans::{Ready, subplans};
use super::title::title;
use super::usage::{buffers, log, millis};
use super::workers::Workers;

/// Writes a plan.
pub(super) struct Writer<'a> {
    pub o: Options,
    pub out: &'a mut Output,
    pub stmt: &'a PlannedStmt,
    pub texts: Box<dyn PlanTexts + 'a>,
    pub report: &'a Report,
    /// Whether the statement has more than one table, so that the columns go with the name of theirs.
    pub many: bool,
    /// The subqueries already written, by their place in the statement.
    pub printed: HashSet<i32>,
    pub hide_workers: bool,
    /// Whether the times of the reads and writes are taken.
    pub timed_io: bool,
    pub workers: Option<Workers>,
}

/// A node being written.
#[derive(Clone, Copy)]
pub(super) struct Spot<'a> {
    pub node: &'a Node,
    pub plan: &'a Plan,
    /// The nodes and the `SubPlan`s over it, from the farthest to the nearest.
    pub ancestors: &'a [&'a Node],
    /// What it did.
    pub did: &'a NodeReport,
}

/// How a node stands to the one over it, and the name of its subquery.
type Relation<'a> = (Option<&'a str>, Option<&'a str>);

/// The nodes below another one, with how they stand to it. The parts left out before running are not there.
pub(super) fn children<'a>(node: &'a Node, did: &NodeReport) -> Vec<(&'static str, &'a Node)> {
    let mut all = Vec::new();
    if let Some(plan) = node.plan() {
        all.extend(plan.lefttree.iter().map(|n| ("Outer", n)));
        all.extend(plan.righttree.iter().map(|n| ("Inner", n)));
    }
    let members = |of: &'a [Node]| match &did.facts.kept {
        Some(kept) => kept.iter().filter_map(|i| of.get(*i)).collect::<Vec<_>>(),
        None => of.iter().collect(),
    };
    match node {
        Node::Append(n) => {
            all.extend(members(&n.appendplans).into_iter().map(|n| ("Member", n)));
        }
        Node::MergeAppend(n) => {
            all.extend(members(&n.mergeplans).into_iter().map(|n| ("Member", n)));
        }
        Node::BitmapAnd(n) => all.extend(n.bitmapplans.iter().map(|n| ("Member", n))),
        Node::BitmapOr(n) => all.extend(n.bitmapplans.iter().map(|n| ("Member", n))),
        Node::SubqueryScan(n) => all.extend(n.subplan.iter().map(|n| ("Subquery", n))),
        Node::CustomScan(n) => {
            let label = if n.custom_plans.len() == 1 { "child" } else { "children" };
            all.extend(n.custom_plans.iter().map(|n| (label, n)));
        }
        _ => {}
    }
    all
}

/// Whether a node was disabled when the plan was made: `plan_is_disabled`. The nodes below it that were left out count too.
fn is_disabled(node: &Node, plan: &Plan) -> bool {
    let below = children(node, &NodeReport::default());
    let below = below.iter().filter_map(|(_, n)| n.plan()).map(|p| p.disabled_nodes);
    plan.disabled_nodes > below.sum()
}

/// The plan of a node.
pub(super) fn plan_of(node: &Node) -> SqlResult<&Plan> {
    node.plan().ok_or_else(|| SqlError::internal(format!("a {} is not a plan", node.tag())))
}

/// The plan a subquery runs.
pub(super) fn planned<'a>(stmt: &'a PlannedStmt, sub: &SubPlan) -> SqlResult<&'a Node> {
    usize::try_from(sub.plan_id - 1)
        .ok()
        .and_then(|i| stmt.subplans.get(i))
        .ok_or_else(|| SqlError::internal(format!("a statement has no subplan {}", sub.plan_id)))
}

/// The times and the rows of a node, each time it ran.
struct Actual {
    startup: f64,
    total: f64,
    rows: f64,
    loops: f64,
}

impl Actual {
    fn of(did: &NodeReport) -> Actual {
        let loops = did.loops as f64;
        Actual {
            startup: millis(did.startup) / loops,
            total: millis(did.total) / loops,
            rows: did.rows as f64 / loops,
            loops,
        }
    }

    fn line(&self, timing: bool) -> String {
        let Actual { startup, total, rows, loops } = self;
        let time = if timing { format!("time={startup:.3}..{total:.3} ") } else { String::new() };
        format!("actual {time}rows={rows:.2} loops={loops:.0}")
    }

    fn properties(&self, out: &mut Output, timing: bool, digits: usize) {
        if timing {
            out.float("Actual Startup Time", Some("ms"), self.startup, 3);
            out.float("Actual Total Time", Some("ms"), self.total, 3);
        }
        out.float("Actual Rows", None, self.rows, digits);
        out.float("Actual Loops", None, self.loops, 0);
    }
}

impl Writer<'_> {
    /// The text of an expression of a node.
    pub fn text(
        &self,
        s: &mut Session,
        spot: Spot<'_>,
        expr: &Node,
        prefix: bool,
        show_implicit: bool,
    ) -> SqlResult<String> {
        let place = PlanPlace { plan: spot.node, ancestors: spot.ancestors };
        self.texts.text(s, place, expr, PlanStyle { prefix, show_implicit })
    }

    /// Writes a node and what is below it: `ExplainNode`.
    pub fn node(
        &mut self,
        s: &mut Session,
        node: &Node,
        ancestors: &[&Node],
        relation: Relation<'_>,
    ) -> SqlResult<()> {
        s.check_stack()?;
        let plan = plan_of(node)?;
        let nothing = NodeReport::default();
        let did = self.report.nodes.get(&plan.plan_node_id).unwrap_or(&nothing);
        let spot = Spot { node, plan, ancestors, did };
        let shows = !did.workers.is_empty() && self.o.analyze && !self.hide_workers;
        let workers = shows.then(|| Workers::new(did.workers.len()));
        let outer = std::mem::replace(&mut self.workers, workers);
        let indent = self.out.indent;
        self.out.open("Plan", relation.0.is_none().then_some("Plan"), true);
        self.header(s, spot, relation)?;
        self.details(s, spot)?;
        self.used(spot);
        if let Some(workers) = std::mem::replace(&mut self.workers, outer) {
            workers.flush(self.out);
        }
        self.below(s, spot)?;
        if self.out.is_text() {
            self.out.indent = indent;
        }
        self.out.close("Plan", true);
        Ok(())
    }

    /// Its first line, and what it did.
    fn header(
        &mut self,
        s: &mut Session,
        spot: Spot<'_>,
        (relation, name): Relation<'_>,
    ) -> SqlResult<()> {
        let title = title(spot.node);
        let plan = spot.plan;
        if self.out.is_text() {
            if let Some(name) = name {
                self.out.indent_text();
                self.out.push(&format!("{name}\n"));
                self.out.indent += 1;
            }
            if self.out.indent > 0 {
                self.out.indent_text();
                self.out.push("->  ");
                self.out.indent += 2;
            }
            self.out.push(if plan.parallel_aware { "Parallel " } else { "" });
            self.out.push(if plan.async_capable { "Async " } else { "" });
            self.out.push(&title.text);
            self.out.indent += 1;
        } else {
            self.out.string("Node Type", title.name);
            let parts = [
                ("Strategy", title.strategy),
                ("Partial Mode", title.partial),
                ("Operation", title.operation),
                ("Parent Relationship", relation),
                ("Subplan Name", name),
                ("Custom Plan Provider", title.provider),
            ];
            for (label, value) in parts {
                if let Some(value) = value {
                    self.out.string(label, value);
                }
            }
            self.out.boolean("Parallel Aware", plan.parallel_aware);
            self.out.boolean("Async Capable", plan.async_capable);
        }
        self.target(s, spot)?;
        self.costs(plan);
        self.actual(spot.did);
        if self.out.is_text() {
            self.out.push("\n");
        }
        let disabled = is_disabled(spot.node, plan);
        if disabled || !self.out.is_text() {
            self.out.boolean("Disabled", disabled);
        }
        Ok(())
    }

    fn costs(&mut self, plan: &Plan) {
        if !self.o.costs {
            return;
        }
        let Plan { startup_cost, total_cost, plan_rows, plan_width, .. } = plan;
        if self.out.is_text() {
            self.out.push(&format!(
                "  (cost={startup_cost:.2}..{total_cost:.2} rows={plan_rows:.0} width={plan_width})"
            ));
        } else {
            self.out.float("Startup Cost", None, *startup_cost, 2);
            self.out.float("Total Cost", None, *total_cost, 2);
            self.out.float("Plan Rows", None, *plan_rows, 0);
            self.out.number("Plan Width", None, plan_width);
        }
    }

    fn actual(&mut self, did: &NodeReport) {
        if !self.o.analyze {
            return;
        }
        let ran = did.loops > 0;
        let actual = if ran {
            Actual::of(did)
        } else {
            Actual { startup: 0.0, total: 0.0, rows: 0.0, loops: 0.0 }
        };
        let timing = self.o.timing;
        match (self.out.is_text(), ran) {
            (true, true) => self.out.push(&format!(" ({})", actual.line(timing))),
            (true, false) => self.out.push(" (never executed)"),
            (false, _) => actual.properties(self.out, timing, if ran { 2 } else { 0 }),
        }
        if !self.o.verbose || self.workers.is_none() {
            return;
        }
        // The first line of the node ends before what its workers say, which goes to their own texts.
        self.each_worker(
            did,
            |w| w.loops > 0,
            |this, worker| {
                let actual = Actual::of(worker);
                if this.out.is_text() {
                    this.out.indent_text();
                    this.out.push(&format!("{}\n", actual.line(timing)));
                } else {
                    actual.properties(this.out, timing, 2);
                }
            },
        );
    }

    /// What it read, wrote and logged.
    fn used(&mut self, spot: Spot<'_>) {
        let Options { buffers: has_buffers, wal: has_log, verbose, .. } = self.o;
        let timed = self.timed_io;
        let write = |out: &mut Output, did: &NodeReport| {
            if has_buffers {
                buffers(out, &did.usage, timed);
            }
            if has_log {
                log(out, &did.usage);
            }
        };
        write(self.out, spot.did);
        if self.workers.is_some() && verbose && (has_buffers || has_log) {
            self.each_worker(spot.did, |w| w.loops > 0, |this, worker| write(this.out, worker));
        }
    }

    /// The nodes below it and its subqueries.
    fn below(&mut self, s: &mut Session, spot: Spot<'_>) -> SqlResult<()> {
        let members = match spot.node {
            Node::Append(n) => Some(n.appendplans.len()),
            Node::MergeAppend(n) => Some(n.mergeplans.len()),
            _ => None,
        };
        if let Some(all) = members {
            let removed = all - spot.did.facts.kept.as_ref().map_or(all, Vec::len);
            if removed > 0 || !self.out.is_text() {
                self.out.number("Subplans Removed", None, removed);
            }
        }
        let below = children(spot.node, spot.did);
        let subs = subplans(spot.node, Ready::new(&self.o, self.stmt));
        let init = &spot.plan.init_plan;
        let has_members = members.is_some();
        if below.is_empty() && subs.is_empty() && init.is_empty() && !has_members {
            return Ok(());
        }
        self.out.open("Plans", Some("Plans"), false);
        let mut ancestors = spot.ancestors.to_vec();
        ancestors.push(spot.node);
        self.subqueries(s, init, &ancestors, "InitPlan")?;
        for (relation, node) in below {
            self.node(s, node, &ancestors, (Some(relation), None))?;
        }
        self.subqueries(s, &subs, &ancestors, "SubPlan")?;
        self.out.close("Plans", false);
        Ok(())
    }

    /// Writes some subqueries, each one only the first time it is found: `ExplainSubPlans`.
    fn subqueries(
        &mut self,
        s: &mut Session,
        subs: &[Node],
        ancestors: &[&Node],
        relation: &str,
    ) -> SqlResult<()> {
        for node in subs {
            let Node::SubPlan(sub) = node else {
                return Err(SqlError::internal(format!("a subquery is a {}", node.tag())));
            };
            if !self.printed.insert(sub.plan_id) {
                continue;
            }
            let kind = match sub.sub_link_type {
                SubLinkType::CteSublink => "CTE",
                _ if sub.is_init_plan => "InitPlan",
                _ => "SubPlan",
            };
            let name = format!("{kind} {}", sub.plan_name.as_deref().unwrap_or_default());
            let mut ancestors = ancestors.to_vec();
            ancestors.push(node);
            let plan = planned(self.stmt, sub)?;
            self.node(s, plan, &ancestors, (Some(relation), Some(&name)))?;
        }
        Ok(())
    }
}
