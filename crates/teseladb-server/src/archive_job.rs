//! The archive job (025 FR-061, FR-065, contracts/archive.md, «Orden de las operaciones»): every
//! [`ArchiveConfig::every`], for each collection with an archive rule and each range of its
//! documents, the node that owns the range's job runs the steps
//! [`teseladb_sql::archive::job::next_step`] decides from the replicated state, until nothing is
//! left to do:
//!
//! - `Freeze` with the rule's cut, proposed by the range's leader holding the write latch of the
//!   span (`RangeHost::archive`);
//! - a window's documents read at a mark above the `Freeze` (above the clock for a copy) once no
//!   intent of the span is pending (the read never pushes one, `backend::archive`), cut into files
//!   of at most 256 MiB by dates, each written by parts, read back whole and checked by its
//!   checksum, then proposed to the catalog (`ArchiveManifestAdd`);
//! - `Release` of each entry written to be released, once the catalog applied it;
//! - `ArchiveManifestRemove` of the copies a release replaced;
//! - the objects of the collection no entry names, deleted once the job has seen them for an hour.
//!
//! A pass decides from the replicated state alone, so a new owner resumes where the old one
//! stopped; an object written by an owner that lost the range before proposing its entry is
//! garbage the next pass deletes. The job of a range runs on one node: the one whose replica leads
//! the range in Raft. The leader Group 0 wants, read from each node's routing table, was not one
//! node: while the tables caught up two nodes took the same range, wrote objects of the same name
//! at the same mark for two partitions of it and overwrote each other's (drivers' battery,
//! 1-12-2026: checksum mismatches and failed uploads on a new cluster).

mod window;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_meta::catalog::{CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::collection_types::CollectionKind;
use teseladb_objstore::client::{ObjError, Op, Reply};
use teseladb_objstore::multipart::{MIN_PART_BYTES, Upload};
use teseladb_range::archive::Span;
use teseladb_range::command::Command;
use teseladb_router::table::RouteEntry;
use teseladb_sql::archive::file::{self, ArchiveRow, FileHeader, FileLayout};
use teseladb_sql::archive::job::{self, Next, PassInput};
use teseladb_wire::commands::Backend;
use teseladb_wire::error::{CommandError, INTERNAL_ERROR};

use crate::backend::ServerBackend;
use crate::backend::archive::is_intent_pending;
use crate::objstore_io::ArchiveStore;
use teseladb_hlc::Hlc;

/// How often a node runs a pass, by default.
pub const PASS_EVERY: Duration = Duration::from_secs(60);
/// The most steps of one range in one pass: a pass ends even if the state never settles.
const MAX_STEPS: usize = 64;
/// The documents a read of a window takes at a time.
const SCAN_BATCH: usize = 1_000;
/// How many times a window's read waits for the intents it meets before the pass leaves it to
/// the next one.
const INTENT_ROUNDS: u32 = 50;
/// How long the read waits for an intent's transaction before reading again.
const INTENT_PAUSE: Duration = Duration::from_millis(20);
/// The size of the parts of an upload.
const PART_BYTES: usize = 8 << 20;

/// The cold tier of a node: `--archive-url` and how often the job passes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveConfig {
    /// `--archive-url`.
    pub url: String,
    /// `--insecure`: an endpoint in clear is admitted.
    pub insecure: bool,
    /// `--tlsFIPSMode`.
    pub fips: bool,
    /// The period of the passes.
    pub every: Duration,
    /// The node's ring of encryption at rest (`--enableEncryption`, 025 FR-066): with one, every
    /// object goes sealed with the cluster's current archive key, which this ring wraps for the
    /// node (`crate::archive_keys`); it also opens the objects sealed before (key id 0).
    pub encryption: Option<teseladb_crypto::at_rest::Encryption>,
    /// The ring of the shared form of the archive keys, derived from the cluster's PKI master
    /// key; none without a PKI.
    pub shared: Option<teseladb_crypto::at_rest::Encryption>,
    /// The archive keys this node took, shared by its job (which refreshes them) and its reads.
    pub keys: crate::archive_keys::KeyCell,
    /// How the files are cut into row groups and pages: the archive's defaults, smaller in tests.
    pub layout: FileLayout,
}

impl Default for ArchiveConfig {
    fn default() -> ArchiveConfig {
        ArchiveConfig {
            url: String::new(),
            insecure: false,
            fips: false,
            every: PASS_EVERY,
            encryption: None,
            shared: None,
            keys: crate::archive_keys::KeyCell::default(),
            layout: FileLayout::default(),
        }
    }
}

/// What a pass did, for the metrics and the tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    /// `Freeze`s proposed.
    pub frozen: u64,
    /// Objects written and proposed to the manifest.
    pub files: u64,
    /// Their rows.
    pub rows: u64,
    /// Their bytes.
    pub bytes: u64,
    /// `Release`s proposed.
    pub released: u64,
    /// Manifest entries removed.
    pub removed: u64,
    /// Objects without entry deleted.
    pub garbage: u64,
    /// Released windows whose index entries were cleaned (`ClearedIndexes` proposed).
    pub cleaned: u64,
    /// Windows left to a later pass because an intent stayed pending.
    pub waited: u64,
    /// Store operations that failed.
    pub store_errors: u64,
    /// Objects of dropped or purged collections deleted, their entries removed (FR-068).
    pub dropped: u64,
    /// Dropped or purged manifests left waiting for the backup retention in this pass.
    pub tombstones: u64,
}

/// The job of a node: its store and what it remembers between passes.
#[derive(Debug)]
pub struct ArchiveJob {
    store: ArchiveStore,
    /// The store's URL, by which the reads of this process keep what they read of its objects (empty for a job
    /// made from a store alone).
    url: String,
    /// The node's own ring, on a node with encryption at rest: it wraps the cluster's archive keys
    /// for the node, whose current one seals the objects.
    encryption: Option<teseladb_crypto::at_rest::Encryption>,
    /// The ring of the shared form of the archive keys (a cluster with a PKI).
    shared: Option<teseladb_crypto::at_rest::Encryption>,
    /// The archive keys this node took, shared with its reads.
    keys: crate::archive_keys::KeyCell,
    /// When the job first saw each object without entry, in ms since the epoch.
    seen: BTreeMap<String, i64>,
    /// When the job first saw each dropped or purged manifest (a tombstone), by collection.
    dropped_seen: BTreeMap<u32, i64>,
    /// How its files are cut into row groups and pages.
    layout: FileLayout,
    /// What all passes did.
    pub total: PassReport,
}

/// Why a step failed.
#[derive(Debug)]
pub enum StepError {
    /// A command of the cluster failed.
    Command(CommandError),
    /// The store failed.
    Store(ObjError),
}

impl From<CommandError> for StepError {
    fn from(e: CommandError) -> StepError {
        StepError::Command(e)
    }
}

impl From<ObjError> for StepError {
    fn from(e: ObjError) -> StepError {
        StepError::Store(e)
    }
}

impl std::fmt::Display for StepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StepError::Command(e) => write!(f, "{}: {}", e.code.name, e.errmsg),
            StepError::Store(e) => write!(f, "{e}"),
        }
    }
}

fn internal(what: impl std::fmt::Display) -> StepError {
    StepError::Command(CommandError::new(INTERNAL_ERROR, what.to_string()))
}

/// The keys both spans hold (an empty end is no end); `None` when they share none.
fn clip(a: &Span, b: &Span) -> Option<Span> {
    let start = a.0.clone().max(b.0.clone());
    let end = match (a.1.is_empty(), b.1.is_empty()) {
        (true, _) => b.1.clone(),
        (false, true) => a.1.clone(),
        (false, false) => a.1.clone().min(b.1.clone()),
    };
    (end.is_empty() || start < end).then_some((start, end))
}

/// The ranges of `table` (this node's routing table, in key order) that hold keys of `docs` and
/// that this node leads (`leads`, which asks the replica on its own core), each with the keys of
/// `docs` it holds. Nothing is asked of a range this node does not lead: a replica of it here
/// that applies nothing (it waits for a snapshot) answers no request, and asked through it, the
/// range's state took the request's whole deadline and failed the pass (025 drivers' battery,
/// 2-12-2026). Its leader's node archives it.
fn led_in(
    table: &[RouteEntry],
    docs: &Span,
    mut leads: impl FnMut(&RouteEntry) -> bool,
) -> Vec<(RouteEntry, Span)> {
    table
        .iter()
        .filter_map(|r| Some((r, clip(&(r.start.clone(), r.end.clone()), docs)?)))
        .filter(|(r, _)| leads(r))
        .map(|(r, span)| (r.clone(), span))
        .collect()
}

/// The keys of the documents of each partition of `coll` (003 FR-012, D-186), in order: a
/// collection spread over partitions keeps its documents under one collection number per
/// partition, each its own interval and range, so a job that looked at the first number alone
/// archived and released none of the others'.
fn partition_documents(coll: &CollectionEntry) -> Result<Vec<Span>, StepError> {
    use teseladb_keys::{DOCUMENTS, KeyBuilder};
    let parts =
        coll.partitions().map_err(|e| internal(format!("collection {}: {e:?}", coll.id)))?;
    let span = |n: u32| {
        let start = KeyBuilder::index_prefix(coll.tenant, n, DOCUMENTS).as_bytes().to_vec();
        let end = KeyBuilder::index_prefix(coll.tenant, n, DOCUMENTS + 1).as_bytes().to_vec();
        (start, end)
    };
    Ok(parts.numbers().map(span).collect())
}

/// One document read for a window, with its date.
struct Read {
    key: Vec<u8>,
    doc: Vec<u8>,
    date: i64,
}

/// The windows the documents of `window`, sorted by date, are written in, each with its
/// documents: consecutive windows whose files stay at or below `max_bytes`, cut only between two
/// dates (documents of the same date stay in one file, whatever its size). The first starts at
/// the window's start and the last ends at its end, so they cover it without a gap.
fn cut_by_dates(
    mut docs: Vec<Read>,
    window: (i64, i64),
    max_bytes: u64,
) -> Vec<((i64, i64), Vec<Read>)> {
    docs.sort_by_key(|d| d.date);
    let mut out: Vec<((i64, i64), Vec<Read>)> = Vec::new();
    let (mut low, mut part, mut bytes) = (window.0, Vec::new(), 0_u64);
    for d in docs {
        let size = d.doc.len() as u64;
        let last_date = part.last().map(|p: &Read| p.date);
        if bytes + size > max_bytes && last_date.is_some_and(|last| last < d.date) {
            out.push(((low, d.date), std::mem::take(&mut part)));
            (low, bytes) = (d.date, 0);
        }
        bytes += size;
        part.push(d);
    }
    out.push(((low, window.1), part));
    out
}

impl ArchiveJob {
    /// The job of a node over `store`.
    #[must_use]
    pub fn new(store: ArchiveStore) -> ArchiveJob {
        ArchiveJob {
            store,
            url: String::new(),
            encryption: None,
            shared: None,
            keys: crate::archive_keys::KeyCell::default(),
            seen: BTreeMap::new(),
            dropped_seen: BTreeMap::new(),
            layout: FileLayout::default(),
            total: PassReport::default(),
        }
    }

    /// The same job sealing its objects with the cluster's archive keys, which the node's own
    /// `ring` wraps for it.
    #[must_use]
    pub fn sealed_with(self, ring: Option<teseladb_crypto::at_rest::Encryption>) -> ArchiveJob {
        ArchiveJob { encryption: ring, ..self }
    }

    /// The job of `cfg`'s store.
    ///
    /// # Errors
    ///
    /// The store's URL is wrong, or no authorities to check its certificate.
    pub fn open(cfg: &ArchiveConfig) -> Result<ArchiveJob, String> {
        let store = ArchiveStore::open(&cfg.url, cfg.insecure, cfg.fips)?;
        let job = ArchiveJob::new(store).sealed_with(cfg.encryption.clone());
        Ok(ArchiveJob {
            url: cfg.url.clone(),
            shared: cfg.shared.clone(),
            keys: cfg.keys.clone(),
            layout: cfg.layout,
            ..job
        })
    }

    /// Takes the cluster's archive keys for this node (`crate::archive_keys::take`): the rings it
    /// opens go to the cell its reads share, and its wrapping of each key it opened only through
    /// the shared form is recorded in Group 0. A node without encryption at rest takes them
    /// through the shared form only.
    ///
    /// # Errors
    ///
    /// Group 0 does not answer.
    pub fn refresh_keys(&mut self, backend: &mut ServerBackend) -> Result<(), StepError> {
        let r = crate::archive_keys::refresh(
            backend,
            (self.encryption.as_ref(), self.shared.as_ref()),
            &self.keys,
        );
        Ok(r?)
    }

    /// The key new objects are sealed with: the cluster's current archive key, whether this node
    /// encrypts at rest or not (decision of 30-11-2026); a node that encrypts makes the first one
    /// when the cluster has none. `None` (in clear) only while the cluster has no key and no node
    /// encrypts at rest ([`crate::archive_keys::sealing`]).
    ///
    /// # Errors
    ///
    /// Group 0 does not answer or refuses the key; the cluster has keys this node has not taken
    /// yet, or a node that encrypts has not made the first one yet (the window waits for a later
    /// pass); the cluster has no PKI to share it ([`crate::archive_keys::UNSHARED`]).
    fn sealing_key(
        &mut self,
        backend: &mut ServerBackend,
    ) -> Result<Option<(u16, teseladb_crypto::at_rest::Encryption)>, StepError> {
        use crate::archive_keys::{Sealing, sealing};
        let own = self.encryption.clone();
        if own.is_some() && self.shared.is_none() {
            return Err(internal(crate::archive_keys::UNSHARED));
        }
        let rings = (own.as_ref(), self.shared.as_ref());
        if self.keys.current().is_none() {
            crate::archive_keys::refresh(backend, rings, &self.keys)?;
        }
        let keys = backend.archive_keys()?;
        let any_encrypts = backend.routes().archive_encrypts();
        match sealing(self.keys.current(), !keys.is_empty(), own.is_some(), any_encrypts) {
            Sealing::Seal(id, ring) => Ok(Some((id, ring))),
            Sealing::Clear => Ok(None),
            Sealing::Make => {
                crate::archive_keys::add_key(backend, rings, &keys)?;
                crate::archive_keys::refresh(backend, rings, &self.keys)?;
                self.keys.current().map(Some).ok_or_else(|| {
                    internal("this node has not taken the cluster's current archive key")
                })
            }
            Sealing::Wait => Err(internal(
                "the window waits for the cluster's archive key: objects are never written in \
                 clear once a node encrypts at rest",
            )),
        }
    }

    /// Its store.
    pub fn store(&mut self) -> &mut ArchiveStore {
        &mut self.store
    }

    /// One pass at `now_ms` (ms since the epoch) over every collection with an archive rule, for
    /// the ranges this node owns. A collection whose step fails is left to the next pass; the
    /// failure goes to the node's log without any credential.
    pub fn pass(&mut self, backend: &mut ServerBackend, now_ms: i64) -> PassReport {
        let mut report = PassReport::default();
        let Some(cluster) = backend.routes().cluster_hex() else {
            crate::archive_metrics::record_error("the cluster's identifier is not known yet");
            return report;
        };
        let collections = match backend.collections() {
            Ok(c) => c,
            // The pass is over before it began; the next one asks again, and the job's figures and log say why.
            Err(e) => {
                crate::archive_metrics::record_error(&e.errmsg);
                crate::log::defer_failure(
                    crate::log::Level::Warn,
                    "The archive pass could not list the collections",
                    &e.errmsg,
                );
                return report;
            }
        };
        // Only the collections with an archive (a rule, or entries of one) have steps or objects.
        let archived: Vec<_> = collections
            .into_iter()
            .filter_map(|(ns, coll)| backend.archive_state(coll.id).map(|s| (ns, coll, s)))
            .collect();
        // The keys this node's reads open objects with, taken again each pass (a key made or
        // rotated by another node, a wrapping to record after a join or a rebuild); a pass with
        // no collection archived seals and opens nothing, so it asks Group 0 for nothing
        // (025 FR-083, FR-084).
        if !archived.is_empty()
            && let Err(e) = self.refresh_keys(backend)
        {
            crate::archive_metrics::record_error(&e.to_string());
        }
        for (ns, coll, state) in archived {
            let r = match state.rule.clone() {
                Some(rule) => {
                    self.collection(backend, (&ns, &coll, &rule), &cluster, now_ms, &mut report)
                }
                None => Ok(()),
            };
            let r = r
                .and_then(|()| self.collect_garbage(backend, &coll, &cluster, now_ms, &mut report));
            if let Err(e) = r {
                if matches!(e, StepError::Store(_)) {
                    report.store_errors += 1;
                }
                crate::archive_metrics::record_error(&e.to_string());
                crate::log::defer(crate::log::Pending {
                    id: 0,
                    msg: "Archive pass of a collection failed".to_owned(),
                    attr: format!("{{\"collection\":{},\"error\":{:?}}}", coll.id, e.to_string()),
                });
            }
        }
        if let Err(e) = self.delete_dropped(backend, now_ms, &mut report) {
            if matches!(e, StepError::Store(_)) {
                report.store_errors += 1;
            }
            crate::archive_metrics::record_error(&e.to_string());
            crate::log::defer(crate::log::Pending {
                id: 0,
                msg: "Archive pass of the dropped collections failed".to_owned(),
                attr: format!("{{\"error\":{:?}}}", e.to_string()),
            });
        }
        backend.end_operation();
        self.total = add(&self.total, &report);
        report
    }

    /// Deletes the objects of the manifests that wait in the catalog's dropped ones (a dropped
    /// collection's, or one whose rule was taken away with `purge`: 025 FR-068, T158), on the
    /// node whose replica leads the range of the collection's first key, and removes each entry once its
    /// object is gone. A store that does not answer leaves the rest for a later pass. The node's
    /// kept rows of them are dropped after ([`crate::archive_reads::forget_objects`]). Objects of another
    /// cluster (a restored backup's) never reach these manifests.
    ///
    /// A manifest waits as a tombstone for the cluster's backup retention
    /// (`teselaArchiveBackupRetention`, decision of 30-11-2026) from the drop's mark, which Group 0
    /// keeps (`ArchiveState::dropped_at_ms`, so a restart or a new owner keeps counting): a backup
    /// taken before the drop, restored within that time, still finds its objects. A manifest
    /// dropped before that time was kept counts from when this job first saw it.
    fn delete_dropped(
        &mut self,
        backend: &mut ServerBackend,
        now_ms: i64,
        report: &mut PassReport,
    ) -> Result<(), StepError> {
        use teseladb_wire::commands::parameters::{
            ARCHIVE_BACKUP_RETENTION, archive_backup_retention_ms,
        };
        let dropped = backend.archive_dropped()?;
        self.dropped_seen.retain(|id, _| dropped.iter().any(|(d, _)| d == id));
        if dropped.is_empty() {
            return Ok(());
        }
        let params = backend.cluster_parameters()?;
        let retention =
            archive_backup_retention_ms(params.get(ARCHIVE_BACKUP_RETENTION).map(Vec::as_slice));
        let retention = i64::try_from(retention).unwrap_or(i64::MAX);
        for (id, state) in dropped {
            let first = teseladb_keys::KeyBuilder::index_prefix(state.tenant, id, 0);
            let ra = backend.range_archive(first.as_bytes())?;
            if !backend.leads(&ra.route) {
                continue;
            }
            // The drop's own time, kept by Group 0; a manifest dropped before it kept one counts
            // from when this job first saw it (decision of 30-11-2026: «now» on upgrade).
            let first = *self.dropped_seen.entry(id).or_insert(now_ms);
            let seen = match i64::try_from(state.dropped_at_ms) {
                Ok(at) if at > 0 => at,
                _ => first,
            };
            if now_ms.saturating_sub(seen) < retention {
                report.tombstones += 1;
                continue;
            }
            let mut done = Ok(());
            let mut deleted = Vec::new();
            for entry in state.entries.values().filter(|e| !e.foreign) {
                if let Err(e) = self.store.run(Op::Delete { key: entry.object.clone() }) {
                    done = Err(StepError::from(e));
                    break;
                }
                deleted.push(entry.object.clone());
                let remove = CatalogCommand::ArchiveManifestRemove { collection: id, id: entry.id };
                if let Err(e) = backend.catalog_write(remove) {
                    done = Err(StepError::from(e));
                    break;
                }
                report.dropped += 1;
            }
            // Names are never used again: this only frees what the reads kept of the objects deleted.
            crate::archive_reads::forget_objects(&self.url, &deleted);
            done?;
        }
        Ok(())
    }

    /// The steps of every range of `coll` this node owns, in each of its partitions, then the
    /// cleanup of the index entries of the windows they released (`archive_cleanup`).
    fn collection(
        &mut self,
        backend: &mut ServerBackend,
        (ns, coll, rule): (&Namespace, &CollectionEntry, &ArchiveRule),
        cluster: &str,
        now_ms: i64,
        report: &mut PassReport,
    ) -> Result<(), StepError> {
        for docs in partition_documents(coll)? {
            self.documents(backend, (ns, coll, rule), docs, (cluster, now_ms), report)?;
        }
        Ok(())
    }

    /// The steps of every range of the documents `docs` of one partition of `coll` this node
    /// leads, picked from its routing table ([`led_in`]); each one's span is then the keys of
    /// `docs` the range holds as its leader applied its bounds.
    fn documents(
        &mut self,
        backend: &mut ServerBackend,
        (ns, coll, rule): (&Namespace, &CollectionEntry, &ArchiveRule),
        docs: Span,
        (cluster, now_ms): (&str, i64),
        report: &mut PassReport,
    ) -> Result<(), StepError> {
        let table = backend.routes().entries();
        for (route, routed) in led_in(&table, &docs, |r| backend.leads(r)) {
            let ra = backend.range_archive(&routed.0)?;
            let Some(span) = clip(&(ra.start.clone(), ra.end.clone()), &docs) else { continue };
            self.range(backend, (coll, rule), (&route, span.clone()), (cluster, now_ms), report)?;
            if rule.release {
                let cleaned = crate::archive_cleanup::clean(backend, (ns, coll), &span)?;
                report.cleaned += cleaned.windows;
            }
        }
        Ok(())
    }

    /// The steps of one range, until nothing is left to do.
    fn range(
        &mut self,
        backend: &mut ServerBackend,
        (coll, rule): (&CollectionEntry, &ArchiveRule),
        (route, span): (&RouteEntry, Span),
        (cluster, now_ms): (&str, i64),
        report: &mut PassReport,
    ) -> Result<(), StepError> {
        let has_indexes = !backend.indexes(coll.id)?.is_empty()
            || backend.search_indexes(coll.id).is_ok_and(|s| !s.is_empty());
        for _ in 0..MAX_STEPS {
            let Some(manifest) = backend.archive_state(coll.id) else { return Ok(()) };
            let ra = backend.range_archive(&span.0)?;
            let input = PassInput {
                rule,
                manifest: &manifest,
                range: &ra.archive,
                span: span.clone(),
                now_ms,
                range_reads_archive_commands: backend.routes().archive_commands(),
                has_indexes,
            };
            match job::next_step(&input) {
                Next::Nothing | Next::NotEveryNodeReadsIt => return Ok(()),
                Next::Freeze { below } => {
                    // A bucket of a time series is frozen, hidden and dropped by its last
                    // measurement, as the job archives it.
                    let bucketed = matches!(
                        teseladb_wire::commands::kinds::kind_of(coll)?,
                        CollectionKind::TimeSeries(_)
                    );
                    let cmd = Command::Freeze {
                        start: span.0.clone(),
                        end: span.1.clone(),
                        field: job::frozen_field(&rule.field, bucketed),
                        below,
                    };
                    backend.archive_command(&span.0, &cmd)?;
                    report.frozen += 1;
                }
                Next::Archive { window } => {
                    // Above every command the range applied, its `Freeze` among them.
                    let floor = ra.applied;
                    let written = self.archive_window(
                        backend,
                        (coll, rule),
                        (route, &span, window),
                        (cluster, floor),
                        report,
                    )?;
                    if !written {
                        return Ok(());
                    }
                }
                Next::Release { entry, window, no_indexes } => {
                    // A restored backup's entry is never released nor taken out here (FR-068);
                    // `next_step` never names one.
                    let Some(e) = manifest.entries.get(&entry).filter(|e| !e.foreign) else {
                        return Ok(());
                    };
                    let cmd = Command::Release {
                        start: span.0.clone(),
                        end: span.1.clone(),
                        from: e.span.0.clone(),
                        to: e.span.1.clone(),
                        low: window.0,
                        high: window.1,
                        entry,
                        no_indexes,
                    };
                    backend.archive_command(&span.0, &cmd)?;
                    let after = backend.range_archive(&span.0)?;
                    let took = after
                        .archive
                        .frozen()
                        .iter()
                        .any(|f| f.released.iter().any(|r| r.entry == entry));
                    if took {
                        report.released += 1;
                    } else {
                        // The range refused it (another entry of the window went first): the
                        // entry's object is garbage once the entry goes.
                        let remove = CatalogCommand::ArchiveManifestRemove {
                            collection: coll.id,
                            id: entry,
                        };
                        backend.catalog_write(remove)?;
                        report.removed += 1;
                    }
                }
                Next::Remove { entry } => {
                    if manifest.entries.get(&entry).is_some_and(|e| e.foreign) {
                        return Ok(());
                    }
                    let remove =
                        CatalogCommand::ArchiveManifestRemove { collection: coll.id, id: entry };
                    backend.catalog_write(remove)?;
                    report.removed += 1;
                }
            }
        }
        Ok(())
    }

    /// Deletes the objects of `coll` no entry names, once the job has seen them for an hour.
    fn collect_garbage(
        &mut self,
        backend: &mut ServerBackend,
        coll: &CollectionEntry,
        cluster: &str,
        now_ms: i64,
        report: &mut PassReport,
    ) -> Result<(), StepError> {
        let Some(manifest) = backend.archive_state(coll.id) else { return Ok(()) };
        let prefix = format!("{cluster}/{}/", coll.id);
        let mut listed = Vec::new();
        let mut after = None;
        loop {
            let page = self.store.run(Op::List { prefix: prefix.clone(), after: after.take() })?;
            let Reply::Listing { objects, next } = page else {
                return Err(internal("a listing answered wrong"));
            };
            listed.extend(objects.into_iter().map(|(name, _)| name));
            match next {
                Some(n) => after = Some(n),
                None => break,
            }
        }
        // A purged manifest's objects wait as a tombstone (`delete_dropped`): not garbage.
        let dropped = backend.archive_dropped()?;
        let waiting: Vec<&str> = dropped
            .iter()
            .filter(|(id, _)| *id == coll.id)
            .flat_map(|(_, s)| s.entries.values().map(|e| e.object.as_str()))
            .collect();
        let seen: Vec<(String, i64)> = listed
            .into_iter()
            .filter(|name| !waiting.contains(&name.as_str()))
            .map(|name| {
                let first = *self.seen.entry(name.clone()).or_insert(now_ms);
                (name, first)
            })
            .collect();
        for name in job::garbage(&seen, &manifest, now_ms) {
            self.store.run(Op::Delete { key: name.clone() })?;
            self.seen.remove(&name);
            report.garbage += 1;
        }
        Ok(())
    }
}

fn add(a: &PassReport, b: &PassReport) -> PassReport {
    PassReport {
        frozen: a.frozen + b.frozen,
        files: a.files + b.files,
        rows: a.rows + b.rows,
        bytes: a.bytes + b.bytes,
        released: a.released + b.released,
        removed: a.removed + b.removed,
        garbage: a.garbage + b.garbage,
        cleaned: a.cleaned + b.cleaned,
        waited: a.waited + b.waited,
        store_errors: a.store_errors + b.store_errors,
        dropped: a.dropped + b.dropped,
        tombstones: b.tombstones,
    }
}

/// The job's task on a node with `--archive-url`: a pass every [`ArchiveConfig::every`] until
/// the clients' port stops. A store that cannot be opened is logged once and the task ends.
pub fn run(cfg: &ArchiveConfig, mut backend: ServerBackend, stop: &crate::client_tasks::TaskStop) {
    let mut job = match ArchiveJob::open(cfg) {
        Ok(job) => job,
        Err(e) => {
            crate::log::defer(crate::log::Pending {
                id: 0,
                msg: "The archive's store cannot be opened".to_owned(),
                attr: format!("{{\"error\":{e:?}}}"),
            });
            return;
        }
    };
    while !stop.stopped() {
        stop.pause(cfg.every);
        if stop.stopped() {
            break;
        }
        let now_ms = i64::try_from(crate::clock::wall_ms()).unwrap_or(i64::MAX);
        job.pass(&mut backend, now_ms);
        crate::archive_metrics::record(&job.total);
    }
}

/// The manifest of a collection the tests read.
#[must_use]
pub fn manifest_of(backend: &mut ServerBackend, collection: u32) -> Option<ArchiveState> {
    backend.archive_state(collection)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn read(date: i64, bytes: usize) -> Read {
        Read { key: vec![], doc: vec![0; bytes], date }
    }

    #[test]
    fn a_window_is_cut_by_dates_into_files_that_cover_it_without_a_gap() {
        let docs = vec![read(5, 40), read(1, 40), read(3, 40), read(3, 40), read(9, 40)];
        // Files of at most 60 bytes: one document each, but the two of date 3 stay together.
        let parts = cut_by_dates(docs, (0, 10), 60);
        let windows: Vec<(i64, i64)> = parts.iter().map(|(w, _)| *w).collect();
        assert_eq!(windows, [(0, 3), (3, 5), (5, 9), (9, 10)]);
        let counts: Vec<usize> = parts.iter().map(|(_, d)| d.len()).collect();
        assert_eq!(counts, [1, 2, 1, 1], "documents of one date stay in one file");
        let one = cut_by_dates(Vec::new(), (0, 10), 100);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, (0, 10), "an empty window is one empty file");
    }

    #[test]
    fn spans_are_clipped_to_the_collections_documents() {
        let docs = (vec![1, 0], vec![1, 9]);
        assert_eq!(clip(&(vec![0], vec![]), &docs), Some(docs.clone()));
        assert_eq!(clip(&(vec![1, 5], vec![]), &docs), Some((vec![1, 5], vec![1, 9])));
        assert_eq!(clip(&(vec![2], vec![3]), &docs), None);
    }

    #[test]
    fn spans_open_at_their_end_clip_to_the_other_s_end_and_touching_spans_share_nothing() {
        let open = (vec![1], vec![]);
        assert_eq!(clip(&open, &(vec![0], vec![])), Some((vec![1], vec![])), "both open");
        assert_eq!(clip(&(vec![0], vec![5]), &open), Some((vec![1], vec![5])));
        assert_eq!(clip(&(vec![0], vec![1]), &(vec![1], vec![2])), None, "they only touch");
        assert_eq!(clip(&(vec![3], vec![3]), &(vec![0], vec![])), None, "an empty span");
    }

    fn route(g: u64, start: &[u8], end: &[u8]) -> RouteEntry {
        RouteEntry {
            group: teseladb_types::GroupId(g),
            start: start.to_vec(),
            end: end.to_vec(),
            core: 0,
            voters: Vec::new(),
            generation: 1,
            replica_epoch: 1,
            leader_hint: None,
            moved_ms: 0,
        }
    }

    /// 025 drivers' battery (2-12-2026): a node held a replica of range 34 that applied nothing,
    /// whose leader was on another node. The job asked every range of each partition for its
    /// archive state before looking whether this node led it, the request through that replica
    /// waited 30 s, and every pass of the node ended in `NetworkTimeout`. It now picks the
    /// ranges it leads from its routing table and the local state of its replicas, and asks only
    /// those.
    #[test]
    fn a_pass_asks_only_the_ranges_this_node_leads_and_a_stuck_follower_is_never_asked() {
        let docs = (vec![1, 0], vec![1, 9]);
        let table = vec![
            route(1, &[0], &[1, 2]),
            route(34, &[1, 2], &[1, 5]),
            route(7, &[1, 5], &[1, 8]),
            route(8, &[1, 8], &[]),
            route(9, &[2], &[]),
        ];
        let mut looked = Vec::new();
        let led = led_in(&table, &docs, |r| {
            looked.push(r.group.0);
            r.group.0 != 34
        });
        let groups: Vec<u64> = led.iter().map(|(r, _)| r.group.0).collect();
        assert_eq!(groups, [1, 7, 8], "the stuck follower of 34 is left to its leader's node");
        assert_eq!(looked, [1, 34, 7, 8], "a range outside the documents is not looked at");
        let spans: Vec<Span> = led.into_iter().map(|(_, s)| s).collect();
        assert_eq!(
            spans,
            [(vec![1, 0], vec![1, 2]), (vec![1, 5], vec![1, 8]), (vec![1, 8], vec![1, 9])],
            "each span is clipped to the documents"
        );
    }

    fn collection(id: u32, options: teseladb_bson::Document) -> CollectionEntry {
        CollectionEntry {
            id,
            uuid: [0; 16],
            options: options.to_bytes().expect("options"),
            created_index: 0,
            tenant: 0,
        }
    }

    #[test]
    fn the_job_looks_at_the_documents_of_every_partition_of_a_collection() {
        use teseladb_meta::catalog::PARTITIONS;
        let spread = collection(7, teseladb_bson::Document::new().with(PARTITIONS, 3_i32));
        let spans = partition_documents(&spread).expect("spans");
        let first = teseladb_wire::commands::query::documents_of(&spread);
        assert_eq!(spans.len(), 3, "one span for each partition");
        assert_eq!(spans[0], first, "the first is the collection number's own");
        for (n, span) in (7_u32..).zip(&spans) {
            let alone = collection(n, teseladb_bson::Document::new());
            assert_eq!(span, &teseladb_wire::commands::query::documents_of(&alone), "{n}");
        }
        let single = collection(9, teseladb_bson::Document::new());
        let spans = partition_documents(&single).expect("spans");
        assert_eq!(spans, vec![teseladb_wire::commands::query::documents_of(&single)]);
        let bad = collection(9, teseladb_bson::Document::new().with(PARTITIONS, 0_i32));
        assert!(partition_documents(&bad).is_err(), "a partition count outside 1 to 64");
    }

    #[test]
    fn a_document_larger_than_a_file_is_one_file_alone() {
        let parts = cut_by_dates(vec![read(2, 500), read(4, 10)], (0, 10), 100);
        let windows: Vec<(i64, i64)> = parts.iter().map(|(w, _)| *w).collect();
        assert_eq!(windows, [(0, 4), (4, 10)]);
        // Documents of one date are never cut apart, whatever their size.
        let same = cut_by_dates(vec![read(2, 80), read(2, 80), read(2, 80)], (0, 10), 100);
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].1.len(), 3);
    }

    #[test]
    fn the_reports_of_two_passes_add_up_and_keep_the_later_tombstones() {
        let a = PassReport {
            frozen: 1,
            files: 2,
            rows: 3,
            bytes: 4,
            tombstones: 9,
            ..PassReport::default()
        };
        let b = PassReport {
            frozen: 10,
            files: 20,
            rows: 30,
            bytes: 40,
            tombstones: 1,
            ..PassReport::default()
        };
        let sum = add(&a, &b);
        assert_eq!((sum.frozen, sum.files, sum.rows, sum.bytes), (11, 22, 33, 44));
        assert_eq!(sum.tombstones, 1, "a count of now, not a sum");
    }

    #[test]
    fn a_step_error_reads_as_its_code_name_and_message() {
        let error = internal("the manifest is gone");
        assert_eq!(error.to_string(), "InternalError: the manifest is gone");
        let from: StepError = CommandError::new(INTERNAL_ERROR, "x").into();
        assert!(matches!(from, StepError::Command(_)));
    }
}
