//! Rows that come from outside a statement on their way to a table. Translated from the writing of rows of
//! commands/copyfrom.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::trigger::TriggerOp;
use teseladb_rel_core::{Relation, Row, Session, SqlResult};
use teseladb_rel_nodes::pipeline::RowSink;
use teseladb_rel_nodes::{Bitmapset, CmdType, Node};

use super::foreign::send_waiting;
use super::recheck::Recheck;
use super::target::{Target, check_relation};
use super::write::Writer;
use crate::state::{EState, Slot};
use crate::trigger;

struct Sink {
    es: Rc<EState>,
    writer: Writer,
    /// The depth of its triggers.
    query: usize,
}

/// A table ready to take rows. Whoever calls it checked the privileges.
pub fn insert(s: &mut Session, rel: &Rc<Relation>) -> SqlResult<Box<dyn RowSink>> {
    let es = Rc::new(EState::new(Rc::default(), Rc::new([])));
    let mut target = Target::over(rel.clone(), 1, Bitmapset::default(), Bitmapset::default());
    target.load_triggers(s, &es)?;
    check_relation(s, &mut target, CmdType::CmdInsert, &[])?;
    let recheck = Recheck::new(Node::Null, Vec::new());
    let mut writer = Writer::new(CmdType::CmdInsert, vec![target], 0, recheck);
    writer.events.push(TriggerOp::Insert);
    writer.together.allowed = true;
    let query = trigger::begin(s)?;
    writer.open_inserts(s, &es, 0, None)?;
    writer.start(s, &es)?;
    Ok(Box::new(Sink { es, writer, query }))
}

impl RowSink for Sink {
    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        let before = self.es.processed.get();
        self.writer.together.arrives();
        self.writer.insert(s, &self.es, 0, &Slot::default(), (row.clone(), None))?;
        Ok(self.es.processed.get() > before || !self.es.waiting_there.borrow().is_empty())
    }

    fn write_each(&mut self) {
        self.writer.together.allowed = false;
    }

    fn behind(&self) -> Option<u64> {
        self.writer.together.behind()
    }

    fn write_waiting(&mut self, s: &mut Session) -> SqlResult<()> {
        self.writer.write_waiting(s, &self.es)
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.write_waiting(s)?;
        send_waiting(s, &self.es)?;
        self.writer.close_foreign(s)?;
        self.writer.end(s, &self.es)?;
        trigger::end(s, self.query)
    }
}
