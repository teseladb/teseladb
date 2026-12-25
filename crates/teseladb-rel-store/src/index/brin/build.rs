//! How the runs are made and how the loose entries go to them.

use std::rc::Rc;

use teseladb_keys::rel::{PART_LEN, put_varint, tag, take_varint};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Datum, Row, Session, SqlResult};

use super::{HEAD, LOOSE, RUN, Run, Shape, prefix, run_end, take_row};
use crate::heap::{Reader, decode};
use crate::index::class::format;
use crate::index::tree::{take_head, write_some};
use crate::key::corrupted;
use crate::kv::{Expect, KvValue, ScanOpts, See, Span, WriteBatch};
use crate::table::{Index, entry_row};

/// The writes that go together.
const BATCH: usize = 64;

/// What a merge did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Merged {
    /// The loose entries that are no longer so.
    pub loose: usize,
    /// The runs that were not there.
    pub made: usize,
}

/// Cuts the rows that go by, in the order of their keys, in runs.
pub struct Cutter<'a> {
    reader: &'a Reader,
    shape: Shape,
    run: Option<Run>,
    batch: WriteBatch,
    made: usize,
}

impl<'a> Cutter<'a> {
    fn new(s: &mut Session, reader: &'a Reader, index: &Rc<Index>) -> SqlResult<Cutter<'a>> {
        let batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
        Ok(Cutter { reader, shape: Shape::new(s, index)?, run: None, batch, made: 0 })
    }

    fn key(&self, start: &[u8]) -> Vec<u8> {
        let mut key = prefix(self.reader.table.space, &self.shape.index, RUN);
        key.extend_from_slice(start);
        key
    }

    /// Adds a row if it goes in the index.
    pub fn add_row(&mut self, s: &mut Session, suffix: &[u8], row: &Row) -> SqlResult<()> {
        let index = self.shape.index.clone();
        if !index.takes(s, row)? {
            return Ok(());
        }
        let values = index.values(s, row, index.info.key_columns)?;
        self.add(s, suffix, &values)
    }

    /// Adds a row after the run there is, or in a new one when it is full.
    fn add(&mut self, s: &mut Session, suffix: &[u8], values: &[Option<Datum>]) -> SqlResult<()> {
        if self.run.as_ref().is_none_or(|r| r.rows >= self.shape.rows) {
            self.close(s)?;
            self.made += 1;
            let (start, summary) = (suffix.to_vec(), self.shape.nothing());
            self.run = Some(Run { start, end: Vec::new(), rows: 0, summary, changed: true });
        }
        self.add_inside(s, values)?;
        if let Some(run) = &mut self.run {
            run.end = [suffix, &[0]].concat();
        }
        Ok(())
    }

    /// Adds a row to the run there is, in which its key is.
    fn add_inside(&mut self, s: &mut Session, values: &[Option<Datum>]) -> SqlResult<()> {
        if let Some(run) = &mut self.run {
            self.shape.add(s, &mut run.summary, values)?;
            run.rows += 1;
            run.changed = true;
        }
        Ok(())
    }

    /// Writes the run there is, if it is not as it was.
    fn close(&mut self, s: &mut Session) -> SqlResult<()> {
        let Some(mut run) = self.run.take().filter(|r| r.changed) else { return Ok(()) };
        self.shape.finish(s, &mut run.summary)?;
        let bytes = self.shape.write(s, &run)?;
        self.batch.put(self.key(&run.start), bytes);
        self.flush(BATCH)
    }

    fn flush(&mut self, most: usize) -> SqlResult<()> {
        if self.batch.ops.is_empty() || self.batch.ops.len() < most {
            return Ok(());
        }
        let next = WriteBatch { at: self.reader.at, ..WriteBatch::default() };
        self.reader.kv.borrow_mut().write(std::mem::replace(&mut self.batch, next))?;
        Ok(())
    }

    /// Makes again a run that has grown too much, from its rows.
    fn cut_again(&mut self, s: &mut Session) -> SqlResult<()> {
        let Some(run) = self.run.take() else { return Ok(()) };
        let reader = self.reader;
        let span =
            Span { start: reader.table.row_key(&run.start), end: reader.table.row_key(&run.end) };
        let mut first = None;
        let before = self.made;
        let mut cursor = reader.kv.borrow_mut().scan(span, reader.at, ScanOpts::default())?;
        while let Some((key, value)) = cursor.next()? {
            s.check()?;
            let suffix = &key[PART_LEN..];
            if let Some(row) = decode(s, reader, suffix, &value)? {
                self.add_row(s, suffix, &row.row)?;
                first = first.or_else(|| self.run.as_ref().map(|r| r.start.clone()));
            }
        }
        if first.as_ref() != Some(&run.start) {
            self.batch.delete(self.key(&run.start));
        }
        // One of them is the one there was.
        self.made = before + (self.made - before).saturating_sub(1);
        Ok(())
    }

    fn finish(mut self, s: &mut Session) -> SqlResult<usize> {
        self.close(s)?;
        self.flush(1)?;
        Ok(self.made)
    }
}

fn head_value(count: u64) -> Vec<u8> {
    let mut out = vec![tag::RECORD];
    put_varint(count, &mut out);
    out
}

/// Fills an empty index with the rows that `rows` hands over in the order of their keys.
pub fn fill(
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    rows: impl FnOnce(&mut Session, &mut Cutter<'_>) -> SqlResult<()>,
) -> SqlResult<usize> {
    let mut cutter = Cutter::new(s, reader, index)?;
    rows(s, &mut cutter)?;
    let made = cutter.finish(s)?;
    let mut batch = WriteBatch { at: reader.at, ..WriteBatch::default() };
    batch.put(prefix(reader.table.space, index, HEAD), head_value(0));
    reader.kv.borrow_mut().write(batch)?;
    Ok(made)
}

/// Takes the loose entries of an index to the summaries of their runs, or to new ones. All of it is what the snapshot
/// sees. It leaves the index as it is when there are fewer than `least` or when another transaction is doing it.
pub fn merge(
    s: &mut Session,
    reader: &Reader,
    index: &Rc<Index>,
    least: usize,
) -> SqlResult<Merged> {
    let reader = Reader { columns: None, ..reader.seeing(See::Snapshot) };
    let (space, at) = (reader.table.space, reader.at);
    let span = Span::prefix(prefix(space, index, LOOSE));
    let mut loose = Vec::new();
    let mut cursor = reader.kv.borrow_mut().scan(span, at, ScanOpts::default())?;
    while let Some(entry) = cursor.next()? {
        loose.push(entry);
    }
    drop(cursor);
    if loose.is_empty() || loose.len() < least {
        return Ok(Merged::default());
    }
    let head = prefix(space, index, HEAD);
    let found = reader.kv.borrow_mut().get(&head, at)?;
    let (count, expect) = match found {
        Some(found) => {
            let count = found.bytes.strip_prefix(&[tag::RECORD]);
            let count = count.and_then(|mut rest| take_varint(&mut rest));
            (
                count.ok_or_else(|| corrupted("a summary of an index"))?,
                Expect::Version(found.version),
            )
        }
        None => (0, Expect::Absent),
    };
    if !take_head(&reader, head.clone(), head_value(count + 1), expect)? {
        return Ok(Merged::default());
    }
    let mut cutter = Cutter::new(s, &reader, index)?;
    let mut waiting = loose.iter().peekable();
    let runs = prefix(space, index, RUN);
    let mut cursor =
        reader.kv.borrow_mut().scan(Span::prefix(runs.clone()), at, ScanOpts::default())?;
    let values = format(&index.classes);
    let read = |s: &mut Session, (key, value): &(Vec<u8>, KvValue)| -> SqlResult<_> {
        let (suffix, mut rest) = entry_row(&key[runs.len()..], &value.bytes)?;
        Ok((suffix.to_vec(), take_row(s, &values, &mut rest)?))
    };
    while let Some((key, value)) = cursor.next()? {
        s.check()?;
        let start = &key[runs.len()..];
        while let Some(entry) = waiting.next_if(|(k, _)| &k[runs.len()..] < start) {
            let (suffix, values) = read(s, entry)?;
            cutter.add(s, &suffix, &values)?;
        }
        cutter.close(s)?;
        let end = run_end(&value.bytes)?.0;
        cutter.run = Some(cutter.shape.read(s, start.to_vec(), &value.bytes)?);
        while let Some(entry) = waiting.next_if(|(k, _)| &k[runs.len()..] < end) {
            let (_, values) = read(s, entry)?;
            cutter.add_inside(s, &values)?;
        }
        if cutter.run.as_ref().is_some_and(|r| r.changed && r.rows > 2 * cutter.shape.rows) {
            cutter.cut_again(s)?;
        }
    }
    for entry in waiting {
        let (suffix, values) = read(s, entry)?;
        cutter.add(s, &suffix, &values)?;
    }
    let made = cutter.finish(s)?;
    let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
    batch.put(head, head_value(count + 1));
    let merged = Merged { loose: loose.len(), made };
    for (key, value) in loose {
        batch.add(key, None, Expect::Version(value.version));
    }
    write_some(&reader, batch)?;
    Ok(merged)
}
