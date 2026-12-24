//! The rows a portal keeps because they can be made only once: those of `RETURNING`, of a command, and of a cursor that
//! outlives its transaction. Translated from utils/sort/tuplestore.c of the reference (see NOTICE): what does not fit in
//! `work_mem` goes to a file, where each row is between two copies of its length, to be read both ways.

use std::borrow::Cow;
use std::rc::Rc;

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::services::TempFile;
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::pipeline::Dest;

/// The bytes that are written or read at once.
const BLOCK: usize = 32 * 1024;
/// The bytes of a length.
const LENGTH: usize = 4;

/// Rows and the place of who reads them.
pub struct Kept {
    rows: Vec<Row>,
    file: Option<Spilled>,
    /// The bytes the rows in memory take, and those they can.
    bytes: usize,
    limit: usize,
    /// How many there are.
    count: u64,
    /// How many are before the reader.
    current: u64,
    /// Whether the reader went past the last one.
    ended: bool,
}

/// The rows in a file.
struct Spilled {
    file: Box<dyn TempFile>,
    /// The end of what is in the file.
    end: u64,
    /// The rows that are not in the file yet.
    pending: Vec<u8>,
    /// Where the next row to read starts.
    at: u64,
    /// Some bytes of the file, and where they are in it.
    window: Vec<u8>,
    from: u64,
}

fn write(row: &Row, out: &mut Vec<u8>) {
    for value in &row.0 {
        match value {
            None => out.push(0),
            Some(Datum::Bool(v)) => out.extend([1, u8::from(*v)]),
            Some(Datum::Char(v)) => out.extend([2, *v]),
            Some(Datum::Int2(v)) => number(out, 3, v.to_le_bytes()),
            Some(Datum::Int4(v)) => number(out, 4, v.to_le_bytes()),
            Some(Datum::Int8(v)) => number(out, 5, v.to_le_bytes()),
            Some(Datum::Oid(v)) => number(out, 6, v.0.to_le_bytes()),
            Some(Datum::Float4(v)) => number(out, 7, v.to_le_bytes()),
            Some(Datum::Float8(v)) => number(out, 8, v.to_le_bytes()),
            Some(Datum::Bytes(v)) => {
                number(out, 9, (v.len() as u64).to_le_bytes());
                out.extend_from_slice(v);
            }
        }
    }
}

fn number<const N: usize>(out: &mut Vec<u8>, kind: u8, bytes: [u8; N]) {
    out.push(kind);
    out.extend_from_slice(&bytes);
}

fn read(bytes: &[u8]) -> SqlResult<Row> {
    let mut from = ByteReader::new(bytes);
    let mut values = Vec::new();
    while !from.rest().is_empty() {
        values.push(Some(match from.u8()? {
            0 => {
                values.push(None);
                continue;
            }
            1 => Datum::Bool(from.u8()? != 0),
            2 => Datum::Char(from.u8()?),
            3 => Datum::Int2(from.i16()?),
            4 => Datum::Int4(from.i32()?),
            5 => Datum::Int8(from.i64()?),
            6 => Datum::Oid(Oid(from.u32()?)),
            7 => Datum::Float4(from.f32()?),
            8 => Datum::Float8(from.f64()?),
            9 => {
                let length = usize::try_from(from.u64()?).map_err(|_| damaged())?;
                Datum::bytes(from.take(length)?)
            }
            _ => return Err(damaged()),
        }));
    }
    Ok(Row(values))
}

#[cold]
fn damaged() -> SqlError {
    SqlError::new(states::DATA_CORRUPTED, "a row in a temporary file is damaged")
}

/// The bytes a row takes in memory.
fn size(row: &Row) -> usize {
    let of = |value: &Option<Datum>| match value {
        Some(Datum::Bytes(bytes)) => bytes.len(),
        _ => 0,
    };
    std::mem::size_of::<Row>()
        + row.0.iter().map(|v| std::mem::size_of::<Option<Datum>>() + of(v)).sum::<usize>()
}

impl Spilled {
    fn push(&mut self, s: &mut Session, row: &Row) -> SqlResult<()> {
        let start = self.pending.len();
        self.pending.extend([0; LENGTH]);
        write(row, &mut self.pending);
        let length = u32::try_from(self.pending.len() - start - LENGTH).map_err(|_| {
            SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "a row is too long to be kept")
        })?;
        self.pending[start..start + LENGTH].copy_from_slice(&length.to_le_bytes());
        self.pending.extend_from_slice(&length.to_le_bytes());
        if self.pending.len() >= BLOCK { self.flush(s) } else { Ok(()) }
    }

    fn flush(&mut self, s: &mut Session) -> SqlResult<()> {
        if !self.pending.is_empty() {
            self.file.append(s, &self.pending)?;
            self.end += self.pending.len() as u64;
            self.pending.clear();
        }
        Ok(())
    }

    /// Some bytes of the file. Those around them are read too, before or after as the reader goes.
    fn bytes(&mut self, s: &mut Session, at: u64, length: usize, back: bool) -> SqlResult<&[u8]> {
        let wanted = at..at + length as u64;
        if wanted.end > self.end {
            return Err(damaged());
        }
        if wanted.start < self.from || wanted.end > self.from + self.window.len() as u64 {
            let room = BLOCK.max(length) as u64;
            let from = if back { wanted.end.saturating_sub(room) } else { at };
            self.window.resize((self.end - from).min(room) as usize, 0);
            self.from = from;
            self.file.read(s, from, &mut self.window)?;
        }
        let start = (at - self.from) as usize;
        Ok(&self.window[start..start + length])
    }

    fn length(&mut self, s: &mut Session, at: u64, back: bool) -> SqlResult<usize> {
        let bytes = self.bytes(s, at, LENGTH, back)?;
        Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| damaged())?) as usize)
    }

    /// Goes past the next row, or before the one before, and gives where the bytes of that row start and how many are.
    fn step(&mut self, s: &mut Session, forward: bool) -> SqlResult<(u64, usize)> {
        let frame = 2 * LENGTH as u64;
        if forward {
            let start = self.at + LENGTH as u64;
            let length = self.length(s, self.at, false)?;
            self.at += length as u64 + frame;
            return Ok((start, length));
        }
        let end = self.at.checked_sub(LENGTH as u64).ok_or_else(damaged)?;
        let length = self.length(s, end, true)?;
        self.at = self.at.checked_sub(length as u64 + frame).ok_or_else(damaged)?;
        Ok((self.at + LENGTH as u64, length))
    }

    /// The row before the place of the reader.
    fn last(&mut self, s: &mut Session, back: bool) -> SqlResult<Row> {
        let place = self.at;
        let (start, length) = self.step(s, false)?;
        self.at = place;
        read(self.bytes(s, start, length, back)?)
    }
}

impl Kept {
    /// No rows, with the memory of a statement.
    pub fn new(s: &Session) -> Kept {
        let limit = usize::try_from(s.guc.int("work_mem", 4096) * 1024).unwrap_or(usize::MAX);
        Kept { rows: Vec::new(), file: None, bytes: 0, limit, count: 0, current: 0, ended: false }
    }

    /// Adds a row at the end.
    pub fn push(&mut self, s: &mut Session, row: &Row) -> SqlResult<()> {
        self.count += 1;
        if let Some(file) = &mut self.file {
            return file.push(s, row);
        }
        self.bytes += size(row);
        self.rows.push(row.clone());
        if self.bytes <= self.limit {
            return Ok(());
        }
        let file = s.store().temp_file(s)?;
        let (pending, window) = (Vec::with_capacity(BLOCK), Vec::new());
        let mut file = Spilled { file, end: 0, pending, at: 0, window, from: 0 };
        for row in std::mem::take(&mut self.rows) {
            file.push(s, &row)?;
        }
        self.file = Some(file);
        Ok(())
    }

    /// The next row, or the one before.
    pub fn read(&mut self, s: &mut Session, forward: bool) -> SqlResult<Option<Cow<'_, Row>>> {
        if forward {
            if self.current == self.count {
                self.ended = true;
                return Ok(None);
            }
            self.go(s, true)?;
        } else if self.ended {
            self.ended = false;
        } else if self.current > 0 {
            self.go(s, false)?;
        }
        if self.current == 0 {
            return Ok(None);
        }
        match &mut self.file {
            Some(file) => file.last(s, !forward).map(|row| Some(Cow::Owned(row))),
            None => Ok(self.rows.get(self.current as usize - 1).map(Cow::Borrowed)),
        }
    }

    fn go(&mut self, s: &mut Session, forward: bool) -> SqlResult<()> {
        if let Some(file) = &mut self.file {
            file.flush(s)?;
            file.step(s, forward)?;
        }
        self.current = if forward { self.current + 1 } else { self.current - 1 };
        Ok(())
    }

    /// Goes back to before the first row.
    pub fn rewind(&mut self) {
        (self.current, self.ended) = (0, false);
        if let Some(file) = &mut self.file {
            file.at = 0;
        }
    }

    /// Goes forward past some rows.
    pub fn skip(&mut self, s: &mut Session, count: u64) -> SqlResult<()> {
        let left = self.count - self.current;
        self.ended |= count > left;
        if self.file.is_none() {
            self.current += count.min(left);
            return Ok(());
        }
        for _ in 0..count.min(left) {
            self.go(s, true)?;
        }
        Ok(())
    }

    /// Goes past the last row.
    pub fn end(&mut self, s: &mut Session) -> SqlResult<()> {
        (self.current, self.ended) = (self.count, true);
        if let Some(file) = &mut self.file {
            file.flush(s)?;
            file.at = file.end;
        }
        Ok(())
    }
}

impl Dest for Kept {
    fn start(&mut self, _: &mut Session, _: &Rc<TupleDesc>) -> SqlResult<()> {
        Ok(())
    }

    fn row(&mut self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        self.push(s, row)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    fn row(n: i32) -> Row {
        Row(vec![Some(Datum::Int4(n)), None, Some(Datum::text("x".repeat(n as usize % 50)))])
    }

    /// Reads both ways, over rows in memory and in a file.
    fn read_both_ways(kit: &mut Kit, limit: usize, count: i32) {
        let s = &mut kit.session;
        let mut kept = Kept { limit, ..Kept::new(s) };
        (1..=count).for_each(|n| kept.push(s, &row(n)).unwrap());
        assert_eq!(kept.file.is_some(), limit == 0);
        let mut read = |kept: &mut Kept, forward| {
            let read = kept.read(s, forward).unwrap()?.into_owned();
            let n = read.0[0].as_ref().unwrap().as_i32().unwrap();
            assert_eq!(read, row(n));
            Some(n)
        };
        for _ in 0..2 {
            (1..=count).for_each(|n| assert_eq!(read(&mut kept, true), Some(n)));
            assert_eq!([read(&mut kept, true), read(&mut kept, true)], [None, None]);
            (1..=count).rev().for_each(|n| assert_eq!(read(&mut kept, false), Some(n)));
            assert_eq!([read(&mut kept, false), read(&mut kept, false)], [None, None]);
        }
        kept.rewind();
        kept.skip(s, 2).unwrap();
        assert_eq!(kept.read(s, true).unwrap().unwrap().into_owned(), row(3));
        assert_eq!(kept.read(s, false).unwrap().unwrap().into_owned(), row(2));
        kept.end(s).unwrap();
        assert!(kept.read(s, true).unwrap().is_none());
        assert_eq!(kept.read(s, false).unwrap().unwrap().into_owned(), row(count));
    }

    #[test]
    fn rows_are_read_both_ways_from_past_the_ends() {
        let mut kit = Kit::new(&[]);
        read_both_ways(&mut kit, usize::MAX, 3);
        assert_eq!(kit.temp_bytes(), 0);
        read_both_ways(&mut kit, 0, 3);
        read_both_ways(&mut kit, 0, 3000);
        assert!(kit.temp_bytes() > 2 * BLOCK as u64);
    }

    #[test]
    fn every_value_comes_back_from_a_file() {
        let row = Row(vec![
            Some(Datum::Bool(true)),
            Some(Datum::Char(b'x')),
            Some(Datum::Int2(-2)),
            Some(Datum::Int8(i64::MIN)),
            Some(Datum::Oid(Oid(7))),
            Some(Datum::Float4(1.5)),
            None,
            Some(Datum::Float8(-0.25)),
            Some(Datum::text("")),
        ]);
        let mut bytes = Vec::new();
        write(&row, &mut bytes);
        assert_eq!(read(&bytes).unwrap(), row);
        assert!(read(&bytes[..bytes.len() - 1]).is_err());
        assert!(read(&[10]).is_err());
    }
}
