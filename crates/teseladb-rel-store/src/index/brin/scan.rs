//! Translated from the scan of access/brin/brin.c of the reference (see NOTICE): the rows of the runs whose summary can
//! meet the conditions, and the loose ones.

use std::collections::VecDeque;
use std::rc::Rc;

use teseladb_keys::rel::PART_LEN;
use teseladb_rel_core::index_support::{BrinConsistent, PLACEHOLDER};
use teseladb_rel_core::services::{Direction, RowScan, ScanKey, ScanSpec, StoredRow};
use teseladb_rel_core::{Session, SqlError, SqlResult};

use super::{LOOSE, RUN, Run, Shape, function, prefix};
use crate::heap::{Reader, decode};
use crate::kv::{ScanOpts, Span};
use crate::scan::condition;
use crate::scan::walk::Walk;
use crate::table::{Index, entry_row};

/// The rows read at a time.
const BATCH: usize = 256;

/// The conditions on a column.
pub(super) struct Conditions {
    /// The place of the column, from 0.
    column: usize,
    /// Those on whether it is null.
    nulls: Vec<ScanKey>,
    others: Rc<[ScanKey]>,
}

/// A scan of a BRIN index, whose rows come in the order of the table save those that have changed.
pub struct BrinScan {
    reader: Reader,
    index: Rc<Index>,
    pub(super) shape: Shape,
    spec: ScanSpec,
    /// The keys of the loose rows, in order, and how many have been read.
    loose: Vec<Vec<u8>>,
    read: usize,
    walk: Walk,
    ahead: VecDeque<StoredRow>,
}

impl BrinScan {
    /// Starts a scan.
    pub fn new(
        s: &mut Session,
        reader: Reader,
        index: Rc<Index>,
        spec: ScanSpec,
    ) -> SqlResult<BrinScan> {
        let shape = Shape::new(s, &index)?;
        let walk = Walk::new(reader.kv.clone(), reader.at, Vec::new(), Direction::Forward, 0);
        let (loose, ahead) = (Vec::new(), VecDeque::new());
        let mut scan = BrinScan { reader, index, shape, spec, loose, read: 0, walk, ahead };
        scan.start(s)?;
        Ok(scan)
    }

    pub(super) fn conditions(&self) -> SqlResult<Vec<Conditions>> {
        let columns = self.index.classes.len();
        if self.spec.keys.iter().any(|k| k.column < 1 || k.column as usize > columns) {
            return Err(SqlError::internal("a condition on no column of an index"));
        }
        if self.spec.keys.iter().any(|k| k.any_of) {
            return Err(SqlError::internal("BRIN does not support a list of values"));
        }
        let mut out = Vec::new();
        for column in 0..columns {
            let of = self.spec.keys.iter().filter(|k| k.column as usize == column + 1).cloned();
            let (nulls, others): (Vec<_>, Vec<_>) = of.partition(|k| k.argument.is_none());
            if !nulls.is_empty() || !others.is_empty() {
                out.push(Conditions { column, nulls, others: others.into() });
            }
        }
        Ok(out)
    }

    /// Whether a row of a run can meet the conditions.
    pub(super) fn can_meet(
        &self,
        s: &mut Session,
        run: &mut Run,
        all: &[Conditions],
    ) -> SqlResult<bool> {
        for Conditions { column, nulls, others } in all {
            let shape = &self.shape.columns[*column];
            let summary = std::mem::take(&mut run.summary[*column]);
            let known = &summary.column;
            // `check_null_keys`.
            let met =
                |k: &ScanKey| if k.strategy == 0 { known.has_nulls } else { !known.all_nulls };
            if shape.regular_nulls && !nulls.iter().all(met) {
                return Ok(false);
            }
            let Some(first) = others.first() else { continue };
            if known.all_nulls {
                return Ok(false);
            }
            let asked = BrinConsistent {
                type_oid: summary.type_oid,
                column: summary.column,
                keys: others.clone(),
                class: shape.class.clone(),
            };
            let internal = || Some(PLACEHOLDER);
            let args = [internal(), internal(), internal(), Some((others.len() as i32).into())];
            let class = &self.index.classes[*column];
            let met = class.call_in(s, function::CONSISTENT, first.collation, &args, asked)?.0;
            if !met.map_or(Ok(false), |m| m.as_bool())? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn start(&mut self, s: &mut Session) -> SqlResult<()> {
        let conditions = self.conditions()?;
        let (space, at) = (self.reader.table.space, self.reader.at);
        let kv = self.reader.kv.clone();
        (self.read, self.loose) = (0, Vec::new());
        self.ahead.clear();
        let span = Span::prefix(prefix(space, &self.index, LOOSE));
        let mut cursor = kv.borrow_mut().scan(span, at, ScanOpts::default())?;
        while let Some((key, value)) = cursor.next()? {
            self.loose.push(entry_row(&key, &value.bytes)?.0.to_vec());
        }
        let runs = prefix(space, &self.index, RUN);
        let mut cursor =
            kv.borrow_mut().scan(Span::prefix(runs.clone()), at, ScanOpts::default())?;
        let mut spans: Vec<Span> = Vec::new();
        let mut together = false;
        while let Some((key, value)) = cursor.next()? {
            s.check()?;
            let mut run = self.shape.read(s, key[runs.len()..].to_vec(), &value.bytes)?;
            if !self.can_meet(s, &mut run, &conditions)? {
                together = false;
                continue;
            }
            let end = self.reader.table.row_key(&run.end);
            match spans.last_mut().filter(|_| together) {
                // Between two runs there are loose rows only.
                Some(last) => last.end = end,
                None => spans.push(Span { start: self.reader.table.row_key(&run.start), end }),
            }
            together = true;
        }
        self.walk = Walk::new(kv, at, spans, Direction::Forward, 0);
        Ok(())
    }

    /// Reads some rows; `false` when there are no more.
    fn fill(&mut self, s: &mut Session) -> SqlResult<bool> {
        // The conditions can be on columns that nobody asked for.
        let reader = Reader { columns: None, ..self.reader.clone() };
        let some = self.loose.len().min(self.read + BATCH);
        if self.read < some {
            let rows = reader.rows(s, &self.loose[self.read..some])?;
            self.read = some;
            rows.into_iter().flatten().try_for_each(|row| self.keep(s, row))?;
            return Ok(true);
        }
        let mut found = Vec::with_capacity(BATCH);
        while found.len() < BATCH {
            match self.walk.next(Direction::Forward)? {
                Some(row) => found.push(row),
                None => break,
            }
        }
        for (key, value) in &found {
            let suffix = &key[PART_LEN..];
            if self.loose.binary_search_by(|l| l.as_slice().cmp(suffix)).is_ok() {
                continue;
            }
            if let Some(row) = decode(s, &reader, suffix, value)? {
                self.keep(s, row)?;
            }
        }
        Ok(!found.is_empty())
    }

    fn keep(&mut self, s: &mut Session, mut row: StoredRow) -> SqlResult<()> {
        if !self.index.takes(s, &row.row)?
            || !condition::all_hold(s, &self.index, &self.spec.keys, &row.row)?
        {
            return Ok(());
        }
        if let Some(columns) = &self.reader.columns {
            let hidden = row.row.0.iter_mut().zip(columns.iter()).filter(|(_, wanted)| !**wanted);
            hidden.for_each(|(value, _)| *value = None);
        }
        self.ahead.push_back(row);
        Ok(())
    }
}

impl RowScan for BrinScan {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        if direction == Direction::Backward {
            let name = &self.index.rel.name;
            return Err(SqlError::internal(format!("index {name} is not read backward")));
        }
        loop {
            if let Some(row) = self.ahead.pop_front() {
                return Ok(Some(row));
            }
            s.check()?;
            if !self.fill(s)? {
                return Ok(None);
            }
        }
    }

    fn rescan(&mut self, s: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        if let Some(keys) = keys {
            self.spec.keys = keys;
        }
        self.start(s)
    }
}
