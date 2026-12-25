//! The part of a plan that works on batches of columns (FR-009), with the operators of `teseladb-sqlexec` and the closed list of
//! functions of [`allowed`]. The planner chooses it (034 FR-007): it asks [`vectorizes`] and puts [`by_columns`] in the place of
//! the plan, which is a `CustomScan` over it.
//!
//! The result is the one of the nodes by rows. When the operators fail for a value, the same plan runs by rows from its start:
//! it gives the error of the reference, or none when the reference never works that value out. A section only has parts that can
//! run twice, and when it gave rows before failing they are left out the second time.

pub(crate) mod allowed;
mod expr;
#[cfg(test)]
mod function_tests;
mod groups;
mod kernel;
mod leaf;
mod plan;
mod run;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::record_batch::RecordBatch;
use teseladb_rel_core::columns::put_value;
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts, NodeReport, Report};
use teseladb_rel_nodes::{Bitmapset, CustomScan, Node, Plan, Scan};

use self::groups::Groups;
use self::plan::{Part, Section, Shape, Top, section};
use self::run::{Failure, Machine, Sources};
use crate::exchange::Flow;
use crate::instrument::{add, again};
use crate::node::{ExecNode, PlanNode, build};
use crate::state::{EState, Slot};
use crate::typing::{need, target_desc};

/// Whether a plan can work by columns, with the references between its nodes already set (`set_plan_references`).
pub fn vectorizes(s: &mut Session, plan: &Node) -> SqlResult<bool> {
    let mut plan = plan.clone();
    if let Some(plan) = plan.plan_mut() {
        plan.init_plan.clear();
    }
    Ok(section(s, &plan)?.is_some())
}

/// The node that runs a plan by columns, with the number `id` in the plan. It takes its subqueries, its costs and its columns.
pub fn by_columns(mut node: Node, id: i32) -> SqlResult<Node> {
    let missing = || SqlError::internal("a part of a plan has no plan");
    let plan = node.plan_mut().ok_or_else(missing)?;
    let init_plan = std::mem::take(&mut plan.init_plan);
    let own = Plan {
        plan_node_id: id,
        init_plan,
        qual: Vec::new(),
        lefttree: None,
        righttree: None,
        parallel_aware: false,
        ..plan.clone()
    };
    Ok(CustomScan {
        scan: Scan { plan: own, scanrelid: 0 },
        custom_plans: vec![node],
        ..Default::default()
    }
    .into())
}

/// How a section runs.
enum Way {
    /// It has not started.
    Ready(Sources),
    Columns(Box<Machine>),
    Rows(PlanNode),
}

/// The batch whose rows are being given.
struct Batch {
    batch: RecordBatch,
    next: usize,
}

/// The last rows given. Who reads them one by one has the last one while it asks for the next, so the one before is free.
#[derive(Default)]
struct Spare {
    rows: [Slot; 2],
    at: usize,
}

impl Spare {
    /// A row of a batch.
    fn row(&mut self, batch: &RecordBatch, row: usize) -> SqlResult<Slot> {
        self.at = 1 - self.at;
        let slot = &mut self.rows[self.at];
        if !slot.alone().is_some_and(|values| values.len() == batch.num_columns()) {
            *slot = Slot::nulls(batch.num_columns());
        }
        for (column, value) in batch.columns().iter().zip(slot.alone().into_iter().flatten()) {
            put_value(column, row, value)?;
        }
        Ok(slot.clone())
    }
}

pub(crate) struct VectorNode {
    plan: Node,
    section: Option<Rc<Section>>,
    /// The part of the rows of this session, for the sources that are made again.
    flow: Option<Rc<Flow>>,
    groups: Option<Groups>,
    way: Way,
    batch: Option<Batch>,
    spare: Spare,
    /// How many rows it gave since it started.
    given: u64,
    bound: Option<u64>,
    /// What its nodes did before it started again, by their number: they are made again with it.
    past: BTreeMap<i32, NodeReport>,
}

impl VectorNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &CustomScan) -> SqlResult<VectorNode> {
        let [plan] = &n.custom_plans[..] else {
            return Err(SqlError::internal("a custom scan is not a part by columns"));
        };
        // A row that is found again to be changed or locked needs its place, which the columns do not have.
        let section = if es.marks_rows() { None } else { section(s, plan)?.map(Rc::new) };
        let mut groups = None;
        let way = match &section {
            None => Way::Rows(build(s, es, plan)?),
            Some(section) => {
                if let Top::Groups { agg, states, .. } = &section.top {
                    let child = need(agg.plan.lefttree.as_ref())?;
                    let list = child.plan().map_or(&[][..], |p| &p.targetlist);
                    let child = Rc::new(target_desc(s, list, false)?);
                    groups = Some(Groups::new(s, es, agg, states, child)?);
                }
                Way::Ready(Sources::new(s, es, section)?)
            }
        };
        Ok(VectorNode {
            plan: plan.clone(),
            section,
            flow: es.flow.borrow().clone(),
            groups,
            way,
            batch: None,
            spare: Spare::default(),
            given: 0,
            bound: None,
            past: BTreeMap::new(),
        })
    }

    /// The next row of the batches.
    fn next_of_batch(&mut self, s: &mut Session, es: &Rc<EState>) -> Result<Option<Slot>, Failure> {
        loop {
            if let Some(batch) = &mut self.batch {
                while batch.next < batch.batch.num_rows() {
                    batch.next += 1;
                    let row = batch.next - 1;
                    match &mut self.groups {
                        Some(groups) => {
                            s.check()?;
                            if let Some(slot) = groups.row(s, es, &batch.batch, row)? {
                                return Ok(Some(slot));
                            }
                        }
                        None => {
                            return Ok(Some(self.spare.row(&batch.batch, row)?));
                        }
                    }
                }
                self.batch = None;
            }
            let Way::Columns(machine) = &mut self.way else { return Ok(None) };
            match machine.next(s, es)? {
                Some(batch) => self.batch = Some(Batch { batch, next: 0 }),
                None => return Ok(None),
            }
        }
    }

    /// Starts the operators, the first time.
    fn start(&mut self, s: &mut Session, es: &Rc<EState>) -> Result<(), Failure> {
        let Some(section) = self.section.clone() else { return Ok(()) };
        if let Way::Ready(sources) = &mut self.way {
            let sources = std::mem::take(sources);
            self.way = Way::Columns(Box::new(Machine::new(s, es, &section, sources, self.bound)?));
        }
        Ok(())
    }

    /// Runs the plan by rows from its start, without the rows that were given.
    fn by_rows(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        why: &impl std::fmt::Display,
    ) -> SqlResult<()> {
        if self.given > 0 && !self.section.as_ref().is_some_and(|section| section.ordered) {
            return Err(SqlError::internal(format!("a part of a plan by columns failed: {why}")));
        }
        #[cfg(test)]
        {
            s.slot::<tests::Failed>().0 += 1;
        }
        self.batch = None;
        let mut node = es.within(self.flow.clone(), || build(s, es, &self.plan))?;
        node.bound(self.bound);
        for _ in 0..self.given {
            node.next(s, es, Direction::Forward)?;
        }
        self.way = Way::Rows(node);
        Ok(())
    }

    /// Keeps what its nodes did, before they are made again.
    fn keep(&mut self) {
        let mut report = Report::default();
        self.others(&mut |id, one| {
            report.nodes.insert(id, one);
        });
        self.below(&mut |node, detail| add(node, detail, &mut report));
        self.past = report.nodes.into_iter().collect();
    }

    /// What the operators did since they started.
    fn turn(&self, see: &mut dyn FnMut(i32, NodeReport)) {
        let (Way::Columns(machine), Some(section)) = (&self.way, &self.section) else { return };
        match &section.top {
            Top::Rows => {}
            Top::Sorted { id, .. } => {
                let (rows, _, took) = machine.counted(*id);
                let facts = Facts { detail: machine.sort(*id, self.bound), ..Facts::default() };
                tell(*id, rows, took, facts, see);
            }
            Top::Groups { agg, .. } => {
                let filtered = self.groups.as_ref().map_or(0, |g| g.filtered);
                let facts = Facts { filtered: [filtered, 0], ..Facts::default() };
                tell(agg.plan.plan_node_id, self.given, 0, facts, see);
            }
        }
        parts(&section.part, machine, see);
    }
}

fn report(shape: &Shape, machine: &Machine, see: &mut dyn FnMut(i32, NodeReport)) {
    let (rows, had, took) = machine.counted(shape.id);
    let filtered = if shape.qual.is_empty() { 0 } else { had.saturating_sub(rows) };
    tell(shape.id, rows, took, Facts { filtered: [filtered, 0], ..Facts::default() }, see);
}

fn tell(id: i32, rows: u64, took: u64, facts: Facts, see: &mut dyn FnMut(i32, NodeReport)) {
    see(id, NodeReport { loops: 1, rows, total: took, facts, ..Default::default() });
}

fn parts(part: &Part, machine: &Machine, see: &mut dyn FnMut(i32, NodeReport)) {
    match part {
        Part::Rows(..) => {}
        Part::Table { shape, .. } => report(shape, machine, see),
        Part::Append { shape, parts: all } => {
            report(shape, machine, see);
            all.iter().for_each(|part| parts(part, machine, see));
        }
        Part::Join(join) => {
            report(&join.shape, machine, see);
            let (rows, _, took) = machine.counted(join.hash);
            let facts = Facts { detail: machine.table(join, rows), ..Facts::default() };
            tell(join.hash, rows, took, facts, see);
            parts(&join.left.part, machine, see);
            parts(&join.right.part, machine, see);
        }
    }
}

impl ExecNode for VectorNode {
    fn next(
        &mut self,
        s: &mut Session,
        es: &Rc<EState>,
        direction: Direction,
    ) -> SqlResult<Option<Slot>> {
        loop {
            if let Way::Rows(node) = &mut self.way {
                return node.next(s, es, direction);
            }
            if direction != Direction::Forward {
                return Err(SqlError::internal("a part of a plan by columns only goes forward"));
            }
            let row = self.start(s, es).and_then(|()| self.next_of_batch(s, es));
            match row {
                Ok(row) => {
                    self.given += u64::from(row.is_some());
                    return Ok(row);
                }
                Err(Failure::Session(error)) => return Err(error),
                Err(Failure::Columns(why)) => self.by_rows(s, es, &why)?,
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, es: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        if es.measure.on && !matches!(self.way, Way::Ready(_)) && self.section.is_some() {
            self.keep();
        }
        (self.batch, self.given) = (None, 0);
        if let Some(groups) = &mut self.groups {
            groups.filtered = 0;
        }
        match (&mut self.way, &self.section) {
            (Way::Rows(node), None) => node.rescan(s, es, changed),
            (Way::Ready(_), _) | (_, None) => Ok(()),
            (way, Some(section)) => {
                let old = match std::mem::replace(way, Way::Ready(Sources::default())) {
                    Way::Columns(machine) => machine.sources(),
                    Way::Ready(_) | Way::Rows(_) => Sources::default(),
                };
                let sources = es.within(self.flow.clone(), || old.again(s, es, section))?;
                *way = Way::Ready(sources);
                Ok(())
            }
        }
    }

    fn bound(&mut self, rows: Option<u64>) {
        self.bound = rows;
        if let Way::Rows(node) = &mut self.way {
            node.bound(rows);
        }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        match &self.way {
            Way::Rows(node) => see(node, Detail::None),
            Way::Ready(sources) => sources.below(&mut |node| see(node, Detail::None)),
            Way::Columns(machine) => machine.below(&mut |node| see(node, Detail::None)),
        }
    }

    fn others(&self, see: &mut dyn FnMut(i32, NodeReport)) {
        let mut all = self.past.clone();
        self.turn(&mut |id, one| again(all.entry(id).or_default(), one));
        all.into_iter().for_each(|(id, one)| see(id, one));
    }
}
