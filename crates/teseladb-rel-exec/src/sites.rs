//! Where the rows that go out of the executor are, for the languages that give their columns of the system.

use teseladb_rel_core::sites::{RowSite, Site};
use teseladb_rel_core::{Row, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::pipeline::{Collect, Dest};

use std::rc::Rc;

use crate::foreign::NOWHERE;
use crate::state::SlotData;

/// What a plan that runs tells of its rows to who asked for it, in a slot.
#[derive(Default)]
pub(crate) struct Telling {
    /// Whether the next plan to run has to tell where its rows are.
    pub asked: bool,
    /// The place of the row that is given now.
    pub row: RowSite,
}

/// The rows with their places.
#[derive(Default)]
pub(crate) struct Placed {
    pub rows: Collect,
    pub sites: Vec<RowSite>,
}

impl Dest for Placed {
    fn start(&mut self, s: &mut Session, desc: &Rc<TupleDesc>) -> SqlResult<()> {
        self.rows.start(s, desc)
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        // Rows that were kept somewhere come without it.
        self.sites.push(match std::mem::take(&mut s.slot::<Telling>().row) {
            RowSite::Unknown => RowSite::Formed,
            site => site,
        });
        self.rows.row(s, row)
    }
}

/// Runs something that gives its rows to a [`Placed`].
pub(crate) fn asking<T>(s: &mut Session, run: impl FnOnce(&mut Session) -> T) -> T {
    *s.slot::<Telling>() = Telling { asked: true, ..Telling::default() };
    let done = run(s);
    *s.slot::<Telling>() = Telling::default();
    done
}

/// Whether the rows of a plan are still those of a table: one that sorts them or joins them makes others.
pub(crate) fn keeps_rows(plan: &Node) -> bool {
    match plan {
        Node::SeqScan(_)
        | Node::SampleScan(_)
        | Node::IndexScan(_)
        | Node::BitmapHeapScan(_)
        | Node::TidScan(_)
        | Node::TidRangeScan(_) => true,
        // The groups of one are not.
        Node::RemoteScan(n) => n.scan.plan.lefttree.is_none(),
        Node::Limit(n) => n.plan.lefttree.as_ref().is_some_and(keeps_rows),
        Node::SubqueryScan(n) => n.subplan.as_ref().is_some_and(keeps_rows),
        Node::Append(n) => n.appendplans.iter().all(keeps_rows),
        Node::MergeAppend(n) => n.mergeplans.iter().all(keeps_rows),
        _ => false,
    }
}

/// The place of a row.
pub(crate) fn site_of(slot: &SlotData) -> RowSite {
    match &slot.system {
        None => RowSite::Formed,
        Some(system) if system.id.0.is_empty() => RowSite::Formed,
        // One that was just written, whose place nobody has read. Who needs it reads the row by its identifier, which is in
        // `TriggerPlaces`.
        Some(system) if [(0, 0), NOWHERE].contains(&system.ctid) => RowSite::Unknown,
        Some(system) => {
            RowSite::Stored(Site { ctid: system.ctid, xmin: system.xmin, table: system.table })
        }
    }
}
