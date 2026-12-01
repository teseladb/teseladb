//! The `sql-archive` workload (025 FR-064, FR-065, FR-088, SC-010, T159): the cold tier of one range with
//! `archive.release`, in memory, with the simulator's object store (`objstore::MemStore`).
//!
//! Each client turn draws one step of the range's life:
//!
//! - a write of a document (a key, a date in the rule's field, a number); one whose date is below the cut is refused,
//!   as the range refuses it from the `Freeze` on (a document keeps its date, so an update of a frozen one is refused
//!   too);
//! - a `Freeze` that raises the cut;
//! - the archive job of the next window `[low, high)` under the cut: the documents of the window read at a mark are
//!   written as an archive file (`teseladb_sql::archive::file::write_file`, the node's own writer) to the store, the
//!   manifest takes its entry, and the range's `Release` notes the window at a later mark (the store may be down: then
//!   the job writes nothing and tries again later);
//! - the store going down or up;
//! - a document written again locally over a released one, with a date above every cut (as an insert of its `_id`
//!   with a date of now), and a delete of a local document: a document written again and deleted shows its file's
//!   row again, as the MQL reads show it;
//! - an object written again under its name (a store restored, a job that ran twice): the same documents, other
//!   bytes, the manifest entry naming the new version;
//! - a read of keys at a mark drawn from the whole history, before and after each `Release`: the local documents the
//!   range does not hide (`Archive::hides`) and the rows of the files the read takes (`files_to_read`), filtered by
//!   each file's keys, a key the local side gives taken from there. It must give each document visible at the mark
//!   once, with its version at the mark: the rows the cluster gave (SC-010), checked by `sql_equivalence`;
//! - a SQL read of the same (lane SIM1, module `sql_reads`): see there.
//!
//! The faulty variant `archive_read_before_release` reads the files of windows released above the mark too: a read
//! below a window's `Release` gets the documents its mark does not see yet (those it sees locally win over the
//! files' rows, as the node's union takes them, so they do not come twice).
//!
//! The objects are sealed with the cluster's archive keys (025 FR-066, lane R5), as encryption at rest does: Group 0
//! keeps each key only wrapped (`teseladb_meta::archive_keys::ArchiveKeys`, the node's own code), with the master key
//! of each node that took it and with the key every node derives from the cluster's PKI. The job of each window
//! runs on a drawn node of three, which makes the first key when the cluster has none and seals with the current one,
//! naming its id in the object. Each read runs on a drawn node, which takes the keys as the node does (its own
//! wrapping, else the shared form, then records its own wrapping) and opens every file it reads with the key the
//! file names. Turns also rotate the key (a new id, which the objects from then on use) and rebuild a node with a new
//! master key, whose old wrappings no longer open. Every released file must open on every node: the variant
//! `archive_rotation_drops_old_keys`, a rotation that replaces the keys, leaves the files sealed before it unread.
//! The wrapping and the sealing are modelled (pads drawn from the keys), not the node's ciphers: what is checked is
//! which key each node holds.
//!
//! The leader's write evaluation looks at the cut only once its process noted one (`archive::in_use`, MQLR row 12,
//! never cleared). The simulated nodes share one process, so each node's flag is modelled where the node sets it: the
//! `Freeze` (proposed and applied everywhere), and opening the range again after a rebuild, which reads its archive
//! state with the node's own decoding. An update that would move a frozen document above the cut is refused only
//! by the leader's look at the old version: a leader whose flag is down then fails the run. The real flag is checked
//! to be up after every `Freeze` and every reopening that read a cut.

mod sql_reads;

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use teseladb_bson::{Document, RawDoc, RawValue, Value};
use teseladb_columns::datatypes::{DataType, Field, SchemaRef, TimeUnit};
use teseladb_hlc::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_meta::archive_keys::ArchiveKeys;
use teseladb_objstore::client::{Op, Reply};
use teseladb_raftlog::Completions;
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::file::{
    ArchiveRow, Expected, FileHeader, FileLayout, WrittenFile, key_rows, write_file,
};
use teseladb_sql::archive::files_to_read;
use teseladb_sql::archive::footers::FooterCache;
use teseladb_sql::schema::{Source, SqlSchema};
use teseladb_types::{Nanos, NodeId};

use crate::checkers::Violation;
use crate::checkers::sql_equivalence::CHECKER;
use crate::objstore::MemStore;
use crate::workloads::Workload;
use crate::world::{Event, World};

/// Clients drawing steps.
const CLIENTS: u32 = 2;
/// The rule's date field.
const FIELD: &str = "d";
/// Dates are drawn in `[0, DATES)`; the cut rises by `CUT_STEP` up to `DATES`.
const DATES: u64 = 1_000;
const CUT_STEP: i64 = 100;
/// Keys of the collection.
const KEYS: u64 = 40;
/// Nodes that run the archive's jobs and reads.
const NODES: usize = 3;
/// The bytes of an archive key.
const KEY_LEN: usize = 32;
/// The master keys the nodes start with, and the one of the cluster's PKI, which wraps the shared form.
const MASTERS: [u64; NODES] = [0x0011_2233, 0x4455_6677, 0x8899_aabb];
const PKI: u64 = 0x5157_0066;
/// The bytes of the field `pad` of an archived document: random bytes, which a rewrite of the object draws again.
const PAD: usize = 16;
/// A rewrite of an object gives its documents pads of half [`PAD`] and puts the bytes left to its length in the pad
/// of its first document, of at most this many bytes.
const CARRIER: usize = 4096;
/// The carrier's bytes of the writing that measures what a byte of it adds to the file.
const SLOPE_BYTES: usize = 64;
/// How far from its aim the carrier's length is tried, and the random contents it is tried with.
const LENGTH_WINDOW: i64 = 16;
const CONTENTS: usize = 6;
/// The bytes of footers each node keeps for its SQL reads (small, so that some go out).
const FOOTER_BYTES: usize = 256 * 1024;

/// The keys a node took, by id.
type Rings = BTreeMap<u16, [u8; KEY_LEN]>;

/// A version of a document: the mark it was written at, its date and its number, or its delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    mark: u64,
    date: i64,
    n: i64,
    deleted: bool,
}

/// A document as a read gives it: its key, date and number.
type Row = (Vec<u8>, i64, i64);

/// The `sql-archive` workload.
#[derive(Debug)]
pub struct SqlArchive {
    /// The versions of each document, oldest first.
    docs: BTreeMap<Vec<u8>, Vec<Version>>,
    /// The version of each document a released file holds, with the mark of its window's `Release`.
    released_rows: BTreeMap<Vec<u8>, (u64, Version)>,
    archive: Archive,
    manifest: ArchiveState,
    store: MemStore,
    down: bool,
    /// The last mark given.
    tick: u64,
    /// The cut (`None` before the first `Freeze`) and where the next released window starts.
    cut: Option<i64>,
    released_to: i64,
    /// Reads checked, reads the store's outage stopped, windows released.
    reads: u64,
    retried: u64,
    releases: u64,
    /// The cluster's archive keys, as Group 0 keeps them.
    keys: ArchiveKeys,
    /// The master key of each node.
    masters: [u64; NODES],
    /// Rotations of the key, nodes rebuilt with another master key, and files read that a key older than the
    /// current one sealed.
    rotations: u64,
    rebuilds: u64,
    old_key_reads: u64,
    /// Whether each node's process noted a cut (`teseladb_range::archive::in_use`, MQLR row 12): its leader's write
    /// evaluation looks at the cut only then. Modelled per node, since the simulator's nodes share one process.
    in_use: [bool; NODES],
    /// Updates that would move a frozen document above the cut, refused by the leader's look at the old version.
    moves_refused: u64,
    /// Documents written again over released ones, deletes, and objects written again with the same length.
    rewrites: u64,
    deletes: u64,
    objects_rewritten: u64,
    /// Rewrites of an object that did not reach its length (or had no document to carry the bytes left).
    rewrites_missed: u64,
    /// The footers each node keeps for its SQL reads (`teseladb_sql::archive::footers`), lost when it restarts.
    footers: Vec<FooterCache<Rc<Vec<u8>>>>,
    /// What the SQL reads went through.
    sql: sql_reads::SqlSeen,
    failed: Option<Violation>,
}

impl Default for SqlArchive {
    fn default() -> SqlArchive {
        SqlArchive {
            docs: BTreeMap::new(),
            released_rows: BTreeMap::new(),
            archive: Archive::default(),
            manifest: ArchiveState {
                rule: Some(rule()),
                field: FIELD.into(),
                ..ArchiveState::default()
            },
            store: MemStore::default(),
            down: false,
            tick: 0,
            cut: None,
            released_to: FIRST,
            reads: 0,
            retried: 0,
            releases: 0,
            keys: ArchiveKeys::default(),
            masters: MASTERS,
            rotations: 0,
            rebuilds: 0,
            old_key_reads: 0,
            in_use: [false; NODES],
            moves_refused: 0,
            rewrites: 0,
            deletes: 0,
            objects_rewritten: 0,
            rewrites_missed: 0,
            footers: (0..NODES).map(|_| FooterCache::new(FOOTER_BYTES)).collect(),
            sql: sql_reads::SqlSeen::default(),
            failed: None,
        }
    }
}

/// A pad of `len` bytes drawn from `seed` (splitmix64).
fn pad(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(len);
    out
}

fn xor(data: &[u8], pad: &[u8]) -> Vec<u8> {
    data.iter().zip(pad).map(|(a, b)| a ^ b).collect()
}

/// `key` wrapped with the master key `master`: the key under two pads of it, so that only `master` opens it.
fn wrap(master: u64, key: &[u8; KEY_LEN]) -> Vec<u8> {
    let pads = pad(master, 2 * KEY_LEN);
    let mut out = xor(key, &pads[..KEY_LEN]);
    out.extend(xor(key, &pads[KEY_LEN..]));
    out
}

/// The key [`wrap`] wrapped with `master`; `None` when `master` is not the key it was wrapped with.
fn unwrap(master: u64, wrapped: &[u8]) -> Option<[u8; KEY_LEN]> {
    if wrapped.len() != 2 * KEY_LEN {
        return None;
    }
    let pads = pad(master, 2 * KEY_LEN);
    let first = xor(&wrapped[..KEY_LEN], &pads[..KEY_LEN]);
    let second = xor(&wrapped[KEY_LEN..], &pads[KEY_LEN..]);
    if first != second {
        return None;
    }
    <[u8; KEY_LEN]>::try_from(first).ok()
}

/// The pad an object sealed with `key` is read under.
fn object_pad(key: &[u8; KEY_LEN], len: usize) -> Vec<u8> {
    let mut seed = [0u8; 8];
    seed.copy_from_slice(&key[..8]);
    pad(u64::from_le_bytes(seed), len)
}

/// The bytes a seal adds to its file: the id of its key.
const SEAL_BYTES: u64 = 2;

/// `plain` sealed with archive key `id`: the id, then the bytes under the key's pad.
fn seal(id: u16, key: &[u8; KEY_LEN], plain: &[u8]) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend(xor(plain, &object_pad(key, plain.len())));
    out
}

/// The id of the key that sealed `sealed`, and its bytes opened with the key of that id in `rings`.
fn open(rings: &Rings, sealed: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let (&[high, low], body) =
        sealed.split_first_chunk::<2>().ok_or("an object without its key")?;
    let id = u16::from_be_bytes([high, low]);
    let key = rings
        .get(&id)
        .ok_or_else(|| format!("sealed with archive key {id}, which the node does not hold"))?;
    Ok((id, xor(body, &object_pad(key, body.len()))))
}

/// The collection's rule: archived and released.
fn rule() -> ArchiveRule {
    ArchiveRule { field: FIELD.into(), after_seconds: 0, release: true }
}

/// The collection's keys.
fn collection() -> Span {
    (b"k".to_vec(), b"l".to_vec())
}

fn key_of(i: u64) -> Vec<u8> {
    format!("k{i:04}").into_bytes()
}

/// The `_id` of the document of key `key`.
fn id_of(key: &[u8]) -> i64 {
    std::str::from_utf8(key.get(1..).unwrap_or_default())
        .ok()
        .and_then(|digits| digits.parse().ok())
        .unwrap_or(-1)
}

fn hlc(mark: u64) -> Hlc {
    Hlc { physical: mark, logical: 0 }
}

fn inside(span: &Span, key: &[u8]) -> bool {
    span.0.as_slice() <= key && (span.1.is_empty() || key < span.1.as_slice())
}

/// The version of a document a read at `mark` sees locally, before the range hides it: none once deleted.
fn visible(versions: &[Version], mark: u64) -> Option<Version> {
    versions.iter().rev().find(|v| v.mark <= mark).copied().filter(|v| !v.deleted)
}

/// The collection's table as the SQL sees it: `_id`, the rule's date, the number (and `_doc`).
fn table() -> SchemaRef {
    let fields = vec![
        Field::new("_id", DataType::Int64, false),
        Field::new(FIELD, DataType::Timestamp(TimeUnit::Millisecond, None), true),
        Field::new("n", DataType::Int64, true),
    ];
    Rc::new(SqlSchema::new(fields, Source::Declared).table_schema())
}

/// The document of `_id` `id` with date `date`, number `n` and the bytes `pad`.
fn document(id: i64, date: i64, n: i64, pad: &[u8]) -> Result<Vec<u8>, String> {
    Document::new()
        .with("_id", id)
        .with(FIELD, Value::DateTime(date))
        .with("n", n)
        .with("pad", Value::Binary { subtype: 0, bytes: pad.to_vec() })
        .to_bytes()
        .map_err(|e| format!("a document: {e:?}"))
}

/// The date and number of an archived document.
fn date_and_number(doc: &[u8]) -> Result<(i64, i64), String> {
    let raw = RawDoc::from_bytes(doc).map_err(|e| format!("an archived document: {e:?}"))?;
    match (raw.get(FIELD), raw.get("n")) {
        (Some(RawValue::DateTime(date)), Some(RawValue::Int64(n))) => Ok((date, n)),
        other => Err(format!("an archived document without its date and number: {other:?}")),
    }
}

/// How the archive file of entry `entry` is cut into row groups and pages: small, and not the same for every file.
fn layout_of(entry: u64) -> FileLayout {
    FileLayout { row_group_rows: 2 + (entry % 4) as usize, page_rows: 2 }
}

/// `count` pads of `len` random bytes each, drawn from `w`.
fn draw_pads(w: &mut World, count: usize, len: usize) -> Vec<Vec<u8>> {
    (0..count)
        .map(|_| {
            let mut pad = vec![0u8; len];
            w.rng.fill(&mut pad);
            pad
        })
        .collect()
}

/// The archive file of `rows` read at `mark`, cut by `layout`, written to exactly `length` bytes with pads drawn from
/// `w`: every document gets a pad of half [`PAD`] random bytes, and the first one carries the bytes left.
///
/// A byte more in the carrier is not a byte more in the file: the carrier may be the least or the greatest document,
/// whose bytes the statistics of the page, of the column and of its index repeat, and the format's compression and
/// the checksum's digits in the footer move the length by a byte or two. So the carrier's length is aimed at by the
/// slope two writings measure (an empty carrier and one of [`SLOPE_BYTES`]), then every length within
/// [`LENGTH_WINDOW`] of the aim is tried, nearest first, with each of [`CONTENTS`] random contents of the carrier,
/// whose compression and checksum fill the lengths a slope above one skips. At most `2 + CONTENTS × (2 ×
/// LENGTH_WINDOW + 1)` writings. `None` without a row to carry the bytes, or when none reaches the length.
fn written_to_length(
    w: &mut World,
    rows: &[Row],
    (mark, layout): (u64, FileLayout),
    length: u64,
) -> Result<Option<WrittenFile>, String> {
    if rows.is_empty() {
        return Ok(None);
    }
    let mut pads = draw_pads(w, rows.len(), PAD / 2);
    let pools = draw_pads(w, CONTENTS, CARRIER);
    let target = i64::try_from(length).unwrap_or(i64::MAX);
    let length_with = |pads: &mut Vec<Vec<u8>>, carrier: &[u8]| {
        pads[0] = carrier.to_vec();
        archive_file(rows, mark, layout, pads)
    };
    let empty = length_with(&mut pads, &[])?;
    let measured = length_with(&mut pads, &pools[0][..SLOPE_BYTES])?;
    if empty.bytes.len() as i64 == target {
        return Ok(Some(empty));
    }
    let slope =
        ((measured.bytes.len() as f64 - empty.bytes.len() as f64) / SLOPE_BYTES as f64).max(0.5);
    let aim = ((target - empty.bytes.len() as i64) as f64 / slope).round() as i64;
    for pool in &pools {
        for step in 0..=2 * LENGTH_WINDOW {
            // The aim, then one above, one below, two above...
            let offset = if step % 2 == 1 { step / 2 + 1 } else { -(step / 2) };
            let Some(carrier) = usize::try_from(aim + offset).ok().and_then(|len| pool.get(..len))
            else {
                continue;
            };
            let written = length_with(&mut pads, carrier)?;
            if written.bytes.len() as i64 == target {
                return Ok(Some(written));
            }
        }
    }
    Ok(None)
}

/// The archive file of `rows` (key, date, number) read at `mark`, document `i` with the pad `pads[i]`.
fn archive_file(
    rows: &[Row],
    mark: u64,
    layout: FileLayout,
    pads: &[Vec<u8>],
) -> Result<WrittenFile, String> {
    let mut archived = Vec::with_capacity(rows.len());
    for (i, (key, date, n)) in rows.iter().enumerate() {
        let pad = pads.get(i).map_or(&[][..], Vec::as_slice);
        archived.push(ArchiveRow { key: key.clone(), doc: document(id_of(key), *date, *n, pad)? });
    }
    let header = FileHeader {
        mark: hlc(mark),
        span: collection(),
        collection: 1,
        schema_version: 0,
        field: FIELD.into(),
    };
    write_file(&table(), &header, archived, layout).map_err(|e| format!("an archive file: {e}"))
}

impl SqlArchive {
    /// A new workload (it runs no cluster: the range, its archive and the store are modelled here).
    pub fn boxed(_nodes: u32, _cores: u16) -> Box<dyn Workload> {
        Box::new(SqlArchive::default())
    }

    fn fail(&mut self, detail: String) {
        if self.failed.is_none() {
            self.failed = Some(Violation::safety(CHECKER, detail));
        }
    }

    fn next_turn(w: &mut World, client: u32) {
        let at = w.now() + Nanos::from_millis(w.rng.range(10, 50));
        w.schedule(at, Event::Client { client });
    }

    fn turn(&mut self, w: &mut World) {
        match w.rng.range(0, 100) {
            0..=39 => self.write(w),
            40..=47 => self.freeze(),
            48..=61 => self.release(w),
            62..=64 => {
                self.down = !self.down;
                self.store.set_down(self.down);
            }
            65..=66 => self.rotate(w),
            67..=68 => self.rebuild(w),
            69..=71 => self.rewrite_released(w),
            72..=73 => self.delete(w),
            74..=75 => self.rewrite_object(w),
            76..=87 => self.read(w),
            _ => self.sql_read(w),
        }
    }

    /// The node `node` takes the cluster's archive keys, as `archive_keys::take` does: each with its own wrapping, or
    /// else with the shared form, whose key it then wraps with its own master key and records in Group 0.
    fn take(&mut self, node: usize) -> Result<Rings, String> {
        let id = NodeId(node as u64 + 1);
        let master = self.masters[node];
        let mut rings = Rings::new();
        let mut record = Vec::new();
        for (key_id, key) in &self.keys.keys {
            let plain = match key.nodes.get(&id).and_then(|wrapped| unwrap(master, wrapped)) {
                Some(plain) => plain,
                // No wrapping of its own, or one its master key no longer opens (a rebuilt node).
                None => {
                    let Some(plain) = unwrap(PKI, &key.shared) else { continue };
                    record.push((*key_id, wrap(master, &plain)));
                    plain
                }
            };
            rings.insert(*key_id, plain);
        }
        for (key_id, wrapped) in record {
            self.keys.apply(key_id, id, &wrapped, None).map_err(|refusal| {
                format!(
                    "node {} could not record its wrapping of archive key {key_id}: {refusal:?}",
                    id.0
                )
            })?;
        }
        Ok(rings)
    }

    /// Node `node` makes the cluster's next archive key: the first one, or a rotation.
    fn add_key(&mut self, w: &mut World, node: usize) -> Result<(), String> {
        let mut key = [0u8; KEY_LEN];
        w.rng.fill(&mut key);
        let id = self.keys.current.checked_add(1).ok_or("the cluster used every archive key id")?;
        let wrapped = wrap(self.masters[node], &key);
        let shared = wrap(PKI, &key);
        self.keys
            .apply(id, NodeId(node as u64 + 1), &wrapped, Some(&shared))
            .map_err(|refusal| format!("Group 0 refused archive key {id}: {refusal:?}"))
    }

    /// The bytes of an object sealed on node `node` with the current key, made first if the cluster has none.
    fn seal_on(&mut self, w: &mut World, node: usize, plain: &[u8]) -> Result<Vec<u8>, String> {
        if self.keys.current == 0 {
            self.add_key(w, node)?;
        }
        let rings = self.take(node)?;
        let current = self.keys.current;
        let key = rings
            .get(&current)
            .ok_or_else(|| format!("node {node} did not take the current archive key {current}"))?;
        Ok(seal(current, key, plain))
    }

    /// A rotation of the archive key on a drawn node (`archiveRotateKey`), once the cluster has one.
    fn rotate(&mut self, w: &mut World) {
        if self.keys.current == 0 {
            return;
        }
        let node = w.rng.below(NODES);
        match self.add_key(w, node) {
            Ok(()) => self.rotations += 1,
            Err(error) => self.fail(error),
        }
    }

    /// A drawn node rebuilt with a new master key: its wrappings in Group 0 no longer open.
    fn rebuild(&mut self, w: &mut World) {
        let node = w.rng.below(NODES);
        self.masters[node] = w.rng.next_u64() | 1;
        self.rebuilds += 1;
        self.reopen(node);
    }

    /// Node `node`'s process starts again (MQLR row 12): it has noted no cut until it opens the range, whose archive
    /// state it reads with the node's own `Archive::decode` (a range with a cut notes it there, as a snapshot does),
    /// and it keeps no footer of its SQL reads.
    fn reopen(&mut self, node: usize) {
        self.in_use[node] = false;
        self.footers[node] = FooterCache::new(FOOTER_BYTES);
        match Archive::decode(&self.archive.encode()) {
            Ok(reopened) if reopened != self.archive => {
                self.fail(format!(
                    "node {node} reopened the range with another archive state: {reopened:?}"
                ));
            }
            Ok(reopened) => {
                self.in_use[node] = !reopened.is_empty();
                if self.in_use[node] && !teseladb_range::archive::in_use() {
                    self.fail(format!(
                        "node {node} read a cut as it opened the range and did not note it"
                    ));
                }
            }
            Err(error) => self
                .fail(format!("node {node} could not read the range's archive state: {error:?}")),
        }
    }

    /// A write of a document, refused below the cut. A new document's date follows its key (as dates of ids that
    /// grow with time), so the files' row groups hold neighbouring keys.
    fn write(&mut self, w: &mut World) {
        let index = w.rng.range(0, KEYS);
        let key = key_of(index);
        let date = match self.docs.get(&key).and_then(|versions| versions.last()) {
            Some(version) => version.date,
            None => (index * (DATES / KEYS) + w.rng.range(0, DATES / KEYS)) as i64,
        };
        if let Some(cut) = self.cut.filter(|&cut| date < cut) {
            // Half the updates of a frozen document would move it above the cut: the replicas' check of the new
            // document lets them through, only the leader's look at the old version refuses them, and the leader's
            // write evaluation looks at the cut only once its process noted one (MQLR row 12).
            let leader = w.rng.below(NODES);
            if w.rng.chance(0.5) {
                if !self.in_use[leader] {
                    return self.fail(format!(
                        "node {leader} led a write moving a document dated {date} above the cut {cut} without \
                         looking at the cut: its process noted none"
                    ));
                }
                self.moves_refused += 1;
            }
            return;
        }
        self.tick += 1;
        let n = w.rng.range(0, 1_000) as i64;
        self.docs.entry(key).or_default().push(Version {
            mark: self.tick,
            date,
            n,
            deleted: false,
        });
    }

    /// A document of a released window written again locally, with a date above every cut (an insert of its `_id`
    /// with a date of now): both local and in a file, the local one wins.
    fn rewrite_released(&mut self, w: &mut World) {
        let read = hlc(self.tick);
        let candidates: Vec<Vec<u8>> = self
            .released_rows
            .keys()
            .filter(|key| {
                let latest = self.docs.get(*key).and_then(|versions| versions.last());
                latest.is_some_and(|v| v.deleted || self.archive.hides(key, v.date, read))
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            return;
        }
        let key = candidates[w.rng.below(candidates.len())].clone();
        self.tick += 1;
        let date = (DATES + w.rng.range(0, 100)) as i64;
        let n = w.rng.range(0, 1_000) as i64;
        self.docs.entry(key).or_default().push(Version {
            mark: self.tick,
            date,
            n,
            deleted: false,
        });
        self.rewrites += 1;
    }

    /// A delete of a local document the cut does not freeze.
    fn delete(&mut self, w: &mut World) {
        let cut = self.cut.unwrap_or(i64::MIN);
        let candidates: Vec<Vec<u8>> = self
            .docs
            .iter()
            .filter(|(_, versions)| versions.last().is_some_and(|v| !v.deleted && v.date >= cut))
            .map(|(key, _)| key.clone())
            .collect();
        if candidates.is_empty() {
            return;
        }
        let key = candidates[w.rng.below(candidates.len())].clone();
        let Some(date) = self.docs.get(&key).and_then(|v| v.last()).map(|v| v.date) else { return };
        self.tick += 1;
        let gone = Version { mark: self.tick, date, n: 0, deleted: true };
        self.docs.entry(key).or_default().push(gone);
        self.deletes += 1;
    }

    /// A `Freeze` that raises the cut.
    fn freeze(&mut self) {
        let below = self.cut.map_or(CUT_STEP, |cut| cut + CUT_STEP);
        if below > DATES as i64 {
            return;
        }
        match self.archive.freeze(&collection(), FIELD, below) {
            Ok(archive) => {
                self.tick += 1;
                self.archive = archive;
                self.cut = Some(below);
                // The leader proposing it (`RangeHost::archive`) and every replica applying it (`Archive::freeze`)
                // note a cut in their process; the real flag is shared by the simulated nodes and only rises.
                self.in_use = [true; NODES];
                if !teseladb_range::archive::in_use() {
                    self.fail("a Freeze applied and the process noted no cut".into());
                }
            }
            Err(refusal) => self.fail(format!("a Freeze to {below} refused: {refusal:?}")),
        }
    }

    /// The archive job of the next window under the cut: the file, its entry, then the `Release`.
    fn release(&mut self, w: &mut World) {
        let Some(cut) = self.cut else { return };
        let low = self.released_to;
        let floor = low.max(0);
        if floor >= cut {
            return;
        }
        let high = w.rng.range(floor as u64 + 1, cut as u64 + 1) as i64;
        self.tick += 1;
        let file_mark = self.tick;
        let rows: Vec<Row> = self
            .docs
            .iter()
            .filter_map(|(key, versions)| visible(versions, file_mark).map(|v| (key.clone(), v)))
            .filter(|(_, v)| low <= v.date && v.date < high)
            .map(|(key, v)| (key, v.date, v.n))
            .collect();
        let id = self.manifest.next_entry.max(1);
        let object = format!("archive/c/{id}.parquet.sealed");
        let pads = draw_pads(w, rows.len(), PAD);
        let written = match archive_file(&rows, file_mark, layout_of(id), &pads) {
            Ok(written) => written,
            Err(error) => return self.fail(error),
        };
        // The job runs on a drawn node and seals the object with the cluster's current key.
        let node = w.rng.below(NODES);
        let body = match self.seal_on(w, node, &written.bytes) {
            Ok(body) => body,
            Err(error) => return self.fail(error),
        };
        let bytes = body.len() as u64;
        if self.store.apply(&Op::Put { key: object.clone(), body }).is_err() {
            // The store is down: the job writes nothing now and tries again later.
            return;
        }
        self.manifest.next_entry = id + 1;
        self.tick += 1;
        self.manifest.entries.insert(
            id,
            ManifestEntry {
                id,
                object,
                range: 1,
                span: collection(),
                window: (low, high),
                mark: hlc(file_mark),
                applied_at: hlc(self.tick),
                rows: written.rows,
                bytes,
                checksum: written.checksum,
                min: written.min,
                max: written.max,
                released: true,
                ..ManifestEntry::default()
            },
        );
        self.tick += 1;
        let part = Released {
            span: collection(),
            low,
            high,
            entry: id,
            mark: hlc(self.tick),
            indexes_cleared: false,
        };
        match self.archive.release(&collection(), part) {
            Ok(archive) => {
                self.archive = archive;
                self.released_to = high;
                self.releases += 1;
                for (key, date, n) in rows {
                    let version = Version { mark: file_mark, date, n, deleted: false };
                    self.released_rows.insert(key, (self.tick, version));
                }
            }
            Err(refusal) => self.fail(format!("a Release of [{low}, {high}) refused: {refusal:?}")),
        }
    }

    /// A released object written again under its name with the same documents and the same length (a store restored,
    /// a job that ran twice): only their pads differ, so its checksum does, and its manifest entry names the new
    /// version. Its footer sits at the same offsets as the old one's.
    fn rewrite_object(&mut self, w: &mut World) {
        if self.down || self.manifest.entries.is_empty() {
            return;
        }
        let ids: Vec<u64> = self.manifest.entries.keys().copied().collect();
        let id = ids[w.rng.below(ids.len())];
        let Some(entry) = self.manifest.entries.get(&id).cloned() else { return };
        let node = w.rng.below(NODES);
        let rows = match self.object_rows(node, &entry) {
            Ok(Some(rows)) => rows,
            Ok(None) => return,
            Err(error) => return self.fail(error),
        };
        let target = entry.bytes.saturating_sub(SEAL_BYTES);
        let written =
            match written_to_length(w, &rows, (entry.mark.physical, layout_of(id)), target) {
                Ok(Some(written)) if written.checksum != entry.checksum => written,
                Ok(_) => {
                    self.rewrites_missed += 1;
                    return;
                }
                Err(error) => return self.fail(error),
            };
        let body = match self.seal_on(w, node, &written.bytes) {
            Ok(body) => body,
            Err(error) => return self.fail(error),
        };
        if body.len() as u64 != entry.bytes {
            return;
        }
        if self.store.apply(&Op::Put { key: entry.object.clone(), body }).is_err() {
            return;
        }
        if let Some(kept) = self.manifest.entries.get_mut(&id) {
            kept.checksum = written.checksum;
        }
        self.objects_rewritten += 1;
    }

    /// The rows (key, date, number) of the object of `entry`, read on node `node` and checked against the entry;
    /// `None` when the store is down.
    fn object_rows(
        &mut self,
        node: usize,
        entry: &ManifestEntry,
    ) -> Result<Option<Vec<Row>>, String> {
        let bytes = match self.store.apply(&Op::Get { key: entry.object.clone(), range: None }) {
            Ok(Reply::Bytes(bytes)) => bytes,
            Ok(other) => {
                return Err(format!(
                    "the object {} of entry {}: {other:?}",
                    entry.object, entry.id
                ));
            }
            Err(_) => return Ok(None),
        };
        let rings = self.take(node)?;
        // Every released file opens on every node, whatever key sealed it and whatever master key the node has.
        let (sealed_with, plain) = open(&rings, &bytes).map_err(|error| {
            format!("the object {} of entry {} on node {node}: {error}", entry.object, entry.id)
        })?;
        if sealed_with < self.keys.current {
            self.old_key_reads += 1;
        }
        let expected = Expected { rows: entry.rows, checksum: entry.checksum };
        let rows = key_rows(&plain, expected)
            .map_err(|e| format!("the object {} of entry {}: {e}", entry.object, entry.id))?;
        rows.into_iter()
            .map(|(key, doc)| date_and_number(&doc).map(|(date, n)| (key, date, n)))
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    /// A read of keys at a mark drawn from the whole history.
    fn read(&mut self, w: &mut World) {
        let mark = w.rng.range(0, self.tick + 1);
        let scan = draw_scan(w);
        let node = w.rng.below(NODES);
        match self.rows_at(mark, mark, &scan, node) {
            Ok(Some(got)) => {
                self.reads += 1;
                if let Err(detail) = check(got, self.want(mark, &scan), mark, &scan) {
                    self.fail(detail);
                }
            }
            Ok(None) => self.retried += 1,
            Err(detail) => self.fail(detail),
        }
    }

    /// The documents of `scan` a read at `mark` gives locally: the visible ones the range does not hide.
    fn local_at(&self, mark: u64, scan: &Span) -> Vec<Row> {
        let read = hlc(mark);
        self.docs
            .iter()
            .filter(|(key, _)| inside(scan, key))
            .filter_map(|(key, versions)| visible(versions, mark).map(|v| (key, v)))
            .filter(|(key, v)| !self.archive.hides(key, v.date, read))
            .map(|(key, v)| (key.clone(), v.date, v.n))
            .collect()
    }

    /// What a read of `scan` at `mark` on node `node` gives: the local documents not hidden and the rows of the files
    /// released at or below `files_at` (the read's own mark, but for the tests of a faulty read), each opened with
    /// the key it names, without the keys the local side gives; `None` when the store is down.
    fn rows_at(
        &mut self,
        mark: u64,
        files_at: u64,
        scan: &Span,
        node: usize,
    ) -> Result<Option<Vec<Row>>, String> {
        let mut rows = self.local_at(mark, scan);
        let local: BTreeSet<Vec<u8>> = rows.iter().map(|(key, _, _)| key.clone()).collect();
        let files =
            files_to_read(Some(&rule()), &self.archive, &self.manifest, hlc(files_at), scan)
                .map_err(|error| format!("the files of a read at {mark}: {error}"))?;
        for file in files {
            let entry = self
                .manifest
                .entries
                .get(&file.entry)
                .cloned()
                .ok_or_else(|| format!("no manifest entry {}", file.entry))?;
            let Some(file_rows) = self.object_rows(node, &entry)? else {
                // An outage: the read fails with an error worth a retry.
                return Ok(None);
            };
            rows.extend(
                file_rows
                    .into_iter()
                    .filter(|(key, _, _)| inside(&file.keys, key) && !local.contains(key)),
            );
        }
        Ok(Some(rows))
    }

    /// The documents of `scan` the cluster gives at `mark`, each once: the local version when the range does not hide
    /// it, else the version a file released at or below the mark holds (a document written again and deleted shows
    /// its file's row again).
    fn want(&self, mark: u64, scan: &Span) -> Vec<Row> {
        let read = hlc(mark);
        self.docs
            .iter()
            .filter(|(key, _)| inside(scan, key))
            .filter_map(|(key, versions)| {
                let local =
                    visible(versions, mark).filter(|v| !self.archive.hides(key, v.date, read));
                let released = self
                    .released_rows
                    .get(key)
                    .filter(|(released_at, _)| *released_at <= mark)
                    .map(|(_, v)| *v);
                local.or(released).map(|v| (key.clone(), v.date, v.n))
            })
            .collect()
    }
}

/// The keys of a read: from a drawn key to a drawn key or the collection's end.
fn draw_scan(w: &mut World) -> Span {
    let first = w.rng.range(0, KEYS);
    let last = w.rng.range(first, KEYS + 1);
    (key_of(first), if last == KEYS { collection().1 } else { key_of(last.max(first + 1)) })
}

/// Whether a read gave the documents the cluster gives, each once.
fn check(mut got: Vec<Row>, mut want: Vec<Row>, mark: u64, scan: &Span) -> Result<(), String> {
    got.sort();
    want.sort();
    if got == want {
        return Ok(());
    }
    let twice: Vec<String> = got
        .windows(2)
        .filter(|pair| pair[0].0 == pair[1].0)
        .map(|pair| String::from_utf8_lossy(&pair[0].0).into_owned())
        .collect();
    Err(format!(
        "a read of [{}, {}) at {mark} over local documents and released files gave {} rows, the cluster {}; \
         documents twice: {twice:?}",
        String::from_utf8_lossy(&scan.0),
        String::from_utf8_lossy(&scan.1),
        got.len(),
        want.len()
    ))
}

impl Workload for SqlArchive {
    fn name(&self) -> &'static str {
        "sql-archive"
    }

    fn cluster(&self) -> bool {
        false
    }

    fn start(&mut self, w: &mut World) {
        for client in 0..CLIENTS {
            Self::next_turn(w, client);
        }
    }

    fn on_client(&mut self, w: &mut World, client: u32) {
        if self.failed.is_none() {
            self.turn(w);
        }
        Self::next_turn(w, client);
    }

    fn on_completions(&mut self, _w: &mut World, _node: u32, _core: u16, _c: Completions) {}

    fn on_crash(&mut self, _w: &mut World, _node: u32) {}

    fn on_restart(&mut self, _w: &mut World, _node: u32) -> Result<(), Violation> {
        self.failed.clone().map_or(Ok(()), Err)
    }

    fn on_heal(&mut self, _w: &mut World) {}

    fn finish(&mut self, _w: &mut World) -> Result<(), Violation> {
        if let Some(v) = self.failed.clone() {
            return Err(v);
        }
        if self.reads == 0 || self.sql.checked == 0 {
            return Err(Violation::liveness(
                CHECKER,
                format!(
                    "no read of the archive was checked ({} reads and {} SQL reads; {} and {} stopped by the \
                     store's outage or a node)",
                    self.reads, self.sql.checked, self.retried, self.sql.retried
                ),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn reads_at_any_mark_give_each_document_once_from_local_storage_and_released_files() {
        let mut w = World::new(7, 1, 1, false);
        let mut archive = SqlArchive::default();
        for _ in 0..2_000 {
            archive.turn(&mut w);
        }
        assert_eq!(archive.failed, None);
        assert!(archive.reads > 100, "{}", archive.reads);
        assert!(archive.releases > 3, "{}", archive.releases);
        // Keys were rotated and nodes rebuilt, and files sealed with an older key were read.
        assert!(
            archive.rotations > 0 && archive.rebuilds > 0,
            "{} {}",
            archive.rotations,
            archive.rebuilds
        );
        assert!(archive.old_key_reads > 0, "{}", archive.old_key_reads);
        assert!(archive.moves_refused > 0, "{}", archive.moves_refused);
        // Documents were written again over released ones and deleted.
        assert!(
            archive.rewrites > 0 && archive.deletes > 0,
            "{} {}",
            archive.rewrites,
            archive.deletes
        );
        assert_eq!(archive.finish(&mut w), Ok(()));
    }

    #[test]
    fn a_node_started_again_looks_at_the_cut_once_it_opens_a_range_that_has_one() {
        let mut archive = SqlArchive::default();
        archive.reopen(0);
        assert_eq!(archive.in_use, [false; NODES], "no cut: no node looks at one");
        archive.freeze();
        assert_eq!(archive.in_use, [true; NODES], "every replica applied the Freeze");
        archive.reopen(1);
        assert!(archive.in_use[1], "the range it opened has a cut");
        assert_eq!(archive.failed, None);
    }

    /// Ten documents dated `0, 10, ..., 90`, a `Freeze` to 100.
    fn frozen() -> SqlArchive {
        let mut archive = SqlArchive::default();
        for i in 0..10 {
            archive.tick += 1;
            let version =
                Version { mark: archive.tick, date: (i * 10) as i64, n: i as i64, deleted: false };
            archive.docs.insert(key_of(i), vec![version]);
        }
        archive.freeze();
        archive
    }

    #[test]
    fn a_file_read_before_its_release_gives_documents_its_mark_does_not_see() {
        let mut w = World::new(11, 1, 1, false);
        let mut archive = frozen();
        // Documents 0..=4 were written at marks 1..=5, documents 5..=9 after; every window is released after them.
        let early = 5;
        while archive.released_to < 100 {
            archive.release(&mut w);
        }
        let scan = collection();
        // The read's own mark: no window is released yet, its local documents are read and no file is.
        let right = archive.rows_at(early, early, &scan, 0).expect("rows").expect("up");
        assert_eq!(check(right, archive.want(early, &scan), early, &scan), Ok(()));
        // The faulty read takes the files released above its mark. The documents it sees locally are taken from
        // there (a key the local side gives wins, as the node's union does), so they do not come twice; but the
        // files also hold documents 5..=9, written after the mark: they come.
        let faulty = archive.rows_at(early, archive.tick, &scan, 1).expect("rows").expect("up");
        let extra: Vec<i64> =
            faulty.iter().map(|(key, _, _)| id_of(key)).filter(|&id| id > 4).collect();
        assert_eq!(extra, vec![5, 6, 7, 8, 9]);
        assert!(check(faulty, archive.want(early, &scan), early, &scan).is_err());
        // At the Release's mark the local documents are hidden and the file gives them once.
        let at = archive.tick;
        let after = archive.rows_at(at, at, &scan, 2).expect("rows").expect("up");
        assert_eq!(check(after, archive.want(at, &scan), at, &scan), Ok(()));
    }

    #[test]
    fn a_document_written_again_over_a_released_one_wins_and_once_deleted_shows_its_file_row_again()
    {
        let mut w = World::new(17, 1, 1, false);
        let mut archive = frozen();
        while archive.releases == 0 || archive.released_to < 100 {
            archive.release(&mut w);
        }
        let scan = collection();
        let released_at = archive.tick;
        archive.rewrite_released(&mut w);
        assert_eq!(archive.rewrites, 1);
        let rewritten_at = archive.tick;
        let (key, rewrite) = archive
            .docs
            .iter()
            .find(|(_, versions)| versions.len() == 2)
            .map(|(key, versions)| (key.clone(), versions[1]))
            .expect("a document written again");
        let at = archive.rows_at(rewritten_at, rewritten_at, &scan, 0).expect("rows").expect("up");
        assert_eq!(
            check(at.clone(), archive.want(rewritten_at, &scan), rewritten_at, &scan),
            Ok(())
        );
        assert!(at.contains(&(key.clone(), rewrite.date, rewrite.n)), "the local one wins");
        // Deleted: the file's row shows again.
        archive.tick += 1;
        let gone = Version { mark: archive.tick, date: rewrite.date, n: 0, deleted: true };
        archive.docs.entry(key.clone()).or_default().push(gone);
        let deleted_at = archive.tick;
        let after = archive.rows_at(deleted_at, deleted_at, &scan, 1).expect("rows").expect("up");
        assert_eq!(
            check(after.clone(), archive.want(deleted_at, &scan), deleted_at, &scan),
            Ok(())
        );
        assert!(after.iter().any(|(k, date, _)| *k == key && *date < 100), "the file's row");
        assert!(released_at < rewritten_at);
    }

    #[test]
    fn files_sealed_before_a_rotation_open_on_every_node_and_on_one_rebuilt_with_another_master_key()
     {
        let mut w = World::new(13, 1, 1, false);
        let mut archive = SqlArchive::default();
        let sealed = archive.seal_on(&mut w, 0, b"k0001,5,7\n").expect("sealed");
        assert_eq!(archive.keys.current, 1, "the first job made the first key");
        archive.rotate(&mut w);
        assert_eq!(archive.keys.current, 2);
        // A node rebuilt with another master key opens the old key through the shared form and records its own.
        archive.masters[1] ^= 0xffff;
        for node in 0..NODES {
            let rings = archive.take(node).expect("keys");
            assert_eq!(open(&rings, &sealed), Ok((1, b"k0001,5,7\n".to_vec())), "node {node}");
            assert!(rings.contains_key(&2), "node {node} holds the current key");
        }
        let rebuilt = &archive.keys.keys[&1].nodes[&NodeId(2)];
        assert_eq!(
            unwrap(archive.masters[1], rebuilt).map(|_| ()),
            Some(()),
            "its own wrapping again"
        );
        // A node that lacks the key of a file cannot read it: what a rotation that drops the old keys would do.
        let without_old: Rings =
            archive.take(2).expect("keys").into_iter().filter(|(id, _)| *id != 1).collect();
        assert!(open(&without_old, &sealed).is_err());
        assert_eq!(archive.failed, None);
    }

    #[test]
    fn a_key_opens_only_with_the_master_key_that_wrapped_it() {
        let key = [7u8; KEY_LEN];
        assert_eq!(unwrap(MASTERS[0], &wrap(MASTERS[0], &key)), Some(key));
        assert_eq!(unwrap(MASTERS[1], &wrap(MASTERS[0], &key)), None);
        assert_eq!(unwrap(PKI, &[]), None);
    }

    #[test]
    fn an_object_written_again_reaches_its_old_length_with_other_documents() {
        let mut w = World::new(41, 1, 1, false);
        for count in [1_u64, 7, 30] {
            let rows: Vec<Row> =
                (0..count).map(|i| (key_of(i), (i * 25) as i64, (i * 13 % 1_000) as i64)).collect();
            let layout = layout_of(count);
            let pads = draw_pads(&mut w, rows.len(), PAD);
            let old = archive_file(&rows, 50, layout, &pads).expect("a file");

            let again = written_to_length(&mut w, &rows, (50, layout), old.bytes.len() as u64)
                .expect("written")
                .expect("its length reached");

            assert_eq!(again.bytes.len(), old.bytes.len(), "{count} rows");
            assert_ne!(again.checksum, old.checksum, "other documents");
            assert_eq!(again.rows, old.rows);
        }
        assert_eq!(written_to_length(&mut w, &[], (50, layout_of(1)), 100), Ok(None));
    }

    #[test]
    fn an_archived_document_reads_back_its_date_and_number() {
        let doc = document(12, 340, -5, &[9; PAD]).expect("a document");
        assert_eq!(date_and_number(&doc), Ok((340, -5)));
        assert_eq!(id_of(&key_of(12)), 12);
    }
}
