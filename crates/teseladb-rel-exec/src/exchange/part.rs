//! Which rows of a scan are of each session that runs the same part of a plan. The reference hands them out as they are
//! asked for, with a memory they all share (access/table/tableam.c, access/nbtree/nbtree.c and executor/nodeAppend.c; see
//! NOTICE). Here each one knows its own before it starts: all of them read at the same snapshot and in the same order.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use teseladb_rel_core::pushed::Filter;
use teseladb_rel_core::services::{RowScan, ScanSpec, Store};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};

use crate::state::EState;

/// A part of the rows: the ones at this place of so many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub at: u32,
    pub of: u32,
}

impl Part {
    pub const WHOLE: Part = Part { at: 0, of: 1 };

    pub fn has(self, number: u64) -> bool {
        number % u64::from(self.of) == u64::from(self.at)
    }
}

/// How the store gives out the rows of some tables ([`Store::divide`]); it cuts by itself those that are not here.
pub(crate) type Divisions = Vec<(Oid, Vec<u8>)>;

/// The part of the rows that the nodes below a `Gather` give in this session. It changes when the `Gather` starts again
/// with other workers.
#[derive(Debug)]
pub(crate) struct Flow {
    pub part: Cell<Part>,
    pub divisions: RefCell<Rc<Divisions>>,
    /// The tables whose rows are given out.
    pub tables: RefCell<Vec<Rc<Relation>>>,
    /// Whether some node needs a memory shared by all the sessions, so that this one has to do all the work.
    pub alone: Cell<bool>,
    /// Whether the workers send rows to each other, so that the session of the statement does none of the work.
    pub apart: Cell<bool>,
}

impl Flow {
    pub fn new(part: Part, divisions: Divisions) -> Rc<Flow> {
        Rc::new(Flow {
            part: Cell::new(part),
            divisions: RefCell::new(Rc::new(divisions)),
            tables: RefCell::default(),
            alone: Cell::new(false),
            apart: Cell::new(false),
        })
    }

    /// Another part, with other workers.
    pub fn change(&self, part: Part, divisions: Divisions) {
        self.part.set(part);
        *self.divisions.borrow_mut() = Rc::new(divisions);
    }
}

/// How a scan leaves out the rows of the other sessions.
pub(crate) struct Share {
    flow: Option<Rc<Flow>>,
    /// The part of the scan in course, and how the rows were given out.
    opened: (Part, Rc<Divisions>),
    /// Whether the store gives all the rows and the others have to be left out here.
    counts: bool,
    seen: u64,
}

impl Share {
    /// `aware` is `Plan::parallel_aware`: any other scan gives all its rows in every session. `table` is
    /// what it reads, when it is a table in its own order.
    pub fn new(es: &EState, aware: bool, table: Option<&Rc<Relation>>) -> Share {
        let flow = es.flow.borrow().clone().filter(|_| aware);
        if let (Some(flow), Some(table)) = (&flow, table) {
            let mut tables = flow.tables.borrow_mut();
            if tables.iter().all(|other| other.oid != table.oid) {
                tables.push(table.clone());
            }
        }
        Share { flow, ..Share::whole() }
    }

    /// Of all the rows.
    pub fn whole() -> Share {
        Share { flow: None, opened: (Part::WHOLE, Rc::default()), counts: false, seen: 0 }
    }

    pub fn part(&self) -> Part {
        self.flow.as_ref().map_or(Part::WHOLE, |flow| flow.part.get())
    }

    /// How many sessions the planner has the rows given out to: also that of the statement when it takes part, which here
    /// leaves the work to the others if they send rows to each other.
    pub fn sessions(&self, s: &Session) -> usize {
        let apart = self.flow.as_ref().is_some_and(|flow| flow.apart.get());
        let leads = apart && s.guc.on("parallel_leader_participation", true);
        self.part().of as usize + usize::from(leads)
    }

    fn divisions(&self) -> Rc<Divisions> {
        self.flow.as_ref().map_or_else(Rc::default, |flow| flow.divisions.borrow().clone())
    }

    /// Whether the scan in course is of other rows than those of now.
    pub fn moved(&self) -> bool {
        self.opened.0 != self.part() || self.opened.1 != self.divisions()
    }

    /// The store to read the part of this session from.
    pub fn store(&self, s: &Session, rel: &Rc<Relation>) -> SqlResult<Rc<dyn Store>> {
        let store = s.store();
        let divisions = self.divisions();
        let Some((_, division)) = divisions.iter().find(|(table, _)| *table == rel.oid) else {
            return Ok(store);
        };
        // To cut in another way would repeat rows of the other sessions and leave some out.
        let unknown = || SqlError::internal("the store does not know how it gave out its rows");
        store.divided(rel, division).ok_or_else(unknown)
    }

    pub fn open(
        &mut self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: ScanSpec,
    ) -> SqlResult<Box<dyn RowScan>> {
        let part = self.part();
        (self.opened, self.counts, self.seen) = ((part, self.divisions()), false, 0);
        if part.of > 1 {
            if let Some(scan) = self.store(s, rel)?.scan_part(s, rel, &spec, (part.at, part.of))? {
                return Ok(scan);
            }
            self.counts = true;
        }
        let limit = spec.limit.saturating_mul(u64::from(part.of));
        s.store().scan(s, rel, ScanSpec { limit, ..spec })
    }

    /// Starts a scan without the rows a filter does not take. `None` when the store does not do it.
    pub fn open_filtered(
        &mut self,
        s: &mut Session,
        rel: &Rc<Relation>,
        spec: &ScanSpec,
        filter: &Filter,
    ) -> SqlResult<Option<Box<dyn RowScan>>> {
        let part = self.part();
        let store = self.store(s, rel)?;
        let scan = store.scan_filtered(s, rel, spec, filter, (part.at, part.of))?;
        (self.opened, self.counts, self.seen) = ((part, self.divisions()), false, 0);
        Ok(scan)
    }

    /// The scan starts again.
    pub fn again(&mut self) {
        self.seen = 0;
    }

    /// Whether the next row the store gave is of this session.
    pub fn takes(&mut self) -> bool {
        self.seen += 1;
        !self.counts || self.opened.0.has(self.seen - 1)
    }
}
