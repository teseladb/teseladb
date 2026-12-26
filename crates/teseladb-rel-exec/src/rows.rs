//! Rows kept to be read later, in memory while they fit and in a temporary file from there on. Translated from
//! utils/sort/tuplestore.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::bytes::ByteReader;
use teseladb_rel_core::services::{Direction, RowId, TempFile};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult};

use teseladb_rel_nodes::instrument::Space;

use crate::state::{Slot, SlotData, System};

/// The rows go to the file in pieces of about this size.
const PIECE_BYTES: usize = 64 * 1024;
/// How many pieces read from the file are kept, for the readers that are in different places.
const KEPT_PIECES: usize = 4;

/// The bytes a node may take before it uses a file.
pub(crate) fn work_mem(s: &Session) -> usize {
    s.guc.int("work_mem", 4096).max(64) as usize * 1024
}

/// The bytes a table by hash may take before it uses files.
pub(crate) fn hash_mem(s: &Session) -> usize {
    (work_mem(s) as f64 * s.guc.real("hash_mem_multiplier", 2.0)) as usize
}

/// The bytes a row takes in the reference, more or less: its values and the bytes before them.
pub(crate) fn row_bytes(row: &Row) -> usize {
    let of = |v: &Option<Datum>| match v {
        None => 0,
        Some(Datum::Bool(_) | Datum::Char(_)) => 1,
        Some(Datum::Int2(_)) => 2,
        Some(Datum::Int4(_) | Datum::Oid(_) | Datum::Float4(_)) => 4,
        Some(Datum::Int8(_) | Datum::Float8(_)) => 8,
        Some(Datum::Bytes(b)) => b.len() + 4,
    };
    (16 + row.0.iter().map(of).sum::<usize>()).next_multiple_of(8)
}

fn bytes(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value);
}

fn tagged(out: &mut Vec<u8>, tag: u8, value: &[u8]) {
    out.push(tag);
    out.extend_from_slice(value);
}

/// The bytes of some values: two rows with the same ones cannot be told apart.
pub(crate) fn bytes_of(key: &Row) -> Vec<u8> {
    let mut out = Vec::new();
    encode(&SlotData { row: key.clone(), system: None }, &mut out);
    out
}

/// Writes a row so that [`decode`] gives it back with the same variants.
pub(crate) fn encode(slot: &SlotData, out: &mut Vec<u8>) {
    out.extend_from_slice(&(slot.row.0.len() as u32).to_le_bytes());
    for value in &slot.row.0 {
        match value {
            None => out.push(0),
            Some(Datum::Bool(v)) => tagged(out, 1, &[u8::from(*v)]),
            Some(Datum::Char(v)) => tagged(out, 2, &[*v]),
            Some(Datum::Int2(v)) => tagged(out, 3, &v.to_le_bytes()),
            Some(Datum::Int4(v)) => tagged(out, 4, &v.to_le_bytes()),
            Some(Datum::Int8(v)) => tagged(out, 5, &v.to_le_bytes()),
            Some(Datum::Oid(v)) => tagged(out, 6, &v.0.to_le_bytes()),
            Some(Datum::Float4(v)) => tagged(out, 7, &v.to_bits().to_le_bytes()),
            Some(Datum::Float8(v)) => tagged(out, 8, &v.to_bits().to_le_bytes()),
            Some(Datum::Bytes(v)) => {
                out.push(9);
                bytes(out, v);
            }
        }
    }
    let Some(system) = &slot.system else {
        out.push(0);
        return;
    };
    out.push(1);
    bytes(out, &system.id.0);
    out.extend(system.ctid.0.to_le_bytes());
    out.extend(system.ctid.1.to_le_bytes());
    out.extend(system.xmin.to_le_bytes());
    out.extend(system.table.0.to_le_bytes());
}

fn read_bytes(r: &mut ByteReader<'_>) -> SqlResult<Rc<[u8]>> {
    let length = u32::from_le_bytes(r.array()?) as usize;
    Ok(Rc::from(r.take(length)?))
}

/// Reads a row [`encode`] wrote.
pub(crate) fn decode(r: &mut ByteReader<'_>) -> SqlResult<Slot> {
    let count = u32::from_le_bytes(r.array()?) as usize;
    let mut row = Vec::with_capacity(count);
    for _ in 0..count {
        let [tag] = r.array()?;
        row.push(match tag {
            0 => None,
            1 => Some(Datum::Bool(r.array::<1>()? != [0])),
            2 => Some(Datum::Char(r.array::<1>()?[0])),
            3 => Some(Datum::Int2(i16::from_le_bytes(r.array()?))),
            4 => Some(Datum::Int4(i32::from_le_bytes(r.array()?))),
            5 => Some(Datum::Int8(i64::from_le_bytes(r.array()?))),
            6 => Some(Datum::Oid(Oid(u32::from_le_bytes(r.array()?)))),
            7 => Some(Datum::Float4(f32::from_bits(u32::from_le_bytes(r.array()?)))),
            8 => Some(Datum::Float8(f64::from_bits(u64::from_le_bytes(r.array()?)))),
            9 => Some(Datum::Bytes(read_bytes(r)?)),
            _ => return Err(SqlError::internal("a temporary file holds no row where one was")),
        });
    }
    let row = Row(row);
    if r.array::<1>()? == [0] {
        return Ok(Slot::new(row));
    }
    let id = RowId(read_bytes(r)?);
    let ctid = (u32::from_le_bytes(r.array()?), u16::from_le_bytes(r.array()?));
    let xmin = u64::from_le_bytes(r.array()?);
    let table = Oid(u32::from_le_bytes(r.array()?));
    Ok(Slot::with_system(row, System { id, ctid, xmin, xmax: 0, table, bare: false }))
}

/// What a scan that is repeated gave first, up to `work_mem`. The scan itself stays after the last of it.
pub(crate) struct Kept<T> {
    items: Vec<T>,
    /// The place of the one given last, from 1; one past the end when there were no more.
    at: usize,
    /// Whether they are all.
    whole: bool,
    /// The bytes they take and may take.
    used: usize,
    most: usize,
}

impl<T: Clone> Kept<T> {
    /// Nothing yet.
    pub fn new(s: &Session) -> Kept<T> {
        Kept { items: Vec::new(), at: 0, whole: false, used: 0, most: work_mem(s) }
    }

    /// Goes back to the start.
    pub fn restart(&mut self) {
        self.at = 0;
    }

    /// The next one in a direction; `None` when it has to be read.
    pub fn next(&mut self, direction: Direction) -> Option<Option<&T>> {
        self.at = match direction {
            Direction::Backward => self.at.saturating_sub(1),
            Direction::Forward if self.at < self.items.len() => self.at + 1,
            Direction::Forward if self.whole => self.items.len() + 1,
            Direction::Forward => return None,
        };
        Some(self.at.checked_sub(1).and_then(|at| self.items.get(at)))
    }

    /// Keeps the one just read, or that there are no more; `false` when there is no room for it.
    pub fn keep(&mut self, item: Option<&T>, size: impl Fn(&T) -> usize) -> bool {
        self.at = self.items.len() + 1;
        let Some(item) = item else {
            self.whole = true;
            return true;
        };
        self.used += size(item);
        self.items.push(item.clone());
        self.used <= self.most
    }
}

/// The next place of a list in a direction, when the ones before `at` were given.
pub(crate) fn step(at: &mut usize, length: usize, direction: Direction) -> Option<usize> {
    match direction {
        // One past the end, so that the way back starts with the last one.
        Direction::Forward => {
            let place = *at;
            *at = (*at + 1).min(length + 1);
            (place < length).then_some(place)
        }
        Direction::Backward => {
            *at = at.saturating_sub(1);
            at.checked_sub(1)
        }
    }
}

/// Some rows one after another in the file.
struct Piece {
    /// The number of its first row.
    first: usize,
    from: u64,
    length: usize,
}

struct Spill {
    file: Box<dyn TempFile>,
    pieces: Vec<Piece>,
    /// The rows that are not in the file yet.
    tail: Vec<Slot>,
    tail_bytes: usize,
    /// The last pieces read, the newest one at the end.
    kept: Vec<(usize, Rc<[Slot]>)>,
}

/// Rows in the order they came, read by their number.
#[derive(Default)]
pub(crate) struct RowStore {
    memory: Vec<Slot>,
    used: usize,
    count: usize,
    spill: Option<Spill>,
    /// The most the rows took before they were forgotten.
    most: Space,
}

impl RowStore {
    pub fn len(&self) -> usize {
        self.count
    }

    pub fn clear(&mut self) {
        *self = RowStore { most: self.space(), ..RowStore::default() };
    }

    /// The most its rows have taken.
    pub fn space(&self) -> Space {
        let now = match &self.spill {
            Some(spill) => {
                let bytes = spill.pieces.iter().map(|p| p.length as u64).sum();
                Space { on_disk: true, bytes }
            }
            None => Space { on_disk: false, bytes: self.used as u64 },
        };
        self.most.max(now)
    }

    /// Adds a row at the end.
    pub fn push(&mut self, s: &mut Session, slot: Slot) -> SqlResult<()> {
        let size = slot.size();
        if self.spill.is_none() && self.used + size <= work_mem(s) {
            self.used += size;
            self.count += 1;
            self.memory.push(slot);
            return Ok(());
        }
        let spill = match &mut self.spill {
            Some(spill) => spill,
            None => {
                let file = s.store().temp_file(s)?;
                let (pieces, tail, kept) = (Vec::new(), Vec::new(), Vec::new());
                self.spill.insert(Spill { file, pieces, tail, tail_bytes: 0, kept })
            }
        };
        self.count += 1;
        spill.tail.push(slot);
        spill.tail_bytes += size;
        if spill.tail_bytes >= PIECE_BYTES {
            spill.flush(s, self.count)?;
        }
        Ok(())
    }

    /// The row `at`, from 0.
    pub fn get(&mut self, s: &mut Session, at: usize) -> SqlResult<Option<Slot>> {
        if let Some(slot) = self.memory.get(at) {
            return Ok(Some(slot.clone()));
        }
        match &mut self.spill {
            Some(spill) if at < self.count => spill.get(s, at, self.count),
            _ => Ok(None),
        }
    }
}

impl Spill {
    /// Writes the rows that wait; `count` are all the rows, these included.
    fn flush(&mut self, s: &mut Session, count: usize) -> SqlResult<()> {
        let mut out = Vec::with_capacity(self.tail_bytes);
        self.tail.iter().for_each(|slot| encode(slot, &mut out));
        let from = self.file.append(s, &out)?;
        self.pieces.push(Piece { first: count - self.tail.len(), from, length: out.len() });
        self.tail.clear();
        self.tail_bytes = 0;
        Ok(())
    }

    fn get(&mut self, s: &mut Session, at: usize, count: usize) -> SqlResult<Option<Slot>> {
        let written = count - self.tail.len();
        if at >= written {
            return Ok(self.tail.get(at - written).cloned());
        }
        let number = self.pieces.partition_point(|p| p.first <= at) - 1;
        let inside = at - self.pieces[number].first;
        if let Some((_, rows)) = self.kept.iter().rev().find(|(n, _)| *n == number) {
            return Ok(rows.get(inside).cloned());
        }
        let piece = &self.pieces[number];
        let mut bytes = vec![0; piece.length];
        self.file.read(s, piece.from, &mut bytes)?;
        let mut r = ByteReader::new(&bytes);
        let mut rows = Vec::new();
        while !r.rest().is_empty() {
            rows.push(decode(&mut r)?);
        }
        if self.kept.len() == KEPT_PIECES {
            self.kept.remove(0);
        }
        let row = rows.get(inside).cloned();
        self.kept.push((number, rows.into()));
        Ok(row)
    }
}

/// Rows with their hash written to a file, to be read in the same order.
pub(crate) struct RowFile {
    file: Box<dyn TempFile>,
    /// Where each piece starts and how long it is.
    pieces: Vec<(u64, usize)>,
    piece: usize,
    /// What is not in the file yet.
    out: Vec<u8>,
}

/// A place in a [`RowFile`], with the piece it is in.
#[derive(Default)]
pub(crate) struct Reader {
    next_piece: usize,
    bytes: Vec<u8>,
    at: usize,
}

impl RowFile {
    /// An empty file whose rows are written in pieces of about `piece` bytes.
    pub fn new(s: &mut Session, piece: usize) -> SqlResult<RowFile> {
        Ok(RowFile { file: s.store().temp_file(s)?, pieces: Vec::new(), piece, out: Vec::new() })
    }

    pub fn push(&mut self, s: &mut Session, hash: u32, slot: &SlotData) -> SqlResult<()> {
        self.out.extend_from_slice(&hash.to_le_bytes());
        encode(slot, &mut self.out);
        if self.out.len() >= self.piece { self.finish(s) } else { Ok(()) }
    }

    /// How many bytes the file has.
    pub fn bytes(&self) -> u64 {
        self.pieces.iter().map(|(_, length)| *length as u64).sum()
    }

    /// Writes what waits. It has to be called before reading.
    pub fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        if !self.out.is_empty() {
            let from = self.file.append(s, &self.out)?;
            self.pieces.push((from, self.out.len()));
            self.out.clear();
        }
        Ok(())
    }

    /// The next row and its hash.
    pub fn read(&mut self, s: &mut Session, reader: &mut Reader) -> SqlResult<Option<(u32, Slot)>> {
        if reader.at >= reader.bytes.len() {
            let Some((from, length)) = self.pieces.get(reader.next_piece).copied() else {
                return Ok(None);
            };
            reader.next_piece += 1;
            reader.bytes.resize(length, 0);
            self.file.read(s, from, &mut reader.bytes)?;
            reader.at = 0;
        }
        let mut r = ByteReader::new(&reader.bytes[reader.at..]);
        let hash = u32::from_le_bytes(r.array()?);
        let slot = decode(&mut r)?;
        reader.at += r.position();
        Ok(Some((hash, slot)))
    }
}

#[cfg(test)]
mod tests {
    use teseladb_rel_testkit::Kit;

    use super::*;

    #[test]
    fn a_row_comes_back_with_its_variants_and_its_place() {
        let row = Row(vec![
            None,
            Some(true.into()),
            Some(Datum::Char(b'x')),
            Some(7i16.into()),
            Some((-7i32).into()),
            Some(i64::MIN.into()),
            Some(Oid(9).into()),
            Some(Datum::Float4(-0.5)),
            Some(Datum::Float8(1e300)),
            Some(Datum::text("a text")),
        ]);
        let id = RowId(Rc::from([1, 2, 3].as_slice()));
        let system =
            System { id, ctid: (70_000, 3), xmin: 1 << 40, xmax: 0, table: Oid(5), bare: false };
        let mut out = Vec::new();
        encode(&Slot::with_system(row.clone(), system), &mut out);
        let back = decode(&mut ByteReader::new(&out)).unwrap();
        assert!(back.row.0 == row.0);
        let system = back.system.as_ref().unwrap();
        assert_eq!((system.ctid, system.xmin, system.table), ((70_000, 3), 1 << 40, Oid(5)));
        assert_eq!(*system.id.0, [1, 2, 3]);
        assert!(decode(&mut ByteReader::new(&out[..out.len() - 1])).is_err());
    }

    #[test]
    fn what_does_not_fit_goes_to_a_file_and_is_read_in_any_order() {
        let mut kit = Kit::new(&[]);
        let mut store = RowStore::default();
        let count = 60_000;
        for i in 0..count {
            let row = Row(vec![Some(i.into()), Some(Datum::text(format!("row {i}")))]);
            store.push(&mut kit.session, Slot::new(row)).unwrap();
        }
        assert!(kit.temp_bytes() > 0);
        assert_eq!(store.len(), count as usize);
        for i in [0, count - 1, 50_000, 40_000, 40_001, 39_999, 1] {
            let row = store.get(&mut kit.session, i as usize).unwrap().unwrap();
            assert!(row.get(1) == Some(&i.into()));
        }
        assert!(store.get(&mut kit.session, count as usize).unwrap().is_none());
        store.clear();
        assert_eq!(store.len(), 0);
    }

    #[test]
    fn a_list_is_read_in_both_directions() {
        use Direction::{Backward, Forward};
        let mut at = 0;
        let mut go = |direction| step(&mut at, 2, direction);
        assert_eq!((go(Backward), go(Forward), go(Forward)), (None, Some(0), Some(1)));
        assert_eq!((go(Backward), go(Forward), go(Forward)), (Some(0), Some(1), None));
        assert_eq!((go(Forward), go(Backward), go(Backward)), (None, Some(1), Some(0)));
        assert_eq!((go(Backward), go(Backward), go(Forward)), (None, None, Some(0)));
    }
}
