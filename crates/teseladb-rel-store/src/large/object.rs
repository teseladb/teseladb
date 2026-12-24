//! Translated from storage/large_object/inv_api.c of the reference (see NOTICE): an open large object, whose bytes are in
//! pages of 2 KiB, rows of `pg_largeobject`. A page that was never written is read as zeros.

use teseladb_rel_core::ids::pg_largeobject::{
    DATA, LARGE_OBJECT_LOID_PNINDEX_ID, LARGE_OBJECT_RELATION_ID, LOID, PAGENO,
};
use teseladb_rel_core::ids::pg_largeobject_metadata::{
    LARGE_OBJECT_METADATA_OID_INDEX_ID, LARGE_OBJECT_METADATA_RELATION_ID,
};
use teseladb_rel_core::ids::pg_type::{INT4OID, OIDOID};
use teseladb_rel_core::large_object::{LargeObjectUse, LargeObjects};
use teseladb_rel_core::services::{
    Direction, RowScan, ScanKey, ScanSpec, Snapshot, StoredRow, WaitPolicy, WriteOutcome,
};
use teseladb_rel_core::{Datum, Oid, Row, Session, SqlError, SqlResult, states};

/// The bytes of a page.
const PAGE: usize = 2048;
/// The most an object can have.
const MAX_SIZE: i64 = i32::MAX as i64 * PAGE as i64;

/// The mode of `lo_open` to write an object, and to read it too.
pub const INV_WRITE: i32 = 0x0002_0000;
/// The mode to read it.
pub const INV_READ: i32 = 0x0004_0000;

const BTREE_EQUAL: u16 = 3;
const BTREE_AT_LEAST: u16 = 4;

/// An open object.
#[derive(Clone)]
pub struct LargeObject {
    /// Which one.
    pub id: Oid,
    /// Whether it was opened to write. One opened to write can be read.
    pub writable: bool,
    offset: i64,
    /// What it reads at: the moment it was opened, or the last one if it can be written.
    snapshot: Option<Snapshot>,
}

/// The error of an object that is not there.
pub fn no_object(id: Oid) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, format!("large object {id} does not exist"))
}

fn invalid(message: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message)
}

/// Whether the privileges of the objects are not looked at.
pub fn without_privileges(s: &Session) -> bool {
    s.guc.on("lo_compat_privileges", false)
}

/// Runs something with a snapshot as the active one: the last, unless one is given.
fn at<T>(
    s: &mut Session,
    snapshot: Option<&Snapshot>,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let txn = s.txn();
    let snapshot = match snapshot {
        Some(snapshot) => snapshot.clone(),
        None => txn.catalog_snapshot(s)?,
    };
    txn.push_snapshot(s, snapshot);
    let result = run(s);
    txn.pop_snapshot(s);
    result
}

fn key(column: i16, strategy: u16, subtype: Oid, argument: Datum) -> ScanKey {
    ScanKey {
        column,
        strategy,
        subtype,
        collation: Oid::INVALID,
        function: Oid::INVALID,
        argument: Some(argument),
        any_of: false,
    }
}

/// Whether an object is there.
pub fn exists(s: &mut Session, id: Oid, snapshot: Option<&Snapshot>) -> SqlResult<bool> {
    at(s, snapshot, |s| {
        let rel = s.relation(LARGE_OBJECT_METADATA_RELATION_ID)?;
        let spec = ScanSpec {
            index: Some(LARGE_OBJECT_METADATA_OID_INDEX_ID),
            keys: vec![key(1, BTREE_EQUAL, OIDOID, id.into())],
            limit: 1,
            ..ScanSpec::default()
        };
        let mut scan = s.store().scan(s, &rel, spec)?;
        Ok(scan.next(s, Direction::Forward)?.is_some())
    })
}

/// A page read.
struct Page {
    row: StoredRow,
    number: i64,
    bytes: Vec<u8>,
}

fn page(row: Option<StoredRow>) -> SqlResult<Option<Page>> {
    let Some(row) = row else { return Ok(None) };
    let number = row.row.need(PAGENO)?.as_i32()?;
    let bytes = row.row.need(DATA)?.as_bytes()?.to_vec();
    if bytes.len() > PAGE {
        return Err(SqlError::new(
            states::DATA_CORRUPTED,
            format!(
                "pg_largeobject entry for OID {}, page {number} has invalid data field size {}",
                row.row.oid(LOID)?,
                bytes.len()
            ),
        ));
    }
    Ok(Some(Page { row, number: number.into(), bytes }))
}

fn lost(outcome: &WriteOutcome) -> SqlError {
    SqlError::internal(match outcome {
        WriteOutcome::Deleted | WriteOutcome::MovedAway => "tuple concurrently deleted",
        WriteOutcome::SelfModified => "tuple already updated by self",
        _ => "tuple concurrently updated",
    })
}

fn write_page(
    s: &mut Session,
    id: Oid,
    number: i64,
    bytes: Vec<u8>,
    old: Option<&StoredRow>,
) -> SqlResult<()> {
    let rel = s.relation(LARGE_OBJECT_RELATION_ID)?;
    let number = i32::try_from(number).map_err(|_| SqlError::internal("a page out of range"))?;
    let row = Row(vec![Some(id.into()), Some(number.into()), Some(bytes.into())]);
    let store = s.store();
    let outcome = match old {
        Some(old) => store.update(s, &rel, &old.id, &row, WaitPolicy::Block)?,
        None => store.insert(s, &rel, &row, None)?,
    };
    match outcome {
        WriteOutcome::Done(_) => Ok(()),
        WriteOutcome::Duplicate { .. } => Err(SqlError::new(
            states::UNIQUE_VIOLATION,
            "duplicate key value violates unique constraint \"pg_largeobject_loid_pn_index\"",
        )
        .detail(format!("Key (loid, pageno)=({id}, {number}) already exists."))),
        outcome => Err(lost(&outcome)),
    }
}

fn remove_page(s: &mut Session, old: &StoredRow) -> SqlResult<()> {
    let rel = s.relation(LARGE_OBJECT_RELATION_ID)?;
    match s.store().delete(s, &rel, &old.id, WaitPolicy::Block)? {
        WriteOutcome::Done(_) => Ok(()),
        outcome => Err(lost(&outcome)),
    }
}

fn next_command(s: &mut Session) -> SqlResult<()> {
    s.txn().command_counter_increment(s)
}

impl LargeObject {
    /// Makes an object, with an identifier or with a new one.
    pub fn create(s: &mut Session, id: Oid) -> SqlResult<Oid> {
        let create = s.slot::<LargeObjects>().create;
        let id = create(s, id)?;
        next_command(s)?;
        Ok(id)
    }

    /// Removes an object.
    pub fn remove(s: &mut Session, id: Oid) -> SqlResult<()> {
        let remove = s.slot::<LargeObjects>().remove;
        remove(s, id)?;
        next_command(s)
    }

    /// Opens an object.
    pub fn open(s: &mut Session, id: Oid, mode: i32) -> SqlResult<LargeObject> {
        let writable = mode & INV_WRITE != 0;
        if !writable && mode & INV_READ == 0 {
            return Err(invalid(format!("invalid flags for opening a large object: {mode}")));
        }
        let snapshot = if writable { None } else { Some(s.txn().active_snapshot(s)?) };
        if !exists(s, id, snapshot.as_ref())? {
            return Err(no_object(id));
        }
        if !without_privileges(s) {
            let allows = s.slot::<LargeObjects>().allows;
            let uses = [Some(LargeObjectUse::Read), writable.then_some(LargeObjectUse::Write)];
            for wanted in uses.into_iter().flatten() {
                if !at(s, snapshot.as_ref(), |s| allows(s, id, wanted))? {
                    return Err(SqlError::new(
                        states::INSUFFICIENT_PRIVILEGE,
                        format!("permission denied for large object {id}"),
                    ));
                }
            }
        }
        Ok(LargeObject { id, writable, offset: 0, snapshot })
    }

    /// The pages from one on, or all of them from the last.
    fn pages(
        &self,
        s: &mut Session,
        from: i64,
        direction: Direction,
    ) -> SqlResult<Box<dyn RowScan>> {
        let mut keys = vec![key(1, BTREE_EQUAL, OIDOID, self.id.into())];
        if direction == Direction::Forward {
            let from = i32::try_from(from).unwrap_or(i32::MAX);
            keys.push(key(2, BTREE_AT_LEAST, INT4OID, from.into()));
        }
        let index = Some(LARGE_OBJECT_LOID_PNINDEX_ID);
        let spec = ScanSpec { index, keys, direction, ..ScanSpec::default() };
        at(s, self.snapshot.as_ref(), |s| {
            let rel = s.relation(LARGE_OBJECT_RELATION_ID)?;
            s.store().scan(s, &rel, spec)
        })
    }

    /// The bytes it has, with its holes.
    fn size(&self, s: &mut Session) -> SqlResult<i64> {
        let mut last = self.pages(s, 0, Direction::Backward)?;
        let last = page(last.next(s, Direction::Backward)?)?;
        Ok(last.map_or(0, |p| p.number * PAGE as i64 + p.bytes.len() as i64))
    }

    /// Goes to a place: from the start, from where it is, or from the end.
    pub fn seek(&mut self, s: &mut Session, offset: i64, whence: i32) -> SqlResult<i64> {
        let from = match whence {
            0 => 0,
            1 => self.offset,
            2 => self.size(s)?,
            _ => return Err(invalid(format!("invalid whence setting: {whence}"))),
        };
        let target = from.wrapping_add(offset);
        if !(0..=MAX_SIZE).contains(&target) {
            return Err(invalid(format!("invalid large object seek target: {target}")));
        }
        self.offset = target;
        Ok(target)
    }

    /// Where it is.
    pub fn tell(&self) -> i64 {
        self.offset
    }

    /// The next bytes, up to a number of them, and goes after them.
    pub fn read(&mut self, s: &mut Session, count: usize) -> SqlResult<Vec<u8>> {
        let mut out = Vec::new();
        if count == 0 {
            return Ok(out);
        }
        let start = self.offset;
        let mut pages = self.pages(s, start / PAGE as i64, Direction::Forward)?;
        while out.len() < count {
            let Some(page) = page(pages.next(s, Direction::Forward)?)? else { break };
            let hole = page.number * PAGE as i64 - (start + out.len() as i64);
            if hole > 0 {
                let zeros = usize::try_from(hole).unwrap_or(usize::MAX).min(count - out.len());
                out.resize(out.len() + zeros, 0);
            }
            let into = (start + out.len() as i64 - page.number * PAGE as i64).max(0) as usize;
            if let Some(bytes) = page.bytes.get(into..) {
                out.extend_from_slice(&bytes[..bytes.len().min(count - out.len())]);
            }
        }
        self.offset += out.len() as i64;
        Ok(out)
    }

    /// Writes bytes where it is, and goes after them.
    pub fn write(&mut self, s: &mut Session, bytes: &[u8]) -> SqlResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.offset.saturating_add(bytes.len() as i64) > MAX_SIZE {
            let size = bytes.len();
            return Err(invalid(format!("invalid large object write request size: {size}")));
        }
        let mut number = self.offset / PAGE as i64;
        let mut pages = self.pages(s, number, Direction::Forward)?;
        let mut old = page(pages.next(s, Direction::Forward)?)?;
        let mut left = bytes;
        while !left.is_empty() {
            let into = (self.offset % PAGE as i64) as usize;
            let (now, after) = left.split_at(left.len().min(PAGE - into));
            let here = old.take_if(|p| p.number == number);
            let mut data = here.as_ref().map(|p| p.bytes.clone()).unwrap_or_default();
            data.resize(data.len().max(into + now.len()), 0);
            data[into..into + now.len()].copy_from_slice(now);
            write_page(s, self.id, number, data, here.as_ref().map(|p| &p.row))?;
            if here.is_some() && !after.is_empty() {
                old = page(pages.next(s, Direction::Forward)?)?;
            }
            self.offset += now.len() as i64;
            left = after;
            number += 1;
        }
        next_command(s)
    }

    /// Leaves it with some bytes: the rest goes, or zeros are added.
    pub fn resize(&mut self, s: &mut Session, size: i64) -> SqlResult<()> {
        if !(0..=MAX_SIZE).contains(&size) {
            return Err(invalid(format!("invalid large object truncation target: {size}")));
        }
        let number = size / PAGE as i64;
        let mut pages = self.pages(s, number, Direction::Forward)?;
        let first = page(pages.next(s, Direction::Forward)?)?;
        let here = first.as_ref().filter(|p| p.number == number);
        let mut data = here.map(|p| p.bytes.clone()).unwrap_or_default();
        data.resize((size % PAGE as i64) as usize, 0);
        write_page(s, self.id, number, data, here.map(|p| &p.row))?;
        if let Some(after) = first.filter(|p| p.number != number) {
            remove_page(s, &after.row)?;
        }
        while let Some(row) = pages.next(s, Direction::Forward)? {
            remove_page(s, &row)?;
        }
        next_command(s)
    }
}
