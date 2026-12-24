//! Writing an SST as a stream: versions go in in order, aligned chunks come out as blocks fill,
//! and [`TableWriter::finish`] adds the filter, properties, index and footer.

use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_crypto::at_rest::{FileKey, KeyRing, WRAPPED_KEY_LEN};
use teseladb_keys::Hlc;
use teseladb_keys::columns::{Pieces, Run};
use teseladb_types::Bytes;

use super::block::{BlockBuilder, Method, TRAILER, frame, frame_plain_into, frame_sealed};
use super::columns::{ColumnWriter, Ended, Written, encode_directory};
use super::meta::{FOOTER, Footer, Handle, Props};
use super::reader::{BlockStats, Table};
use super::schema::Packer;
use super::value::ValueRef;
use super::zone::ZoneBuilder;
use super::{ALIGN, PAD, filter, pad, put_varint, separator};
use crate::columns::typed::{RowsRun, is_rows};
use crate::config::{Codec, KnownRows};
use crate::entry::{self, Kind, RangeTombstone};

/// Restart interval of data blocks.
const RESTART_INTERVAL: usize = 16;
/// Varints and kind byte of an entry, at most.
const ENTRY_HEADER: usize = 3 * 10 + 1;

/// The newest dictionary of each collection, by the collection's prefix (004 FR-022).
pub(crate) type CurrentDictionaries = BTreeMap<Vec<u8>, (u64, Arc<[u8]>)>;

/// Work of [`TableWriter::prepare`] that one column block counts for, in filter keys: framing
/// and compressing a column block of a 16 KiB data block takes about what 200 keys of the filter
/// take.
const COLUMN_WORK: usize = 256;

/// What the directory says of each data block's columns, when it has them.
type ColumnSizes = Vec<Option<Written>>;

/// The column blocks of a file as its end writes them (010 FR-033): each data block's own, or
/// one for each run of data blocks that follow one another.
#[derive(Debug)]
struct ColumnsEnd {
    /// The column blocks left to write, by data block.
    left: std::vec::IntoIter<Option<Ended>>,
    /// What was written of each data block gone through.
    sizes: ColumnSizes,
    /// Whether the blocks are joined into runs.
    runs: bool,
    /// The run being joined and the data block it starts at.
    open: Option<(usize, Joining)>,
}

/// The blocks being joined: of documents or of rows of SQL.
#[derive(Debug)]
enum Joining {
    Documents(Run),
    Rows(RowsRun),
}

impl Joining {
    /// A run that starts with a block of `docs` documents or rows.
    fn new(payload: Vec<u8>, docs: usize) -> Joining {
        if is_rows(&payload) {
            return Joining::Rows(RowsRun::new(payload, docs));
        }
        let mut run = Run::new();
        run.push(&payload, docs);
        Joining::Documents(run)
    }

    fn push(&mut self, payload: &[u8], docs: usize) -> bool {
        match self {
            Joining::Documents(run) => !is_rows(payload) && run.push(payload, docs),
            Joining::Rows(run) => is_rows(payload) && run.push(payload),
        }
    }

    fn blocks(&self) -> usize {
        match self {
            Joining::Documents(run) => run.blocks(),
            Joining::Rows(run) => run.blocks(),
        }
    }

    fn finish(self) -> Option<Vec<u8>> {
        match self {
            Joining::Documents(run) => run.finish(),
            Joining::Rows(run) => Some(run.finish()),
        }
    }
}

/// The end of a file worked out ahead of [`TableWriter::finish`] (FR-030).
#[derive(Debug)]
enum Ending {
    /// The column blocks left to write, and those written.
    Columns(ColumnsEnd),
    /// The filter in the making, with the column blocks written (none when no block has one).
    Filter(Option<ColumnSizes>, super::ribbon::Builder),
    /// Both done; each is taken once by [`TableWriter::finish`].
    Ready(Option<ColumnSizes>, Option<Vec<u8>>),
}

/// Which of a file and its history file each version of an output goes to (FR-031): the newest
/// version of a key goes to the file, and the older ones to the history file when that newest
/// one is a value or a deletion. Under an intent or a `Retract` they stay in the file: a read
/// that passes one of those needs what is below it. A value that only serves the history is no
/// version of its key here: the other versions are split as if it were not there, and it goes
/// to the history file unless it may stand over a version of its mark in an older source
/// (FR-047). Only the scans by time read it, and they read the history file.
#[derive(Debug, Default)]
pub(crate) struct Split {
    /// The logical key of the last version taken.
    key: Vec<u8>,
    /// Whether the older versions of that key go to the history file.
    apart: bool,
    /// Whether a version was taken.
    any: bool,
}

impl Split {
    /// Whether the version of internal key `ikey` and kind `kind`, taken in the order of the
    /// output, goes to the history file. A value that only serves the history is not asked
    /// about: its output decides where it goes (FR-047).
    pub(crate) fn sets_apart(&mut self, ikey: &[u8], kind: Kind) -> bool {
        let logical = entry::logical(ikey);
        if self.any && self.key == logical {
            return self.apart;
        }
        self.key.clear();
        self.key.extend_from_slice(logical);
        self.apart = match kind {
            Kind::Put | Kind::Delete => true,
            Kind::Intent | Kind::Retract => false,
        };
        self.any = true;
        false
    }
}

/// Writes one file.
#[derive(Debug)]
pub(crate) struct TableWriter {
    block_bytes: usize,
    codec: Codec,
    /// The dictionaries its blocks may use ([`Codec::ZstdDict`]); none for a flush or an export.
    dicts: Option<Arc<CurrentDictionaries>>,
    /// The dictionary of the file: that of the first block whose collection has one. Blocks of
    /// another collection use zstd alone.
    file_dict: Option<(u64, Arc<[u8]>)>,
    /// The first logical key of the open data block.
    block_first: Option<Vec<u8>>,
    /// What its data blocks took.
    stats: BlockStats,
    data: BlockBuilder,
    index: BlockBuilder,
    /// The last key and the handle of the block just written, whose index entry waits for the
    /// first key of the next block (or the end of the file) to get its short key.
    unindexed: Option<(Vec<u8>, Vec<u8>)>,
    /// Whether an index entry has a short key in place of its block's last key (version 2).
    short_keys: bool,
    out: Vec<u8>,
    taken: u64,
    hashes: Vec<(u32, u32)>,
    last_logical: Option<Vec<u8>>,
    first_logical: Option<Vec<u8>>,
    /// The lowest and the highest key of the values that only serve the history sent to the
    /// history file alone ([`TableWriter::span`]): bounds of the file apart from the keys it
    /// holds, since a version of one of those keys may come to the file after them.
    spanned: Option<(Vec<u8>, Vec<u8>)>,
    min_ts: Option<Hlc>,
    max_ts: Option<Hlc>,
    /// The highest mark of the deletions [`TableWriter::cover`] took in.
    apart: Option<Hlc>,
    versions: u64,
    /// The file's data key and its wrapped form, when the files are encrypted.
    key: Option<(Arc<FileKey>, [u8; WRAPPED_KEY_LEN])>,
    /// The value files its references point to, by slot: their numbers and the bytes the
    /// references keep alive (FR-034).
    slots: Vec<(u64, u64)>,
    /// The zone map of its data blocks (FR-039); none for a history file, whose values may be
    /// deltas, and for a value file.
    zones: Option<ZoneBuilder>,
    /// The logical key of the last version of the block just written.
    block_last: Vec<u8>,
    /// The shapes of its packed documents (003 FR-024); none for a history file, whose values
    /// may be deltas, and for a value file.
    packer: Option<Packer>,
    /// The column blocks of its data blocks (010 FR-033); none where there are no zones.
    columns: Option<ColumnWriter>,
    /// The pieces of 025 FR-058 its column blocks use, known once they are all ended.
    used_pieces: Pieces,
    /// What [`TableWriter::prepare`] did of the end of the file.
    ending: Option<Ending>,
    /// The data blocks written since [`TableWriter::take_written`], each with its number in the
    /// file and as it was before compression, when the file keeps them for the block cache
    /// (FR-048, [`TableWriter::keeping_blocks`]).
    written: Option<Vec<(u32, Bytes)>>,
    /// The data blocks written so far.
    blocks: u32,
}

impl TableWriter {
    /// A writer with data blocks of about `block_bytes`.
    pub(crate) fn new(block_bytes: usize, codec: Codec) -> TableWriter {
        TableWriter {
            block_bytes,
            codec,
            dicts: None,
            file_dict: None,
            block_first: None,
            stats: BlockStats::default(),
            data: BlockBuilder::new(RESTART_INTERVAL),
            index: BlockBuilder::new(1),
            unindexed: None,
            short_keys: false,
            out: Vec::new(),
            taken: 0,
            hashes: Vec::new(),
            last_logical: None,
            first_logical: None,
            spanned: None,
            min_ts: None,
            max_ts: None,
            apart: None,
            versions: 0,
            key: None,
            slots: Vec::new(),
            zones: Some(ZoneBuilder::default()),
            block_last: Vec::new(),
            packer: Some(Packer::default()),
            columns: Some(ColumnWriter::default()),
            used_pieces: Pieces::NONE,
            ending: None,
            written: None,
            blocks: 0,
        }
    }

    /// The writer keeping each data block it writes, as it was before compression, for whoever
    /// writes the file to leave it in the block cache (FR-048).
    pub(crate) fn keeping_blocks(self) -> TableWriter {
        TableWriter { written: Some(Vec::new()), ..self }
    }

    /// The data blocks written since the last call, each with its number in the file; none
    /// unless the writer keeps them ([`TableWriter::keeping_blocks`]).
    pub(crate) fn take_written(&mut self) -> Vec<(u32, Bytes)> {
        self.written.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Ends the open data block, as the end of the file would, and gives the blocks written
    /// since the last take: the last ones of the file, before [`TableWriter::finish`] takes the
    /// writer.
    pub(crate) fn last_written(&mut self) -> Vec<(u32, Bytes)> {
        if self.written.is_some() && self.ending.is_none() && !self.data.is_empty() {
            self.flush_block();
        }
        self.take_written()
    }

    /// How many data blocks it wrote: the block written last is the one before.
    pub(crate) fn blocks_written(&self) -> u32 {
        self.blocks
    }

    /// Takes the block written last out of those it keeps for the block cache (FR-052): a
    /// value set apart for the history, which no read of today asks for.
    pub(crate) fn forget_last_written(&mut self) {
        let last = self.blocks.checked_sub(1);
        if let Some(kept) = &mut self.written
            && kept.last().map(|(block, _)| *block) == last
        {
            kept.pop();
        }
    }

    /// The writer whose column blocks and zone map may use `pieces` (025 FR-058): with
    /// [`Pieces::NONE`] it writes them as before the pieces.
    pub(crate) fn with_column_pieces(
        self,
        pieces: Pieces,
        kinds: Option<&KnownRows>,
    ) -> TableWriter {
        if pieces.is_none() {
            return self;
        }
        let columns = self.columns.as_ref().map(|_| ColumnWriter::with_pieces(pieces, kinds));
        let zones = self.zones.as_ref().map(|_| ZoneBuilder::with_nested(pieces.nested));
        TableWriter { columns, zones, ..self }
    }

    /// The writer storing every document whole, as files were written before 003 FR-024.
    pub(crate) fn unpacked(self) -> TableWriter {
        TableWriter { packer: None, ..self }
    }

    /// The writer sealing its blocks with a new data key of `ring` (013 FR-015); without a ring,
    /// in clear.
    pub(crate) fn sealed(self, ring: Option<&KeyRing>) -> TableWriter {
        // The ring reseeds itself from the system when its randomness runs out (D-090).
        let key = ring.map(|r| {
            let (k, w) = r
                .new_file_key()
                .expect("a key ring seeded by the system makes every data key it is asked for");
            (Arc::new(k), w)
        });
        TableWriter { key, ..self }
    }

    /// The writer of a history file: an old version goes as a delta against the next newer
    /// version of its key when that takes fewer bytes (FR-035).
    pub(crate) fn for_history(self) -> TableWriter {
        let data = self.data.with_deltas();
        TableWriter { data, zones: None, packer: None, columns: None, ..self }
    }

    /// The writer compressing its blocks with the dictionaries of `dicts` too.
    pub(crate) fn with_dicts(self, dicts: Arc<CurrentDictionaries>) -> TableWriter {
        TableWriter { dicts: Some(dicts), ..self }
    }

    /// `payload` framed for offset `offset` with `method`, sealed when the file is encrypted.
    fn framed(&self, payload: &[u8], method: Method<'_>, offset: u64) -> Vec<u8> {
        match &self.key {
            None => frame(payload, method),
            // A file has far fewer than 2³² blocks (each takes at least 4 KiB), the most one data
            // key seals.
            Some((k, _)) => frame_sealed(payload, method, k, offset)
                .expect("a data key seals fewer than 2³² blocks of one file"),
        }
    }

    /// The dictionary of a data block that starts at logical key `first`: its collection's, when
    /// that is the file's (the first one taken becomes the file's).
    fn block_dict(&mut self, first: &[u8]) -> Option<Arc<[u8]>> {
        let prefix = teseladb_keys::space::collection_of(first)?;
        let (version, content) = self.dicts.as_ref()?.get(prefix)?.clone();
        match &self.file_dict {
            None => {
                self.file_dict = Some((version, content.clone()));
                Some(content)
            }
            Some((v, c)) => (*v == version).then(|| c.clone()),
        }
    }

    /// Bytes of the file so far, the open block included.
    pub(crate) fn size(&self) -> u64 {
        self.taken + self.out.len() as u64 + self.data.framed_size() as u64
    }

    fn flush_block(&mut self) -> Handle {
        let last = self.data.last_key().to_vec();
        if let Some(z) = &mut self.zones {
            z.end_block();
        }
        if let Some(c) = &mut self.columns {
            c.end_block();
        }
        self.block_last.clear();
        self.block_last.extend_from_slice(entry::logical(&last));
        let payload = self.data.finish();
        let offset = self.taken + self.out.len() as u64;
        let first = self.block_first.take().unwrap_or_default();
        let dict = match self.codec {
            Codec::ZstdDict => self.block_dict(&first),
            Codec::None | Codec::Zlib | Codec::Zstd | Codec::Lz4 => None,
        };
        let method = match (self.codec, &dict) {
            (Codec::None, _) => Method::None,
            (Codec::Zlib, _) => Method::Zlib,
            (Codec::Lz4, _) => Method::Lz4,
            (Codec::ZstdDict, Some(d)) => Method::Dict(d),
            (Codec::Zstd | Codec::ZstdDict, _) => Method::Zstd,
        };
        let framed = self.framed(&payload, method, offset);
        self.stats.codes[usize::from(framed[framed.len() - TRAILER])] += 1;
        self.stats.raw += payload.len() as u64;
        self.stats.stored += framed.len() as u64;
        let block = self.blocks;
        self.blocks += 1;
        if let Some(kept) = &mut self.written {
            // The block itself, not a copy: nothing below reads it again. A buffer that grew
            // well past its block is cut to it, since the cache counts the block's bytes.
            let mut payload = payload;
            if payload.capacity() > payload.len() + payload.len() / 4 {
                payload.shrink_to_fit();
            }
            kept.push((block, Bytes::from_vec(payload)));
        }
        let mut handle = Vec::new();
        put_varint(&mut handle, offset);
        put_varint(&mut handle, framed.len() as u64);
        let written = Handle { offset, len: framed.len() as u64 };
        // The next block starts right after it (FR-043).
        self.out.extend_from_slice(&framed);
        debug_assert!(self.unindexed.is_none(), "every block is indexed before the next ends");
        self.unindexed = Some((last, handle));
        written
    }

    /// Adds the index entry of the block written last, now that the first key of the next one,
    /// `next`, is known (`None`: it was the file's last): its last key, or a short key for a long
    /// one ([`separator`]).
    fn index_last_block(&mut self, next: Option<&[u8]>) {
        let Some((last, handle)) = self.unindexed.take() else { return };
        let short = match next {
            Some(n) => separator::between(&last, n),
            None => separator::after(&last),
        };
        self.short_keys |= short.is_some();
        self.index.add(short.as_deref().unwrap_or(&last), Kind::Put, &handle);
    }

    /// Adds a version; internal keys come in order. A document with a shape of the file goes
    /// packed (003 FR-024).
    pub(crate) fn add(&mut self, ikey: &[u8], kind: Kind, value: &[u8]) {
        let packed = match (&mut self.packer, kind) {
            (Some(p), Kind::Put) => p.pack(entry::logical(ikey), value),
            _ => None,
        };
        self.open_block(ikey, packed.as_ref().map_or(value.len(), Vec::len));
        if let Some(z) = &mut self.zones {
            z.add(ikey, kind, Some(value));
        }
        if let Some(c) = &mut self.columns {
            c.add(ikey, kind, value);
        }
        match &packed {
            Some(p) => self.data.add_packed(ikey, kind, p),
            None => self.data.add(ikey, kind, value),
        }
        self.note(ikey);
    }

    /// Adds an old version to a history file, whose next newer version `newer` (internal key and
    /// value) is a `Put` with its value in line: it goes as a delta against it when that is
    /// smaller (FR-035).
    pub(crate) fn add_old(&mut self, ikey: &[u8], kind: Kind, value: &[u8], newer: (&[u8], &[u8])) {
        self.open_block(ikey, value.len());
        if let Some(z) = &mut self.zones {
            z.add(ikey, kind, Some(value));
        }
        if let Some(c) = &mut self.columns {
            c.spoil();
        }
        self.data.add_old(ikey, kind, value, newer);
        self.note(ikey);
    }

    /// Adds a version whose value is in value file `file` at `r` (FR-034); the reference's slot
    /// is the file's place among those this file refers to.
    pub(crate) fn add_ref(&mut self, ikey: &[u8], kind: Kind, file: u64, r: &ValueRef) {
        let slot = match self.slots.iter().position(|(n, _)| *n == file) {
            Some(s) => s,
            None => {
                self.slots.push((file, 0));
                self.slots.len() - 1
            }
        };
        self.slots[slot].1 += r.bytes();
        let encoded = ValueRef { slot: slot as u32, ..*r }.encode();
        self.open_block(ikey, encoded.len());
        if let Some(z) = &mut self.zones {
            z.add(ikey, kind, None);
        }
        if let Some(c) = &mut self.columns {
            c.spoil();
        }
        self.data.add_ref(ikey, kind, &encoded);
        self.note(ikey);
    }

    /// Adds a version to a value file in a block of its own, and returns the reference to it
    /// (slot 0, which the file of its key sets) (FR-034).
    pub(crate) fn add_alone(&mut self, ikey: &[u8], value: &[u8]) -> ValueRef {
        self.zones = None;
        self.columns = None;
        if !self.data.is_empty() {
            self.flush_block();
        }
        self.index_last_block(Some(ikey));
        self.block_first = Some(entry::logical(ikey).to_vec());
        self.data.add(ikey, Kind::Put, value);
        self.note(ikey);
        let h = self.flush_block();
        ValueRef { slot: 0, offset: h.offset, len: h.len, crc: teseladb_hash::crc32c(value) }
    }

    /// The numbers of the value files its references point to, by slot (FR-034).
    pub(crate) fn value_numbers(&self) -> Vec<u64> {
        self.slots.iter().map(|(n, _)| *n).collect()
    }

    /// Ends the open data block when an entry of `value_len` bytes and key `ikey` does not fit,
    /// and notes the first key of a new one.
    fn open_block(&mut self, ikey: &[u8], value_len: usize) {
        // A version of a long key whose value fits a block stays in the block of the version
        // before it, sharing the key with it ([`BlockBuilder`]): a block may then pass its size
        // by those versions, which keeps the key once.
        let joins = !self.data.is_empty()
            && value_len + ENTRY_HEADER <= self.block_bytes
            && entry::logical(ikey).len() > separator::LONG_KEY
            && entry::logical(self.data.last_key()) == entry::logical(ikey);
        if !self.data.is_empty()
            && !joins
            && self.data.framed_size() + ikey.len() + value_len + ENTRY_HEADER > self.block_bytes
        {
            self.flush_block();
        }
        if self.data.is_empty() {
            self.index_last_block(Some(ikey));
            let first = entry::logical(ikey);
            if !self.block_last.is_empty() && self.block_last == first {
                // The versions of the previous block's last key go on in this one.
                if let Some(z) = &mut self.zones {
                    z.continues();
                }
                if let Some(c) = &mut self.columns {
                    c.continues();
                }
            }
            self.block_first = Some(first.to_vec());
        }
    }

    /// Takes in the bounds and marks of the file the version `ikey` that goes to its history file
    /// alone (FR-031): the key of a deletion set apart whole. Its key stays out of the filter.
    pub(crate) fn cover(&mut self, ikey: &[u8]) {
        let (logical, ts) = entry::split(ikey);
        if self.first_logical.is_none() {
            self.first_logical = Some(logical.to_vec());
        }
        if self.last_logical.as_deref().is_none_or(|l| l < logical) {
            self.last_logical = Some(logical.to_vec());
        }
        self.min_ts = Some(self.min_ts.map_or(ts, |m| m.min(ts)));
        self.max_ts = Some(self.max_ts.map_or(ts, |m| m.max(ts)));
        self.apart = Some(self.apart.map_or(ts, |m| m.max(ts)));
    }

    /// Takes in the bounds and marks of the file the version `ikey` that goes to its history file
    /// alone, a value that only serves the history (FR-047): an output whose only versions are
    /// such values still has its file. Its key stays out of the filter, and it is no deletion
    /// set apart: no read opens the history file for it.
    pub(crate) fn span(&mut self, ikey: &[u8]) {
        let (logical, ts) = entry::split(ikey);
        // Apart from the last key the file holds: the versions of this key that are no such
        // value come to the file after it, and their key goes into its filter then.
        match &mut self.spanned {
            Some((_, hi)) if hi.as_slice() < logical => *hi = logical.to_vec(),
            Some(_) => {}
            None => self.spanned = Some((logical.to_vec(), logical.to_vec())),
        }
        self.min_ts = Some(self.min_ts.map_or(ts, |m| m.min(ts)));
        self.max_ts = Some(self.max_ts.map_or(ts, |m| m.max(ts)));
    }

    /// Counts a version just added: its key in the filter and the bounds.
    fn note(&mut self, ikey: &[u8]) {
        let (logical, ts) = entry::split(ikey);
        if self.last_logical.as_deref() != Some(logical) {
            self.hashes.push(filter::hashes(logical));
            self.last_logical = Some(logical.to_vec());
        }
        if self.first_logical.is_none() {
            self.first_logical = Some(logical.to_vec());
        }
        self.min_ts = Some(self.min_ts.map_or(ts, |m| m.min(ts)));
        self.max_ts = Some(self.max_ts.map_or(ts, |m| m.max(ts)));
        self.versions += 1;
    }

    /// The bytes ready to write and their offset, if any: the whole aligned pages; the start of
    /// a page that a block only began waits for the rest.
    pub(crate) fn take(&mut self) -> Option<(u64, Vec<u8>)> {
        let whole = self.out.len() - self.out.len() % ALIGN;
        if whole == 0 {
            return None;
        }
        let at = self.taken;
        let rest = self.out.split_off(whole);
        let chunk = std::mem::replace(&mut self.out, rest);
        self.taken += chunk.len() as u64;
        Some((at, chunk))
    }

    /// Bytes [`TableWriter::take`] would give.
    pub(crate) fn pending(&self) -> usize {
        self.out.len() - self.out.len() % ALIGN
    }

    /// Writes the column blocks after the last data block, one after the other (010 FR-033):
    /// each framed with the file's compression, zstd alone for a file with a dictionary. The
    /// framed length and highest mark of each, by data block; `None` when no block has one.
    /// What [`TableWriter::prepare`] left undone is done now.
    fn write_columns(&mut self) -> Option<ColumnSizes> {
        while !self.prepare(usize::MAX) {}
        match &mut self.ending {
            Some(Ending::Ready(columns, _)) => columns.take(),
            _ => unreachable!("a prepared end is ready"),
        }
    }

    /// The payload of the file's filter, built by [`TableWriter::prepare`].
    fn take_filter(&mut self) -> Vec<u8> {
        while !self.prepare(usize::MAX) {}
        match &mut self.ending {
            Some(Ending::Ready(_, filter)) => filter.take().expect("the filter is taken once"),
            _ => unreachable!("a prepared end is ready"),
        }
    }

    /// Does part of the end of the file ahead of [`TableWriter::finish`], so that whoever writes
    /// it serves other work in between (FR-030): it ends the open data block, then writes up to
    /// `work / COLUMN_WORK` column blocks or puts up to `work` keys in the filter. Whether that
    /// work is all done; [`TableWriter::finish`] then only writes the meta blocks. No version is
    /// added once it is called.
    pub(crate) fn prepare(&mut self, work: usize) -> bool {
        let ending = match self.ending.take() {
            None => {
                if !self.data.is_empty() {
                    self.flush_block();
                }
                let blocks = self.columns.take().map(|c| {
                    let runs = c.runs();
                    let (blocks, used) = c.finish();
                    self.used_pieces = used;
                    (blocks, runs)
                });
                match blocks.filter(|(b, _)| b.iter().any(Option::is_some)) {
                    Some((b, runs)) => {
                        let sizes = Vec::with_capacity(b.len());
                        Ending::Columns(ColumnsEnd { left: b.into_iter(), sizes, runs, open: None })
                    }
                    None => Ending::Filter(
                        None,
                        super::ribbon::Builder::new(std::mem::take(&mut self.hashes)),
                    ),
                }
            }
            Some(Ending::Columns(mut end)) => {
                self.write_some_columns(&mut end, work);
                if end.left.len() == 0 && end.open.is_none() {
                    Ending::Filter(
                        Some(end.sizes),
                        super::ribbon::Builder::new(std::mem::take(&mut self.hashes)),
                    )
                } else {
                    Ending::Columns(end)
                }
            }
            Some(Ending::Filter(columns, mut b)) => match b.step(work) {
                Some(filter) => Ending::Ready(columns, Some(filter)),
                None => Ending::Filter(columns, b),
            },
            Some(ready @ Ending::Ready(..)) => ready,
        };
        let ready = matches!(ending, Ending::Ready(..));
        self.ending = Some(ending);
        ready
    }

    /// A step of the column blocks of the file's end: `work / COLUMN_WORK` of them, or, in a file
    /// with runs, the blocks up to the end of one run, which is written whole.
    fn write_some_columns(&mut self, end: &mut ColumnsEnd, work: usize) {
        let method = match self.codec {
            Codec::None => Method::None,
            Codec::Zlib => Method::Zlib,
            Codec::Lz4 => Method::Lz4,
            Codec::Zstd | Codec::ZstdDict => Method::Zstd,
        };
        if !end.runs {
            for b in end.left.by_ref().take((work / COLUMN_WORK).max(1)) {
                end.sizes.push(b.map(|Ended { payload, max_ts, docs }| {
                    let len = self.write_column_block(&payload, method);
                    Written::Starts { len, max_ts, docs }
                }));
            }
            return;
        }
        // Joining a block into its run copies its columns; framing the run is the work of all
        // its blocks at once, so the step ends there.
        loop {
            let Some(next) = end.left.next() else {
                self.end_run(end, method);
                return;
            };
            let Some(Ended { payload, max_ts, docs }) = next else {
                // A data block without columns ends the run before it.
                let ended = self.end_run(end, method);
                end.sizes.push(None);
                if ended {
                    return;
                }
                continue;
            };
            let joins = end.open.as_mut().is_some_and(|(_, run)| run.push(&payload, docs));
            if joins {
                end.sizes.push(Some(Written::Follows { max_ts, docs }));
                continue;
            }
            let ended = self.end_run(end, method);
            end.open = Some((end.sizes.len(), Joining::new(payload, docs)));
            // Its length is known when its run ends.
            end.sizes.push(Some(Written::Starts { len: 0, max_ts, docs }));
            if ended {
                return;
            }
        }
    }

    /// Writes the run a file's end is joining, if any, and its length in the entry of the data
    /// block it starts at; whether there was one.
    fn end_run(&mut self, end: &mut ColumnsEnd, method: Method<'_>) -> bool {
        let Some((first, run)) = end.open.take() else { return false };
        let joined = run.blocks() > 1;
        let Some(payload) = run.finish() else { return false };
        let written = self.write_column_block(&payload, method);
        if let Some(Some(Written::Starts { len, .. })) = end.sizes.get_mut(first) {
            *len = written;
        }
        self.used_pieces.runs |= joined;
        true
    }

    /// Frames column block `payload` with `method` after what the file holds; its framed length.
    fn write_column_block(&mut self, payload: &[u8], method: Method<'_>) -> u64 {
        let offset = self.taken + self.out.len() as u64;
        let framed = self.framed(payload, method, offset);
        self.out.extend_from_slice(&framed);
        framed.len() as u64
    }

    /// Writes `payload` as a meta block in a chunk of its own, padded to the page, at the end of
    /// what was taken (the meta blocks come after every data block was taken).
    fn meta_block(&mut self, payload: &[u8], chunks: &mut Vec<(u64, Bytes)>) -> Handle {
        debug_assert!(self.out.is_empty(), "the data blocks were taken");
        let offset = self.taken;
        let mut framed = match &self.key {
            None => {
                // Framed straight into a buffer of whole pages: no copy past the chunk itself.
                let pages = (payload.len() + TRAILER).next_multiple_of(ALIGN);
                let mut v = Vec::with_capacity(pages);
                frame_plain_into(&mut v, payload);
                v
            }
            Some(_) => self.framed(payload, Method::None, offset),
        };
        let handle = Handle { offset, len: framed.len() as u64 };
        pad(&mut framed);
        self.taken += framed.len() as u64;
        chunks.push((offset, Bytes::from_vec(framed)));
        handle
    }

    /// Ends the file with `tombstones`: the writes that remain, each a whole number of pages at
    /// its offset, and the file ready to read with number `number`. `None` when there is nothing
    /// to write.
    ///
    /// Each meta block is a write of its own and the file reads them where they are: what the end
    /// of a file takes at once is its largest block, not the sum of its meta blocks, nor a copy
    /// of them (an index of keys of MiB takes tens of MiB, and a shard's memory is its own pool).
    pub(crate) fn finish(
        mut self,
        number: u64,
        mut tombstones: Vec<RangeTombstone>,
    ) -> Option<(Vec<(u64, Bytes)>, Table)> {
        // A file may hold no version: only range deletions, or only the bounds of keys whose
        // deletions went whole to its history file (FR-031).
        if self.versions == 0 && tombstones.is_empty() && self.max_ts.is_none() {
            return None;
        }
        if !self.data.is_empty() {
            self.flush_block();
        }
        self.index_last_block(None);
        let column_sizes = self.write_columns();
        pad(&mut self.out);
        // The filter was built in steps by `prepare` (FR-030), which took the hashes.
        let filter_payload = self.take_filter();
        let mut chunks = Vec::new();
        if let Some((at, chunk)) = self.take() {
            chunks.push((at, Bytes::from_vec(chunk)));
        }
        let meta_start = self.taken;
        let meta_first = chunks.len();
        let filter = self.meta_block(&filter_payload, &mut chunks);
        let zones = self.zones.take().and_then(ZoneBuilder::finish).map(|z| {
            let h = self.meta_block(&z, &mut chunks);
            (h.offset, h.len)
        });
        let columns = column_sizes.map(|sizes| {
            let h = self.meta_block(&encode_directory(&sizes, self.used_pieces), &mut chunks);
            (h.offset, h.len)
        });
        tombstones.sort_by(|a, b| (&a.start, &a.end, a.ts).cmp(&(&b.start, &b.end, b.ts)));
        let mut lo = self.first_logical.take();
        let mut hi = self.last_logical.take();
        if let Some((first, last)) = self.spanned.take() {
            if lo.as_ref().is_none_or(|l| *l > first) {
                lo = Some(first);
            }
            if hi.as_ref().is_none_or(|h| *h < last) {
                hi = Some(last);
            }
        }
        let (mut min_ts, mut max_ts) = (self.min_ts, self.max_ts);
        for t in &tombstones {
            lo = Some(lo.map_or(t.start.clone(), |l| l.min(t.start.clone())));
            hi = Some(hi.map_or(t.end.clone(), |h| h.max(t.end.clone())));
            min_ts = Some(min_ts.map_or(t.ts, |m| m.min(t.ts)));
            max_ts = Some(max_ts.map_or(t.ts, |m| m.max(t.ts)));
        }
        let props = Props {
            lo: lo.expect("a version or a tombstone"),
            hi: hi.expect("a version or a tombstone"),
            min_ts: min_ts.expect("a version or a tombstone"),
            max_ts: max_ts.expect("a version or a tombstone"),
            versions: self.versions,
            tombstones,
            dictionary: self.file_dict.as_ref().map_or(0, |(v, _)| *v),
            values: self.slots.iter().map(|(_, b)| *b).collect(),
            zones,
            shapes: self.packer.take().map(Packer::finish).unwrap_or_default(),
            columns,
            apart: self.apart,
        };
        let props_handle = self.meta_block(&props.encode(), &mut chunks);
        drop(props);
        let index_payload = self.index.finish();
        let index = self.meta_block(&index_payload, &mut chunks);
        drop(index_payload);
        let wrapped = self.key.as_ref().map(|(_, w)| *w);
        let footer =
            Footer { filter, props: props_handle, index, wrapped, short_keys: self.short_keys };
        let mut last = Vec::with_capacity(ALIGN);
        last.resize(ALIGN - FOOTER, PAD);
        last.extend_from_slice(&footer.encode());
        chunks.push((self.taken, Bytes::from_vec(last)));
        self.taken += ALIGN as u64;
        let size = self.taken;
        let key = self.key.as_ref().map(|(k, _)| k.clone());
        let dict = self.file_dict.as_ref().map(|(_, c)| c.clone());
        let mut table =
            Table::from_written(number, size, meta_start, &chunks[meta_first..], key, &|_| {
                dict.clone()
            })
            .expect("a file just written reads back");
        table.written = self.stats;
        Some((chunks, table))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::super::block::BlockCursor;
    use super::*;

    /// The end of a file of long keys (five of 2 MiB, as the entries of five indexes on one long
    /// string) writes each meta block apart: no write holds more than the largest block, the
    /// writes follow one another, and the file reads back from them. Its index holds a short key
    /// for each block (version 2), so its meta blocks take the properties' two keys and little
    /// more.
    #[test]
    fn the_meta_blocks_of_a_file_of_long_keys_are_written_apart() {
        let mut w = TableWriter::new(4096, Codec::None);
        let mut file = Vec::new();
        for i in 0..5u8 {
            let mut key = vec![i];
            key.extend(std::iter::repeat_n(b'x', 2 << 20));
            let ik = entry::internal_key(&key, Hlc { physical: 1, logical: 0 });
            w.add(&ik, Kind::Put, b"v");
            if let Some((_, c)) = w.take() {
                file.extend_from_slice(&c);
            }
        }
        let data_end = w.size();
        let (chunks, table) = w.finish(9, Vec::new()).unwrap();
        let index = (5 * (2 << 20) + 5 * (TRAILER + 64)).next_multiple_of(ALIGN);
        let meta: usize =
            chunks.iter().filter(|(at, _)| *at >= data_end).map(|(_, c)| c.len()).sum();
        for (at, c) in &chunks {
            assert_eq!(*at, file.len() as u64);
            assert!(c.len() <= index, "a write of {} bytes", c.len());
            file.extend_from_slice(c);
        }
        // The properties hold the lowest and highest keys; the index, a key of a few bytes for
        // each block.
        assert!(meta > 2 * (2 << 20) && meta < 2 * (2 << 20) + 8 * ALIGN, "{meta}");
        assert_eq!(table.size, file.len() as u64);
        assert_eq!(table.blocks(), 5);
        for i in 0..5 {
            assert!(table.last_key(i).len() <= 2 + teseladb_keys::VERSION_LEN, "block {i}");
            assert!(!table.exact_last(i));
        }
        let footer = Table::footer(&file).unwrap();
        assert!(footer.short_keys);
        let start = footer.filter.offset;
        let meta_bytes = Bytes::from_vec(file[start as usize..].to_vec());
        let read = Table::with_key(9, table.size, start, &meta_bytes, None, &|_| None).unwrap();
        assert_eq!(read.blocks(), 5);
        assert_eq!(read.props.versions, 5);
        // Every key is found in its block by the short keys.
        for i in 0..5u8 {
            let mut key = vec![i];
            key.extend(std::iter::repeat_n(b'x', 2 << 20));
            let ik = entry::internal_key(&key, Hlc { physical: 1, logical: 0 });
            assert_eq!(read.find_block(&ik), Some(usize::from(i)));
        }
    }

    /// The versions of a long key (an intent, its `Retract` and its commit, on an index entry of
    /// 1 MiB) share one block and take the key once; they read back in order.
    #[test]
    fn the_versions_of_a_long_key_take_it_once() {
        let mut w = TableWriter::new(4096, Codec::None);
        let mut file = Vec::new();
        let mut keys = Vec::new();
        for i in 0..2u8 {
            let mut key = vec![i];
            key.extend(std::iter::repeat_n(b'x', 1 << 20));
            for (v, kind) in [(3, Kind::Put), (2, Kind::Retract), (1, Kind::Intent)] {
                let ik = entry::internal_key(&key, Hlc { physical: v, logical: 0 });
                w.add(&ik, kind, b"v");
                keys.push(ik);
                if let Some((_, c)) = w.take() {
                    file.extend_from_slice(&c);
                }
            }
        }
        let (chunks, table) = w.finish(9, Vec::new()).unwrap();
        chunks.iter().for_each(|(_, c)| file.extend_from_slice(c));
        // Two blocks of one key each, the properties' two keys: about four times the key.
        assert_eq!(table.blocks(), 2);
        assert!(file.len() < 4 * (1 << 20) + 16 * ALIGN, "{} bytes", file.len());
        let mut read = Vec::new();
        for i in 0..table.blocks() {
            let (offset, len) = table.pages(i);
            let bytes = Bytes::from_vec(file[offset as usize..(offset + len) as usize].to_vec());
            let mut c = BlockCursor::first(table.block(i, &bytes).unwrap()).unwrap();
            while c.valid() {
                read.push(c.key().to_vec());
                c.advance().unwrap();
            }
        }
        assert_eq!(read, keys);
    }

    /// A file of short keys keeps each block's last key in its index and is written as version 1.
    #[test]
    fn a_file_of_short_keys_keeps_its_last_keys_and_version_1() {
        let mut w = TableWriter::new(4096, Codec::None);
        let mut file = Vec::new();
        for i in 0..2000u32 {
            let ik =
                entry::internal_key(format!("k{i:06}").as_bytes(), Hlc { physical: 1, logical: 0 });
            w.add(&ik, Kind::Put, &[7; 40]);
            if let Some((_, c)) = w.take() {
                file.extend_from_slice(&c);
            }
        }
        let (chunks, table) = w.finish(9, Vec::new()).unwrap();
        chunks.iter().for_each(|(_, c)| file.extend_from_slice(c));
        assert!(table.blocks() > 10);
        assert!((0..table.blocks()).all(|i| table.exact_last(i)));
        assert!(!Table::footer(&file).unwrap().short_keys);
    }

    /// FR-031: the versions under a value or a deletion go to the history file; those under an
    /// intent or a `Retract` stay with it.
    #[test]
    fn the_versions_under_a_value_or_a_deletion_go_to_the_history_file() {
        let ts = |n| Hlc { physical: n, logical: 0 };
        let mut split = Split::default();
        let mut goes =
            |key: &[u8], at: u64, kind| split.sets_apart(&entry::internal_key(key, ts(at)), kind);
        // A value, then its older versions of every kind.
        assert!(!goes(b"a", 9, Kind::Put));
        assert!(goes(b"a", 7, Kind::Put));
        assert!(goes(b"a", 5, Kind::Retract));
        assert!(goes(b"a", 3, Kind::Delete));
        // A deletion leads its key as a value does.
        assert!(!goes(b"b", 9, Kind::Delete));
        assert!(goes(b"b", 2, Kind::Put));
        // Under an intent, and under a `Retract`, every version stays.
        assert!(!goes(b"c", 9, Kind::Intent));
        assert!(!goes(b"c", 4, Kind::Put));
        assert!(!goes(b"d", 9, Kind::Retract));
        assert!(!goes(b"d", 9, Kind::Intent));
        assert!(!goes(b"d", 4, Kind::Put));
        // A key that is the start of another is another key.
        assert!(!goes(b"da", 1, Kind::Put));
        assert!(goes(b"da", 0, Kind::Put));
    }

    /// FR-030: a file whose end is prepared in small steps, columns and filter, is the file
    /// finished at once, byte for byte; each step writes few column blocks.
    #[test]
    fn a_file_prepared_in_steps_is_the_file_finished_at_once() {
        use teseladb_bson::Document;
        let doc = |i: u32| {
            let d = Document::new().with("_id", i64::from(i)).with("n", format!("v{}", i % 7));
            [&[crate::DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
        };
        let write = |codec: Codec, work: Option<usize>| {
            let mut w = TableWriter::new(4096, codec);
            let mut file = Vec::new();
            for i in 0..5000u32 {
                let ik = entry::internal_key(&data_key(7, i), Hlc { physical: 5, logical: i });
                w.add(&ik, Kind::Put, &doc(i));
                if let Some((at, c)) = w.take() {
                    assert_eq!(at, file.len() as u64);
                    file.extend_from_slice(&c);
                }
            }
            let mut steps = 0;
            if let Some(work) = work {
                let mut out = w.out.len();
                while !w.prepare(work) {
                    steps += 1;
                    let wrote = w.out.len() - out;
                    assert!(wrote <= (work / COLUMN_WORK).max(1) * 4096, "{wrote} bytes in a step");
                    out = w.out.len();
                }
            }
            let tombstone = RangeTombstone {
                start: data_key(7, 10),
                end: data_key(7, 20),
                ts: Hlc { physical: 6, logical: 0 },
            };
            let (chunks, table) = w.finish(4, vec![tombstone]).unwrap();
            for (at, c) in chunks {
                assert_eq!(at, file.len() as u64);
                file.extend_from_slice(&c);
            }
            (file, table, steps)
        };
        for codec in [Codec::None, Codec::Lz4] {
            let (whole, wt, _) = write(codec, None);
            assert!(wt.props.columns.is_some(), "the file has column blocks");
            for work in [1, 300, 5000] {
                let (stepped, st, steps) = write(codec, Some(work));
                assert_eq!(stepped, whole, "{codec:?} in steps of {work}");
                assert_eq!(st.size, wt.size);
                assert!(steps > 1, "{steps} steps of {work}");
            }
        }
        // A writer with nothing in it is prepared at once, and writes nothing.
        let mut w = TableWriter::new(4096, Codec::None);
        while !w.prepare(1) {}
        assert!(w.finish(1, Vec::new()).is_none());
    }

    #[test]
    fn an_empty_writer_writes_nothing() {
        let w = TableWriter::new(4096, Codec::None);
        assert!(w.finish(1, Vec::new()).is_none());
    }

    #[test]
    fn chunks_are_aligned_and_contiguous() {
        let mut w = TableWriter::new(4096, Codec::None);
        let mut file = Vec::new();
        for i in 0..2000u32 {
            let key =
                entry::internal_key(format!("k{i:06}").as_bytes(), Hlc { physical: 5, logical: i });
            w.add(&key, Kind::Put, &[1; 40]);
            if w.pending() > 0 {
                let (at, chunk) = w.take().unwrap();
                assert_eq!(at, file.len() as u64);
                assert_eq!(chunk.len() % ALIGN, 0);
                file.extend_from_slice(&chunk);
            }
        }
        assert!(w.size() > file.len() as u64);
        let (chunks, table) = w.finish(9, Vec::new()).unwrap();
        for (at, chunk) in chunks {
            assert_eq!(at, file.len() as u64);
            assert_eq!(chunk.len() % ALIGN, 0);
            file.extend_from_slice(&chunk);
        }
        assert_eq!(table.size, file.len() as u64);
        assert_eq!(file.len() % ALIGN, 0);
        assert_eq!(table.props.versions, 2000);
        assert!(table.blocks() > 20);
    }

    /// A key of collection `coll` in the data space.
    fn data_key(coll: u32, i: u32) -> Vec<u8> {
        let mut k = vec![teseladb_keys::space::DATA, 0, 0, 0, 1];
        k.extend_from_slice(&coll.to_be_bytes());
        k.extend_from_slice(&[0, 0, 0, 0]);
        k.extend_from_slice(&i.to_be_bytes());
        k
    }

    #[test]
    fn blocks_use_the_dictionary_of_the_file_s_collection() {
        let value = br#"{"name": "customer", "city": "Bilbao", "zip": "48001"}"#.repeat(3);
        let dict: Arc<[u8]> = Arc::from(&value[..60]);
        let prefix = data_key(7, 0)[..9].to_vec();
        let dicts = Arc::new(BTreeMap::from([(prefix, (4u64, dict.clone()))]));
        let mut w = TableWriter::new(4096, Codec::ZstdDict).with_dicts(dicts);
        let mut file = Vec::new();
        // Collection 7 has a dictionary, collection 8 none, and the system space is not data.
        let keys = (0..300).map(|i| data_key(7, i)).chain((0..300).map(|i| data_key(8, i)));
        for (n, key) in keys.chain([vec![teseladb_keys::space::SYSTEM, 1]]).enumerate() {
            let ik = entry::internal_key(&key, Hlc { physical: 5, logical: n as u32 });
            w.add(&ik, Kind::Put, &value);
            if let Some((_, chunk)) = w.take() {
                file.extend_from_slice(&chunk);
            }
        }
        let (chunks, table) = w.finish(9, Vec::new()).unwrap();
        chunks.iter().for_each(|(_, c)| file.extend_from_slice(c));
        assert_eq!(table.props.dictionary, 4);
        let codes = table.written.codes;
        assert!(codes[3] > 0 && codes[2] > 0, "{codes:?}");
        // The file opens with its dictionary, and without it is unreadable.
        let footer = Table::footer(&file).unwrap();
        let meta = Bytes::from_vec(file[footer.filter.offset as usize..].to_vec());
        let size = file.len() as u64;
        let dicts = crate::sst::reader::Dictionaries::from([(4, dict)]);
        let t = Table::from_meta(9, size, footer.filter.offset, &meta, (None, &dicts)).unwrap();
        for i in 0..t.blocks() {
            let (start, len) = t.pages(i);
            let read = Bytes::from_vec(file[start as usize..(start + len) as usize].to_vec());
            assert!(t.block(i, &read).is_ok(), "block {i}");
        }
        let none = crate::sst::reader::Dictionaries::new();
        assert!(Table::from_meta(9, size, footer.filter.offset, &meta, (None, &none)).is_err());
    }

    /// 003 FR-024: the documents of a file's shapes go packed and every block reads back with
    /// them whole, in a file smaller than one with every document whole; the other values, and
    /// a history file, stay as they were.
    #[test]
    fn documents_go_packed_and_read_back_whole() {
        use teseladb_bson::Document;
        let doc = |i: u32| {
            let d = Document::new().with("_id", i64::from(i)).with("name", format!("user {i}"));
            let d = match i % 5 {
                0 => d.with("tags", Document::new().with("0", "a").with("1", "b")),
                _ => d.with("age", i32::try_from(i % 90).unwrap()).with("city", "Bilbao"),
            };
            [&[crate::DOCUMENT_VALUE][..], &d.to_bytes().unwrap()].concat()
        };
        let mut versions = Vec::new();
        for i in 0..400u32 {
            let ik = entry::internal_key(&data_key(7, i), Hlc { physical: 5, logical: i });
            versions.push((ik, Kind::Put, doc(i)));
        }
        // A value that is not a document, and a deletion.
        versions.push((
            entry::internal_key(&data_key(7, 500), Hlc { physical: 1, logical: 0 }),
            Kind::Put,
            vec![9; 30],
        ));
        versions.push((
            entry::internal_key(&data_key(7, 501), Hlc { physical: 1, logical: 0 }),
            Kind::Delete,
            Vec::new(),
        ));
        let write = |w: TableWriter| {
            let mut w = w;
            let mut file = Vec::new();
            for (k, kind, v) in &versions {
                w.add(k, *kind, v);
                if let Some((_, c)) = w.take() {
                    file.extend_from_slice(&c);
                }
            }
            let (chunks, table) = w.finish(3, Vec::new()).unwrap();
            chunks.iter().for_each(|(_, c)| file.extend_from_slice(c));
            (file, table)
        };
        let read_all = |file: &[u8], t: &Table| {
            let mut out = Vec::new();
            for i in 0..t.blocks() {
                let (start, len) = t.pages(i);
                let read = Bytes::from_vec(file[start as usize..(start + len) as usize].to_vec());
                let mut c = BlockCursor::first(t.block(i, &read).unwrap()).unwrap();
                while c.valid() {
                    out.push((c.key().to_vec(), c.kind(), c.value_slice().to_vec()));
                    c.advance().unwrap();
                }
            }
            out
        };
        let (packed, pt) = write(TableWriter::new(4096, Codec::None));
        let (whole, wt) = write(TableWriter::new(4096, Codec::None).unpacked());
        assert_eq!(pt.props.shapes.len(), 2, "two shapes");
        assert!(wt.props.shapes.is_empty());
        assert_eq!(read_all(&packed, &pt), versions);
        assert_eq!(read_all(&whole, &wt), versions);
        assert!(pt.blocks() * 10 < wt.blocks() * 8, "{} and {} blocks", pt.blocks(), wt.blocks());
        // A history file keeps its documents whole.
        let (_, ht) = write(TableWriter::new(4096, Codec::None).for_history());
        assert!(ht.props.shapes.is_empty());
    }
}
