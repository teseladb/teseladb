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
//!   written as an object to the store, the manifest takes its entry, and the range's `Release` notes the window at a
//!   later mark (the store may be down: then the job writes nothing and tries again later);
//! - the store going down or up;
//! - a read of keys at a mark drawn from the whole history, before and after each `Release`: the local documents the
//!   range does not hide (`Archive::hides`) and the rows of the files the read takes (`files_to_read`), filtered by
//!   each file's keys. It must give each document visible at the mark once, with its version at the mark: the rows
//!   the cluster gave (SC-010), checked by `sql_equivalence`.
//!
//! The faulty variant `archive_read_before_release` reads the files of windows released above the mark too: a read
//! between a file's writing and its `Release` gets the window's documents twice.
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

use std::collections::BTreeMap;

use teseladb_hlc::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_meta::archive_keys::ArchiveKeys;
use teseladb_objstore::client::{Op, Reply};
use teseladb_raftlog::Completions;
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::files_to_read;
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

/// The keys a node took, by id.
type Rings = BTreeMap<u16, [u8; KEY_LEN]>;

/// A version of a document: the mark it was written at, its date and its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Version {
    mark: u64,
    date: i64,
    n: i64,
}

/// A document as a read gives it: its key, date and number.
type Row = (Vec<u8>, i64, i64);

/// The `sql-archive` workload.
#[derive(Debug)]
pub struct SqlArchive {
    /// The versions of each document, oldest first.
    docs: std::collections::BTreeMap<Vec<u8>, Vec<Version>>,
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
    failed: Option<Violation>,
}

impl Default for SqlArchive {
    fn default() -> SqlArchive {
        SqlArchive {
            docs: std::collections::BTreeMap::new(),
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

fn hlc(mark: u64) -> Hlc {
    Hlc { physical: mark, logical: 0 }
}

fn inside(span: &Span, key: &[u8]) -> bool {
    span.0.as_slice() <= key && (span.1.is_empty() || key < span.1.as_slice())
}

/// The version of a document a read at `mark` sees.
fn visible(versions: &[Version], mark: u64) -> Option<Version> {
    versions.iter().rev().find(|v| v.mark <= mark).copied()
}

/// The rows of an archived file: one line per document, `key,date,number`.
fn encode(rows: &[Row]) -> Vec<u8> {
    let mut out = String::new();
    for (key, date, n) in rows {
        out.push_str(&format!("{},{date},{n}\n", String::from_utf8_lossy(key)));
    }
    out.into_bytes()
}

/// The rows [`encode`] wrote.
fn decode(bytes: &[u8]) -> Result<Vec<Row>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| format!("an archived file: {e}"))?;
    text.lines()
        .map(|line| {
            let mut parts = line.split(',');
            let (Some(key), Some(date), Some(n), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return Err(format!("an archived row: {line}"));
            };
            let number = |s: &str| s.parse::<i64>().map_err(|e| format!("{line}: {e}"));
            Ok((key.as_bytes().to_vec(), number(date)?, number(n)?))
        })
        .collect()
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
            0..=44 => self.write(w),
            45..=52 => self.freeze(),
            53..=67 => self.release(w),
            68..=71 => {
                self.down = !self.down;
                self.store.set_down(self.down);
            }
            72..=74 => self.rotate(w),
            75..=76 => self.rebuild(w),
            _ => self.read(w),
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
    /// state it reads with the node's own `Archive::decode` (a range with a cut notes it there, as a snapshot does).
    fn reopen(&mut self, node: usize) {
        self.in_use[node] = false;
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

    /// A write of a document, refused below the cut.
    fn write(&mut self, w: &mut World) {
        let key = key_of(w.rng.range(0, KEYS));
        let date = match self.docs.get(&key).and_then(|versions| versions.last()) {
            Some(version) => version.date,
            None => w.rng.range(0, DATES) as i64,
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
        self.docs.entry(key).or_default().push(Version { mark: self.tick, date, n });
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
        let object = format!("archive/c/{id}.rows");
        // The job runs on a drawn node and seals the object with the cluster's current key.
        let node = w.rng.below(NODES);
        let body = match self.seal_on(w, node, &encode(&rows)) {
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
                rows: rows.len() as u64,
                bytes,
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
            }
            Err(refusal) => self.fail(format!("a Release of [{low}, {high}) refused: {refusal:?}")),
        }
    }

    /// A read of keys at a mark drawn from the whole history.
    fn read(&mut self, w: &mut World) {
        let mark = w.rng.range(0, self.tick + 1);
        let first = w.rng.range(0, KEYS);
        let last = w.rng.range(first, KEYS + 1);
        let scan: Span = (
            key_of(first),
            if last == KEYS { collection().1 } else { key_of(last.max(first + 1)) },
        );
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

    /// What a read of `scan` at `mark` on node `node` gives: the local documents not hidden and the rows of the files
    /// released at or below `files_at` (the read's own mark, but for the tests of a faulty read), each opened with
    /// the key it names; `None` when the store is down.
    fn rows_at(
        &mut self,
        mark: u64,
        files_at: u64,
        scan: &Span,
        node: usize,
    ) -> Result<Option<Vec<Row>>, String> {
        let read = hlc(mark);
        let mut rows: Vec<Row> = self
            .docs
            .iter()
            .filter(|(key, _)| inside(scan, key))
            .filter_map(|(key, versions)| visible(versions, mark).map(|v| (key, v)))
            .filter(|(key, v)| !self.archive.hides(key, v.date, read))
            .map(|(key, v)| (key.clone(), v.date, v.n))
            .collect();
        let files =
            files_to_read(Some(&rule()), &self.archive, &self.manifest, hlc(files_at), scan)
                .map_err(|error| format!("the files of a read at {mark}: {error}"))?;
        let rings = if files.is_empty() { Rings::new() } else { self.take(node)? };
        for file in files {
            let bytes = match self.store.apply(&Op::Get { key: file.object.clone(), range: None }) {
                Ok(Reply::Bytes(bytes)) => bytes,
                Ok(other) => {
                    return Err(format!(
                        "the object {} of entry {}: {other:?}",
                        file.object, file.entry
                    ));
                }
                // An outage: the read fails with an error worth a retry.
                Err(_) => return Ok(None),
            };
            // Every released file opens on every node, whatever key sealed it and whatever master key the node has.
            let (sealed_with, plain) = open(&rings, &bytes).map_err(|error| {
                format!(
                    "the object {} of entry {} on node {node}: {error}",
                    file.object, file.entry
                )
            })?;
            if sealed_with < self.keys.current {
                self.old_key_reads += 1;
            }
            rows.extend(decode(&plain)?.into_iter().filter(|(key, _, _)| inside(&file.keys, key)));
        }
        Ok(Some(rows))
    }

    /// The documents of `scan` the cluster gives at `mark`, each once.
    fn want(&self, mark: u64, scan: &Span) -> Vec<Row> {
        self.docs
            .iter()
            .filter(|(key, _)| inside(scan, key))
            .filter_map(|(key, versions)| {
                visible(versions, mark).map(|v| (key.clone(), v.date, v.n))
            })
            .collect()
    }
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
        if self.reads == 0 {
            return Err(Violation::liveness(
                CHECKER,
                format!(
                    "no read of the archive was checked ({} stopped by the store's outage)",
                    self.retried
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

    #[test]
    fn a_file_read_before_its_release_gives_the_documents_of_its_window_twice() {
        let mut w = World::new(11, 1, 1, false);
        let mut archive = SqlArchive::default();
        for i in 0..10 {
            archive.tick += 1;
            let version = Version { mark: archive.tick, date: (i * 10) as i64, n: i as i64 };
            archive.docs.insert(key_of(i), vec![version]);
        }
        archive.freeze();
        let before_release = archive.tick + 1;
        archive.release(&mut w);
        assert_eq!(archive.releases, 1);
        let scan = collection();
        // The read's own mark: the window is not released yet, its local documents are read and the file is not.
        let right =
            archive.rows_at(before_release, before_release, &scan, 0).expect("rows").expect("up");
        assert_eq!(
            check(right, archive.want(before_release, &scan), before_release, &scan),
            Ok(())
        );
        // The faulty read takes the file released above its mark: its window comes twice.
        let faulty =
            archive.rows_at(before_release, archive.tick, &scan, 1).expect("rows").expect("up");
        assert!(check(faulty, archive.want(before_release, &scan), before_release, &scan).is_err());
        // At the Release's mark the local documents are hidden and the file gives them once.
        let at = archive.tick;
        let after = archive.rows_at(at, at, &scan, 2).expect("rows").expect("up");
        assert_eq!(check(after, archive.want(at, &scan), at, &scan), Ok(()));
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
}
