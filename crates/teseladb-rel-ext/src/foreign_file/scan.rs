//! What the executor and `ANALYZE` ask of a table that is a file.

use std::rc::Rc;

use teseladb_rel_core::foreign_sample::{ForeignSample, Sampled};
use teseladb_rel_core::{Datum, Relation, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_exec::foreign::{
    ForeignAccess, ForeignCall, ForeignExplain, ForeignFact, ForeignRow, ForeignRows,
};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::file_rows::{FileCopy, FileOrigin, FileRows};
use teseladb_rel_types::sampling::Reservoir;

use super::{Files, options, pages, size};

struct Reading {
    relation: Rc<Relation>,
    origin: FileOrigin,
    options: Vec<Node>,
    rows: Option<Box<dyn FileRows>>,
}

impl Reading {
    fn open(&mut self, s: &mut Session) -> SqlResult<()> {
        let FileCopy { open, .. } = *s.slot::<FileCopy>();
        self.rows = Some(open(s, &self.relation, &self.origin, &self.options, true)?);
        Ok(())
    }

    fn close(&mut self, s: &mut Session, tells: bool) -> SqlResult<()> {
        self.rows.take().map_or(Ok(()), |rows| rows.close(s, tells))
    }
}

fn no_table() -> SqlError {
    SqlError::internal("a file is read for a single table")
}

impl ForeignAccess for Files {
    fn open(&self, s: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        let relation = call.relation.ok_or_else(no_table)?.clone();
        let (origin, mut options) = options::of(s, &relation)?;
        options.extend(call.plan.fdw_private.iter().cloned());
        let mut reading = Reading { relation, origin, options, rows: None };
        reading.open(s)?;
        Ok(Box::new(reading))
    }

    fn explain(
        &self,
        s: &mut Session,
        asked: &ForeignExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        let relation = asked.relation.ok_or_else(no_table)?;
        let (origin, _) = options::of(s, relation)?;
        let what = if origin.is_program { "Foreign Program" } else { "Foreign File" };
        let mut facts = vec![(what.to_owned(), ForeignFact::Text(origin.name.clone()))];
        if asked.costs
            && !origin.is_program
            && let Ok(size) = size(s, &origin.name)?
        {
            let size = ForeignFact::Integer(size.cast_signed(), "b");
            facts.push(("Foreign File Size".to_owned(), size));
        }
        Ok(facts)
    }
}

impl ForeignRows for Reading {
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<ForeignRow>> {
        let Some(rows) = &mut self.rows else { return Ok(None) };
        let row = rows.next(s)?;
        Ok(row.map(|row| ForeignRow { row, ctid: None, changed: None }))
    }

    fn restart(&mut self, s: &mut Session, _: &[Option<Datum>], _: bool) -> SqlResult<()> {
        self.close(s, false)?;
        self.open(s)
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.close(s, true)
    }
}

impl ForeignSample for Files {
    fn pages(&self, s: &mut Session, table: &Rc<Relation>) -> SqlResult<Option<u32>> {
        let (origin, _) = options::of(s, table)?;
        if origin.is_program {
            return Ok(None);
        }
        let path = &origin.name;
        size(s, path)?.map(|size| Some(pages(size))).map_err(|e| {
            SqlError::new(e.code, format!("could not stat file \"{path}\": {}", e.reason))
        })
    }

    /// `file_acquire_sample_rows`
    fn sample(
        &self,
        s: &mut Session,
        table: &Rc<Relation>,
        most: usize,
        tells: bool,
    ) -> SqlResult<Sampled> {
        let (origin, options) = options::of(s, table)?;
        let FileCopy { open, .. } = *s.slot::<FileCopy>();
        // A limit of the errors does not stop this.
        let mut file = open(s, table, &origin, &options, false)?;
        let mut reservoir = Reservoir::new(s.env().random(), most);
        let mut rows = Vec::new();
        while let Some(row) = file.next(s)? {
            match reservoir.place() {
                Some(place) if place < rows.len() => rows[place] = row,
                Some(_) => rows.push(row),
                None => {}
            }
        }
        file.close(s, true)?;
        let total = reservoir.seen();
        if tells {
            let (name, kept) = (&table.name, rows.len());
            let text = format!("\"{name}\": file contains {total:.0} rows; {kept} rows in sample");
            s.notice(SqlError::message(Severity::Info, states::SUCCESSFUL_COMPLETION, text));
        }
        Ok(Sampled { rows, total })
    }
}
