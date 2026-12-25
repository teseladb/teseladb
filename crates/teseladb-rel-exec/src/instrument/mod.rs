//! The numbers of `EXPLAIN ANALYZE`: what each node and each trigger did. Translated from executor/instrument.c and from the
//! counts commands/explain.c reads of each node of the reference (see NOTICE).

#[cfg(test)]
pub(crate) mod tests;

use std::rc::Rc;

use teseladb_rel_core::Session;
use teseladb_rel_core::trigger::Trigger;
use teseladb_rel_core::usage::Usage;
use teseladb_rel_nodes::instrument::{Detail, Measure, NodeReport, Report, TriggerReport};

use crate::node::PlanNode;
use crate::state::EState;

/// The moment a node started and what the session had used.
type Start = (i64, Usage);

fn start(s: &mut Session, what: Measure) -> Start {
    let time = if what.time { s.env().now() } else { 0 };
    (time, if what.usage { *s.slot::<Usage>() } else { Usage::default() })
}

/// The time since a start. The clock may have been put back.
fn since(s: &Session, start: i64) -> u64 {
    u64::try_from(s.env().now() - start).unwrap_or(0)
}

/// What a node did so far. A turn goes from its first row until it starts again.
#[derive(Clone, Debug, Default)]
pub(crate) struct Stats {
    what: Measure,
    started: Option<Start>,
    /// Whether the turn in course gave its first row, and the time and the rows of the turn.
    running: bool,
    counter: u64,
    first: u64,
    rows: u64,
    done: NodeReport,
}

impl Stats {
    /// The counts of a node, when they are wanted.
    pub fn new(what: Measure) -> Option<Box<Stats>> {
        what.on.then(|| Box::new(Stats { what, ..Stats::default() }))
    }

    pub fn start(&mut self, s: &mut Session) {
        self.started = Some(start(s, self.what));
    }

    pub fn stop(&mut self, s: &mut Session, rows: u64) {
        let Some((time, usage)) = self.started.take() else { return };
        self.rows += rows;
        if self.what.time {
            self.counter += since(s, time);
        }
        if self.what.usage {
            self.done.usage = self.done.usage.plus(s.slot::<Usage>().since(usage));
        }
        if !std::mem::replace(&mut self.running, true) {
            self.first = self.counter;
        }
    }

    /// Counts some rows more (`InstrUpdateTupleCount`).
    pub fn add(&mut self, rows: u64) {
        self.rows += rows;
    }

    /// Ends the turn in course.
    pub fn end_loop(&mut self) {
        if !std::mem::take(&mut self.running) {
            return;
        }
        self.done.startup += std::mem::take(&mut self.first);
        self.done.total += std::mem::take(&mut self.counter);
        self.done.rows += std::mem::take(&mut self.rows);
        self.done.loops += 1;
    }

    /// Everything, with the turn in course.
    pub fn report(&self) -> NodeReport {
        let mut all = self.clone();
        all.end_loop();
        all.done
    }
}

/// The triggers of the statement in course, when they are measured. In a slot of the session.
#[derive(Default)]
pub(crate) struct Firings(pub Option<Vec<TriggerReport>>);

/// Runs `work`, the function of a trigger, and notes what it took. What it runs is not of the statement in course.
pub(crate) fn firing<T>(
    s: &mut Session,
    relation: teseladb_rel_core::Oid,
    trigger: &Rc<Trigger>,
    work: impl FnOnce(&mut Session) -> T,
) -> T {
    let Some(mut all) = s.slot::<Firings>().0.take() else { return work(s) };
    let started = s.env().now();
    let result = work(s);
    let time = since(s, started);
    let is_it = |r: &TriggerReport| r.relation == relation && r.name == trigger.name;
    match all.iter_mut().find(|r| is_it(r)) {
        Some(report) => (report.time, report.calls) = (report.time + time, report.calls + 1),
        None => all.push(TriggerReport {
            relation,
            name: trigger.name.clone(),
            constraint: trigger.constraint,
            time,
            calls: 1,
        }),
    }
    s.slot::<Firings>().0 = Some(all);
    result
}

/// Adds what a node did in a later turn, when it was made again for it. The table of a join says the most it took, and any
/// other thing is of the last turn.
pub(crate) fn again(all: &mut NodeReport, one: NodeReport) {
    let detail = match (&all.facts.detail, &one.facts.detail) {
        (Detail::Hash(before), Detail::Hash(now)) => Detail::Hash(before.most(*now)),
        (before, Detail::None) => before.clone(),
        (_, now) => now.clone(),
    };
    crate::exchange::add(all, one);
    all.facts.detail = detail;
}

/// Adds what a node and those below it did.
pub(crate) fn add(node: &PlanNode, detail: Detail, report: &mut Report) {
    let mut own = node.stats.as_ref().map_or_else(NodeReport::default, |stats| stats.report());
    own.facts = node.kind.facts();
    if detail != Detail::None {
        own.facts.detail = detail;
    }
    // The node over it may know what it did before it was made again.
    again(report.nodes.entry(node.id).or_default(), own);
    node.kind.others(&mut |id, other| {
        report.nodes.insert(id, other);
    });
    node.kind.below(&mut |child, detail| add(child, detail, report));
}

/// What a plan did.
pub(crate) fn report(es: &EState, plan: &PlanNode, triggers: Vec<TriggerReport>) -> Report {
    let mut report = Report { triggers, ..Report::default() };
    add(plan, Detail::None, &mut report);
    for node in es.subplans.borrow().iter().flatten() {
        // One in course is being asked from a function it runs.
        if let Ok(node) = node.try_borrow() {
            add(&node, Detail::None, &mut report);
        }
    }
    for workers in es.workers.borrow().iter() {
        workers.borrow().add_to(&mut report);
    }
    report
}
