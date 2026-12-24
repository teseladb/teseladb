//! The statements of the foreign keys, planned each time they run: the session keeps them (036).

use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlResult, TupleDesc};
use teseladb_rel_nodes::kept::{KeptStatement, Portals};
use teseladb_rel_nodes::pipeline::{ParamTypes, Params, Pipeline};
use teseladb_rel_nodes::{CmdType, PlannedStmt, RawStmt};

struct Kept {
    raw: RawStmt,
    text: String,
    types: Vec<Oid>,
    /// Whether it gives rows.
    reads: bool,
}

impl KeptStatement for Kept {
    fn tag(&self) -> &'static str {
        if self.reads { "SELECT" } else { "UPDATE" }
    }
    fn desc(&self) -> Option<Rc<TupleDesc>> {
        self.reads.then(Rc::default)
    }
    fn plans(&self, s: &mut Session, params: &Params) -> SqlResult<Vec<Rc<PlannedStmt>>> {
        let stages = *s.slot::<Pipeline>();
        let mut types = ParamTypes { types: self.types.clone(), fixed: true };
        let query = (stages.analyze)(s, &self.raw, &self.text, &mut types)?;
        Ok(vec![Rc::new((stages.plan)(s, query, 0, Some(params.clone()))?)])
    }
}

/// Puts it in the session.
pub(super) fn install(s: &mut Session) {
    s.slot::<Portals>().keep = |s, raw, text, types| {
        let analyze = s.slot::<Pipeline>().analyze;
        let mut given = ParamTypes { types: types.to_vec(), fixed: true };
        let query = analyze(s, &raw, text, &mut given)?;
        let reads = query.command_type == CmdType::CmdSelect;
        Ok(Rc::new(Kept { raw, text: text.to_owned(), types: types.to_vec(), reads }))
    };
}
