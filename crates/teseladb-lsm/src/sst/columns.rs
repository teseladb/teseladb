//! The column blocks of a data file (010 FR-033): for each data block whose entries are all
//! documents of one version, the copy of their top-level fields as columns
//! ([`teseladb_keys::columns`]). They follow the last data block, one after the other in the
//! order of their data blocks, and the column directory says how long each is and the highest
//! mark of its versions:
//!
//! ```text
//! directory := blocks(varint) · (len(varint) · [max_ts(12)])* · [pieces(u8)]   len 0: no column block
//!            | 0 · blocks(varint) · entry* · pieces(u8)                         a file with runs
//! entry     := 0                                 no column block
//!            | 1 · max_ts(12) · docs(varint)     its columns go on in the run of the block before
//!            | len(varint) · max_ts(12) · docs(varint)   a column block of `len` bytes starts here
//! ```
//!
//! `pieces` holds the bits of the pieces of 025 FR-058 ([`Pieces::bits`]) that some column
//! block of the file uses, and is there only when one does: a file whose blocks use none is
//! written as before the pieces. A reader from before them does not read a file with it, which
//! is why no writer uses a piece until every node of the cluster reads it (FR-056).
//!
//! A file with runs ([`teseladb_keys::columns::Run`]) keeps one column block for the data blocks
//! of each run, where the first of them would have its own, and its directory starts with a zero
//! no file without runs starts with (a file has a data block). Each data block still has its
//! entry, with the highest mark of its own versions and its documents, which say where its
//! documents are among the run's: a scan decides data block by data block what it takes. A framed
//! block is never one byte long, so a length of 1 is free to say that a block follows.

use teseladb_keys::columns::{ColumnsBuilder, Pieces};
use teseladb_keys::{Hlc, VERSION_LEN, space};

use super::meta::Handle;
use super::{Bad, get_varint, put_varint};
use crate::columns::typed::RowsBuilder;
use crate::config::KnownRows;
use crate::entry::{self, Kind};
use crate::{DOCUMENT_VALUE, HISTORY_VALUE};

/// The column block of one ended data block.
#[derive(Debug)]
pub(crate) struct Ended {
    pub(crate) payload: Vec<u8>,
    /// The highest mark of the block's versions.
    pub(crate) max_ts: Hlc,
    /// The documents of the block.
    pub(crate) docs: usize,
}

/// What a file's directory says of the columns of one data block that has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Written {
    /// A column block of `len` framed bytes starts here: the block's own, or the run of it and
    /// the blocks that follow it.
    Starts { len: u64, max_ts: Hlc, docs: usize },
    /// Its columns go on in the run of the block before it.
    Follows { max_ts: Hlc, docs: usize },
}

/// The column block of one data block while it is written.
#[derive(Debug, Default)]
struct Open {
    builder: ColumnsBuilder,
    /// The rows of the block, when they are of a table of SQL instead of documents.
    rows: Option<RowsBuilder>,
    /// The logical key of its last version.
    last: Option<Vec<u8>>,
    max_ts: Option<Hlc>,
}

impl Open {
    fn with_pieces(pieces: Pieces) -> Open {
        Open { builder: ColumnsBuilder::with_pieces(pieces), ..Open::default() }
    }

    /// Counts the version of a key.
    fn keep(&mut self, logical: &[u8], ts: Hlc) {
        self.last = Some(logical.to_vec());
        self.max_ts = Some(self.max_ts.map_or(ts, |m| m.max(ts)));
    }
}

/// Builds the column blocks of a file as its versions go in.
#[derive(Debug, Default)]
pub(crate) struct ColumnWriter {
    pieces: Pieces,
    /// Who knows the columns of the rows of SQL.
    kinds: Option<KnownRows>,
    open: Open,
    /// Each ended data block's column block, if it has one.
    blocks: Vec<Option<Ended>>,
    /// The pieces the ended blocks use.
    used: Pieces,
}

impl ColumnWriter {
    /// A writer whose blocks may use `pieces` (025 FR-058), and have the rows of SQL that `kinds` knows when they are
    /// one of them.
    pub(crate) fn with_pieces(pieces: Pieces, kinds: Option<&KnownRows>) -> ColumnWriter {
        let kinds = kinds.filter(|_| pieces.rows).cloned();
        ColumnWriter { pieces, kinds, open: Open::with_pieces(pieces), ..ColumnWriter::default() }
    }

    /// Counts a row of SQL of the open block; whether it is one the block takes.
    fn add_row(&mut self, logical: &[u8], value: &[u8]) -> bool {
        let Some(kinds) = &self.kinds else { return false };
        if self.open.last.is_none() {
            self.open.rows = teseladb_keys::rel::split(logical).and_then(|(table, part, _)| {
                Some(RowsBuilder::new(table, part, kinds.0.kinds(table, part)?))
            });
        }
        self.open.rows.as_mut().is_some_and(|rows| rows.add(logical, value))
    }

    /// Counts a version of the open block.
    pub(crate) fn add(&mut self, ikey: &[u8], kind: Kind, value: &[u8]) {
        let o = &self.open;
        if o.builder.is_spoiled() {
            return;
        }
        let (logical, ts) = entry::split(ikey);
        let again = o.last.as_deref() == Some(logical);
        let fresh = kind == Kind::Put && !again && space::in_documents(logical);
        let is_row = kind == Kind::Put && !again && value.first() == Some(&DOCUMENT_VALUE);
        if is_row && !fresh && self.add_row(logical, &value[1..]) {
            self.open.keep(logical, ts);
            return;
        }
        let o = &mut self.open;
        match value.first() {
            // A version that only serves the history (014) is no document: no scan's reader
            // gives it, so the block's columns leave it out.
            Some(&HISTORY_VALUE) if fresh => {}
            Some(&DOCUMENT_VALUE) if fresh => match teseladb_keys::stored::raw(&value[1..]) {
                Ok(doc) => o.builder.add(doc),
                Err(_) => {
                    o.builder.spoil();
                    return;
                }
            },
            _ => {
                o.builder.spoil();
                return;
            }
        }
        // The block had rows of a table before its documents.
        if o.rows.is_some() {
            o.builder.spoil();
            return;
        }
        o.keep(logical, ts);
    }

    /// The open block cannot have columns: a version whose value is elsewhere.
    pub(crate) fn spoil(&mut self) {
        self.open.builder.spoil();
    }

    /// Ends the open block.
    pub(crate) fn end_block(&mut self) {
        let open = std::mem::replace(&mut self.open, Open::with_pieces(self.pieces));
        if let Some(rows) = open.rows.filter(|_| !open.builder.is_spoiled()) {
            self.used.rows = true;
            let ended = rows.finish().zip(open.max_ts);
            let docs = rows.rows();
            self.blocks.push(ended.map(|(payload, max_ts)| Ended { payload, max_ts, docs }));
            return;
        }
        let docs = open.builder.docs();
        let block =
            open.builder.finish_with_pieces().zip(open.max_ts).map(|((payload, used), max_ts)| {
                self.used = self.used.union(used);
                Ended { payload, max_ts, docs }
            });
        self.blocks.push(block);
    }

    /// The block just ended ends with a key whose versions go on in the open one: neither has
    /// columns.
    pub(crate) fn continues(&mut self) {
        if let Some(b) = self.blocks.last_mut() {
            *b = None;
        }
        self.open.builder.spoil();
    }

    /// Each ended block's column block, by data block, and the pieces they use.
    pub(crate) fn finish(self) -> (Vec<Option<Ended>>, Pieces) {
        (self.blocks, self.used)
    }

    /// Whether the file joins its column blocks into runs.
    pub(crate) fn runs(&self) -> bool {
        self.pieces.runs
    }
}

/// Where the columns of a data block are and the highest mark of its versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColumnEntry {
    /// Its column block, or that of the run it is in.
    pub(crate) handle: Handle,
    pub(crate) max_ts: Hlc,
    /// The data block the column block starts at: this one, or the first of its run.
    pub(crate) first: u32,
    /// Where the block's documents start among the column block's.
    pub(crate) row: u32,
    /// The documents of the data block; 0 in a file without runs, whose directory does not keep
    /// them: its column block says them.
    pub(crate) docs: u32,
}

/// The directory's payload for the columns `written` of each data block, in a file whose column
/// blocks use `pieces`: with runs when the runs are one of them.
pub(crate) fn encode_directory(written: &[Option<Written>], pieces: Pieces) -> Vec<u8> {
    let mut out = Vec::new();
    if pieces.runs {
        put_varint(&mut out, 0);
    }
    put_varint(&mut out, written.len() as u64);
    for b in written {
        let (len, max_ts, docs) = match b {
            None => {
                put_varint(&mut out, 0);
                continue;
            }
            Some(Written::Starts { len, max_ts, docs }) => (*len, max_ts, docs),
            Some(Written::Follows { max_ts, docs }) => (FOLLOWS, max_ts, docs),
        };
        put_varint(&mut out, len);
        out.extend_from_slice(&max_ts.to_be_bytes());
        if pieces.runs {
            put_varint(&mut out, *docs as u64);
        }
    }
    if !pieces.is_none() {
        out.push(pieces.bits());
    }
    out
}

/// The length that, in the directory of a file with runs, says a block's columns go on in the
/// run of the block before it.
const FOLLOWS: u64 = 1;

/// The column blocks of a file of `blocks` data blocks whose last one ends at `first`, from the
/// directory's payload, and the pieces they use; they must end by `limit`.
pub(crate) fn decode_directory(
    b: &[u8],
    blocks: usize,
    (first, limit): (u64, u64),
) -> Result<(Box<[Option<ColumnEntry>]>, Pieces), Bad> {
    let mut at = 0;
    let count = get_varint(b, &mut at)?;
    // No file without runs has a directory of no blocks: the zero says the file has runs.
    let runs = count == 0;
    let count = if runs { get_varint(b, &mut at)? } else { count };
    if count != blocks as u64 {
        return Err(Bad);
    }
    let mut offset = first;
    let mut out: Vec<Option<ColumnEntry>> = Vec::with_capacity(blocks);
    for i in 0..u32::try_from(blocks).map_err(|_| Bad)? {
        let len = get_varint(b, &mut at)?;
        if len == 0 {
            out.push(None);
            continue;
        }
        let ts = b.get(at..at + VERSION_LEN).ok_or(Bad)?;
        at += VERSION_LEN;
        let max_ts = Hlc::from_be_bytes(ts.try_into().map_err(|_| Bad)?);
        let docs = match runs {
            true => u32::try_from(get_varint(b, &mut at)?).ok().filter(|d| *d > 0).ok_or(Bad)?,
            false => 0,
        };
        if runs && len == FOLLOWS {
            // The block before it has columns, its own or its run's: the run goes on.
            let before = out.last().copied().flatten().ok_or(Bad)?;
            let row = before.row.checked_add(before.docs).ok_or(Bad)?;
            out.push(Some(ColumnEntry { max_ts, row, docs, ..before }));
            continue;
        }
        let handle = Handle { offset, len };
        offset = offset.checked_add(len).ok_or(Bad)?;
        out.push(Some(ColumnEntry { handle, max_ts, first: i, row: 0, docs }));
    }
    let pieces = match &b[at..] {
        [] => Pieces::NONE,
        [bits] => Pieces::from_bits(*bits).filter(|p| !p.is_none()).ok_or(Bad)?,
        _ => return Err(Bad),
    };
    // The runs are a piece of the file with them, and of no other.
    if pieces.runs != runs || offset > limit || out.iter().all(Option::is_none) {
        return Err(Bad);
    }
    Ok((out.into(), pieces))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_bson::{Document, RawValue};
    use teseladb_keys::KeyBuilder;
    use teseladb_keys::columns::ColumnsView;

    use super::*;

    fn ikey(id: i32, ts: u64) -> Vec<u8> {
        let key = KeyBuilder::document(1, 7, RawValue::Int32(id));
        entry::internal_key(key.as_bytes(), Hlc { physical: ts, logical: 0 })
    }

    fn doc(n: i32) -> Vec<u8> {
        [&[DOCUMENT_VALUE][..], &Document::new().with("n", n).to_bytes().unwrap()].concat()
    }

    #[test]
    fn only_blocks_of_documents_of_one_version_get_columns() {
        let mut w = ColumnWriter::default();
        w.add(&ikey(1, 9), Kind::Put, &doc(1));
        w.add(&ikey(2, 4), Kind::Put, &doc(2));
        w.end_block();
        // A second version of a key.
        w.add(&ikey(3, 9), Kind::Put, &doc(3));
        w.add(&ikey(3, 5), Kind::Put, &doc(4));
        w.end_block();
        // A deletion, an intent and bytes that are no document.
        for (kind, value) in [
            (Kind::Delete, Vec::new()),
            (Kind::Intent, doc(5)),
            (Kind::Put, vec![DOCUMENT_VALUE, 1, 2]),
        ] {
            w.add(&ikey(4, 9), kind, &value);
            w.end_block();
        }
        w.spoil();
        w.end_block();
        // A key outside the documents.
        let system = entry::internal_key(b"\x02system", Hlc { physical: 1, logical: 0 });
        w.add(&system, Kind::Put, &doc(6));
        w.end_block();
        w.add(&ikey(7, 3), Kind::Put, &doc(7));
        w.end_block();
        // The next block starts with a version of block 6's last key.
        w.continues();
        w.add(&ikey(7, 2), Kind::Put, &doc(8));
        w.end_block();
        // A history value is no document of the block; a block of nothing else has no columns.
        w.add(&ikey(9, 4), Kind::Put, &doc(9));
        w.add(&ikey(10, 4), Kind::Put, &[HISTORY_VALUE, 1]);
        w.end_block();
        w.add(&ikey(11, 4), Kind::Put, &[HISTORY_VALUE, 1]);
        w.end_block();
        let (mut blocks, used) = w.finish();
        assert_eq!(used, Pieces::NONE);
        assert_eq!(blocks.len(), 11);
        let history = blocks.remove(9).expect("a document and a history value");
        assert_eq!(ColumnsView::parse(&history.payload).unwrap().docs(), 1);
        assert_eq!(history.docs, 1, "the documents of the block, without its history value");
        assert!(blocks.remove(9).is_none());
        let first = blocks[0].as_ref().unwrap();
        assert_eq!(first.max_ts, Hlc { physical: 9, logical: 0 });
        assert_eq!(first.docs, 2);
        assert_eq!(ColumnsView::parse(&first.payload).unwrap().docs(), 2);
        assert!(blocks[1..].iter().all(Option::is_none), "{blocks:?}");
    }

    #[test]
    fn a_directory_round_trips_and_damaged_ones_do_not_read() {
        let ts = Hlc { physical: 5, logical: 1 };
        let starts = |len| Some(Written::Starts { len, max_ts: ts, docs: 7 });
        let dir = encode_directory(&[starts(100), None, starts(50)], Pieces::NONE);
        let (read, pieces) = decode_directory(&dir, 3, (4096, 4246)).unwrap();
        assert_eq!(pieces, Pieces::NONE);
        let handle = Handle { offset: 4096, len: 100 };
        // A file without runs does not keep the documents of its blocks.
        assert_eq!(read[0], Some(ColumnEntry { handle, max_ts: ts, first: 0, row: 0, docs: 0 }));
        assert_eq!(read[1], None);
        assert_eq!(read[2].unwrap().handle, Handle { offset: 4196, len: 50 });
        assert_eq!(read[2].unwrap().first, 2);
        assert!(decode_directory(&dir, 2, (4096, 4246)).is_err(), "another number of blocks");
        assert!(decode_directory(&dir, 3, (4096, 4245)).is_err(), "past the data");
        assert!(decode_directory(&dir[..dir.len() - 1], 3, (4096, 4246)).is_err());
        assert!(decode_directory(&[dir.clone(), vec![0]].concat(), 3, (4096, 4246)).is_err());
        let empty = encode_directory(&[None, None], Pieces::NONE);
        assert!(decode_directory(&empty, 2, (0, 0)).is_err(), "no column block");
        // The pieces go last, only when a block uses one, and must be pieces.
        let with = encode_directory(&[starts(100)], Pieces::ALL);
        assert_eq!(with.len(), encode_directory(&[starts(100)], Pieces::NONE).len() + 1);
        assert_eq!(decode_directory(&with, 1, (0, 100)).unwrap().1, Pieces::ALL);
        let mut zero = with.clone();
        *zero.last_mut().unwrap() = 0;
        assert!(decode_directory(&zero, 1, (0, 100)).is_err(), "a byte of no piece");
        *zero.last_mut().unwrap() = 0x01;
        assert!(decode_directory(&zero, 1, (0, 100)).is_err(), "a bit of no piece");
        *zero.last_mut().unwrap() = 0x40;
        assert!(decode_directory(&zero, 1, (0, 100)).is_err(), "runs in a file written without");
        // The bounds of the fields (025, `min` and `max` from the blocks) are a piece.
        let bounds = Pieces { bounds: true, ..Pieces::NONE };
        let with = encode_directory(&[starts(100)], bounds);
        assert_eq!(decode_directory(&with, 1, (0, 100)).unwrap().1, bounds);
    }

    /// A file with runs keeps one column block for the data blocks of each run, and its directory
    /// says of each data block where its documents are among those of its column block.
    #[test]
    fn a_directory_with_runs_says_where_the_documents_of_each_block_are() {
        let ts = |p| Hlc { physical: p, logical: 0 };
        let runs = Pieces { runs: true, ..Pieces::NONE };
        let written = [
            Some(Written::Starts { len: 300, max_ts: ts(5), docs: 100 }),
            Some(Written::Follows { max_ts: ts(9), docs: 107 }),
            Some(Written::Follows { max_ts: ts(2), docs: 90 }),
            None,
            Some(Written::Starts { len: 80, max_ts: ts(4), docs: 12 }),
        ];
        let dir = encode_directory(&written, runs);
        let (read, pieces) = decode_directory(&dir, 5, (4096, 4476)).unwrap();
        assert_eq!(pieces, runs);
        let run = Handle { offset: 4096, len: 300 };
        let entry =
            |max_ts, row, docs| Some(ColumnEntry { handle: run, max_ts, first: 0, row, docs });
        assert_eq!(read[0], entry(ts(5), 0, 100));
        assert_eq!(read[1], entry(ts(9), 100, 107));
        assert_eq!(read[2], entry(ts(2), 207, 90));
        assert_eq!(read[3], None);
        let alone = Handle { offset: 4396, len: 80 };
        assert_eq!(
            read[4],
            Some(ColumnEntry { handle: alone, max_ts: ts(4), first: 4, row: 0, docs: 12 })
        );
        assert!(decode_directory(&dir, 5, (4096, 4475)).is_err(), "past the data");
        assert!(decode_directory(&dir[..dir.len() - 1], 5, (4096, 4476)).is_err(), "no pieces");
        let mut plain = dir.clone();
        *plain.last_mut().unwrap() = Pieces { bounds: true, ..Pieces::NONE }.bits();
        assert!(decode_directory(&plain, 5, (4096, 4476)).is_err(), "runs that are no piece");
        // A block cannot follow a block without columns, nor be the file's first.
        for orphan in [
            vec![Some(Written::Follows { max_ts: ts(1), docs: 3 })],
            vec![
                Some(Written::Starts { len: 30, max_ts: ts(1), docs: 3 }),
                None,
                Some(Written::Follows { max_ts: ts(1), docs: 3 }),
            ],
        ] {
            let dir = encode_directory(&orphan, runs);
            assert!(decode_directory(&dir, orphan.len(), (0, 1000)).is_err(), "{orphan:?}");
        }
        // A block of no documents is none.
        let none = [Some(Written::Starts { len: 30, max_ts: ts(1), docs: 0 })];
        assert!(decode_directory(&encode_directory(&none, runs), 1, (0, 1000)).is_err());
    }

    #[test]
    fn the_writer_counts_the_pieces_its_blocks_use() {
        let mut w = ColumnWriter::with_pieces(Pieces::ALL, None);
        w.add(&ikey(1, 9), Kind::Put, &doc(1));
        w.end_block();
        let nested = Document::new().with("o", Document::new().with("a", 1));
        let value = [&[DOCUMENT_VALUE][..], &nested.to_bytes().unwrap()].concat();
        w.add(&ikey(2, 9), Kind::Put, &value);
        w.end_block();
        let (blocks, used) = w.finish();
        assert_eq!(blocks.len(), 2);
        assert_eq!(used, Pieces { nested: true, ..Pieces::NONE });
    }
}
