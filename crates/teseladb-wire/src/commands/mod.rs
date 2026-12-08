//! The commands that read and write data and the catalog (FR-006 to FR-008, FR-016 to FR-018,
//! FR-026, FR-027), without I/O: they run against a [`Backend`] that reaches the catalog in
//! Group 0 and the ranges, and keep the node's cursors and sessions in [`NodeSessions`].
//!
//! - [`crud`]: `insert`, `update`, `delete`, `findAndModify` and `bulkWrite`.
//! - [`query`]: `find`, `getMore`, `killCursors`, `count` and `distinct`.
//! - [`catalog`]: `create`, `drop`, `renameCollection`, `collMod`, `listDatabases`,
//!   `listCollections` and `dropDatabase`.
//! - [`session`]: `endSessions`, `refreshSessions`, `killSessions`, `killAllSessions` and
//!   `startSession`.
//! - [`mutation`]: the writes as range mutations, evaluated on the range's leader.
//! - [`registry`]: the cluster's record of sessions, `config.system.sessions`.

pub mod admin;
pub mod agg_memory;
pub mod aggregate;
pub mod api_keys;
pub mod apply_ops;
pub mod args;
pub mod audit;
pub mod auth;
pub mod authorize;
pub mod authz_collections;
pub mod authz_writes;
pub mod balancing;
pub mod batch_bytes;
pub mod capped;
pub mod catalog;
pub mod change_stream;
pub mod change_stream_ddl;
pub mod chunks;
pub mod cluster_admin;
pub mod coll_mod_kinds;
mod command_list;
pub mod embed_health;
pub mod embedding_models;
pub mod embedding_providers;
mod min_max;
pub(crate) use command_list::in_api_v1;
mod coll_stats_shards;
pub mod config_db;
pub mod config_settings;
pub mod context;
pub mod cross_range;
pub mod crud;
pub mod cursor_spill;
pub mod data_distribution;
pub mod diagnostic_data;
pub mod diagnostics;
pub mod durations;
pub mod engines;
pub mod explain;
pub mod fcv;
mod field_names;
pub mod fle;
pub mod fle_write;
pub mod hints;
pub mod hot;
pub mod http_parameters;
pub mod index_build;
pub mod index_maintenance;
pub mod index_mod;
pub mod index_runs;
pub mod index_spec;
pub(crate) mod index_usage;
pub mod indexes;
pub mod js;
pub mod kinds;
pub mod list_catalog;
pub mod local_db;
pub mod lock_wait;
pub mod maintenance;
pub mod mapreduce;
pub mod move_collection;
pub mod mutation;
pub mod names;
pub mod near_find;
pub mod oplog;
pub mod out_merge;
pub mod parameters;
pub mod partial_filter;
pub mod placement;
pub(crate) mod plan_cache;
pub(crate) mod plan_exec;
pub(crate) mod plan_fetch;
pub(crate) mod plan_hash;
pub mod presentation;
pub mod primaries;
pub mod profile;
pub mod pushed_filter;
pub mod query;
pub mod query_analysis;
pub mod query_settings;
pub mod query_shape;
pub mod query_stats;
pub mod range_stats;
pub mod registry;
pub mod replset;
pub(crate) mod rerank;
pub mod reshard;
pub mod roles;
pub mod router_info;
pub mod search_graphs;
pub mod search_indexes;
pub mod search_ops;
pub mod search_read_at;
pub mod search_recall;
pub mod server_params;
pub mod session;
pub mod shard_key_analysis;
mod shard_rekey;
pub mod sharding;
pub mod shards;
pub mod sort;
pub mod sql;
pub mod sql_schema;
pub mod status;
pub mod tenants;
pub mod text_search;
pub mod timeseries;
pub mod timeseries_catalog;
pub mod timeseries_filter;
pub mod timeseries_range;
pub mod ttl;
pub mod txn;
mod txn_buffer;
pub mod txn_concern;
pub mod txn_ddl;
pub mod txn_stats;
pub mod users;
pub mod users_info;
pub mod uuid;
pub mod validate;
pub mod views;
pub mod write_block;
pub mod zones;

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use teseladb_auth::privileges::Privilege;
use teseladb_auth::users::{RoleName, User, UserName};
use teseladb_bson::{Document, Value};
use teseladb_meta::catalog::{CatalogCommand, CollectionEntry, Namespace};
use teseladb_meta::indexes::{IndexCommand, IndexEntry};
use teseladb_meta::security::{Principal, SecurityError, SecurityOp};
use teseladb_range::ack::WriteConcern;
use teseladb_range::read::ReadConcern;
use teseladb_session::cursor::{CURSOR_TIMEOUT_MS, CursorTable};
use teseladb_session::retry::StatementKey;
use teseladb_session::session::{SESSION_TIMEOUT_MS, SessionTable};

use crate::error::CommandError;
use crate::failpoint::FailPoint;

/// What a read of a span gives: `(key, document)` in key order.
pub type Rows = Vec<(Vec<u8>, Vec<u8>)>;

pub use index_runs::{EntryKeys, Run, RunsOutcome, index_runs};
pub use plan_fetch::Fetched;

/// What [`Backend::scan_matching`] read.
#[derive(Debug, Default)]
pub struct Matching {
    /// The documents the filter accepted, in key order.
    pub rows: Rows,
    /// For each of them, how many documents the scan had examined when it took it.
    pub seen: Vec<usize>,
    /// Documents examined.
    pub examined: usize,
    /// Where the scan goes on when it stopped at its number of documents; `None` at the end.
    pub next: Option<Vec<u8>>,
}

/// What the cores that own the ranges of a span gave for a [`Backend::scatter_groups`] (010
/// FR-034): the partial groups of each part of the span, in key order, and the documents they
/// examined.
#[derive(Debug, Default)]
pub struct Scattered {
    /// The partial groups of each part, in key order.
    pub parts: Vec<teseladb_exec::pipeline::PartialGroups>,
    /// Documents examined.
    pub examined: usize,
}

/// What the cores gave for a [`Backend::scatter_groups_runs`] (010 FR-034).
#[derive(Debug)]
pub enum RunsFold {
    /// The partial groups of every span.
    Folded(Scattered),
    /// A span held more documents than its cap, and its cores left it.
    Left,
    /// A core declined or a range moved, as in any split run.
    Declined,
}

/// The most documents a scan hands its filter at once: a batch of the register machine
/// (010 FR-028).
pub const SCAN_BATCH: usize = teseladb_mql::vm::BATCH;

/// The signal of a collection's multikey marks ([`Backend::marks_signal`]): each range that holds
/// marks of its partitions, with the last of its entries that wrote one.
pub type MarksSignal = Vec<(u64, u64)>;

/// The filter of a scan (010 FR-027, FR-028): it takes the documents of a batch, at most
/// [`SCAN_BATCH`] in key order, and gives the bits of those it keeps (bit `i` for the document
/// at `i`).
pub type Keep<'k> = dyn FnMut(&[&[u8]]) -> u64 + 'k;

/// `[start, end)` in each partition, when its keys are those of a collection spread over several
/// (003 FR-012, D-186): what a read of them goes to.
pub fn partition_spans<B: Backend + ?Sized>(
    backend: &mut B,
    start: &[u8],
    end: &[u8],
) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    let word = |i: usize| Some(u32::from_be_bytes(start.get(i..i + 4)?.try_into().ok()?));
    if start.first() != Some(&teseladb_keys::space::DATA) {
        return None;
    }
    let parts = backend.partitions_at(word(1)?, word(5)?)?;
    (parts.count() > 1).then(|| parts.spans(start, end)).flatten()
}

/// [`Backend::scan_matching`] by a plain scan: every document is read, then filtered a batch at
/// a time.
pub fn matching_by_scan<B: Backend + ?Sized>(
    backend: &mut B,
    (start, end): (&[u8], &[u8]),
    examine: usize,
    concern: ReadConcern,
    keep: &mut Keep<'_>,
) -> Result<Matching, CommandError> {
    let read = backend.scan(start, end, examine, concern)?;
    let mut out = Matching { examined: read.len(), ..Matching::default() };
    if read.len() >= examine {
        out.next = read.last().map(|(k, _)| [k.as_slice(), &[0]].concat());
    }
    let mut seen = 0;
    let mut rows = read.into_iter();
    loop {
        let batch: Rows = rows.by_ref().take(SCAN_BATCH).collect();
        if batch.is_empty() {
            return Ok(out);
        }
        let docs: Vec<&[u8]> = batch.iter().map(|(_, d)| d.as_slice()).collect();
        let kept = keep(&docs);
        for (l, row) in batch.into_iter().enumerate() {
            seen += 1;
            if (kept >> l) & 1 == 1 {
                out.seen.push(seen);
                out.rows.push(row);
            }
        }
    }
}

/// A span of keys `[start, end)` a read takes at most `limit` documents of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// Its first key.
    pub start: Vec<u8>,
    /// The key after its last.
    pub end: Vec<u8>,
    /// The most documents it gives.
    pub limit: usize,
    /// From its last key down, those nearest `end` first (H-003).
    pub backward: bool,
}

/// A write for the range: its keys, the encoded [`mutation::Bound`], its statement and its write
/// concern.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteOp {
    /// Distinct keys the write latches.
    pub keys: Vec<Vec<u8>>,
    /// The encoded [`mutation::Bound`].
    pub mutation: Vec<u8>,
    /// The statement of a retryable write.
    pub dedup: Option<StatementKey>,
    /// Write concern.
    pub wc: WriteConcern,
}

/// What a read of a write's keys across ranges gives: the mark it read at and, for each key, its
/// value type and value (`None` without one).
pub type Versions = (teseladb_hlc::Hlc, Vec<Option<(u8, Vec<u8>)>>);

/// What the LDAP server answered to a PLAIN login (013 FR-025, FR-026).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LdapLogin {
    /// A wrong password, or a user the LDAP server does not know.
    Refused,
    /// Logged in; the roles are those of the user's document in `$external`.
    LoggedIn,
    /// Logged in with the roles of its LDAP groups (`security.ldap.authz.queryTemplate`): each
    /// group's DN, a role of `admin`.
    Authorized(Vec<RoleName>),
}

/// What a change stream read of an interval: the versions up to the resolved mark, and the mark.
pub type ChangeBatch = (Vec<teseladb_range::changes::Versioned>, teseladb_hlc::Hlc);

/// What a change stream reads of the catalog changes after a mark (014 FR-014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdlBatch {
    /// The changes above the mark, oldest first.
    pub records: Vec<teseladb_meta::ddl_log::DdlRecord>,
    /// At or below this mark the changes are no longer complete.
    pub floor: teseladb_hlc::Hlc,
    /// No change at or below this mark appears later.
    pub resolved: teseladb_hlc::Hlc,
}

/// What one range of an interval gives after a mark (011 FR-009): its bounds within the
/// interval, its versions up to its resolved mark and that mark.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeBatch {
    /// First key of the range within the interval.
    pub start: Vec<u8>,
    /// End of the range within the interval (exclusive).
    pub end: Vec<u8>,
    /// Its versions after the mark, up to `resolved`.
    pub rows: Vec<teseladb_range::changes::Versioned>,
    /// The range's resolved mark: no version at or below it appears later.
    pub resolved: teseladb_hlc::Hlc,
}

/// A query text the coordinator embeds (026 FR-039, FR-040).
#[derive(Clone, Copy, Debug)]
pub struct QueryToEmbed<'a> {
    /// The tenant of the command: the cache of embedded queries keeps each tenant's apart.
    pub tenant: u32,
    /// The models the index pins, one per distinct model of its fields (FR-017).
    pub pins: &'a [teseladb_meta::indexes::SearchModelPin],
    /// The automatic embedding field the text is read against.
    pub field: &'a teseladb_search::definition::AutoEmbedField,
    /// The text, whole.
    pub text: &'a teseladb_search::query::vector_search::QueryText,
}

/// The vector of a query text.
#[derive(Clone, Debug, PartialEq)]
pub struct EmbeddedQuery {
    /// The vector, of the field's dimensions.
    pub vector: Vec<f32>,
    /// Whether the core's cache of embedded queries gave it (`cacheHit` of `explain`).
    pub cache_hit: bool,
}

/// What a backend that embeds the documents of a search index hands its indexer for one batch of versions (026
/// FR-028, FR-031): an [`EmbedSource`](teseladb_search::embed_source::EmbedSource) seen through a trait object, whose
/// jobs live as long as the models (`'m`) they read.
pub trait DocumentEmbedder<'m> {
    /// A job for `field`, with the model the field names.
    fn job(
        &mut self,
        field: &teseladb_search::definition::AutoEmbedField,
    ) -> Box<dyn teseladb_search::embed_source::EmbedJob + 'm>;
    /// The tokens a step reads at most.
    fn step_tokens(&self) -> u32;
    /// The tenant's `maxPassagesPerIndex` (026 FR-071); `None` for no limit.
    fn passage_cap(&self) -> Option<u64>;
    /// The tokens one batch may embed, from the tenant's `embedTokensPerSecond` (026 FR-071); `None` for no limit.
    fn token_room(&self) -> Option<u64>;
    /// The tokens one batch embedded, which the tenant's `embedTokensPerSecond` counts (026 FR-071).
    fn spent(&mut self, tokens: u64);
}

impl<'m, S> DocumentEmbedder<'m> for S
where
    S: teseladb_search::embed_source::EmbedSource,
    S::Job: 'm,
{
    fn job(
        &mut self,
        field: &teseladb_search::definition::AutoEmbedField,
    ) -> Box<dyn teseladb_search::embed_source::EmbedJob + 'm> {
        Box::new(teseladb_search::embed_source::EmbedSource::job(self, field))
    }

    fn step_tokens(&self) -> u32 {
        teseladb_search::embed_source::EmbedSource::step_tokens(self)
    }

    fn passage_cap(&self) -> Option<u64> {
        teseladb_search::embed_source::EmbedSource::passage_cap(self)
    }

    fn token_room(&self) -> Option<u64> {
        teseladb_search::embed_source::EmbedSource::token_room(self)
    }

    fn spent(&mut self, tokens: u64) {
        teseladb_search::embed_source::EmbedSource::spent(self, tokens);
    }
}

/// What applies one batch of versions to the segments of an index with automatic embedding fields, with the embedder
/// the backend gives it (`None`: the backend embeds nothing, and the segments take the batch without vectors).
pub type ApplyEmbedded<'a> =
    dyn FnMut(Option<&mut dyn DocumentEmbedder<'_>>) -> Result<(), CommandError> + 'a;

/// What the commands need from the node: Group 0's catalog, the ranges and the cluster time.
/// The server's implementation finds the leaders and forwards; errors come translated.
pub trait Backend {
    /// The collection of `ns`, as the node's copy of Group 0 has it.
    fn collection(&mut self, ns: &Namespace) -> Result<Option<CollectionEntry>, CommandError>;
    /// Every collection.
    fn collections(&mut self) -> Result<Vec<(Namespace, CollectionEntry)>, CommandError>;
    /// The databases of the catalog, with or without collections (D-077), in the order they were
    /// added.
    fn databases(&mut self) -> Result<Vec<String>, CommandError>;
    /// The mark of the Group 0 entry that added database `db`, if the node's copy knows it
    /// (008 FR-012).
    fn database_mark(&mut self, db: &str) -> Result<Option<teseladb_hlc::Hlc>, CommandError>;
    /// The dictionary of field names of collection `collection` (003 FR-022), as the node's copy
    /// of Group 0 has it; `None` while it has none.
    fn field_numbers(
        &mut self,
        collection: u32,
    ) -> Option<std::sync::Arc<teseladb_keys::fields::FieldNumbers>> {
        let _ = collection;
        None
    }
    /// Runs a catalog command in Group 0 and waits until this node's copy applied it.
    fn catalog_write(
        &mut self,
        cmd: CatalogCommand,
    ) -> Result<Option<CollectionEntry>, CommandError>;
    /// The secondary indexes of collection `collection`, as the node's copy of Group 0 has them
    /// (009).
    fn indexes(&mut self, collection: u32) -> Result<Vec<IndexEntry>, CommandError>;
    /// The search indexes of collection `collection`, by name, as the node's copy of Group 0 has
    /// them (011).
    fn search_indexes(
        &mut self,
        collection: u32,
    ) -> Result<Vec<teseladb_meta::indexes::SearchIndexEntry>, CommandError>;
    /// Runs a change of the secondary indexes in Group 0 and waits until this node's copy
    /// applied it (009).
    fn index_write(&mut self, cmd: IndexCommand) -> Result<(), CommandError>;
    /// Runs a write; the mutation's encoded result.
    fn write(&mut self, op: WriteOp) -> Result<Vec<u8>, CommandError>;
    /// Writes `ops`, which do not depend on each other (the parts of an unordered insert in the
    /// partitions of a collection, D-186), each as [`Backend::write`] does: a backend that can
    /// sends them all before it waits for any answer. By default one after the other.
    fn write_all(&mut self, ops: Vec<WriteOp>) -> Vec<Result<Vec<u8>, CommandError>> {
        ops.into_iter().map(|op| self.write(op)).collect()
    }
    /// The encoded result of `op` answered without its range's core, when its keys have no
    /// version and it changes nothing (005 FR-030); `None` when it goes as a [`Backend::write`].
    /// It has no default: a backend that wraps another forwards it, or the shortcut is lost.
    fn write_unchanged(&mut self, op: &WriteOp) -> Option<Vec<u8>>;
    /// Starts the statements of a command of several outside a transaction (005 FR-036): from
    /// now on the backend keeps the entry of each write for [`Backend::statement_barrier`].
    /// `false` when its writes take no barrier (a transaction's are its intents), and each one
    /// waits for its own write concern.
    fn begin_statements(&mut self) -> bool;
    /// The barrier of the writes since [`Backend::begin_statements`], which it ends: once it
    /// returns `Ok`, each of them is confirmed at `wc`. A write the leader of its range no
    /// longer holds fails it with `InterruptedDueToReplStateChange`; a `wc` above the replicas
    /// of a range fails it with `UnsatisfiableWriteConcern` once the writes are confirmed at
    /// `w: "majority"`.
    fn statement_barrier(&mut self, wc: WriteConcern) -> Result<(), CommandError>;
    /// The newest committed versions of `keys` (value type and value, `None` without one) and a
    /// mark at which they are all current: what a write that spans ranges evaluates with
    /// (009 FR-003).
    fn read_versions(&mut self, keys: &[Vec<u8>]) -> Result<Versions, CommandError>;
    /// The newest committed value of each of `keys`, `None` without one, with every write
    /// already answered: what [`Backend::read_versions`] gives without the types and without a
    /// mark, for a caller that only asks whether they are there (the result an earlier send of
    /// a retryable write left across ranges, 009 FR-003). By default it reads the versions; a
    /// backend may read the values where its connection runs.
    fn read_values(&mut self, keys: &[Vec<u8>]) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        let (_, versions) = self.read_versions(keys)?;
        Ok(versions.into_iter().map(|v| v.map(|(_, value)| value)).collect())
    }
    /// Writes `writes` as one internal transaction of 008 that reads at `read_ts`, as
    /// transaction `txn` or a new one: all or nothing. A version committed after `read_ts` on
    /// one of the keys is `WriteConflict`. Its commit mark.
    fn transact(
        &mut self,
        read_ts: teseladb_hlc::Hlc,
        writes: Vec<(Vec<u8>, teseladb_range::intents::IntentOp)>,
        txn: Option<teseladb_range::intents::TxnId>,
    ) -> Result<teseladb_hlc::Hlc, CommandError>;
    /// The range that holds `key`, for the coordinator of a client transaction (008), if the
    /// node knows one.
    fn txn_route(&self, key: &[u8]) -> Option<teseladb_types::GroupId>;
    /// Every range the node knows, each with a key it holds, for the recovery of the decision
    /// of a transaction that committed in one phase (008 FR-022); none by default.
    fn txn_ranges(&self) -> Vec<(teseladb_types::GroupId, Vec<u8>)> {
        Vec::new()
    }
    /// What the state of a client transaction may take in its coordinator's memory before it
    /// fails with `TransactionTooLarge` (008 FR-010).
    fn txn_memory_budget(&self) -> usize;
    /// Waits a pause before the coordinator of a client transaction asks again (008): `false`
    /// once the operation's deadline passed.
    fn txn_pause(&mut self) -> bool;
    /// Waits until the wall clock ([`Backend::wall_ms`]) reaches `until_ms`, for a commit that
    /// answers once the clock is at its mark (008 FR-008): `false` once the operation's deadline
    /// passed.
    fn txn_wait_clock(&mut self, until_ms: u64) -> bool;
    /// Waits a pause before a command looks again for what it waits for (an `awaitData` cursor,
    /// 015): `false` once the operation's deadline passed.
    fn pause(&mut self) -> bool {
        self.txn_pause()
    }
    /// Lets go of the indexes the running operation read ([`Backend::indexes`]), which a node pins until the
    /// operation ends or changes them (009 FR-006): a command that waits for another request's index build holds
    /// none while it waits, or that build's next change of the indexes waits for it and neither ends (F020). The
    /// command reads the indexes again before it writes with them. Nothing by default.
    fn release_index_reads(&mut self) {}
    /// Runs `work`, long work on data it owns (a search index's segments written as their file, 026 FR-028), where
    /// it does not hold the shard's core, and returns once it ended: a node hands it to its threads that are not
    /// shards while the shard runs its other work. Here it runs at once.
    fn off_shard(&mut self, work: Box<dyn FnOnce() + Send>) {
        work();
    }
    /// The error that stops the running operation now, if any: its `maxTimeMS` passed or it was
    /// killed (006 FR-012). Work that touches no storage, such as the stages of an aggregation in
    /// memory, asks it as it goes; a backend without a running operation never stops one. A node
    /// gives its shard back here once the engine asks for it (005 FR-035): what asks is long
    /// work on the connection's thread.
    fn interrupted(&self) -> Result<(), crate::error::CommandError> {
        Ok(())
    }
    /// Sends request `op` of a client transaction to range `g` and waits for its answer, until
    /// the operation's deadline (008).
    fn txn_send(
        &mut self,
        g: teseladb_types::GroupId,
        op: teseladb_range::host::TxnOp,
    ) -> Result<teseladb_range::host::Reply, teseladb_range::host::RangeError>;
    /// Reads `key` at mark `at` with what the reader knows about transactions (`view`: its own
    /// transaction, whose intents it reads, and those it learned about): its value type and
    /// value, `None` without one (008 FR-003).
    fn txn_get(
        &mut self,
        key: &[u8],
        at: teseladb_hlc::Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Option<(u8, Vec<u8>)>, CommandError>;
    /// Reads at most `limit` documents of `[start, end)` in key order at mark `at` with `view`,
    /// as [`Backend::txn_get`] reads one (008 FR-003).
    fn txn_scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: teseladb_hlc::Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError>;

    /// [`Backend::txn_scan`] from the last key down (H-003); by default, in key order and the
    /// last documents kept.
    fn txn_scan_back(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: teseladb_hlc::Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let mut rows = self.txn_scan(start, end, usize::MAX, at, view, uncertain_to)?;
        rows.reverse();
        rows.truncate(limit);
        Ok(rows)
    }
    /// Reads each of `keys` as [`Backend::txn_get`] reads it, all at mark `at`: a backend that
    /// can send the reads together answers them in one round instead of one round each
    /// (017 SC-002).
    fn txn_gets(
        &mut self,
        keys: &[Vec<u8>],
        at: teseladb_hlc::Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<Option<(u8, Vec<u8>)>>, CommandError> {
        keys.iter().map(|k| self.txn_get(k, at, view, uncertain_to)).collect()
    }
    /// The document stored at each of `keys`, read as [`Backend::txn_scan`] reads `[key, key ‖
    /// 0)` with a limit of one, all at mark `at`; together when the backend can (017 SC-002).
    fn txn_points(
        &mut self,
        keys: &[Vec<u8>],
        at: teseladb_hlc::Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            let rows = self.txn_scan(k, &point_end(k), 1, at, view, uncertain_to)?;
            out.push(rows.into_iter().next().map(|(_, v)| v));
        }
        Ok(out)
    }
    /// The document stored at each of `keys`, as [`Backend::scan`] reads `[key, key ‖ 0)` with a
    /// limit of one; a transaction's backend reads them together at its mark (017 SC-002).
    fn points(
        &mut self,
        keys: &[Vec<u8>],
        concern: ReadConcern,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            let rows = self.scan(k, &point_end(k), 1, concern)?;
            out.push(rows.into_iter().next().map(|(_, v)| v));
        }
        Ok(out)
    }
    /// The fewest voters of the ranges that hold `[start, end)`: what a `commitQuorum` may ask
    /// of them (009 FR-006).
    fn voters(&mut self, start: &[u8], end: &[u8]) -> Result<usize, CommandError>;
    /// The running operation ended: what it read of the catalog no longer holds back the
    /// changes of the indexes (009 FR-006). Every backend says what it does, so that a wrapper
    /// cannot drop the call.
    fn end_operation(&mut self);
    /// The plan a read of the running operation ran (`planSummary`, `execStats` and the hashes
    /// of its shape), for the profiler (010 FR-015). Every backend says what it does, so that a
    /// wrapper cannot drop the call.
    fn note_plan(&mut self, plan: Document);
    /// [`Backend::note_plan`] of a report built only if something reads it (H-035). It has no
    /// default, so that a wrapper cannot drop it.
    fn note_plan_lazy(&mut self, plan: crate::ops::PendingPlan);
    /// What the running operation has examined so far, for `$queryStats` (010 FR-023). Every
    /// backend says what it does, so that a wrapper cannot drop the call.
    fn op_reads(&mut self) -> crate::ops::OpReads;
    /// `docs` documents a scan read and did not look at (it stopped at its limit): they leave
    /// the documents the operation examined (`docsExamined`, H-012). It has no default, so that a
    /// wrapper cannot drop it.
    fn not_examined(&mut self, docs: u64);
    /// The client metadata of the running operation's connection, for `$queryStats`.
    fn op_client(&mut self) -> Option<Document>;
    /// The plan the running operation noted ([`Backend::note_plan`]), for `$queryStats`.
    fn op_plan(&mut self) -> Option<Document>;
    /// Raises (`on`) or lifts the write fence of `[start, end)` on every range of it (018 FR-002,
    /// `teseladb_range::fence`): from then on those ranges refuse the writes and intents of the
    /// span with `StaleConfig`. The highest mark of the `Fence` entries: every write the ranges
    /// took in the span before them is at or below it.
    fn fence(
        &mut self,
        start: &[u8],
        end: &[u8],
        on: bool,
    ) -> Result<teseladb_hlc::Hlc, CommandError>;
    /// What a change stream reads of `[start, end)` after mark `from` (014 FR-003, FR-004): the
    /// versions of every range of the interval up to the lowest resolved mark of those ranges,
    /// and that mark, below which no version appears later.
    fn changes(
        &mut self,
        start: &[u8],
        end: &[u8],
        from: teseladb_hlc::Hlc,
    ) -> Result<ChangeBatch, CommandError>;
    /// The catalog changes Group 0 recorded above mark `from` (014 FR-014), as the node's copy has
    /// them, with the mark up to which that copy is complete.
    fn catalog_changes(&mut self, from: teseladb_hlc::Hlc) -> Result<DdlBatch, CommandError>;

    /// [`Backend::changes`] range by range, each up to its own resolved mark, for the search
    /// indexes' segments (011 FR-009, FR-013). With `at`, the mark a search waits for (FR-010),
    /// a range whose closed marks are behind it reads up to it as a read at that mark. A backend
    /// of one range gives the interval as one.
    fn range_changes(
        &mut self,
        start: &[u8],
        end: &[u8],
        from: teseladb_hlc::Hlc,
        at: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<RangeBatch>, CommandError> {
        let _ = at;
        let (rows, resolved) = self.changes(start, end, from)?;
        Ok(vec![RangeBatch { start: start.to_vec(), end: end.to_vec(), rows, resolved }])
    }
    /// Whether this node holds, with its data, a replica of a range with keys in `[start, end)`
    /// (an empty `end`: up to the end of the keys). The builder of the search indexes builds over a
    /// collection only then (026 FR-035): a node that joins holds no data until a snapshot brings
    /// it, with the segments of the indexes, and a build before it would embed every document
    /// again. A backend without ranges holds every key.
    fn holds_data_in(&mut self, start: &[u8], end: &[u8]) -> bool {
        let _ = (start, end);
        true
    }
    /// The nodes with a replica of a range with keys in `[start, end)` (an empty `end`: up to the end of the keys), as
    /// this node's routes know them: those that serve the search indexes over those keys (026 FR-033). A backend
    /// without ranges is the only node that serves them.
    fn data_nodes_in(&mut self, start: &[u8], end: &[u8]) -> Vec<u64> {
        let _ = (start, end);
        vec![self.node()]
    }
    /// The ranges as this node's router knows them (018 FR-004, FR-006); none by default.
    fn route_entries(&mut self) -> Result<Vec<teseladb_router::table::RouteEntry>, CommandError> {
        Ok(Vec::new())
    }
    /// The live bytes of range `e` as its state machine keeps them (007 FR-005, D-068), without
    /// reading its data (018 FR-017); a backend without that count weighs the stored bytes of its
    /// bounds.
    fn range_live_bytes(
        &mut self,
        e: &teseladb_router::table::RouteEntry,
    ) -> Result<u64, CommandError> {
        self.stored_bytes(&e.start, &e.end)
    }
    /// Sends Group 0 an order on a range (`SplitRange`, `MergeRanges`, `SetReplicas`,
    /// `SetLeaderHint`) for the chunk commands (018 FR-004).
    fn range_order(
        &mut self,
        _cmd: teseladb_meta::command::Group0Command,
    ) -> Result<(), CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node cannot change the ranges",
        ))
    }
    /// Reads at most `limit` documents of `[start, end)` in key order: `(key, document)`.
    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError>;
    /// As [`Backend::scan`], for a reader that goes on from the last key it is given until it is
    /// given none: it may give fewer than `limit` documents while the interval holds more, and
    /// gives none only when it holds none. A collection spread over partitions is then read a
    /// share of `limit` in each one, instead of `limit` in every one to give `limit` in all
    /// (D-186): the build of an index read its collection that way once for each partition.
    fn scan_some(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        self.scan(start, end, limit, concern)
    }
    /// Examines at most `examine` documents of `[start, end)` in key order and gives those
    /// `keep` accepts, handing it the documents a batch at a time (010 FR-027, FR-028). A
    /// backend that can evaluates `keep` on the stored bytes and copies only what it accepts;
    /// by default it reads them all and filters. A backend whose storage keeps zone maps passes
    /// over, unread and unexamined, the blocks for which `block` says no document of theirs can
    /// be accepted (004 FR-039). `sent` is the filter in BSON when the node that holds the
    /// documents may evaluate it alone ([`pushed_filter::sendable`], 010 FR-027): a backend whose
    /// ranges live on other nodes sends it to their leaders, which give back only what it keeps.
    fn scan_matching(
        &mut self,
        start: &[u8],
        end: &[u8],
        examine: usize,
        concern: ReadConcern,
        keep: &mut Keep<'_>,
        _block: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
        _sent: Option<&[u8]>,
    ) -> Result<Matching, CommandError> {
        matching_by_scan(self, (start, end), examine, concern, keep)
    }
    /// Runs `program` (the `$match`es and the partial `$group` of an aggregation) over the
    /// documents of `[start, end)` on the cores that own its ranges, all at once, each giving
    /// back only its partial groups (010 FR-034). `None` when the span is not held by several
    /// ranges this node leads, a core declined or a range moved: the caller then reads the
    /// documents and runs the pipeline itself. By default it never does.
    fn scatter_groups(
        &mut self,
        _span: (&[u8], &[u8]),
        _program: &std::sync::Arc<teseladb_exec::pipeline::Program>,
        _concern: ReadConcern,
    ) -> Result<Option<Scattered>, CommandError> {
        Ok(None)
    }
    /// [`Backend::scatter_groups`] over several spans at once (the partitions of a collection,
    /// D-186): their parts all start before any is awaited. By default one span after the other.
    fn scatter_groups_spans(
        &mut self,
        spans: &[(Vec<u8>, Vec<u8>)],
        program: &std::sync::Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<Option<Scattered>, CommandError> {
        let mut all = Scattered::default();
        for (s, e) in spans {
            let Some(part) = self.scatter_groups((s, e), program, concern)? else {
                return Ok(None);
            };
            all.parts.extend(part.parts);
            all.examined += part.examined;
        }
        Ok(Some(all))
    }
    /// Whether this command's reads may fold the spans of an index scan's document keys on the
    /// cores ([`Backend::scatter_groups_runs`]): asked before the entries are read, since a
    /// read that never does would read them twice. By default it never does.
    fn folds_runs(&self) -> bool {
        false
    }
    /// [`Backend::scatter_groups_spans`] over the spans of the document keys of an index scan
    /// (010 FR-034), each with the most documents its cores may examine ([`Run::most`]): the
    /// cores of a span that holds more leave it ([`RunsFold::Left`]).
    fn scatter_groups_runs(
        &mut self,
        _runs: &[Run],
        _program: &std::sync::Arc<teseladb_exec::pipeline::Program>,
        _concern: ReadConcern,
    ) -> Result<RunsFold, CommandError> {
        Ok(RunsFold::Declined)
    }
    /// [`Backend::scatter_groups_runs`] without the entries read before (010 FR-034): `spans`
    /// are intervals of the keys of one index, and the core of each reads the entries its
    /// interval holds, finds the span of their documents with `keys` ([`EntryKeys::span_of`])
    /// and folds it under its cap, all in one trip. It declines as any split run, and when an
    /// interval is not in one range this node leads, holds more entries than
    /// [`EntryKeys::most`] or its documents are not in its range. By default it declines.
    fn scatter_groups_index(
        &mut self,
        _spans: &[(Vec<u8>, Vec<u8>)],
        _keys: &EntryKeys,
        _program: &std::sync::Arc<teseladb_exec::pipeline::Program>,
        _concern: ReadConcern,
    ) -> Result<RunsFold, CommandError> {
        Ok(RunsFold::Declined)
    }
    /// The documents stored at `keys`, an index scan's entries, read together (010 FR-027): a
    /// backend whose ranges live on several nodes groups them by range and asks each leader for
    /// its batch at once. `filter` is the scan's residual filter in BSON when the leader may
    /// evaluate it alone ([`pushed_filter::sendable`]); the leader then says which documents it
    /// kept and which it refused. `None` when the backend reads key by key, and the caller reads
    /// each document with [`Backend::scan`]. By default it never reads them together.
    fn fetch_documents(
        &mut self,
        _keys: &[Vec<u8>],
        _filter: Option<&[u8]>,
        _concern: ReadConcern,
    ) -> Result<Option<Vec<Fetched>>, CommandError> {
        Ok(None)
    }
    /// The live documents of collection `collection` of tenant `tenant`, added up from the counts
    /// its ranges keep (007 FR-039), when every one of them is exact; `None` when one is
    /// estimated or the backend keeps none, and the caller counts by reading.
    fn doc_count(&mut self, _tenant: u32, _collection: u32) -> Result<Option<u64>, CommandError> {
        Ok(None)
    }
    /// The live documents of collection `coll` (tenant and number) in `span` of its documents,
    /// with their bytes of BSON and of keys, added up from the counts its ranges keep (007
    /// FR-039, `collStats`); `None` when a range's counts or their bytes are estimated or the
    /// backend keeps none, and the caller reads the documents. `span` covers whole ranges.
    fn doc_tally(
        &mut self,
        _coll: (u32, u32),
        _span: (&[u8], &[u8]),
    ) -> Result<Option<(u64, u64, u64)>, CommandError> {
        Ok(None)
    }
    /// Reads at most `limit` documents of `[start, end)` from the last key down: those nearest
    /// `end` first (H-003). A backend without a backward read reads the interval in key order and
    /// keeps its last documents.
    fn scan_back(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let mut rows = self.scan(start, end, usize::MAX, concern)?;
        rows.reverse();
        rows.truncate(limit);
        Ok(rows)
    }
    /// Brings this node's copy of Group 0 up to every change committed before the call, so that a read of
    /// users and roles after it sees what any node wrote (013 T058). A backend with a single copy has
    /// nothing to wait for.
    fn catalog_barrier(&mut self) -> Result<(), CommandError> {
        Ok(())
    }
    /// How many partitions a new collection is spread over (003 FR-012, D-186): one per core of
    /// the node once every node reads them; by default one.
    fn new_partitions(&mut self) -> u8 {
        1
    }
    /// The partitions of the collection that collection number `number` of tenant `tenant`
    /// belongs to, when it is spread over several (003 FR-012, D-186): a read of its keys goes
    /// to each of them. By default no collection is.
    fn partitions_at(
        &mut self,
        _tenant: u32,
        _number: u32,
    ) -> Option<teseladb_keys::partition::Partitions> {
        None
    }
    /// The signal of the multikey marks of the collection with first number `collection` (010
    /// FR-037): for each range that holds marks of its partitions, the range and the last of its
    /// entries that wrote one. While it is the same, no mark of the collection was written, so
    /// the marks read after asking for it are still its marks. `None` when the backend cannot
    /// tell (it is the default): the marks are then read each time.
    fn marks_signal(&mut self, _tenant: u32, _collection: u32) -> Option<MarksSignal> {
        None
    }
    /// Reads `spans` as [`Backend::scan`] reads each, in their order. A node sends them to their
    /// ranges at once and then takes the answers, instead of one trip after the other.
    fn scan_spans(
        &mut self,
        spans: &[Span],
        concern: ReadConcern,
    ) -> Result<Vec<Rows>, CommandError> {
        spans
            .iter()
            .map(|s| match s.backward {
                true => self.scan_back(&s.start, &s.end, s.limit, concern),
                false => self.scan(&s.start, &s.end, s.limit, concern),
            })
            .collect()
    }
    /// Bytes of the keys and documents stored in `[start, end)`, read in chunks of
    /// [`query::SCAN_CHUNK`].
    fn stored_bytes(&mut self, start: &[u8], end: &[u8]) -> Result<u64, CommandError> {
        let mut next = start.to_vec();
        let mut total = 0u64;
        loop {
            let rows = self.scan(&next, end, query::SCAN_CHUNK, ReadConcern::Local)?;
            let short = rows.len() < query::SCAN_CHUNK;
            for (key, doc) in &rows {
                total += (key.len() + doc.len()) as u64;
            }
            match rows.last() {
                Some((key, _)) if !short => {
                    next = key.clone();
                    next.push(0);
                }
                _ => return Ok(total),
            }
        }
    }
    /// Kills the sessions of `scope` and their cursors on the other nodes of the cluster; a node
    /// alone has none.
    fn kill_everywhere(&mut self, _scope: &session::KillScope) -> Result<(), CommandError> {
        Ok(())
    }
    /// The operations in progress on the other nodes of the cluster, as `currentOp` describes
    /// them ([`admin::node_operations`], 010 T033); a node alone has no others.
    fn other_operations(&mut self) -> Result<Vec<Document>, CommandError> {
        Ok(Vec::new())
    }
    /// The documents of collection `coll` of `config` that the node generates from its copy of
    /// Group 0 (007 FR-017, [`config_db`]); a backend without a cluster has none.
    fn config_documents(&mut self, _coll: &str) -> Result<Vec<Document>, CommandError> {
        Ok(Vec::new())
    }
    /// Changes documents of `config.settings` in Group 0 together (007 FR-017,
    /// [`config_settings`]); `Ok(false)` if one of them is no longer as it was read. A backend
    /// without a cluster keeps no settings.
    fn config_settings_write(
        &mut self,
        _writes: Vec<config_settings::SettingsWrite>,
    ) -> Result<bool, CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node keeps no cluster settings",
        ))
    }
    /// The Group 0 settings whose key starts with `prefix` (018: the zones,
    /// `teseladb_meta::zones`); a backend without a cluster keeps none.
    fn group0_settings(
        &mut self,
        _prefix: &[u8],
    ) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, CommandError> {
        Ok(BTreeMap::new())
    }
    /// Changes Group 0 settings together; `Ok(false)` if one of them is no longer as it was read.
    fn group0_settings_write(
        &mut self,
        _changes: Vec<teseladb_meta::command::SettingChange>,
    ) -> Result<bool, CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node keeps no cluster settings",
        ))
    }
    /// Compacts the node's storage for `compact` (DV-017) and gives the bytes of files it freed;
    /// a backend that keeps no files frees none.
    fn compact(&mut self) -> Result<u64, CommandError> {
        Ok(0)
    }
    /// The bytes `compact` with `dryRun` estimates it would free, without compacting (DV-017):
    /// the files the node's storage no longer uses that stay on disk; a backend that keeps no
    /// files has none.
    fn compact_estimate(&mut self) -> Result<u64, CommandError> {
        Ok(0)
    }
    /// Asks the node to stop (`shutdown`, 007 FR-018); a backend that cannot stop refuses.
    fn request_shutdown(&mut self) -> Result<(), CommandError> {
        Err(CommandError::new(crate::error::ILLEGAL_OPERATION, "this node cannot be shut down"))
    }
    /// The cluster parameters as Group 0 keeps them: name and the BSON document of its value.
    fn cluster_parameters(&mut self) -> Result<BTreeMap<String, Vec<u8>>, CommandError>;
    /// The cluster's write gates (007 FR-029), from the cluster parameters unless the backend
    /// keeps them closer at hand.
    fn write_gate(&mut self) -> Result<write_block::WriteGate, CommandError> {
        Ok(write_block::gate_of(&self.cluster_parameters()?))
    }
    /// The tenant the running command works in (007 FR-025); the default one outside an
    /// operation, where a backend sees every tenant's databases with their qualified names.
    fn tenant(&self) -> u32 {
        teseladb_meta::tenants::DEFAULT_TENANT
    }
    /// The number of tenant `name` (007 FR-025); `None` if there is none.
    fn tenant_named(&mut self, _name: &str) -> Result<Option<u32>, CommandError> {
        Ok(None)
    }
    /// Whether every other live node of the cluster already applies write gates `want` (007
    /// FR-029: `fsync` and `setUserWriteBlockMode` answer once every node has them, as the
    /// reference router answers once every shard did); a node alone has no other.
    fn gate_everywhere(&mut self, _want: write_block::WriteGate) -> Result<bool, CommandError> {
        Ok(true)
    }
    /// Lets a command of user `user` of tenant `tenant` that writes `bytes` begin under the
    /// tenant's limits on this node (007 FR-031, FR-032): `None` when nothing limits it (no
    /// limits, its service user), or the milliseconds it waited; an error 462 when it may not run,
    /// or 14031 when it makes the tenant's data grow (`grows`) past its storage quota.
    fn tenant_begin(
        &mut self,
        _tenant: u32,
        _user: &teseladb_auth::users::UserName,
        _bytes: u64,
        _grows: bool,
    ) -> Result<Option<u64>, CommandError> {
        Ok(None)
    }
    /// The name of tenant `tenant`, for the messages of its quotas (007 FR-031).
    fn tenant_name(&mut self, _tenant: u32) -> Option<String> {
        None
    }
    /// A command [`Backend::tenant_begin`] let run ended.
    fn tenant_end(&mut self, _tenant: u32) {}
    /// The state of tenant `tenant`, as this node's copy of Group 0 has it (007 FR-030, FR-034);
    /// none for the default tenant or one that does not exist.
    fn tenant_state(&mut self, _tenant: u32) -> Option<teseladb_meta::tenants::TenantState> {
        None
    }
    /// The embedding models tenant `tenant` sees, with whether it has a provider, whether the
    /// cluster has inference threads and what an index of each model of the cluster pins (026
    /// FR-017, FR-030); the search index commands check the automatic embedding fields against
    /// it. A backend without a catalog has none.
    fn embed_catalog(
        &mut self,
        _tenant: u32,
    ) -> Result<search_indexes::EmbedCatalog, CommandError> {
        Ok(search_indexes::EmbedCatalog::default())
    }
    /// The vector of a query text of `$vectorSearch` or of the `vectorSearch` operator of
    /// `$search`, embedded once by the coordinator with the model the index pins for the field, in
    /// its query mode (026 FR-039), or taken from the core's cache of embedded queries (FR-040).
    /// A backend without an embedder refuses it.
    fn embed_query(&mut self, _ask: &QueryToEmbed<'_>) -> Result<EmbeddedQuery, CommandError> {
        Err(CommandError::new(
            crate::error::UNKNOWN_ERROR,
            "cannot embed the query text: this node has no embedding service",
        ))
    }
    /// The terms of the query text of a `sparse` operator of `$search` with their weights (026 FR-095,
    /// `contracts/embed-index.md`, «Vector disperso»): tokenized with the tokenizer of the sparse model `ask` names,
    /// each token's weight from the model file's table, without running the model. A backend without the model's
    /// file refuses it.
    fn sparse_query(
        &mut self,
        _ask: &QueryToEmbed<'_>,
    ) -> Result<Vec<(String, f32)>, CommandError> {
        Err(CommandError::new(
            crate::error::UNKNOWN_ERROR,
            "cannot weigh the query text: this node has no embedding service",
        ))
    }
    /// The score of each text of `ask` against its query with the rerank model it names, for tenant `tenant` (026
    /// FR-086, FR-088): the model is one the tenant's catalog lists as a `READY` cross encoder, checked before. The
    /// backend admits the pairs to the tenant's `embedTokensPerSecond` (`EmbeddingQuotaExceeded` past it), scores them
    /// on its inference threads, or with the tenant's provider for a provider's model, and counts their tokens. A
    /// backend without inference threads refuses it.
    fn rerank(
        &mut self,
        _tenant: u32,
        ask: &teseladb_exec::pipeline::rerank::RerankAsk<'_>,
    ) -> Result<Vec<f64>, CommandError> {
        Err(CommandError::new(
            crate::error::EMBEDDING_INFERENCE_UNAVAILABLE,
            format!(
                "rerank model {} needs inference threads, which this node does not run",
                ask.model
            ),
        ))
    }
    /// The name of tenant `tenant`'s provider that scores with rerank model `model`, `None` for a model of the
    /// catalog: the provider a `$rerank` with that model sends its texts to, which its audit line names (026 FR-078).
    fn rerank_provider(&mut self, _tenant: u32, _model: &str) -> Option<String> {
        None
    }
    /// Runs `apply` over one batch of versions of a search index with automatic embedding fields of tenant `tenant`,
    /// with the embedder of the models `pins` names (026 FR-028, FR-031): the server's binds each pin to its table,
    /// once per process, and holds the batch to the tenant's limits of the embeddings (FR-071). Only an index with
    /// such fields comes here (FR-047). A backend without an embedder gives none.
    fn embed_documents(
        &mut self,
        _tenant: u32,
        _pins: &[teseladb_meta::indexes::SearchModelPin],
        apply: &mut ApplyEmbedded<'_>,
    ) -> Result<(), CommandError> {
        apply(None)
    }
    /// The vectors the ranges' derived writes hold for the versions of `wanted` (documents and marks, in key order) of
    /// the search index `index` names in them (026 FR-065), over the documents of `[start, end)`: only the versions
    /// whose orders all applied. A backend without derived writes has none.
    fn derived_vectors(
        &mut self,
        _span: (&[u8], &[u8]),
        _index: u64,
        _wanted: &[(Vec<u8>, teseladb_hlc::Hlc)],
    ) -> Result<Vec<teseladb_search::vector_indexer::DerivedVectors>, CommandError> {
        Ok(Vec::new())
    }
    /// The terms the ranges' derived writes hold for the versions of `wanted` (documents and marks, in key order) of
    /// the `search` index `index` names in them (026 FR-065, FR-095), over the documents of `[start, end)`: only the
    /// versions whose orders all applied. A backend without derived writes has none.
    fn derived_terms(
        &mut self,
        _span: (&[u8], &[u8]),
        _index: u64,
        _wanted: &[(Vec<u8>, teseladb_hlc::Hlc)],
    ) -> Result<Vec<teseladb_search::indexer::DerivedTerms>, CommandError> {
        Ok(Vec::new())
    }
    /// The tenant's `maxPassagesPerIndex` (026 FR-071); `None` without one.
    fn passage_cap(&mut self, _tenant: u32) -> Option<u64> {
        None
    }
    /// The catalog of embedding models of this node's copy of Group 0, with the nodes that are not removed and the
    /// names of the search indexes that pin a model (026 FR-014, FR-015). A backend without a catalog refuses it.
    fn embed_models(&mut self) -> Result<embedding_models::EmbedModelsView, CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node has no catalog of embedding models",
        ))
    }
    /// Proposes a change of the catalog of embedding models (kinds 57 and 58) and waits until this node's copy applied
    /// it: what Group 0 refused, if it refused it.
    fn embed_model_change(
        &mut self,
        _cmd: teseladb_meta::command::Group0Command,
    ) -> Result<Result<(), teseladb_meta::embedding_models::ModelError>, CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node has no catalog of embedding models",
        ))
    }
    /// Proposes a change of the embedding providers (kind 59) and waits until this node's copy applied it: what Group
    /// 0 refused, if it refused it (026 FR-062).
    fn embed_provider_change(
        &mut self,
        _cmd: teseladb_meta::command::Group0Command,
    ) -> Result<Result<(), teseladb_meta::group0::Group0Error>, CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node keeps no embedding providers",
        ))
    }
    /// Key `plain` of provider `provider` of tenant `tenant`, for `key`, sealed with the cluster's current archive key
    /// (026 FR-063, 013 FR-040): the cluster's first key is made when it has none. A node that can neither open nor
    /// make a key the other nodes open refuses it; the key is never kept in clear.
    fn seal_provider_key(
        &mut self,
        _tenant: u32,
        _provider: &str,
        _key: teseladb_meta::embedding_providers::KeyUse,
        _plain: &[u8],
    ) -> Result<teseladb_meta::embedding_providers::SealedSecret, CommandError> {
        Err(CommandError::new(
            crate::error::INVALID_OPTIONS,
            "this node has no key of the cluster to seal a provider's keys with",
        ))
    }
    /// Writes the bytes of the model file `sha` at `offset` into this node's copy, as `loadEmbeddingModel` reads its
    /// portions back from the system collection (026 FR-014).
    fn embed_copy_put(
        &mut self,
        _sha: &[u8; 32],
        _offset: u64,
        _bytes: &[u8],
    ) -> Result<(), CommandError> {
        Ok(())
    }
    /// Checks this node's whole copy of the model file `sha` of `total` bytes: the catalog entry its descriptor gives,
    /// or why the file is refused. A backend that checks no model file refuses every one.
    fn embed_copy_check(
        &mut self,
        _sha: &[u8; 32],
        _total: u64,
    ) -> Result<Result<teseladb_meta::embedding_models::ModelEntry, String>, CommandError> {
        Ok(Err("this node does not check model files".to_owned()))
    }
    /// The highest feature compatibility version every node of the cluster runs (007 FR-027),
    /// if one runs less than this binary's latest.
    fn fcv_limit(&mut self) -> Result<Option<String>, CommandError> {
        Ok(None)
    }
    /// Waits, once the cluster's feature compatibility version is below the latest, until no
    /// node holds or writes data files with column pieces, which the version before does not
    /// read (025 FR-056): the nodes stop writing them and their compactions write those files
    /// again without them. A backend without such files has nothing to wait for.
    fn wait_column_pieces_rewritten(&mut self) -> Result<(), CommandError> {
        Ok(())
    }
    /// Whether a new collection keeps its documents in `_id` order (D-153): every node of the
    /// cluster reads that layout. A backend that does not say keeps the hash bucket.
    fn ordered_ids(&mut self) -> Result<bool, CommandError> {
        Ok(false)
    }
    /// The archive rule and manifest of collection `collection` (025 FR-061), as the node's copy
    /// of Group 0 has them; a backend without a cluster keeps none.
    fn archive_state(&mut self, _collection: u32) -> Option<teseladb_meta::archive::ArchiveState> {
        None
    }
    /// The cold tier's figures of the node for `serverStatus.archive` (025 FR-086): what its
    /// archive job did and its last error, without any credential; `None` on a node without an
    /// archive store, and by default.
    fn archive_status(&mut self) -> Option<Document> {
        None
    }
    /// The SQL schema of collection `collection` and its version (025 FR-019), as the node's copy
    /// of Group 0 has it; a backend without a cluster keeps none.
    fn sql_schema(&mut self, _collection: u32) -> Option<teseladb_meta::catalog::SqlSchemaEntry> {
        None
    }
    /// Runs a statement of the native SQL with everything it reads (025 FR-028): a node runs it in its SQL
    /// scheduling group after its queue (FR-038); by default it runs in the command's thread.
    fn sql_run(&mut self, job: sql::SqlJob) -> Result<sql::SqlAnswer, CommandError> {
        sql::run_job(job, &mut sql::PlainRunner)
    }
    /// Opens a statement of the native SQL for the `sql` command's cursor (025 FR-025, FR-038): a node plans it and
    /// keeps its operators in its shard, which make its rows as the cursor asks ([`sql::SqlOpened::Stream`]); by
    /// default it runs whole with [`Backend::sql_run`].
    ///
    /// # Errors
    ///
    /// The statement's error before its first row: its text, its plan, its place in the queue.
    fn sql_open(&mut self, job: sql::SqlJob) -> Result<sql::SqlOpened, CommandError> {
        self.sql_run(job).map(sql::SqlOpened::Whole)
    }
    /// The next batch of the statement `rows` that [`Backend::sql_open`] opened, asked with `limits`: a node adds the
    /// deadline of the command that asks.
    ///
    /// # Errors
    ///
    /// What the statement failed with; it is then ended.
    fn sql_more(
        &mut self,
        rows: &sql::SqlRows,
        want: sql::SqlWant,
        limits: sql::SqlLimits,
    ) -> Result<sql::SqlPart, CommandError> {
        rows.more(want, limits)
    }
    /// Whether every node of the cluster that is not removed speaks the protocol of the SQL frames (025 FR-056,
    /// SC-017): until then the `sql` command answers `CommandNotSupported`. A backend without a cluster does.
    fn sql_frames(&mut self) -> bool {
        true
    }
    /// Whether every gate of the cluster the node's SQL needs is open (025 FR-056, FR-086): the SQL frames and, on a
    /// node of a cluster, the chained keyed stages. `serverStatus.sql.ready` shows it, so that a client that started or
    /// joined a node waits for it instead of reading `CommandNotSupported`: the gates stay shut until every node
    /// recorded its versions on its first ticks with Group 0. By default, [`Backend::sql_frames`].
    fn sql_ready(&mut self) -> bool {
        self.sql_frames()
    }
    /// Proposes `schema` as the SQL schema of collection `collection`, which a statement found at version
    /// `expected_version` (025 FR-019), once: `request` is the same on every node for the same collection and
    /// version, so that statements on several nodes that compute it at once leave one record. It returns once this
    /// node applied it. By default it is a catalog write.
    ///
    /// # Errors
    ///
    /// `CommandNotSupported` (115) while a node does not read the record; `MaxTimeMSExpired` (50) when Group 0 does
    /// not answer within the statement's time.
    fn propose_sql_schema(
        &mut self,
        collection: u32,
        expected_version: u64,
        schema: Option<teseladb_meta::sql_schema::SqlSchemaRecord>,
        request: u64,
    ) -> Result<(), CommandError> {
        let _ = request;
        let cmd = teseladb_meta::catalog::CatalogCommand::SetSqlSchema {
            collection,
            expected_version,
            schema,
        };
        self.catalog_write(cmd).map(drop)
    }
    /// A place of the node's queue of SQL statements (025 FR-038), taken for work that counts as a statement without
    /// being one (each namespace of `sqlGenerateSchema`) and let go when the place drops. `None` by default: a
    /// backend without a queue takes none.
    ///
    /// # Errors
    ///
    /// `MaxTimeMSExpired` (50) when the command's time ends in the queue.
    fn sql_place(
        &mut self,
        _params: &server_params::SqlParams,
    ) -> Result<Option<sql::SqlPlace>, CommandError> {
        Ok(None)
    }
    /// The section `sql` of `serverStatus` (025 FR-086, `contracts/options-metrics.md`): the node's counters of its
    /// statements, steps, spills and reads. `None` by default: a backend without a node reports none.
    fn sql_status(&mut self) -> Option<Document> {
        None
    }
    /// `setParameter sqlShares` changed the parameters of the native SQL to `params` (025 FR-028, FR-084): a node gives
    /// the scheduling groups of the SQL it already made the new share. Nothing by default: a backend without a node has
    /// no group.
    fn sql_shares_changed(&mut self, _params: &server_params::SqlParams) {}
    /// What reads the tables of a statement of the native SQL from the thread the statement runs in (025 FR-030): a
    /// node gives a reader of its own, made for that thread, that reads the ranges' published views and their
    /// column blocks. `None` by default: the command reads the documents first, and the statement reads them.
    fn sql_reader(&mut self) -> Option<Box<dyn sql::scan::TableRead>> {
        None
    }
    /// What runs the search functions of a statement of the native SQL from the thread the statement runs in (026
    /// FR-054, FR-055): a node gives a searcher of its own, made for that thread, over its search indexes. `None` by
    /// default: the statement refuses them.
    fn sql_searcher(&mut self) -> Option<Box<dyn teseladb_sql::table_search::TableSearcher>> {
        None
    }
    /// The models `chunks()` of the native SQL counts its tokens with (026 FR-057): the one a call names, a `READY`
    /// model of the catalog, or the default model. `None` by default: the statement refuses the function.
    fn sql_passage_models(&mut self) -> Option<Box<dyn teseladb_sql::table_chunks::PassageModels>> {
        None
    }
    /// The models `embed()` of the native SQL embeds with (026 FR-056): those of the node's catalog, for a statement
    /// of `tenant` over `database` of a user with `privileges` (`None` without authorization), within the tenant's
    /// `embedTokensPerSecond`. `None` by default: the statement refuses the function.
    fn sql_embedder(
        &mut self,
        _tenant: u32,
        _database: &str,
        _privileges: Option<Vec<Privilege>>,
    ) -> Option<Box<dyn teseladb_sql::embed::SqlEmbedder>> {
        None
    }
    /// At most `examine` documents of `[start, end)` read as [`Backend::scan_matching`] reads them, except that a
    /// data block the storage keeps a column block for, with every field of `want`, comes whole as that block, its
    /// documents not decoded and `keep` not applied to them (025 FR-030, 010 FR-033). `None` when the backend gives
    /// no column blocks for that span: the caller reads it with [`Backend::scan_matching`]. By default it never does.
    fn scan_columns(
        &mut self,
        _span: (&[u8], &[u8]),
        _examine: usize,
        _concern: ReadConcern,
        _filter: (&mut Keep<'_>, &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool),
        _want: &std::sync::Arc<[String]>,
    ) -> Result<Option<sql::scan::Part>, CommandError> {
        Ok(None)
    }
    /// The bytes of the archive objects of tenant `tenant` (025 FR-079), as the node's copy of
    /// Group 0 has them: they count in its `storageBytes`. A backend without a cluster keeps none.
    fn archive_bytes(&mut self, _tenant: u32) -> u64 {
        0
    }
    /// Whether every node of the cluster that is not removed has `--archive-url` (025 FR-060):
    /// any replica may have to read an archived file. A backend that does not say has none.
    fn archive_ready(&mut self) -> bool {
        false
    }
    /// Why this node cannot share the key its archived objects would be sealed with: it encrypts
    /// at rest and the cluster has no PKI to derive the shared wrapping from (`--insecure`, 025
    /// FR-066). `None` when it can, or when it seals nothing.
    fn archive_keys_unshared(&mut self) -> Option<String> {
        None
    }
    /// Rotates the cluster's archive key (`archiveRotateKey`, 025 FR-066): the id of the new key,
    /// which the objects sealed from now on use. A backend without a cluster has no archive.
    fn archive_rotate_key(&mut self) -> Result<u16, CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node has no archive (--archive-url) to rotate the key of",
        ))
    }
    /// The hosts (as `config.shards` gives them) of the nodes Group 0 holds as non-voting (025
    /// FR-080): their replicas never count for a majority. A backend without a cluster has none.
    fn non_voting_hosts(&mut self) -> Result<Vec<String>, CommandError> {
        Ok(Vec::new())
    }
    /// Records in Group 0 whether the node at `host` votes (`SetNodeVoting`, 025 FR-080) and waits
    /// until this node's copy applied it. A backend without a cluster has no votes to change.
    fn set_host_voting(&mut self, _host: &str, _voting: bool) -> Result<(), CommandError> {
        Err(CommandError::new(
            crate::error::ILLEGAL_OPERATION,
            "this node has no cluster whose votes could change",
        ))
    }
    /// Sets a cluster parameter in Group 0 and waits until this node's copy applied it.
    fn set_cluster_parameter(&mut self, name: &str, value: Vec<u8>) -> Result<(), CommandError>;
    /// The time, on the monotonic clock of [`Backend::now_micros`] in milliseconds, at which the
    /// running command's `maxTimeMS` ends (`None`: no limit); the node waits for the catalog and
    /// the range no longer than that.
    fn set_deadline(&mut self, _at_ms: Option<u64>) {}

    /// The read preference of the command about to run (`$readPreference`, 007 FR-013); `None`:
    /// the leader. A backend without followers to read on ignores it.
    fn set_read_preference(&mut self, _pref: Option<teseladb_router::read_pref::ReadPreference>) {}
    /// Whether the command about to run reads `linearizable` with a read preference that picks a
    /// node for each range (`secondaryPreferred`, `nearest`): a range whose picked node is not its
    /// leader answers `NotWritablePrimary` (10107), as the reference's secondary does, and the others
    /// are read on their leaders ([`crate::generic::linearizable_on_chosen_node`]). A backend without
    /// followers to read on ignores it.
    fn set_linearizable_on_chosen(&mut self, _on: bool) {}
    /// The mark the reads of the command about to run are served at (`readConcern` `snapshot`
    /// or `afterClusterTime`, 008 FR-012, FR-013), and whether its reply gives it
    /// (`atClusterTime`); `None`: each read at its range's mark.
    fn set_read_mark(&mut self, at: Option<teseladb_txn::causal::ReadMark>);
    /// The mark [`Backend::set_read_mark`] set last.
    fn read_mark(&self) -> Option<teseladb_txn::causal::ReadMark>;
    /// The command reads `spans`, the partitions of a collection, under `concern`: from now on
    /// it reads every range at one mark, chosen as a SQL statement's (005 FR-044, 025 FR-023),
    /// when it is a read outside a transaction without a mark of its own
    /// ([`Backend::set_fixes_marks`]). A backend whose reads are all at one mark ignores it.
    fn fix_read_mark(&mut self, _spans: &[(Vec<u8>, Vec<u8>)], _concern: ReadConcern) {}
    /// Whether the command about to run fixes one mark for its reads over several ranges
    /// ([`Backend::fix_read_mark`]): a read command outside a transaction without a mark of its
    /// own. A write keeps reading each range at its own mark.
    fn set_fixes_marks(&mut self, _on: bool) {}
    /// Cluster time in milliseconds.
    fn now_ms(&self) -> u64;
    /// The node's wall clock in milliseconds, which no mark heard from another node raises: the
    /// clock a commit waits for before it answers (008 FR-008).
    fn wall_ms(&self) -> u64;
    /// Queues an audit event of the command for its client (013 FR-031); without an audit log,
    /// or outside a command, nothing.
    fn audit_event(&mut self, _atype: teseladb_auth::audit::AuditType, _param: Document) {}
    /// The node's clock as a mark: at or above every mark the node issued or received (008).
    fn cluster_mark(&self) -> teseladb_hlc::Hlc;
    /// Takes a mark a client sent in its `$clusterTime` into the node's clock (008 FR-013): the
    /// node's next mark is above it. Without a clock of its own, nothing.
    fn observe_mark(&mut self, _mark: teseladb_hlc::Hlc) {}
    /// The mark of the last write this backend committed, if any: a command that commits writes
    /// answers it as its `operationTime`, the optime of a write in the reference server.
    fn last_commit(&self) -> Option<teseladb_hlc::Hlc> {
        None
    }
    /// A monotonic clock in microseconds, for the latencies of `serverStatus`.
    fn now_micros(&self) -> u64 {
        self.now_ms().saturating_mul(1000)
    }
    /// A random number (UUIDs, ObjectIds, cursor identifiers).
    fn random(&mut self) -> u64;
    /// This node's number.
    fn node(&self) -> u64;
    /// The document of user or role `name` of `db` as this node's copy of Group 0 has it
    /// (013 FR-013).
    fn principal(
        &mut self,
        kind: Principal,
        db: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, CommandError>;
    /// The documents of the users or roles of `db` (of every database with `None`), in name
    /// order.
    fn principals(
        &mut self,
        kind: Principal,
        db: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, CommandError>;
    /// Applies a batch of changes of the users and roles in Group 0, all or none, and waits
    /// until this node's copy applied it; the expectation that failed, if one did.
    fn security_write(
        &mut self,
        ops: Vec<SecurityOp>,
    ) -> Result<Result<(), SecurityError>, CommandError>;
    /// User `name`, decoded from [`Backend::principal`].
    fn user(&mut self, name: &UserName) -> Result<Option<User>, CommandError> {
        let Some(bytes) = self.principal(Principal::User, &name.db, &name.user)? else {
            return Ok(None);
        };
        let doc = Document::from(teseladb_bson::RawDoc::from_bytes(&bytes)?);
        match User::from_document(&doc) {
            Ok(u) => Ok(Some(u)),
            // A document whose `user` or `db` is not a string names no user (measured).
            Err(e) if e.code == teseladb_auth::users::USER_NOT_FOUND => Ok(None),
            Err(e) => Err(authz_collections::stored_error(e)),
        }
    }
    /// The document of `kind` whose `_id` has key `id` ([`teseladb_meta::security::id_key`]):
    /// an API key by the SHA-256 of the key (019 FR-016).
    fn principal_by_id(
        &mut self,
        kind: Principal,
        id: &[u8],
    ) -> Result<Option<Vec<u8>>, CommandError> {
        Ok(self
            .principals(kind, None)?
            .into_iter()
            .find(|d| teseladb_meta::security::id_key(d).is_ok_and(|k| k == id)))
    }
    /// Fills `out` with random bytes of the operating system (the SCRAM nonces).
    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), CommandError>;
    /// Whether `user` logs in to the node's LDAP server with `password` (PLAIN on `$external`,
    /// 013 FR-025), and its roles when the node authorizes by LDAP groups (FR-026); a node
    /// without `security.ldap.servers` logs in no one.
    fn ldap_login(&mut self, _user: &str, _password: &[u8]) -> Result<LdapLogin, CommandError> {
        Ok(LdapLogin::Refused)
    }
    /// The LDAP groups of `user`, who logged in another way (X.509), as roles of `admin`,
    /// when the node authorizes by LDAP groups (013 FR-026, FR-033); `None` when it does not.
    fn ldap_groups(&mut self, _user: &str) -> Result<Option<Vec<RoleName>>, CommandError> {
        Ok(None)
    }
    /// The roles of the running command's user when they come from LDAP groups (013 FR-026).
    fn authenticated_roles(&self) -> Option<Vec<RoleName>> {
        None
    }
    /// `invalidateUserCache`: forgets the LDAP groups kept of each user (013 FR-026).
    fn invalidate_user_cache(&mut self) {}
    /// The service keys of the node's keytab (GSSAPI, 013 FR-025); none by default.
    fn kerberos_keys(&self) -> Vec<teseladb_auth::kerberos::ServiceKey> {
        Vec::new()
    }
    /// `oidcIdentityProviders` (OIDC, 013 FR-025); none by default.
    fn oidc_providers(&self) -> teseladb_auth::oidc::Providers {
        teseladb_auth::oidc::Providers::default()
    }
    /// The JWKS of the provider `issuer`; `refresh` reads it again (a key it does not know yet).
    fn oidc_keys(
        &mut self,
        _issuer: &str,
        _refresh: bool,
    ) -> Result<teseladb_auth::oidc::KeySet, CommandError> {
        Err(CommandError::new(crate::error::OPERATION_FAILED, "no JWKS"))
    }
    /// `awsSTSUrl`, where AWS IAM sends the client's request (013 FR-025).
    fn aws_sts_url(&self) -> String {
        teseladb_auth::aws::DEFAULT_STS_URL.to_owned()
    }
    /// Sends `req` to the STS: the answer's status and body. A node that cannot reach it fails
    /// the login.
    fn aws_sts(
        &mut self,
        _req: &teseladb_auth::aws::StsRequest,
    ) -> Result<(u16, Vec<u8>), CommandError> {
        Err(CommandError::new(crate::error::AUTHENTICATION_FAILED, "Authentication failed."))
    }
    /// The user the running command's connection authenticated as; none outside an operation.
    fn authenticated_user(&self) -> Option<UserName> {
        None
    }
    /// Whether the node holds an authorization lease (013 FR-012): without one its copy of the
    /// users and roles may be behind a revocation, and it authorizes nothing.
    fn authorization_lease(&self) -> bool;
    /// The privileges of the running command's user when the node authorizes commands (013);
    /// `None` without authorization or outside an operation.
    fn privileges(&self) -> Option<Vec<Privilege>> {
        None
    }
    /// Writes a warning line of the node's log, with the reference server's identifier `id`, its
    /// message and its attributes (the validation lines of `warn` and `errorAndLog`).
    fn log_warning(&mut self, id: i32, msg: &str, attr: &Document);
    /// Writes a «Slow query» line of the node's log (the reference server's identifier 51803,
    /// severity I) with attributes `attr` (010 FR-015).
    fn log_slow_query(&mut self, attr: &Document);
    /// Loads the node's certificates again (`rotateCertificates`, 013 FR-006): the new TLS
    /// settings serve the connections that come after, and on failure the old ones stay. A node
    /// without TLS has nothing to load. Every backend says what it does, so that a wrapper cannot
    /// drop the call.
    fn rotate_certificates(&mut self, message: Option<&str>) -> Result<(), CommandError>;
    /// The node's `host:port`, as the replies and the errors name it. It is read on every write,
    /// so a node keeps it from its start, as the reference server caches its host name; it has no
    /// default, so that a wrapper cannot answer it with [`Backend::process`], which reads
    /// everything again.
    fn host_port(&mut self) -> String;
    /// What the diagnostic commands report of the process and its host; nothing by default (a
    /// node in tests).
    fn process(&mut self) -> diagnostics::ProcessFacts {
        diagnostics::ProcessFacts::default()
    }
    /// The CPU time the thread running the command has used, in nanoseconds (`cpuNanos` of the
    /// profiler, 010 FR-015); `None` where the node cannot tell (a node in tests).
    fn thread_cpu_nanos(&mut self) -> Option<u64> {
        None
    }
}

/// How long cursors and sessions live without use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// A cursor outside any session (`cursorTimeoutMillis`).
    pub cursor_ms: u64,
    /// A session (`localLogicalSessionTimeoutMinutes`).
    pub session_ms: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts { cursor_ms: CURSOR_TIMEOUT_MS, session_ms: SESSION_TIMEOUT_MS }
    }
}

/// Milliseconds between two reapings of a node's cursors and sessions
/// (`clientCursorMonitorFrequencySecs`, 4 on 9.0.4).
pub const REAP_INTERVAL_MS: u64 = 4_000;

/// The `uid` of a session without authentication, as the reference server writes it in messages:
/// the base64 of the SHA-256 of the empty user name.
pub const ANONYMOUS_UID: &str = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

/// What a node's name in `config.shards` starts with, before its number.
pub const SHARD_PREFIX: &str = "node";

/// The end of the span that holds only `key`: `key ‖ 0`.
pub fn point_end(key: &[u8]) -> Vec<u8> {
    let mut end = Vec::with_capacity(key.len() + 1);
    end.extend_from_slice(key);
    end.push(0);
    end
}

/// The name of node `node` as `config.shards` lists it (`_id`, 007 `config-db.md`): the shard a
/// client sees in a transaction's `recoveryToken` and in the errors a write gets as through
/// the reference router (008).
pub fn shard_name(node: u64) -> String {
    format!("{SHARD_PREFIX}{node}")
}

/// The name the reference router gives a shard's part of a reply (`raw`), here the node's:
/// `node<N>/host:port` (D-102).
pub fn raw_name<B: Backend + ?Sized>(backend: &mut B) -> String {
    format!("{}/{}", shard_name(backend.node()), backend.host_port())
}

/// The host and port of the node, as the reference router names the shard whose writes it could not
/// relay.
pub fn host_port<B: Backend + ?Sized>(backend: &mut B) -> String {
    backend.host_port()
}

/// Error `e` of node `node` as the reference router relays a shard's: «failed on: node<N> :: caused
/// by ::» before its message (D-102).
pub fn failed_on(node: u64, mut e: crate::error::CommandError) -> crate::error::CommandError {
    e.errmsg = format!("failed on: {} :: caused by :: {}", shard_name(node), e.errmsg);
    e
}

/// The cursors and sessions of a node, shared by its client workers.
#[derive(Debug, Default)]
pub struct NodeSessions {
    /// Open cursors.
    pub cursors: CursorTable<query::QueryCursor>,
    /// Sessions in use.
    pub sessions: SessionTable,
    /// The `failCommand` failpoint, with `enableTestCommands` only.
    pub failpoint: Option<FailPoint>,
    /// The node's server parameters (`setParameter`).
    pub params: server_params::ServerParams,
    /// The rest of what `serverStatus` reports (006 T046).
    pub status: status::StatusCounters,
    /// What the commands read and write without this lock ([`hot`]): its command counters
    /// plus `status` are what `serverStatus` reports.
    pub hot: std::sync::Arc<hot::Hot>,
    /// The audit log, on a node started with `--auditDestination` (013 FR-016).
    pub audit: Option<audit::Audit>,
    /// The sessions' client transactions (008 FR-009).
    pub txns: txn::Transactions,
    /// What the node's readers learned by pushing transactions (008 FR-003).
    pub pushes: teseladb_txn::push_cache::PushCache,
    /// Wakes the readers that wait for a push of [`NodeSessions::pushes`] on the way.
    pub push_settled: std::sync::Arc<std::sync::Condvar>,
    /// The collections the running transactions of the node created and have not committed
    /// (T019): the keeper drops the node's others.
    pub txn_scratch: std::collections::BTreeSet<Namespace>,
    /// Transactions that answered their commit or abort and whose intents are still to resolve
    /// (008 FR-005).
    pub txn_resolving: Vec<teseladb_txn::coordinator::Coordinator>,
    /// The ranges that hold intents of those transactions, by transaction: until its resolution
    /// ends, the counts of those ranges are short of what it committed (007 FR-039).
    pub txn_unresolved: BTreeMap<
        teseladb_range::intents::TxnId,
        std::collections::BTreeSet<teseladb_types::GroupId>,
    >,
    /// The bucket counters of each time series this node wrote, by collection (015 FR-010).
    pub timeseries: BTreeMap<u32, timeseries::TsStats>,
    /// The cluster's default concerns as this node last read them (007 FR-018).
    pub rw_defaults: cluster_admin::Defaults,
    /// The node's part of the ObjectIds it makes.
    pub object_ids: ObjectIds,
    /// The plans the node's reads chose, by shape (010 FR-002).
    pub plan_cache: plan_cache::PlanCache,
    /// What the node counted of each query shape (`$queryStats`, 010 FR-023).
    pub query_stats: query_stats::QueryStats,
    /// The queries this node sampled for the query analyzer (018 FR-017).
    pub sampled_queries: query_analysis::Samples,
    /// The query settings as this node last read them (010 FR-023).
    pub query_settings: query_settings::Cache,
    /// The profiler's settings (010 FR-015).
    pub profiler: profile::Profiler,
    /// The search indexes this node built (011 FR-009).
    pub search: search_ops::SearchIndexes,
    /// Where stages write what passes their memory (010 FR-010).
    pub spill: Spill,
    /// The limiter of the node's new connections (006 FR-036).
    pub ingress: crate::ingress::Limiter,
    /// The node's failed password attempts, by address and by user, shared by the drivers' port, the BI port and
    /// Flight SQL (013, 025 FR-071): its own lock, so that a login never waits for this one.
    pub failed_logins: std::sync::Arc<Mutex<teseladb_auth::throttle::FailedLogins>>,
    /// `authenticationMechanisms` as the start gave it; empty, the reference server's default.
    pub mechanisms: Vec<teseladb_auth::sasl::SaslMechanism>,
}

/// What a node puts after the seconds of each ObjectId it makes (ObjectId specification): five
/// random bytes drawn once and a three-byte counter that grows from a random start. Both come
/// from the node's random source, so a simulated node with a seed makes the same ones.
#[derive(Clone, Copy, Debug, Default)]
pub struct ObjectIds {
    /// The random bytes and the next counter, once drawn.
    state: Option<([u8; 5], u32)>,
}

impl ObjectIds {
    /// The ObjectId made at `secs`; `random` draws the node's part the first time.
    pub fn next(&mut self, secs: u32, random: impl FnOnce() -> u64) -> [u8; 12] {
        let (bytes, counter) = *self.state.get_or_insert_with(|| {
            let r = random().to_be_bytes();
            ([r[0], r[1], r[2], r[3], r[4]], u32::from_be_bytes([0, r[5], r[6], r[7]]))
        });
        self.state = Some((bytes, (counter + 1) & 0x00ff_ffff));
        let mut id = [0u8; 12];
        id[..4].copy_from_slice(&secs.to_be_bytes());
        id[4..9].copy_from_slice(&bytes);
        id[9..].copy_from_slice(&counter.to_be_bytes()[1..]);
        id
    }
}

impl NodeSessions {
    /// The tables of a node started with `enableTestCommands`.
    pub fn with_test_commands(self) -> NodeSessions {
        NodeSessions { failpoint: Some(FailPoint::default()), ..self }
    }

    /// Empty tables with timeouts `t`.
    pub fn new(t: Timeouts) -> NodeSessions {
        NodeSessions {
            cursors: CursorTable::with_timeout(t.cursor_ms),
            sessions: SessionTable::with_timeout(t.session_ms),
            failpoint: None,
            profiler: profile::Profiler::default(),
            query_stats: query_stats::QueryStats::default(),
            sampled_queries: query_analysis::Samples::default(),
            query_settings: query_settings::Cache::default(),
            search: search_ops::SearchIndexes::default(),
            spill: Spill::default(),
            ingress: crate::ingress::Limiter::default(),
            failed_logins: std::sync::Arc::default(),
            mechanisms: Vec::new(),
            status: status::StatusCounters::default(),
            hot: std::sync::Arc::default(),
            audit: None,
            txns: txn::Transactions::new(),
            rw_defaults: cluster_admin::Defaults::default(),
            object_ids: ObjectIds::default(),
            plan_cache: plan_cache::PlanCache::default(),
            pushes: teseladb_txn::push_cache::PushCache::new(),
            push_settled: std::sync::Arc::default(),
            txn_scratch: std::collections::BTreeSet::new(),
            txn_resolving: Vec::new(),
            txn_unresolved: BTreeMap::new(),
            timeseries: BTreeMap::new(),
            params: server_params::ServerParams {
                cursor_timeout_ms: i64::try_from(t.cursor_ms).unwrap_or(i64::MAX),
                ..server_params::ServerParams::default()
            },
        }
    }
}

/// What one reaping ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reaped {
    /// Sessions that expired.
    pub sessions: Vec<u128>,
    /// Cursors killed: those of the expired sessions, then the idle ones outside any session.
    pub cursors: Vec<i64>,
}

/// Ends the sessions and cursors idle at cluster time `now_ms`; a session's cursors die with it,
/// also those opened with `noCursorTimeout`.
pub fn reap(shared: &Shared, now_ms: u64) -> Reaped {
    let mut g = lock(shared);
    let sessions = g.sessions.expire(now_ms);
    let mut cursors = g.cursors.kill_sessions(&sessions);
    let idle = g.cursors.expire(now_ms);
    let at = i64::try_from(now_ms).unwrap_or(i64::MAX);
    let jobs = &mut g.status.sessions;
    jobs.reapings += 1;
    jobs.reap_at = at;
    jobs.sessions_reaped = i64::try_from(sessions.len()).unwrap_or(i64::MAX);
    jobs.cursors_closed = i64::try_from(cursors.len() + idle.len()).unwrap_or(i64::MAX);
    g.status.cursors_timed_out += i64::try_from(idle.len()).unwrap_or(i64::MAX);
    cursors.extend(idle);
    for id in &cursors {
        g.query_stats.close(*id, at);
    }
    Reaped { sessions, cursors }
}

/// The node's temporary store for stages that pass their memory and that memory (010 FR-010):
/// with no store, stages keep everything in memory.
#[derive(Clone, Debug, Default)]
pub struct Spill {
    /// The store, over the node's files.
    pub store: Option<std::sync::Arc<dyn teseladb_exec::pipeline::spill::SpillStore + Send + Sync>>,
    /// The memory of a stage when the node's part for aggregations (D-105) is less than
    /// the reference server's 100 MiB.
    pub stage_bytes: Option<usize>,
    /// The bytes the open cursors' computed results may hold in memory: the node's part for
    /// cursors (012 FR-013, D-105); `None`: no limit.
    pub cursor_bytes: Option<usize>,
    /// The node's temporary store as the SQL's spill uses it (025 FR-035), which only the server
    /// knows the type of; `None` for a node without a data directory, whose statements spill to
    /// memory.
    pub sql_temp: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    /// The most the SQL's statements of one core may hold, a quarter of the core's memory (025
    /// FR-034); `None`: no part of a node's memory was set.
    pub sql_share_bytes: Option<usize>,
}

impl Spill {
    /// The memory one stage may hold.
    pub fn stage_limit(&self) -> usize {
        let most = teseladb_exec::pipeline::errors::STAGE_MEMORY_LIMIT;
        self.stage_bytes.map_or(most, |n| n.min(most))
    }
}

/// The node's cursors and sessions behind their lock.
pub type Shared = Mutex<NodeSessions>;

/// Locks the node's cursors and sessions; a command that panicked with the lock held left them
/// consistent, since every change is one call. A wait for it of [`lock_wait::NOTE_FROM_MS`] or more
/// is noted with the caller and the last holder (F012); a lock nobody holds costs no clock read.
#[track_caller]
pub fn lock(shared: &Shared) -> MutexGuard<'_, NodeSessions> {
    let at = std::panic::Location::caller();
    let guard = match shared.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let holder = lock_wait::last_taken();
            let started = lock_wait::now_ms();
            let guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(started) = started {
                let waited = lock_wait::now_ms().map_or(0, |now| now.saturating_sub(started));
                lock_wait::waited(waited, at, holder);
            }
            guard
        }
    };
    lock_wait::taken(at);
    guard
}

/// One command: its database, its document and where it runs.
pub struct Ctx<'a, B: Backend + ?Sized> {
    /// The node.
    pub backend: &'a mut B,
    /// Its cursors and sessions.
    pub shared: &'a Shared,
    /// `$db`.
    pub db: &'a str,
    /// The command.
    pub cmd: &'a Document,
}

impl<B: Backend + ?Sized> Ctx<'_, B> {
    /// The command's name.
    pub fn name(&self) -> &str {
        self.cmd.iter().next().map_or("", |(k, _)| k)
    }

    /// The value of the command's first field.
    pub fn first(&self) -> &Value {
        self.cmd.iter().next().map_or(&Value::Null, |(_, v)| v)
    }
}

/// The commands of this module.
const NAMES: [&str; 130] = [
    maintenance::ARCHIVE_ROTATE_KEY,
    sql::SQL,
    sql_schema::SQL_SET_SCHEMA,
    sql_schema::SQL_GET_SCHEMA,
    sql_schema::SQL_GENERATE_SCHEMA,
    apply_ops::APPLY_OPS,
    fle::COMPACT,
    fle::CLEANUP,
    aggregate::AGGREGATE,
    query_settings::SET_QUERY_SETTINGS,
    query_settings::REMOVE_QUERY_SETTINGS,
    plan_cache::PLAN_CACHE_CLEAR,
    explain::EXPLAIN,
    audit::LOG_APPLICATION_MESSAGE,
    authz_collections::MERGE_AUTHZ_COLLECTIONS,
    server_params::GET_PARAMETER,
    server_params::SET_PARAMETER,
    parameters::SET_CLUSTER_PARAMETER,
    parameters::GET_CLUSTER_PARAMETER,
    cluster_admin::GET_DEFAULT_RW_CONCERN,
    cluster_admin::SET_DEFAULT_RW_CONCERN,
    cluster_admin::FSYNC,
    write_block::FSYNC_UNLOCK,
    write_block::SET_USER_WRITE_BLOCK_MODE,
    fcv::SET_FCV,
    cluster_admin::COMPACT,
    cluster_admin::AUTO_COMPACT,
    cluster_admin::SHUTDOWN,
    admin::KILL_OP,
    admin::CURRENT_OP,
    admin::REPL_SET_GET_STATUS,
    sharding::ENABLE_SHARDING,
    sharding::SHARD_COLLECTION,
    reshard::RESHARD_COLLECTION,
    reshard::REFINE_COLLECTION_SHARD_KEY,
    reshard::ABORT_RESHARD_COLLECTION,
    move_collection::MOVE_COLLECTION,
    placement::UNTRACK_UNSHARDED_COLLECTION,
    placement::RESET_PLACEMENT_HISTORY,
    move_collection::UNSHARD_COLLECTION,
    move_collection::REWRITE_COLLECTION,
    move_collection::ABORT_MOVE_COLLECTION,
    move_collection::ABORT_UNSHARD_COLLECTION,
    move_collection::ABORT_REWRITE_COLLECTION,
    move_collection::COMMIT_RESHARD_COLLECTION,
    query_analysis::CONFIGURE_QUERY_ANALYZER,
    shard_key_analysis::ANALYZE_SHARD_KEY,
    zones::ADD_SHARD_TO_ZONE,
    zones::REMOVE_SHARD_FROM_ZONE,
    zones::UPDATE_ZONE_KEY_RANGE,
    balancing::LIST_SHARDS,
    balancing::BALANCER_START,
    balancing::BALANCER_STOP,
    balancing::BALANCER_STATUS,
    balancing::CONFIGURE_COLLECTION_BALANCING,
    balancing::BALANCER_COLLECTION_STATUS,
    chunks::SPLIT,
    chunks::SPLIT_VECTOR,
    chunks::MOVE_CHUNK,
    chunks::MOVE_RANGE,
    chunks::MERGE_CHUNKS,
    chunks::CLEAR_JUMBO_FLAG,
    chunks::MERGE_ALL_CHUNKS_ON_SHARD,
    balancing::SET_ALLOW_MIGRATIONS,
    primaries::MOVE_PRIMARY,
    shards::ADD_SHARD,
    shards::REMOVE_SHARD,
    shards::START_SHARD_DRAINING,
    shards::STOP_SHARD_DRAINING,
    shards::SHARD_DRAINING_STATUS,
    shards::COMMIT_SHARD_REMOVAL,
    router_info::GET_SHARD_MAP,
    router_info::GET_SHARD_VERSION,
    router_info::FLUSH_ROUTER_CONFIG,
    router_info::CHECK_METADATA_CONSISTENCY,
    router_info::APPEND_OPLOG_NOTE,
    router_info::TRANSITION_TO_DEDICATED_CONFIG_SERVER,
    mapreduce::MAP_REDUCE,
    crud::INSERT,
    crud::UPDATE,
    crud::DELETE,
    crud::FIND_AND_MODIFY,
    crud::FIND_AND_MODIFY_LEGACY,
    crud::BULK_WRITE,
    query::FIND,
    query::GET_MORE,
    query::KILL_CURSORS,
    query::COUNT,
    query::DISTINCT,
    catalog::CREATE,
    catalog::DROP,
    catalog::RENAME_COLLECTION,
    capped::CONVERT_TO_CAPPED,
    catalog::COLL_MOD,
    catalog::LIST_DATABASES,
    catalog::LIST_COLLECTIONS,
    catalog::LIST_INDEXES,
    indexes::CREATE_INDEXES,
    indexes::DROP_INDEXES,
    search_indexes::CREATE_SEARCH_INDEXES,
    search_indexes::LIST_SEARCH_INDEXES,
    search_indexes::UPDATE_SEARCH_INDEX,
    search_indexes::DROP_SEARCH_INDEX,
    search_recall::SEARCH_INDEX_RECALL,
    catalog::DROP_DATABASE,
    session::END_SESSIONS,
    session::REFRESH_SESSIONS,
    session::KILL_SESSIONS,
    session::KILL_ALL_SESSIONS,
    session::START_SESSION,
    session::KILL_ALL_SESSIONS_BY_PATTERN,
    maintenance::DATA_SIZE,
    maintenance::LOG_ROTATE,
    maintenance::DROP_CONNECTIONS,
    maintenance::LOCK_INFO,
    maintenance::CONN_POOL_STATS,
    maintenance::IS_DB_GRID,
    maintenance::ROTATE_CERTIFICATES,
    diagnostics::BUILD_INFO,
    diagnostics::HOST_INFO,
    diagnostics::SERVER_STATUS,
    diagnostics::CONNECTION_STATUS,
    diagnostics::LIST_COMMANDS,
    diagnostics::GET_CMD_LINE_OPTS,
    diagnostics::GET_LOG,
    diagnostics::DB_STATS,
    diagnostics::COLL_STATS,
    profile::PROFILE,
    validate::VALIDATE,
    diagnostic_data::GET_DIAGNOSTIC_DATA,
];

/// The commands of this module and its submodules, as [`run`] takes them (with the lower-case
/// `findandmodify` that [`crate::concerns::canonical`] names `findAndModify`).
pub fn data_command_names() -> impl Iterator<Item = &'static str> {
    NAMES
        .iter()
        .chain(&[txn::COMMIT_TRANSACTION, txn::ABORT_TRANSACTION])
        .chain(&users::NAMES)
        .chain(&roles::NAMES)
        .chain(&api_keys::NAMES)
        .chain(&embedding_models::NAMES)
        .chain(&embedding_providers::NAMES)
        .chain(&replset::NAMES)
        .copied()
}

/// Whether `name` is one of this module's commands.
pub fn is_data_command(name: &str) -> bool {
    let name = crate::concerns::canonical(name);
    data_command_names().any(|n| crate::concerns::canonical(n) == name)
}

/// Runs the command of `ctx`; `None` if it is not one of this module's.
pub fn run<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Option<Result<Document, CommandError>> {
    if !is_data_command(ctx.name()) {
        return None;
    }
    Some(session_info(ctx).and_then(|()| {
        // The cluster's default concerns apply to the commands without their own (007 FR-018).
        let d = cluster_admin::current(ctx)?;
        let limit =
            hot::of(ctx.shared).expression_memory.load(std::sync::atomic::Ordering::Relaxed);
        let limit = u64::try_from(limit).unwrap_or(u64::MAX);
        teseladb_exec::expr::optimize::with_expression_memory_limit(limit, || {
            // A failed sample never fails the command.
            let _ = query_analysis::sample(ctx);
            crate::concerns::with_defaults(d.read, d.write, || match fle::intercept(ctx) {
                Some(r) => r,
                None => command(ctx),
            })
        })
    }))
}

/// Reads the command's session fields, as every command does, and records the session's use.
fn session_info<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<(), CommandError> {
    let lsid = args::lsid(ctx.cmd)?;
    args::txn_number(ctx.cmd)?;
    if let Some(l) = lsid {
        let now = ctx.backend.now_ms();
        let owner = session::caller(ctx.backend);
        lock(ctx.shared).sessions.touch(l, &owner, now);
    }
    Ok(())
}

pub(crate) fn command<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    // A change stream refuses a buckets namespace as an internal one (014, measured).
    if let Value::String(coll) = ctx.first()
        && !change_stream::opens(ctx.cmd)
    {
        timeseries::legacy_buckets(ctx.db, coll, ctx.name())?;
    }
    if query_shape::SHAPED.contains(&ctx.name()) {
        return shaped(ctx);
    }
    if ctx.name() == explain::EXPLAIN
        && let Some(Value::Document(inner)) = ctx.cmd.get(explain::EXPLAIN)
    {
        // `explain` plans under the shape's index hints and ignores `reject` (measured).
        let settings = query_settings::applying(ctx.backend, ctx.shared, ctx.db, inner)?;
        return with_settings_indexes(ctx, inner, settings.as_ref(), dispatch);
    }
    dispatch(ctx)
}

/// Runs `run` on `ctx` with the indexes `settings` allow on the collection of command `target`.
fn with_settings_indexes<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    target: &Document,
    settings: Option<&Document>,
    run: fn(&mut Ctx<'_, B>) -> Result<Document, CommandError>,
) -> Result<Document, CommandError> {
    let coll = match target.iter().next() {
        Some((_, Value::String(c))) => c.clone(),
        _ => return run(ctx),
    };
    let Some(allowed) = query_settings::allowed_indexes(settings, ctx.db, &coll) else {
        return run(ctx);
    };
    let ns = Namespace { db: ctx.db.to_owned(), coll };
    match ctx.backend.collection(&ns)? {
        Some(c) => plan_exec::with_allowed_indexes(c.id, allowed, || run(ctx)),
        None => run(ctx),
    }
}

/// A command with a query shape: its query settings first (010 FR-023), then the run, counted
/// in `$queryStats`.
fn shaped<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    let settings = match query_settings::applying(ctx.backend, ctx.shared, ctx.db, ctx.cmd) {
        Ok(s) => s,
        // A node that refuses requests (a statement refused in a transaction) still reads the
        // command's arguments first, and their errors come first (measured).
        Err(e) => return dispatch(ctx).and(Err(e)),
    };
    query_settings::check_rejected(settings.as_ref())?;
    let limited = match query_settings::max_time_ms(settings.as_ref()) {
        Some(ms) if ctx.cmd.get("maxTimeMS").is_none() => {
            Some(ctx.cmd.clone().with("maxTimeMS", ms))
        }
        _ => None,
    };
    let cmd = limited.as_ref().unwrap_or(ctx.cmd);
    let start = query_stats_start(ctx.backend);
    // The shape's index hints limit the indexes of its collection in the run too (measured on
    // a reference replica set member 9.0.4 on 02-11-2026 with `$indexStats`).
    let reply = with_settings_indexes(
        &mut Ctx { backend: &mut *ctx.backend, shared: ctx.shared, db: ctx.db, cmd },
        cmd,
        settings.as_ref(),
        dispatch,
    )?;
    // The shape only of a sampled query: the others cost no more than the draw.
    if sampled(ctx)
        && let Some(shape) = query_shape::shape(ctx.db, ctx.cmd)
    {
        let run = query_stats_batch(ctx.backend, &start, returned(&reply));
        let plan = ctx.backend.op_plan();
        let planner = query_stats::Planner {
            has_sort_stage: sorts_in_memory(ctx.cmd, plan.as_ref()),
            from_multi_planner: plan
                .as_ref()
                .is_some_and(|p| p.get(plan_exec::MULTI_PLANNED) == Some(&Value::Boolean(true))),
            from_plan_cache: plan
                .as_ref()
                .is_some_and(|p| p.get(plan_exec::FROM_CACHE) == Some(&Value::Boolean(true))),
            planning_micros: match plan.as_ref().and_then(|p| p.get(plan_exec::PLANNING_TIME)) {
                Some(Value::Int64(n)) => *n,
                _ => 0,
            },
            ..run.planner
        };
        let run = query_stats::Run { first_micros: run.micros, planner, ..run };
        count_query(ctx, &shape, run, &reply);
    }
    Ok(reply)
}

/// Whether command `cmd`, whose read noted `plan`, sorts in memory or on disk (`hasSortStage`
/// of `$queryStats`, measured on the reference router 9.0.4): a `find` whose sort its index does
/// not give, an `aggregate` with a `$sort`, `$sortByCount` or a window that sorts, unless its only
/// sort leads the pipeline (after `$match`) and its index gives it.
fn sorts_in_memory(cmd: &Document, plan: Option<&Document>) -> bool {
    let served = plan.is_some_and(|p| p.get(plan_exec::SORT_SERVED) == Some(&Value::Boolean(true)));
    let non_empty = |v: Option<&Value>| matches!(v, Some(Value::Document(d)) if !d.is_empty());
    match cmd.iter().next().map(|(k, _)| k) {
        Some("find") => non_empty(cmd.get("sort")) && !served,
        Some("aggregate") => {
            // The command ran: its pipeline is an array of stages of one field each.
            let stages = match cmd.get("pipeline") {
                Some(Value::Array(stages)) => stages.as_slice(),
                _ => &[],
            };
            let mut leading = true;
            let mut sorts = Vec::new();
            for st in stages {
                let first = match st {
                    Value::Document(d) => d.iter().next(),
                    _ => None,
                };
                let (name, spec) = first.unwrap_or(("", &Value::Null));
                let sorting = match name {
                    "$sort" | "$sortByCount" => true,
                    "$setWindowFields" | "$fill" => {
                        matches!(spec, Value::Document(w) if non_empty(w.get("sortBy")))
                    }
                    _ => false,
                };
                if sorting {
                    sorts.push(leading && name == "$sort");
                }
                leading &= name == "$match";
            }
            match sorts.as_slice() {
                [] => false,
                [first] => !(*first && served),
                _ => true,
            }
        }
        _ => false,
    }
}

/// Whether `$queryStats` counts the query of `ctx`, by its parameters.
fn sampled<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> bool {
    let now = ctx.backend.now_ms();
    let (limit, rate) = {
        let g = lock(ctx.shared);
        (g.params.query_stats_rate_limit, g.params.query_stats_sample_rate())
    };
    // A draw only where it decides something.
    let random = if rate > 0.0 && rate < 1.0 { ctx.backend.random() } else { 0 };
    lock(ctx.shared).query_stats.sample(limit, rate, random, now)
}

/// Where a batch started, for `$queryStats`: the clock, the thread's CPU time and what the
/// operation had examined.
pub(crate) struct BatchStart {
    micros: u64,
    cpu: Option<u64>,
    reads: crate::ops::OpReads,
    spilled: u64,
}

/// The start of a batch on `backend`.
pub(crate) fn query_stats_start<B: Backend + ?Sized>(backend: &mut B) -> BatchStart {
    BatchStart {
        micros: backend.now_micros(),
        cpu: backend.thread_cpu_nanos(),
        reads: backend.op_reads(),
        spilled: teseladb_exec::pipeline::spill::runs_written(),
    }
}

/// What the batch that began at `start` counted, having returned `docs` documents.
pub(crate) fn query_stats_batch<B: Backend + ?Sized>(
    backend: &mut B,
    start: &BatchStart,
    docs: i64,
) -> query_stats::Run {
    let long = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
    let reads = backend.op_reads();
    query_stats::Run {
        micros: long(backend.now_micros().saturating_sub(start.micros)),
        first_micros: 0,
        docs_returned: docs,
        keys_examined: long(reads.keys.saturating_sub(start.reads.keys)),
        docs_examined: long(reads.docs.saturating_sub(start.reads.docs)),
        cpu_nanos: start
            .cpu
            .zip(backend.thread_cpu_nanos())
            .map(|(a, b)| long(b.saturating_sub(a))),
        planner: query_stats::Planner {
            used_disk: teseladb_exec::pipeline::spill::runs_written() > start.spilled,
            ..query_stats::Planner::default()
        },
    }
}

/// Counts in `$queryStats` the query of `ctx`, of shape `shape`, that counted `run` and
/// answered `reply`, if the node samples it: now, or when its cursor ends.
fn count_query<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    shape: &query_shape::Shape,
    run: query_stats::Run,
    reply: &Document,
) {
    let now = ctx.backend.now_ms();
    let client = ctx.backend.op_client();
    let mut g = lock(ctx.shared);
    let Some(keyed) = query_stats::keyed(ctx.db, ctx.cmd, shape, client.as_ref()) else { return };
    let at = i64::try_from(now).unwrap_or(i64::MAX);
    let open = match reply.get("cursor") {
        Some(Value::Document(c)) => match c.get("id") {
            Some(Value::Int64(id)) if *id != 0 => Some(*id),
            _ => None,
        },
        _ => None,
    };
    match open {
        Some(id) => {
            let g = &mut *g;
            let cursors = &g.cursors;
            let pending = query_stats::Pending { keyed, run };
            g.query_stats.open(id, pending, |c| cursors.get(c).is_some(), at);
        }
        None => g.query_stats.record(keyed, run, at),
    }
}

/// The documents a reply returned: its first batch, its values or its count.
fn returned(reply: &Document) -> i64 {
    let n = match (reply.get("cursor"), reply.get("values"), reply.get("n")) {
        (Some(Value::Document(c)), _, _) => match c.get("firstBatch") {
            Some(Value::Array(b)) => b.len(),
            _ => 0,
        },
        (_, Some(Value::Array(v)), _) => v.len(),
        (_, _, Some(_)) => 1,
        _ => 0,
    };
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Runs the command of `ctx` by its name.
fn dispatch<B: Backend + ?Sized>(ctx: &mut Ctx<'_, B>) -> Result<Document, CommandError> {
    engines::reseed(ctx.backend.random());
    let enabled = hot::of(ctx.shared).javascript_enabled.load(std::sync::atomic::Ordering::Relaxed);
    let max_time = match ctx.cmd.get("maxTimeMS") {
        Some(Value::Int32(n)) => u64::try_from(*n).ok(),
        Some(Value::Int64(n)) => u64::try_from(*n).ok(),
        // A negative or NaN time saturates to 0, no limit, as an absent one.
        Some(Value::Double(x)) => Some(*x as u64),
        _ => None,
    };
    js::begin(enabled, ctx.backend.now_ms(), js::deadline_from(max_time));
    js::load_stored(ctx.backend, ctx.db, ctx.cmd)?;
    match crate::concerns::canonical(ctx.name()) {
        query_settings::SET_QUERY_SETTINGS => query_settings::set_query_settings(ctx),
        query_settings::REMOVE_QUERY_SETTINGS => query_settings::remove_query_settings(ctx),
        audit::LOG_APPLICATION_MESSAGE => audit::log_application_message(ctx),
        authz_collections::MERGE_AUTHZ_COLLECTIONS => authz_collections::merge(ctx),
        parameters::SET_CLUSTER_PARAMETER => parameters::set_cluster_parameter(ctx),
        parameters::GET_CLUSTER_PARAMETER => parameters::get_cluster_parameter(ctx),
        cluster_admin::GET_DEFAULT_RW_CONCERN => cluster_admin::get_default_rw_concern(ctx),
        cluster_admin::SET_DEFAULT_RW_CONCERN => cluster_admin::set_default_rw_concern(ctx),
        cluster_admin::FSYNC => cluster_admin::fsync(ctx),
        write_block::FSYNC_UNLOCK => write_block::fsync_unlock(ctx),
        write_block::SET_USER_WRITE_BLOCK_MODE => write_block::set_user_write_block_mode(ctx),
        fcv::SET_FCV => fcv::set_fcv(ctx),
        cluster_admin::COMPACT => cluster_admin::compact(ctx),
        cluster_admin::AUTO_COMPACT => cluster_admin::auto_compact(ctx),
        cluster_admin::SHUTDOWN => cluster_admin::shutdown(ctx),
        server_params::GET_PARAMETER => server_params::get_parameter(ctx),
        server_params::SET_PARAMETER => server_params::set_parameter(ctx),
        admin::KILL_OP => admin::kill_op(ctx),
        diagnostics::BUILD_INFO => diagnostics::build_info(ctx),
        diagnostics::HOST_INFO => diagnostics::host_info(ctx),
        diagnostics::SERVER_STATUS => diagnostics::server_status(ctx),
        diagnostics::CONNECTION_STATUS => diagnostics::connection_status(ctx),
        diagnostics::LIST_COMMANDS => diagnostics::list_commands(ctx),
        diagnostics::GET_CMD_LINE_OPTS => diagnostics::get_cmd_line_opts(ctx),
        diagnostics::GET_LOG => diagnostics::get_log(ctx),
        diagnostics::DB_STATS => diagnostics::db_stats(ctx),
        diagnostics::COLL_STATS => diagnostics::coll_stats(ctx),
        profile::PROFILE => profile::profile(ctx),
        validate::VALIDATE => validate::validate(ctx),
        fle::COMPACT | fle::CLEANUP => fle::compact(ctx),
        diagnostic_data::GET_DIAGNOSTIC_DATA => diagnostic_data::get_diagnostic_data(ctx),
        admin::CURRENT_OP => admin::current_op(ctx),
        admin::REPL_SET_GET_STATUS => admin::repl_set_get_status(ctx),
        apply_ops::APPLY_OPS => apply_ops::apply_ops(ctx),
        sharding::ENABLE_SHARDING => sharding::enable_sharding(ctx),
        sharding::SHARD_COLLECTION => sharding::shard_collection(ctx),
        reshard::RESHARD_COLLECTION => reshard::reshard_collection(ctx),
        reshard::REFINE_COLLECTION_SHARD_KEY => reshard::refine_collection_shard_key(ctx),
        reshard::ABORT_RESHARD_COLLECTION => reshard::abort_reshard_collection(ctx),
        move_collection::MOVE_COLLECTION => move_collection::move_collection(ctx),
        placement::UNTRACK_UNSHARDED_COLLECTION => placement::untrack_unsharded_collection(ctx),
        placement::RESET_PLACEMENT_HISTORY => placement::reset_placement_history(ctx),
        move_collection::UNSHARD_COLLECTION => move_collection::unshard_collection(ctx),
        move_collection::REWRITE_COLLECTION => move_collection::rewrite_collection(ctx),
        move_collection::ABORT_MOVE_COLLECTION => move_collection::abort_move_collection(ctx),
        move_collection::ABORT_UNSHARD_COLLECTION => move_collection::abort_unshard_collection(ctx),
        move_collection::ABORT_REWRITE_COLLECTION => move_collection::abort_rewrite_collection(ctx),
        move_collection::COMMIT_RESHARD_COLLECTION => {
            move_collection::commit_reshard_collection(ctx)
        }
        query_analysis::CONFIGURE_QUERY_ANALYZER => query_analysis::configure_query_analyzer(ctx),
        shard_key_analysis::ANALYZE_SHARD_KEY => shard_key_analysis::analyze_shard_key(ctx),
        zones::ADD_SHARD_TO_ZONE => zones::add_shard_to_zone(ctx),
        zones::REMOVE_SHARD_FROM_ZONE => zones::remove_shard_from_zone(ctx),
        zones::UPDATE_ZONE_KEY_RANGE => zones::update_zone_key_range(ctx),
        balancing::LIST_SHARDS => balancing::list_shards(ctx),
        balancing::BALANCER_START => balancing::balancer_start(ctx),
        balancing::BALANCER_STOP => balancing::balancer_stop(ctx),
        balancing::BALANCER_STATUS => balancing::balancer_status(ctx),
        balancing::CONFIGURE_COLLECTION_BALANCING => balancing::configure_collection_balancing(ctx),
        balancing::BALANCER_COLLECTION_STATUS => balancing::balancer_collection_status(ctx),
        chunks::SPLIT => chunks::split(ctx),
        chunks::SPLIT_VECTOR => chunks::split_vector(ctx),
        chunks::MOVE_CHUNK => chunks::move_chunk(ctx),
        chunks::MOVE_RANGE => chunks::move_range(ctx),
        chunks::MERGE_CHUNKS => chunks::merge_chunks(ctx),
        chunks::CLEAR_JUMBO_FLAG => chunks::clear_jumbo_flag(ctx),
        chunks::MERGE_ALL_CHUNKS_ON_SHARD => chunks::merge_all_chunks_on_shard(ctx),
        balancing::SET_ALLOW_MIGRATIONS => balancing::set_allow_migrations(ctx),
        primaries::MOVE_PRIMARY => primaries::move_primary(ctx),
        shards::ADD_SHARD => shards::add_shard(ctx),
        shards::REMOVE_SHARD => shards::remove_shard(ctx),
        shards::START_SHARD_DRAINING => shards::start_shard_draining(ctx),
        shards::STOP_SHARD_DRAINING => shards::stop_shard_draining(ctx),
        shards::SHARD_DRAINING_STATUS => shards::shard_draining_status(ctx),
        shards::COMMIT_SHARD_REMOVAL => shards::commit_shard_removal(ctx),
        router_info::GET_SHARD_MAP => router_info::get_shard_map(ctx),
        router_info::GET_SHARD_VERSION => router_info::get_shard_version(ctx),
        router_info::FLUSH_ROUTER_CONFIG => router_info::flush_router_config(ctx),
        router_info::CHECK_METADATA_CONSISTENCY => router_info::check_metadata_consistency(ctx),
        router_info::APPEND_OPLOG_NOTE => router_info::append_oplog_note(ctx),
        router_info::TRANSITION_TO_DEDICATED_CONFIG_SERVER => {
            router_info::transition_to_dedicated_config_server(ctx)
        }
        mapreduce::MAP_REDUCE => mapreduce::map_reduce(ctx),
        crud::INSERT => crud::insert(ctx),
        crud::UPDATE => crud::update(ctx),
        crud::DELETE => crud::delete(ctx),
        crud::FIND_AND_MODIFY | crud::FIND_AND_MODIFY_LEGACY => crud::find_and_modify(ctx),
        crud::BULK_WRITE => crud::bulk_write(ctx),
        query::FIND => query::find(ctx),
        aggregate::AGGREGATE => aggregate::aggregate(ctx),
        sql::SQL => sql::sql(ctx),
        sql_schema::SQL_SET_SCHEMA => sql_schema::sql_set_schema(ctx),
        sql_schema::SQL_GET_SCHEMA => sql_schema::sql_get_schema(ctx),
        sql_schema::SQL_GENERATE_SCHEMA => sql_schema::sql_generate_schema(ctx),
        plan_cache::PLAN_CACHE_CLEAR => plan_cache::plan_cache_clear(ctx),
        explain::EXPLAIN => explain::explain(ctx),
        query::GET_MORE => query::get_more(ctx),
        query::KILL_CURSORS => query::kill_cursors(ctx),
        query::COUNT => query::count(ctx),
        query::DISTINCT => query::distinct(ctx),
        catalog::CREATE => catalog::create(ctx),
        catalog::DROP => catalog::drop(ctx),
        catalog::RENAME_COLLECTION => catalog::rename(ctx),
        capped::CONVERT_TO_CAPPED => capped::convert_to_capped(ctx),
        catalog::COLL_MOD => catalog::coll_mod(ctx),
        catalog::LIST_DATABASES => catalog::list_databases(ctx),
        catalog::LIST_COLLECTIONS => catalog::list_collections(ctx),
        catalog::LIST_INDEXES => catalog::list_indexes(ctx),
        indexes::CREATE_INDEXES => indexes::create_indexes(ctx),
        indexes::DROP_INDEXES => indexes::drop_indexes(ctx),
        search_indexes::CREATE_SEARCH_INDEXES => search_indexes::create(ctx),
        search_indexes::LIST_SEARCH_INDEXES => search_indexes::list(ctx),
        search_indexes::UPDATE_SEARCH_INDEX => search_indexes::update(ctx),
        search_indexes::DROP_SEARCH_INDEX => search_indexes::drop(ctx),
        search_recall::SEARCH_INDEX_RECALL => search_recall::recall(ctx),
        catalog::DROP_DATABASE => catalog::drop_database(ctx),
        session::END_SESSIONS => session::end_sessions(ctx),
        session::REFRESH_SESSIONS => session::refresh_sessions(ctx),
        session::KILL_SESSIONS => session::kill_sessions(ctx),
        session::KILL_ALL_SESSIONS => session::kill_all_sessions(ctx),
        session::START_SESSION => session::start_session(ctx),
        session::KILL_ALL_SESSIONS_BY_PATTERN => session::kill_all_sessions_by_pattern(ctx),
        maintenance::DATA_SIZE => maintenance::data_size(ctx),
        maintenance::LOG_ROTATE => maintenance::log_rotate(ctx),
        maintenance::DROP_CONNECTIONS => maintenance::drop_connections(ctx),
        maintenance::LOCK_INFO => maintenance::lock_info(ctx),
        maintenance::CONN_POOL_STATS => maintenance::conn_pool_stats(ctx),
        maintenance::IS_DB_GRID => maintenance::is_db_grid(ctx),
        maintenance::ROTATE_CERTIFICATES => maintenance::rotate_certificates(ctx),
        maintenance::ARCHIVE_ROTATE_KEY => maintenance::archive_rotate_key(ctx),
        other if roles::NAMES.contains(&other) => {
            let name = other.to_owned();
            roles::run(ctx).unwrap_or_else(|| Err(not_found_error(&name)))
        }
        other if api_keys::NAMES.contains(&other) => {
            let name = other.to_owned();
            api_keys::run(ctx).unwrap_or_else(|| Err(not_found_error(&name)))
        }
        other if embedding_models::NAMES.contains(&other) => {
            let name = other.to_owned();
            embedding_models::run(ctx).unwrap_or_else(|| Err(not_found_error(&name)))
        }
        other if embedding_providers::NAMES.contains(&other) => {
            let name = other.to_owned();
            embedding_providers::run(ctx).unwrap_or_else(|| Err(not_found_error(&name)))
        }
        other if replset::NAMES.contains(&other) => {
            let name = other.to_owned();
            replset::run(ctx, &name)
        }
        other if users::NAMES.contains(&other) => {
            let name = other.to_owned();
            users::run(ctx).unwrap_or_else(|| Err(not_found_error(&name)))
        }
        other => {
            Err(CommandError::new(crate::error::COMMAND_NOT_FOUND, format!("no such cmd: {other}")))
        }
    }
}

fn not_found_error(name: &str) -> CommandError {
    CommandError::new(crate::error::COMMAND_NOT_FOUND, format!("no such cmd: {name}"))
}

/// A value as the reference server writes it in messages (`1`, `"a"`, `ObjectId('…')`).
pub fn display(v: &Value) -> String {
    let d = Document::new().with("v", v.clone());
    match d.to_bytes() {
        Ok(b) => match teseladb_bson::RawDoc::from_bytes(&b).ok().and_then(|r| r.get("v")) {
            Some(raw) => teseladb_mql::shell(raw),
            None => String::new(),
        },
        Err(_) => String::new(),
    }
}

/// A UUID as text (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`).
pub fn uuid_text(u: &[u8; 16]) -> String {
    let h: String = u.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// A session as the reference server names it in messages: its id and its user's `uid`.
pub fn session_text(lsid: u128) -> String {
    format!("{} - {ANONYMOUS_UID} -  - ", uuid_text(&lsid.to_be_bytes()))
}

/// A fresh UUID (version 4) from the backend's random numbers.
pub fn new_uuid<B: Backend + ?Sized>(b: &mut B) -> [u8; 16] {
    let mut u = [0u8; 16];
    u[..8].copy_from_slice(&b.random().to_be_bytes());
    u[8..].copy_from_slice(&b.random().to_be_bytes());
    u[6] = (u[6] & 0x0f) | 0x40;
    u[8] = (u[8] & 0x3f) | 0x80;
    u
}

/// A fresh ObjectId of the node: seconds of the cluster time, then the node's part
/// ([`ObjectIds`]).
pub fn new_object_id<B: Backend + ?Sized>(b: &mut B, shared: &Shared) -> [u8; 12] {
    let secs = u32::try_from(b.now_ms() / 1000).unwrap_or(u32::MAX);
    lock(shared).object_ids.next(secs, || b.random())
}
