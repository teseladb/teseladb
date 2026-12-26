//! What a table leaves behind and how it is freed (FR-012).

use std::rc::Rc;

use teseladb_keys::rel::{TABLE_LEN, TableSpace, split, tag};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlResult};

use crate::key::corrupted;
use crate::kv::{Expect, KvHandle, KvSource, KvWrite, ReadAt, ScanOpts, Span, Version, WriteBatch};
use crate::temp::discard;

/// The table whose keys are the notes of what to free. No relation has it.
const NOTES: u32 = 0;
/// The part of a note about a whole table.
const WHOLE: u32 = 0;
/// The part of the notes about whole databases, which are with what all of them share.
const DATABASES: u32 = 1;

/// Keys that nobody will read once the transaction that says so is committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Garbage {
    /// The table.
    pub space: TableSpace,
    /// One of its parts, or all of it.
    pub part: Option<u32>,
}

impl Garbage {
    /// The key of the note. A note of the rows of a table laid out by number is written in full, as `ROWS` is 0.
    fn key(self) -> Vec<u8> {
        let mut key = TableSpace { table: NOTES, ..self.space }.part(WHOLE);
        key.extend_from_slice(&self.space.table.to_be_bytes());
        if let Some(part) = self.part {
            key.extend_from_slice(&part.to_be_bytes());
        }
        key
    }

    fn read(key: &[u8]) -> SqlResult<Garbage> {
        let bad = || corrupted("a note of what to free");
        let (space, _, rest) = split(key).ok_or_else(bad)?;
        let (table, part) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
        let part = match part {
            [] => None,
            part => Some(u32::from_be_bytes(part.try_into().map_err(|_| bad())?)),
        };
        let space = TableSpace { table: u32::from_be_bytes(*table), ..space };
        Ok(Garbage { space, part })
    }

    fn span(self) -> Span {
        let (start, end) = match self.part {
            Some(part) => self.space.part_span(part),
            None => self.space.span(),
        };
        Span { start, end }
    }
}

/// Writes down, in the transaction, some keys to free when it is committed.
pub fn note(source: &Rc<dyn KvSource>, s: &mut Session, garbage: Garbage) -> SqlResult<()> {
    if discard(s, &garbage.span())? {
        return Ok(());
    }
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    batch.put(garbage.key(), vec![tag::RECORD]);
    kv.borrow_mut().write(batch)?;
    Ok(())
}

/// What a committed transaction left to free.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    key: Vec<u8>,
    version: Version,
    span: Span,
}

/// The notes of a database that are seen at a moment.
///
/// # Errors
///
/// The ranges do not answer, or no longer have that moment.
pub fn notes(kv: &KvHandle, database: u32, at: ReadAt) -> SqlResult<Vec<Note>> {
    let notes = TableSpace { database, table: NOTES };
    debug_assert_eq!(notes.prefix().len(), TABLE_LEN);
    let span = Span::prefix(notes.part(WHOLE));
    let mut cursor = kv.borrow_mut().scan(span, at, ScanOpts::default())?;
    let mut found = Vec::new();
    while let Some((key, note)) = cursor.next()? {
        let span = Garbage::read(&key)?.span();
        found.push(Note { key, version: note.version, span });
    }
    Ok(found)
}

/// Frees what a note says, and gives whether it did: another one may be at it, or have done it. No session reads those
/// keys any more; who reads the ranges at a mark of before, as a backup does, finds them while their history lasts. It
/// takes the note out in the transaction of the caller, which commits after this and so only when the keys are gone; one
/// that is undone leaves the note, and to free them again does no harm. While the ranges are still cut inside what it
/// freed the note stays, and it gives that it did not ([`kept`]).
///
/// # Errors
///
/// The ranges do not answer.
pub fn free(kv: &KvHandle, at: ReadAt, note: &Note) -> SqlResult<bool> {
    let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
    batch.add(note.key.clone(), None, Expect::Version(note.version));
    if !matches!(kv.borrow_mut().write(batch)?, KvWrite::Done(_)) {
        return Ok(false);
    }
    kv.borrow_mut().clear(note.span.clone())?;
    Ok(!kept(kv, at, (&note.key, &[tag::RECORD]), &note.span)?)
}

/// Whether the ranges are still cut inside a span that was just left without anything (FR-018): no table will have keys
/// there again, and nobody else knows that those cuts are of no use. Then its note, which the transaction took out, is
/// written again: it is what brings whoever frees back, until the ranges are joined.
fn kept(kv: &KvHandle, at: ReadAt, (key, value): (&[u8], &[u8]), span: &Span) -> SqlResult<bool> {
    if kv.borrow_mut().join_ranges(span)? == 0 {
        return Ok(false);
    }
    let mut batch = WriteBatch { at, ..WriteBatch::default() };
    batch.put(key.to_vec(), value.to_vec());
    kv.borrow_mut().write(batch)?;
    Ok(true)
}

/// Frees everything that is noted in a database, with nobody else there.
#[cfg(test)]
pub(crate) fn sweep(kv: &KvHandle, database: u32, at: ReadAt) -> SqlResult<usize> {
    let notes = notes(kv, database, at)?;
    notes.iter().map(|note| free(kv, at, note).map(usize::from)).sum()
}

/// The keys of a database.
pub fn database_span(database: u32) -> Span {
    let mut prefix = TableSpace { database, table: 0 }.prefix();
    prefix.truncate(TABLE_LEN - size_of::<u32>());
    Span::prefix(prefix)
}

/// The note that says that the keys of a database are to be freed, written at a moment: its key and its value. Whoever
/// makes the database commits it before the first of those keys, and takes it out in the transaction that makes the
/// database be there: one that stops halfway leaves the note.
pub fn database_note(database: u32, now: i64) -> (Vec<u8>, Vec<u8>) {
    let mut key = TableSpace { database: 0, table: NOTES }.part(DATABASES);
    key.extend_from_slice(&database.to_be_bytes());
    (key, [&[tag::RECORD], &now.to_be_bytes()[..]].concat())
}

/// Frees the databases noted before a moment, and gives how many they were. It is run in a transaction, which takes the
/// notes out: those that another transaction has are of databases that are being made, and stay.
pub fn sweep_databases(kv: &KvHandle, at: ReadAt, before: i64) -> SqlResult<usize> {
    let bad = || corrupted("a note of what to free");
    let span = Span::prefix(TableSpace { database: 0, table: NOTES }.part(DATABASES));
    let mut cursor = kv.borrow_mut().scan(span, at, ScanOpts::default())?;
    let mut count = 0;
    while let Some((key, note)) = cursor.next()? {
        let (_, _, database) = split(&key).ok_or_else(bad)?;
        let database = u32::from_be_bytes(database.try_into().map_err(|_| bad())?);
        let written = note.bytes.get(1..).and_then(|b| b.try_into().ok()).ok_or_else(bad)?;
        if i64::from_be_bytes(written) >= before {
            continue;
        }
        let mut batch = WriteBatch { at, wait: WaitPolicy::Skip, ..WriteBatch::default() };
        batch.add(key.clone(), None, Expect::Version(note.version));
        if matches!(kv.borrow_mut().write(batch)?, KvWrite::Done(_)) {
            let span = database_span(database);
            kv.borrow_mut().clear(span.clone())?;
            count += usize::from(!kept(kv, at, (&key, &note.bytes), &span)?);
        }
    }
    Ok(count)
}

/// What was done to a table, for the statistics of its use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    /// `VACUUM`, without `FULL`.
    Vacuum,
    /// `ANALYZE`, also when nobody asked for it.
    Analyze {
        /// Whether nobody did.
        auto: bool,
    },
}

/// Who is told of what was done to a table: whoever keeps the views about the use of the tables (036) fills it. In a slot
/// of the session.
#[derive(Clone, Copy, Debug, Default)]
pub struct Report(pub Option<fn(&mut Session, Oid, Work)>);

/// Tells what was done to a table.
pub fn report(s: &mut Session, table: Oid, work: Work) {
    if let Some(tell) = s.slot::<Report>().0 {
        tell(s, table, work);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::kv::KvPart;
    use crate::kv::memory::MemoryKv;

    /// A table that was cut into three ranges and dropped: its keys go at once, and its note stays until the ranges that
    /// were cut inside it are joined (FR-018).
    #[test]
    fn the_note_of_what_was_cut_into_ranges_stays_until_they_are_joined() {
        let memory = MemoryKv::default();
        let kv: KvHandle = Rc::new(RefCell::new(memory.clone()));
        let gone = Garbage { space: TableSpace { database: 5, table: 77 }, part: None };
        let row = |n: u8| [gone.span().start.as_slice(), &[n]].concat();
        let in_a_transaction = |run: &dyn Fn(ReadAt) -> usize| {
            let txn = memory.begin();
            let done = run(ReadAt { txn, mark: memory.now(), ..ReadAt::default() });
            memory.commit(txn);
            done
        };
        in_a_transaction(&|at| {
            let mut batch = WriteBatch { at, ..WriteBatch::default() };
            batch.put(gone.key(), vec![tag::RECORD]);
            for n in [1, 2, 3] {
                batch.put(row(n), vec![n]);
            }
            usize::from(matches!(kv.borrow_mut().write(batch).unwrap(), KvWrite::Done(_)))
        });
        let part = |start: Vec<u8>, end: Vec<u8>| KvPart {
            start,
            end,
            leader: None,
            here: true,
            pieces: 1,
        };
        memory.set_parts(vec![part(vec![6], row(2)), part(row(2), row(3)), part(row(3), vec![7])]);
        let pass = || in_a_transaction(&|at| sweep(&kv, 5, at).unwrap());
        let cuts = || kv.borrow_mut().parts(&gone.span()).unwrap().len() - 1;
        let keys = || memory.dump(&gone.span()).len();
        assert_eq!((keys(), cuts()), (3, 2));
        // The keys go the first time, and one of the two cuts.
        assert_eq!((pass(), keys(), cuts()), (0, 0, 1));
        assert_eq!((pass(), cuts()), (0, 0));
        // No cut is left: the note goes.
        assert_eq!(pass(), 1);
        assert_eq!(pass(), 0);
    }
}
