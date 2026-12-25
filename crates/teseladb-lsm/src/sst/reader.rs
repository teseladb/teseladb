//! An open SST: its properties, index and filter stay in memory (FR-013), and its data blocks are
//! read by offset through the cache.
//!
//! Opening needs two reads: the last page (footer) and the bytes from the filter to the end.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use teseladb_crypto::at_rest::{FileKey, KeyRing};
use teseladb_types::Bytes;

use super::block::{Block, BlockCursor, unframe_with, unpack};
use super::columns::{ColumnEntry, decode_directory};
use super::elias_fano::EliasFano;
use super::filter::Filter;
use super::meta::{FOOTER, Footer, Handle, Props};
use super::pgm::{self, Pgm};
use super::zone::ZoneMap;
use super::{ALIGN, Bad, align_down, align_up, get_varint, separator};
use crate::columns::typed::{RowsView, is_rows};
use crate::entry;

/// An open SST.
#[derive(Debug)]
pub struct Table {
    /// File number.
    pub number: u64,
    /// Bytes of the file.
    pub size: u64,
    /// Properties.
    pub props: Props,
    /// The last internal key of each data block, or in a file of version 2 a short key at or
    /// above it and below the next block's first key ([`separator`]).
    last_keys: Vec<Box<[u8]>>,
    /// Whether its index may hold short keys (version 2).
    short_keys: bool,
    /// Where each data block starts and ends, in turn, as Elias-Fano (FR-040): the blocks follow
    /// one another, so the sequence never decreases.
    bounds: EliasFano,
    /// The model that narrows the search of a block when the keys grow regularly (FR-041).
    pgm: Option<Pgm>,
    filter: Filter,
    /// The filter's and the index's payloads, which the filter points into; the cache pins them.
    pub(crate) meta: Bytes,
    /// The data key of an encrypted file (013 FR-015).
    key: Option<Arc<FileKey>>,
    /// The dictionary of its blocks with code 3 (004 FR-022).
    dict: Option<Arc<[u8]>>,
    /// What its data blocks took, for a file this LSM just wrote.
    pub(crate) written: BlockStats,
    /// Its history file (FR-031): the versions older than the value or the deletion that is the
    /// newest version here of their key. A read at or above `props.max_ts` does not open it.
    pub(crate) history: Option<Arc<Table>>,
    /// The value files its references point to, by slot (FR-034).
    pub(crate) values: Vec<Arc<Table>>,
    /// Its zone map (FR-039), when it has one.
    pub(crate) zones: Option<ZoneMap>,
    /// Its column blocks by data block (010 FR-033), when it has any.
    pub(crate) columns: Option<Box<[Option<ColumnEntry>]>>,
    /// The pieces of 025 FR-058 its column blocks use.
    pub(crate) column_pieces: teseladb_keys::columns::Pieces,
    /// The bytes of its data blocks with those of its value files ([`Table::bytes_with_values`]), added up the
    /// first time they are asked for: a file never changes.
    bytes_with_values: OnceLock<u64>,
}

/// The slots of the cache and of the reads that stand for column blocks: data block `i`'s column
/// block is slot `COLUMN_SLOT + i`.
pub(crate) const COLUMN_SLOT: usize = 1 << 31;

/// Data blocks written: how many with each compression code, and their bytes before and after
/// compression (the latter framed, without the padding to the page).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BlockStats {
    pub(crate) codes: [u64; 5],
    pub(crate) raw: u64,
    pub(crate) stored: u64,
}

/// Dictionaries by version.
pub(crate) type Dictionaries = BTreeMap<u64, Arc<[u8]>>;

impl Table {
    /// The footer, from the last page of a file.
    pub(crate) fn footer(last_page: &[u8]) -> Result<Footer, Bad> {
        let at = last_page.len().checked_sub(FOOTER).ok_or(Bad)?;
        Footer::decode(&last_page[at..])
    }

    /// Opens a file of `size` bytes from `meta`, its bytes from `meta_start` (the filter's
    /// offset) to the end; an encrypted file opens with its data key from `ring`, and a file whose
    /// blocks use a dictionary with that dictionary from `dicts` (one it does not have makes the
    /// file unreadable).
    pub(crate) fn from_meta(
        number: u64,
        size: u64,
        meta_start: u64,
        meta: &Bytes,
        (ring, dicts): (Option<&KeyRing>, &Dictionaries),
    ) -> Result<Table, Bad> {
        let footer = Table::footer(meta)?;
        let key = match (footer.wrapped, ring) {
            (None, _) => None,
            (Some(w), Some(r)) => Some(Arc::new(r.open_file_key(&w).map_err(|_| Bad)?)),
            (Some(_), None) => return Err(Bad),
        };
        Table::with_key(number, size, meta_start, meta, key, &|v| dicts.get(&v).cloned())
    }

    /// [`Table::from_meta`] with the file's data key already open, and its dictionary from
    /// `dict_of`.
    pub(crate) fn with_key(
        number: u64,
        size: u64,
        meta_start: u64,
        meta: &Bytes,
        key: Option<Arc<FileKey>>,
        dict_of: &dyn Fn(u64) -> Option<Arc<[u8]>>,
    ) -> Result<Table, Bad> {
        if meta_start + meta.len() as u64 != size {
            return Err(Bad);
        }
        let footer = Table::footer(meta)?;
        let stored = |offset: u64, end: u64| {
            Some(meta.slice((offset - meta_start) as usize..(end - meta_start) as usize))
        };
        Table::with_blocks(number, (size, meta_start), footer, key, dict_of, &stored)
    }

    /// [`Table::with_key`] of a file just written, from the writes of its meta blocks and its
    /// footer page (`pieces`, in order, each at its offset), read where they are.
    pub(crate) fn from_written(
        number: u64,
        size: u64,
        meta_start: u64,
        pieces: &[(u64, Bytes)],
        key: Option<Arc<FileKey>>,
        dict_of: &dyn Fn(u64) -> Option<Arc<[u8]>>,
    ) -> Result<Table, Bad> {
        let (_, last) = pieces.last().ok_or(Bad)?;
        let footer = Table::footer(last)?;
        let stored = |offset: u64, end: u64| {
            let (at, piece) =
                pieces.iter().find(|(at, b)| *at <= offset && end <= at + b.len() as u64)?;
            Some(piece.slice((offset - at) as usize..(end - at) as usize))
        };
        Table::with_blocks(number, (size, meta_start), footer, key, dict_of, &stored)
    }

    /// The table of a file of `size` bytes whose meta blocks start at `meta_start`, with `footer`,
    /// whose stored bytes `[offset, end)` within its meta blocks `stored` gives.
    fn with_blocks(
        number: u64,
        (size, meta_start): (u64, u64),
        footer: Footer,
        key: Option<Arc<FileKey>>,
        dict_of: &dyn Fn(u64) -> Option<Arc<[u8]>>,
        stored: &dyn Fn(u64, u64) -> Option<Bytes>,
    ) -> Result<Table, Bad> {
        if !size.is_multiple_of(ALIGN as u64) || size < meta_start + ALIGN as u64 {
            return Err(Bad);
        }
        if footer.wrapped.is_some() != key.is_some() {
            return Err(Bad);
        }
        let footer_page = size - ALIGN as u64;
        let block = |h: Handle| -> Result<Bytes, Bad> {
            if h.offset < meta_start || !h.offset.is_multiple_of(ALIGN as u64) {
                return Err(Bad);
            }
            let end = h.offset.checked_add(h.len).ok_or(Bad)?;
            if end > footer_page {
                return Err(Bad);
            }
            let stored = stored(h.offset, end).ok_or(Bad)?;
            unframe_with(&stored, key.as_deref().map(|k| (k, h.offset)), None)
        };
        if footer.filter.offset != meta_start {
            return Err(Bad);
        }
        let (filter_payload, index_payload) = (block(footer.filter)?, block(footer.index)?);
        let pinned = Bytes::from_vec([&filter_payload[..], &index_payload[..]].concat());
        let filter = Filter::parse(&pinned.slice(..filter_payload.len()))?;
        let props = Props::decode(&block(footer.props)?)?;
        let dict = match props.dictionary {
            0 => None,
            v => Some(dict_of(v).ok_or(Bad)?),
        };
        let mut cursor = BlockCursor::first(Block::parse(index_payload)?)?;
        let mut last_keys: Vec<Box<[u8]>> = Vec::new();
        let mut bounds: Vec<u64> = Vec::new();
        let mut next_free = 0;
        while cursor.valid() {
            let v = cursor.value_slice();
            let mut at = 0;
            let h = Handle { offset: get_varint(v, &mut at)?, len: get_varint(v, &mut at)? };
            let ordered = last_keys.last().is_none_or(|k| entry::compare(k, cursor.key()).is_lt());
            let end = h.offset.checked_add(h.len).ok_or(Bad)?;
            if at != v.len()
                || !ordered
                || cursor.key().len() < teseladb_keys::VERSION_LEN
                || h.offset < next_free
                || end > meta_start
            {
                return Err(Bad);
            }
            next_free = end;
            last_keys.push(cursor.key().into());
            bounds.extend([h.offset, end]);
            cursor.advance()?;
        }
        let zones = match props.zones {
            None => None,
            Some((offset, len)) => {
                Some(ZoneMap::decode(&block(Handle { offset, len })?, last_keys.len())?)
            }
        };
        let (columns, column_pieces) = match props.columns {
            None => (None, teseladb_keys::columns::Pieces::NONE),
            Some((offset, len)) => {
                let first = bounds.last().copied().ok_or(Bad)?;
                let dir = block(Handle { offset, len })?;
                let (columns, pieces) =
                    decode_directory(&dir, last_keys.len(), (first, meta_start))?;
                (Some(columns), pieces)
            }
        };
        Ok(Table {
            short_keys: footer.short_keys,
            zones,
            columns,
            column_pieces,
            number,
            size,
            props,
            pgm: Pgm::build(last_keys.iter().map(|k| entry::logical(k))),
            bounds: EliasFano::new(&bounds),
            last_keys,
            filter,
            meta: pinned,
            key,
            dict,
            written: BlockStats::default(),
            bytes_with_values: OnceLock::new(),
            history: None,
            values: Vec::new(),
        })
    }

    /// Bytes of the file and of its history file.
    pub(crate) fn bytes(&self) -> u64 {
        self.size + self.history.as_ref().map_or(0, |h| h.size)
    }

    /// Bytes of its data blocks with their padding: what a value file holds of values (FR-034).
    pub(crate) fn data_bytes(&self) -> u64 {
        match self.blocks() {
            0 => 0,
            n => align_up(self.bounds.get(2 * n - 1)),
        }
    }

    /// The value file of `slot` (FR-034).
    pub(crate) fn value_file(&self, slot: u32) -> Result<&Arc<Table>, Bad> {
        self.values.get(slot as usize).ok_or(Bad)
    }

    /// Each data block's last internal key and its length.
    pub(crate) fn index_entries(&self) -> impl Iterator<Item = (&[u8], u64)> {
        self.last_keys.iter().enumerate().map(|(i, k)| (&k[..], self.handle(i).len))
    }

    /// [`Table::index_entries`] with the bytes the file keeps in value files (FR-034) shared
    /// among its blocks by their length: the references do not say which block holds which.
    pub(crate) fn index_entries_with_values(&self) -> impl Iterator<Item = (&[u8], u64)> {
        let values: u64 = self.props.values.iter().sum();
        let blocks: u64 = self.index_entries().map(|(_, len)| len).sum();
        self.index_entries().map(move |(k, len)| {
            let share = u128::from(values) * u128::from(len) / u128::from(blocks.max(1));
            (k, len + share as u64)
        })
    }

    /// About the bytes, before they are compressed, of the data blocks whose last logical key is in `[start, end)`, with
    /// their part of those the file keeps in value files. A block is cut when it has `block_bytes`. It goes from one end to
    /// the other, and not over the blocks of the whole file.
    pub(crate) fn bytes_within(&self, start: &[u8], end: &[u8], block_bytes: u64) -> u64 {
        let place = |at: &[u8]| self.last_keys.partition_point(|k| entry::logical(k) < at);
        let (first, last) = (place(start), place(end));
        // One can be larger, with a value that did not fit, and the last one is only what was left.
        let size = |i: usize| {
            let stored = self.handle(i).len;
            if i + 1 == self.last_keys.len() { stored } else { stored.max(block_bytes) }
        };
        let blocks: u64 = (first..last).map(size).sum();
        let values: u64 = self.props.values.iter().sum();
        let share = (last.saturating_sub(first)) as u64;
        blocks + values * share / self.last_keys.len().max(1) as u64
    }

    /// The bytes of every data block of the file with those it keeps in value files: the sum of
    /// [`Table::index_entries_with_values`], added up once and kept. A range asks the bound of its size every
    /// second, of every file that overlaps it, and each asking added up the blocks of the whole file again: with
    /// sixty ranges over a file of ten million documents, 12 ms of the core's thread every second, 1.1 % of its
    /// CPU, which a statement in hand waited for (025 campaign, profiled pass `o9-all`: one run in ten of a
    /// statement of 60 ms took 12 ms more, a second apart).
    pub(crate) fn bytes_with_values(&self) -> u64 {
        *self.bytes_with_values.get_or_init(|| {
            blocks_added_up(self.blocks());
            self.index_entries_with_values().map(|(_, len)| len).sum()
        })
    }

    /// Number of data blocks.
    pub fn blocks(&self) -> usize {
        self.last_keys.len()
    }

    /// Whether the filter lets the logical key through.
    pub(crate) fn may_contain(&self, hashes: (u32, u32)) -> bool {
        self.filter.may_contain(hashes)
    }

    /// The first block that may hold internal keys at or after `ikey`.
    pub(crate) fn find_block(&self, ikey: &[u8]) -> Option<usize> {
        let before = |last: &[u8], key: &[u8]| entry::compare(last, key).is_lt();
        let i = pgm::find(self.pgm.as_ref(), &self.last_keys, (ikey, entry::logical(ikey)), before);
        (i < self.last_keys.len()).then_some(i)
    }

    /// The index key of data block `i`: its last internal key, or a short key at or above it and
    /// below the next block's first key when [`Table::exact_last`] says it may not be.
    pub(crate) fn last_key(&self, i: usize) -> &[u8] {
        &self.last_keys[i]
    }

    /// Whether [`Table::last_key`] of block `i` is the block's last internal key: always in a file
    /// of version 1, and in one of version 2 unless it has the version of a short key.
    pub(crate) fn exact_last(&self, i: usize) -> bool {
        !self.short_keys || !separator::may_be_short(&self.last_keys[i])
    }

    /// The logical keys data block `i` may hold, both included: from the logical key of the
    /// last version of the block before it (the file's lowest key for the first) to that of its
    /// own last version.
    pub(crate) fn block_span(&self, i: usize) -> (&[u8], &[u8]) {
        let from = match i {
            0 => self.props.lo.as_slice(),
            _ => entry::logical(&self.last_keys[i - 1]),
        };
        (from, entry::logical(&self.last_keys[i]))
    }

    /// The data blocks that may hold a version of a logical key in `[start, end)`: from the
    /// first whose last version is at or after `start` to the last that begins before `end`.
    ///
    /// The blocks begin in the order of their keys, so the one that begins at or after `end` is looked for by
    /// halves. Looked for one by one from the first, a scan that reads a range in parts walked every block
    /// still to read at each part, since each part asks from its start to the end of the range: 12.2 % of the
    /// CPU of a filtered scan of ten million rows in 53 ranges, and the square of a range's blocks as it grows
    /// (025 campaign, profiled pass `g9-all`).
    pub(crate) fn blocks_over(&self, start: &[u8], end: &[u8]) -> std::ops::Range<usize> {
        let Some(first) = self.find_block(&entry::first_version(start)) else { return 0..0 };
        let (mut from, mut to) = (first, self.blocks());
        while from < to {
            let middle = from + (to - from) / 2;
            span_asked();
            if self.block_span(middle).0 < end {
                from = middle + 1;
            } else {
                to = middle;
            }
        }
        first..from
    }

    /// The bytes of the data blocks that may hold a version of a logical key in `[start, end)`
    /// ([`Table::blocks_over`]).
    pub(crate) fn bytes_over(&self, start: &[u8], end: &[u8]) -> u64 {
        self.blocks_over(start, end).map(|i| self.handle(i).len).sum()
    }

    /// Whether the file may hold a version of a logical key in `[lo, hi]`, from its index alone:
    /// `false` is certain.
    pub(crate) fn may_hold(&self, lo: &[u8], hi: &[u8]) -> bool {
        if self.props.hi.as_slice() < lo || hi < self.props.lo.as_slice() {
            return false;
        }
        // The first block whose last version is at or after `lo`: the blocks before it end
        // below `lo`, and its versions and those of the blocks after it are at or above `from`.
        match self.find_block(&entry::first_version(lo)) {
            None => false,
            Some(k) => self.block_span(k).0 <= hi,
        }
    }

    /// Where block `i` is.
    pub(crate) fn handle(&self, i: usize) -> Handle {
        let offset = self.bounds.get(2 * i);
        Handle { offset, len: self.bounds.get(2 * i + 1) - offset }
    }

    #[cfg(test)]
    /// Whether a model narrows its block searches (FR-041).
    pub(crate) fn has_model(&self) -> bool {
        self.pgm.is_some()
    }

    /// Where the columns of data block `i` are, when it has them (010 FR-033): in its own
    /// column block, or in that of the run it is in.
    pub(crate) fn column_entry(&self, i: usize) -> Option<ColumnEntry> {
        *self.columns.as_ref()?.get(i)?
    }

    /// The data blocks from `i` on whose columns are in the column block that holds those of
    /// `i`: the rest of its run, or `i` alone; none when `i` has no columns.
    pub(crate) fn column_run(&self, i: usize) -> std::ops::Range<usize> {
        let Some(e) = self.column_entry(i) else { return i..i };
        let follows = |k: &usize| self.column_entry(*k).is_some_and(|next| next.first == e.first);
        i..(i + 1..self.blocks()).find(|k| !follows(k)).unwrap_or(self.blocks())
    }

    /// The documents of the column block that starts at data block `first`, by the file's
    /// directory; `None` in a file without runs, whose directory does not say them.
    fn column_docs(&self, first: usize) -> Option<usize> {
        let e = self.column_entry(first).filter(|e| e.docs > 0)?;
        let last = self.column_entry(self.column_run(first).end - 1)?;
        Some((last.row + last.docs - e.row) as usize)
    }

    /// Whether the file has a block in slot `slot`: a data block, or a column block from
    /// [`COLUMN_SLOT`] of the data block it starts at (its own, or the first of its run).
    pub(crate) fn has_slot(&self, slot: usize) -> bool {
        match slot.checked_sub(COLUMN_SLOT) {
            None => slot < self.blocks(),
            Some(i) => self.column_entry(i).is_some_and(|e| e.first as usize == i),
        }
    }

    /// Where the block of slot `slot` is: a data block, or a column block from [`COLUMN_SLOT`].
    pub(crate) fn slot_handle(&self, slot: usize) -> Handle {
        match slot.checked_sub(COLUMN_SLOT) {
            None => self.handle(slot),
            Some(i) => self.column_entry(i).expect("a column block the file has").handle,
        }
    }

    /// The aligned pages that hold the block of slot `i` (a data block, or a column block from
    /// [`COLUMN_SLOT`]), as `(offset, len)`: what a read of it takes (FR-043).
    pub(crate) fn pages(&self, i: usize) -> (u64, u64) {
        let h = self.slot_handle(i);
        let start = align_down(h.offset);
        (start, align_up(h.offset + h.len) - start)
    }

    /// The checked payload of data block `i` from bytes read from the start of its first page
    /// ([`Table::pages`]), its packed documents whole (003 FR-024).
    pub(crate) fn payload(&self, i: usize, read: &Bytes) -> Result<Bytes, Bad> {
        let h = self.slot_handle(i);
        let skip = (h.offset - align_down(h.offset)) as usize;
        let end = skip + h.len as usize;
        if read.len() < end {
            return Err(Bad);
        }
        let key = self.key.as_deref().map(|k| (k, h.offset));
        if i >= COLUMN_SLOT {
            let payload = unframe_with(&read.slice(skip..end), key, None)?;
            let docs_held = match is_rows(&payload) {
                true => RowsView::parse(&payload).ok_or(Bad)?.rows(),
                false => {
                    teseladb_keys::columns::ColumnsView::parse(&payload).map_err(|_| Bad)?.docs()
                }
            };
            // A run holds the documents the directory says its data blocks have: a scan takes
            // those of each data block by where the directory says they are.
            if self.column_docs(i - COLUMN_SLOT).is_some_and(|docs| docs != docs_held) {
                return Err(Bad);
            }
            return Ok(payload);
        }
        self.unpacked(unframe_with(&read.slice(skip..end), key, self.dict.as_deref())?)
    }

    /// A data block as the readers of the cache take it, from the block as its file's writer
    /// left it before compressing it, which is also what a read of the file unframes (FR-048):
    /// checked, its packed documents whole (003 FR-024).
    pub(crate) fn unpacked(&self, written: Bytes) -> Result<Bytes, Bad> {
        if self.props.shapes.is_empty() {
            Block::parse(written.clone())?;
            return Ok(written);
        }
        unpack(written, &self.props.shapes)
    }

    /// Data block `i` from bytes read from the start of its first page.
    pub(crate) fn block(&self, i: usize, read: &Bytes) -> Result<Block, Bad> {
        Block::parse(self.payload(i, read)?)
    }
}

#[cfg(test)]
thread_local! {
    /// The blocks this thread's tables were asked where they begin to find the end of a span ([`span_asked`]).
    static SPANS_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// The data blocks this thread's tables added up for their bytes ([`blocks_added_up`]).
    static BLOCKS_ADDED_UP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the data blocks of a file whose bytes were added up.
#[inline]
fn blocks_added_up(_blocks: usize) {
    #[cfg(test)]
    BLOCKS_ADDED_UP.with(|blocks| blocks.set(blocks.get() + _blocks as u64));
}

/// Counts, in the tests, a block asked where it begins while the blocks over a span are looked for.
#[inline]
fn span_asked() {
    #[cfg(test)]
    SPANS_ASKED.with(|blocks| blocks.set(blocks.get() + 1));
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_keys::Hlc;

    use super::*;
    use crate::entry::{Kind, RangeTombstone};
    use crate::sst::meta::{Footer, Handle, Props};
    use crate::sst::writer::TableWriter;

    fn file(n: u32, codec: crate::config::Codec) -> (Vec<u8>, Table) {
        let mut w = TableWriter::new(4096, codec);
        let mut bytes = Vec::new();
        for i in 0..n {
            let key = entry::internal_key(
                format!("k{i:05}").as_bytes(),
                Hlc { physical: u64::from(i), logical: 0 },
            );
            w.add(&key, if i % 2 == 0 { Kind::Put } else { Kind::Delete }, &[i as u8; 100]);
            if let Some((_, c)) = w.take() {
                bytes.extend_from_slice(&c);
            }
        }
        let t = RangeTombstone {
            start: b"a".to_vec(),
            end: b"zz".to_vec(),
            ts: Hlc { physical: 7, logical: 0 },
        };
        let (chunks, table) = w.finish(3, vec![t]).unwrap();
        for (at, c) in chunks {
            assert_eq!(at, bytes.len() as u64, "the writes follow one another");
            bytes.extend_from_slice(&c);
        }
        (bytes, table)
    }

    fn open(bytes: &[u8]) -> Result<Table, Bad> {
        let size = bytes.len() as u64;
        let footer = Table::footer(&bytes[bytes.len() - ALIGN..])?;
        let start = footer.filter.offset;
        Table::from_meta(
            3,
            size,
            start,
            &Bytes::from_vec(bytes[start as usize..].to_vec()),
            (None, &Dictionaries::new()),
        )
    }

    /// A file of `n` versions whose logical keys are the big-endian numbers `i · 1000`, as an
    /// ObjectId or a timestamp grows.
    fn numbered(n: u64) -> Vec<u8> {
        let mut w = TableWriter::new(4096, crate::config::Codec::None);
        let mut bytes = Vec::new();
        for i in 0..n {
            let key =
                entry::internal_key(&(i * 1000).to_be_bytes(), Hlc { physical: i, logical: 0 });
            w.add(&key, Kind::Put, &[i as u8; 100]);
            if let Some((_, c)) = w.take() {
                bytes.extend_from_slice(&c);
            }
        }
        let (chunks, _) = w.finish(3, Vec::new()).unwrap();
        for (_, c) in chunks {
            bytes.extend_from_slice(&c);
        }
        bytes
    }

    /// FR-040, FR-041: the blocks' places come back from their Elias-Fano code, and over keys
    /// that grow regularly the model finds the block a search of the whole index finds.
    #[test]
    fn block_places_and_the_model_answer_as_the_plain_index() {
        let t = open(&numbered(20_000)).unwrap();
        assert!(t.blocks() > 200, "{} blocks", t.blocks());
        assert!(t.has_model(), "increasing keys get a model");
        let mut end = 0;
        for i in 0..t.blocks() {
            let h = t.handle(i);
            // FR-043: each block starts where the one before ends.
            assert!(h.offset == end && h.len > 0);
            end = h.offset + h.len;
        }
        for i in (0..20_010u64).map(|i| i * 1000).chain([1, 999, 7_777_777]) {
            for physical in [0, i / 1000, u64::MAX] {
                let key = entry::internal_key(&i.to_be_bytes(), Hlc { physical, logical: 0 });
                let plain = t.last_keys.partition_point(|k| entry::compare(k, &key).is_lt());
                assert_eq!(t.find_block(&key), (plain < t.blocks()).then_some(plain), "{i}");
            }
        }
        assert!(t.bounds.bytes() < t.blocks() * 16, "{} bytes", t.bounds.bytes());
        // Keys that are text, not numbers, get no model and the same answers.
        let (bytes, _) = file(500, crate::config::Codec::None);
        let t = open(&bytes).unwrap();
        let key = entry::internal_key(b"k00250", Hlc { physical: 0, logical: 0 });
        let plain = t.last_keys.partition_point(|k| entry::compare(k, &key).is_lt());
        assert_eq!(t.find_block(&key), Some(plain));
    }

    /// The blocks over a span, looked for one by one, cost a scan in parts every block still to read at each
    /// part. They are those the walk gave, found asking a few blocks where they begin.
    #[test]
    fn the_blocks_over_a_span_are_found_by_halves() {
        let t = open(&numbered(20_000)).unwrap();
        let blocks = t.blocks();
        assert!(blocks > 200, "{blocks} blocks");
        // The blocks from the first that may hold `start` to the one that begins at or after `end`, one by one.
        let walked = |start: &[u8], end: &[u8]| {
            let Some(first) = t.find_block(&entry::first_version(start)) else { return 0..0 };
            let past = (first..blocks).find(|&k| t.block_span(k).0 >= end);
            first..past.unwrap_or(blocks)
        };
        // As many halvings as find one block among all, and one more.
        let most = u64::from(usize::BITS - blocks.leading_zeros()) + 1;
        let spans: [(u64, u64); 12] = [
            (0, 20_000_000),
            (0, 1),
            (0, 0),
            (5_000, 5_000),
            (7_000, 19_999_000),
            (19_990_000, 30_000_000),
            (25_000_000, 26_000_000),
            (3_000, 4_000),
            (100_500, 10_000_500),
            (9_999_999, 10_000_001),
            (12_345_678, 12_345_679),
            (10_000_000, 3_000),
        ];
        for (start, end) in spans {
            let (start, end) = (start.to_be_bytes(), end.to_be_bytes());
            let before = SPANS_ASKED.with(std::cell::Cell::get);
            let found = t.blocks_over(&start, &end);
            let asked = SPANS_ASKED.with(std::cell::Cell::get) - before;
            assert_eq!(found, walked(&start, &end), "{start:?} to {end:?}");
            assert!(asked <= most, "{asked} blocks asked where they begin, {most} at most");
        }
        // The whole file, by its first key and one past its last.
        assert_eq!(t.blocks_over(&0u64.to_be_bytes(), &u64::MAX.to_be_bytes()), 0..blocks);
    }

    /// The bytes of a file are added up once, however many times they are asked for: a range asks every
    /// second, of each of its files.
    #[test]
    fn the_bytes_of_a_file_are_added_up_once() {
        let t = open(&numbered(20_000)).unwrap();
        let blocks = t.blocks() as u64;
        let whole: u64 = t.index_entries_with_values().map(|(_, len)| len).sum();
        assert!(whole > 0);
        BLOCKS_ADDED_UP.with(|added| added.set(0));
        for _ in 0..60 {
            assert_eq!(t.bytes_with_values(), whole);
        }
        assert_eq!(
            BLOCKS_ADDED_UP.with(std::cell::Cell::get),
            blocks,
            "blocks added up for sixty askings"
        );
    }

    #[test]
    fn reopens_what_it_wrote_and_finds_every_key() {
        for codec in
            [crate::config::Codec::None, crate::config::Codec::Zlib, crate::config::Codec::Zstd]
        {
            let (bytes, written) = file(500, codec);
            let t = open(&bytes).unwrap();
            assert_eq!(t.props, written.props);
            assert_eq!(t.blocks(), written.blocks());
            assert_eq!(t.props.lo, b"a");
            assert_eq!(t.props.hi, b"zz");
            assert_eq!(t.props.min_ts, Hlc { physical: 0, logical: 0 });
            assert!(!t.meta.is_empty());
            for i in (0..500u32).step_by(37) {
                let logical = format!("k{i:05}");
                assert!(t.may_contain(crate::sst::filter::hashes(logical.as_bytes())));
                let key = entry::internal_key(
                    logical.as_bytes(),
                    Hlc { physical: u64::from(i), logical: 0 },
                );
                let b = t.find_block(&key).unwrap();
                let (start, _) = t.pages(b);
                let read = Bytes::from_vec(bytes[start as usize..].to_vec());
                let block = t.block(b, &read).unwrap();
                let c = BlockCursor::seek(block, &key, entry::compare).unwrap();
                assert_eq!(c.key(), &key[..]);
                assert_eq!(c.value_slice(), &[i as u8; 100]);
            }
            assert!(t.find_block(&entry::first_version(b"zzz")).is_none());
        }
    }

    #[test]
    fn a_broken_file_does_not_open() {
        let (bytes, _) = file(50, crate::config::Codec::None);
        assert!(open(&bytes[..bytes.len() - 1]).is_err());
        // Every byte of the meta part matters: a flip anywhere is caught.
        let footer = Table::footer(&bytes[bytes.len() - ALIGN..]).unwrap();
        let checked = [
            footer.filter.offset as usize,
            footer.props.offset as usize + 3,
            footer.index.offset as usize + 1,
            bytes.len() - 1,
        ];
        for at in checked {
            let mut bad = bytes.clone();
            bad[at] ^= 0x10;
            assert!(open(&bad).is_err(), "byte {at}");
        }
        assert!(Table::footer(&[0; 10]).is_err());
        let size = bytes.len() as u64;
        let meta = Bytes::from_vec(bytes[footer.filter.offset as usize..].to_vec());
        assert!(
            Table::from_meta(
                3,
                size + 1,
                footer.filter.offset,
                &meta,
                (None, &Dictionaries::new())
            )
            .is_err()
        );
        assert!(
            Table::from_meta(
                3,
                size,
                footer.filter.offset + 1,
                &meta,
                (None, &Dictionaries::new())
            )
            .is_err()
        );
        let short = Bytes::from_vec(bytes[footer.filter.offset as usize + ALIGN..].to_vec());
        assert!(
            Table::from_meta(
                3,
                size,
                footer.filter.offset + ALIGN as u64,
                &short,
                (None, &Dictionaries::new())
            )
            .is_err()
        );
        let block = Bytes::from_vec(vec![0; 10]);
        let t = open(&bytes).unwrap();
        assert!(t.block(0, &block).is_err());
    }

    /// Meta bytes at `meta_start` with an empty filter, valid properties, an index of `entries`
    /// and a footer built by `footer` from the three handles; every checksum is right.
    fn crafted(
        meta_start: u64,
        entries: &[(Vec<u8>, Vec<u8>)],
        footer: impl Fn(Handle, Handle, Handle) -> Footer,
    ) -> (u64, Bytes) {
        use crate::sst::block::{BlockBuilder, frame};
        use crate::sst::{PAD, pad};
        let mut out = Vec::new();
        let put = |payload: &[u8], out: &mut Vec<u8>| {
            let framed = frame(payload, crate::sst::block::Method::None);
            let h = Handle { offset: meta_start + out.len() as u64, len: framed.len() as u64 };
            out.extend_from_slice(&framed);
            pad(out);
            h
        };
        let f = put(&crate::sst::filter::build(&[]), &mut out);
        let at = Hlc { physical: 1, logical: 0 };
        let props = Props {
            lo: b"a".to_vec(),
            hi: b"z".to_vec(),
            min_ts: at,
            max_ts: at,
            versions: 1,
            tombstones: Vec::new(),
            dictionary: 0,
            values: Vec::new(),
            zones: None,
            shapes: Vec::new(),
            columns: None,
            apart: None,
        };
        let pr = put(&props.encode(), &mut out);
        let mut index = BlockBuilder::new(1);
        for (k, v) in entries {
            index.add(k, Kind::Put, v);
        }
        let ix = put(&index.finish(), &mut out);
        out.resize(out.len() + ALIGN - crate::sst::meta::FOOTER, PAD);
        out.extend_from_slice(&footer(f, pr, ix).encode());
        (meta_start + out.len() as u64, Bytes::from_vec(out))
    }

    /// FR-043: a file written before it, whose data blocks each start a page, reads the same.
    #[test]
    fn a_file_whose_data_blocks_start_pages_reads_back() {
        use crate::sst::block::{BlockBuilder, Method, frame};
        let mut data = Vec::new();
        let mut entries = Vec::new();
        for k in [&b"b"[..], b"m"] {
            let mut b = BlockBuilder::new(16);
            b.add(&ikey(k), Kind::Put, k);
            let framed = frame(&b.finish(), Method::None);
            entries.push((ikey(k), handle(data.len() as u64, framed.len() as u64)));
            data.extend_from_slice(&framed);
            crate::sst::pad(&mut data);
        }
        let start = data.len() as u64;
        let ok =
            |f, p, i| Footer { filter: f, props: p, index: i, wrapped: None, short_keys: false };
        let (size, meta) = crafted(start, &entries, ok);
        let t = Table::from_meta(1, size, start, &meta, (None, &Dictionaries::new())).unwrap();
        for (i, k) in [&b"b"[..], b"m"].into_iter().enumerate() {
            let (offset, len) = t.pages(i);
            assert_eq!((offset, len), (i as u64 * ALIGN as u64, ALIGN as u64));
            let read = Bytes::from_vec(data[offset as usize..(offset + len) as usize].to_vec());
            let c = BlockCursor::first(t.block(i, &read).unwrap()).unwrap();
            assert_eq!(c.value_slice(), k);
        }
    }

    fn handle(offset: u64, len: u64) -> Vec<u8> {
        let mut v = Vec::new();
        crate::sst::put_varint(&mut v, offset);
        crate::sst::put_varint(&mut v, len);
        v
    }

    fn ikey(k: &[u8]) -> Vec<u8> {
        entry::internal_key(k, Hlc { physical: 1, logical: 0 })
    }

    #[test]
    fn impossible_handles_with_right_checksums_are_refused() {
        let start = 2 * ALIGN as u64;
        let ok =
            |f, p, i| Footer { filter: f, props: p, index: i, wrapped: None, short_keys: false };
        let good = vec![(ikey(b"m"), handle(0, 100))];
        let (size, meta) = crafted(start, &good, ok);
        assert!(Table::from_meta(1, size, start, &meta, (None, &Dictionaries::new())).is_ok());
        let footers: [&dyn Fn(Handle, Handle, Handle) -> Footer; 3] = [
            &|f, p: Handle, i| Footer {
                filter: f,
                props: Handle { offset: 0, ..p },
                index: i,
                wrapped: None,
                short_keys: false,
            },
            &|f, p: Handle, i| Footer {
                filter: f,
                props: Handle { offset: p.offset + 1, ..p },
                index: i,
                wrapped: None,
                short_keys: false,
            },
            &|f, p: Handle, i| Footer {
                filter: f,
                props: Handle { len: 1 << 20, ..p },
                index: i,
                wrapped: None,
                short_keys: false,
            },
        ];
        for (n, footer) in footers.iter().enumerate() {
            let (size, meta) = crafted(start, &good, footer);
            assert_eq!(
                Table::from_meta(1, size, start, &meta, (None, &Dictionaries::new())).err(),
                Some(Bad),
                "footer {n}"
            );
        }
        // FR-043: a data block may start anywhere after the one before it.
        let unaligned = vec![(ikey(b"c"), handle(0, 100)), (ikey(b"m"), handle(100, 100))];
        let (size, meta) = crafted(start, &unaligned, ok);
        assert!(Table::from_meta(1, size, start, &meta, (None, &Dictionaries::new())).is_ok());
        let mut trailing = handle(0, 100);
        trailing.push(0);
        let indexes = [
            vec![(ikey(b"m"), trailing)],
            vec![(ikey(b"m"), handle(0, 100)), (ikey(b"c"), handle(4096, 100))],
            vec![(b"short".to_vec(), handle(0, 100))],
            vec![(ikey(b"c"), handle(0, 5000)), (ikey(b"m"), handle(4096, 100))],
            vec![(ikey(b"m"), handle(4096, 5000))],
        ];
        for (n, index) in indexes.iter().enumerate() {
            let (size, meta) = crafted(start, index, ok);
            assert_eq!(
                Table::from_meta(1, size, start, &meta, (None, &Dictionaries::new())).err(),
                Some(Bad),
                "index {n}"
            );
        }
    }
}
