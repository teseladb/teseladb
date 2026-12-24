//! An in-memory node for the command tests: a catalog applied as Group 0 applies it, the
//! documents in a map, and every write evaluated as the range's leader evaluates it.

use std::collections::BTreeMap;
use teseladb_keys::stored;

use teseladb_auth::users::{RoleName, UserName};
use teseladb_bson::{Document, Value};
use teseladb_hlc::Hlc;
use teseladb_meta::catalog::{Catalog, CatalogCommand, CatalogError, CollectionEntry, Namespace};
use teseladb_meta::indexes::{IndexCommand, IndexEntry, Indexes};
use teseladb_meta::security::{Principal, Security, SecurityError, SecurityOp};
use teseladb_range::host::Mutation;
use teseladb_range::read::ReadConcern;
use teseladb_session::retry::StatementKey;
use teseladb_wire::commands::config_db::COLLECTIONS;
use teseladb_wire::commands::mutation::Bound;
use teseladb_wire::commands::session::KillScope;
use teseladb_wire::commands::sharding;
use teseladb_wire::commands::{Backend, Ctx, LdapLogin, Shared, WriteOp, run};
use teseladb_wire::error::{
    CommandError, DATABASE_DIFFER_CASE, INTERNAL_ERROR, NAMESPACE_EXISTS, NAMESPACE_NOT_FOUND,
    UNSATISFIABLE_WRITE_CONCERN,
};

/// The node.
/// Versions by key, with their value type; `None` for a deletion.
pub type Versions = BTreeMap<Vec<u8>, Option<(u8, Vec<u8>)>>;

#[derive(Default)]
pub struct Mem {
    pub catalog: Catalog,
    pub data: BTreeMap<Vec<u8>, Vec<u8>>,
    pub dedup: BTreeMap<StatementKey, Vec<u8>>,
    pub index: u64,
    pub now: u64,
    /// How far the node's clock (`cluster_mark`) runs ahead of `now`, as a node's clock may run
    /// ahead of the commit of a write a leader on another node made.
    pub mark_ahead: u64,
    /// The mark of the last write committed.
    pub committed: Option<Hlc>,
    /// The monotonic clock in milliseconds when it differs from the cluster time `now`.
    pub mono: Option<u64>,
    /// The last deadline an operation set.
    pub last_deadline: Option<u64>,
    pub rnd: u64,
    /// Writes the range ran (not counting answers from the idempotence records).
    pub writes: usize,
    /// Rows the forward scans gave (`Backend::scan`, and each span of `Backend::scan_spans`).
    pub rows_scanned: usize,
    /// Documents the filtered scans handed out (`Backend::scan_matching`).
    pub matched: usize,
    /// Replicas: a `w` above it is unsatisfiable.
    pub replicas: u32,
    /// The node holds no range with its data, as a node that joined before its snapshots came
    /// (026 FR-035).
    pub holds_no_data: bool,
    /// The next write fails with this error.
    pub fail_next: Option<CommandError>,
    /// The shares `setParameter sqlShares` handed the node, in order (025 FR-028).
    pub sql_shares: Vec<i64>,
    /// The write concerns of the statement barriers asked for (005 FR-036).
    pub statement_barriers: Vec<teseladb_range::ack::WriteConcern>,
    /// Whether the statements of a command wait for a barrier now.
    pub open_statements: bool,
    /// The error the next statement barrier fails with.
    pub fail_barrier: Option<CommandError>,
    /// The write after this many more fails with this error (`(0, e)` is the next one).
    pub fail_write_at: Option<(usize, CommandError)>,
    pub shared: Shared,
    /// The kills sent to the other nodes; with `Some`, the next one fails with that error.
    pub killed: Vec<KillScope>,
    pub fail_kill: Option<CommandError>,
    /// The operations of the other nodes of the cluster, as each node describes its own.
    pub other_ops: Vec<Document>,
    /// Milliseconds the clock moves with each read of the range.
    pub tick: u64,
    /// The users and passwords the LDAP server of the node takes (013 PLAIN).
    pub ldap: Vec<(String, Vec<u8>)>,
    /// The groups of each LDAP user, as roles, when the node authorizes by LDAP (013 FR-026).
    pub ldap_groups: Option<Vec<(String, Vec<RoleName>)>>,
    /// `invalidateUserCache` calls.
    pub invalidations: usize,
    /// Lookups of the mark at which a database was added.
    pub database_marks: usize,
    /// The marks of the `$clusterTime`s clients sent (`Backend::observe_mark`).
    pub observed: Vec<Hlc>,
    /// What the STS answers to AWS authentication (status and body); `None`: unreachable.
    pub sts: Option<(u16, Vec<u8>)>,
    /// `oidcIdentityProviders` and the JWKS each provider gives, as JSON.
    pub oidc: Option<(String, Vec<u8>)>,
    /// The JWKS reads, with whether each was a refresh.
    pub jwks_reads: Vec<bool>,
    /// The requests sent to the STS.
    pub sts_requests: Vec<teseladb_auth::aws::StsRequest>,
    /// The service keys of the node's keytab (GSSAPI).
    pub kerberos: Vec<teseladb_auth::kerberos::ServiceKey>,
    /// Runs before each read of the range (a `killOp` from another connection).
    pub on_scan: Option<Box<dyn FnMut()>>,
    /// The cluster parameters.
    pub params: BTreeMap<String, Vec<u8>>,
    /// The last deadline the commands set.
    pub deadline: Option<u64>,
    /// What `process` reports.
    pub facts: teseladb_wire::commands::diagnostics::ProcessFacts,
    /// The users and roles of Group 0.
    pub security: Security,
    /// Whether the reads of users and roles see the copy of Group 0 as it was at the last
    /// [`Backend::catalog_barrier`], as a node behind the writes of another one does (013 T058).
    pub stale_security: bool,
    /// The copy those reads see, and the barriers taken.
    pub seen_security: Security,
    pub barriers: usize,
    /// The next this many security writes find a concurrent change (`usize::MAX`: all).
    pub fail_security_writes: usize,
    /// A user removed just before the next security write.
    pub drop_before_write: Option<UserName>,
    /// A role `(db, role)` removed just before the next security write.
    pub drop_role_before_write: Option<(String, String)>,
    /// The node lost its authorization lease (013 FR-012).
    pub lease_lost: bool,
    /// The user the running command's connection authenticated as.
    pub user: Option<UserName>,
    /// The privileges of that user when the node authorizes commands; `None` without
    /// authorization.
    pub user_privileges: Option<Vec<teseladb_auth::privileges::Privilege>>,
    /// The warning lines the commands logged: identifier, message, attributes.
    pub logged: Vec<(i32, String, Document)>,
    /// The `message` of each certificate rotation that ran.
    pub rotations: Vec<Option<String>>,
    /// The next certificate rotation fails with this error.
    pub fail_rotation: Option<CommandError>,
    /// The secondary indexes of Group 0 (009).
    pub indexes: Indexes,
    /// The changes of the indexes the commands made, in order (009 FR-006).
    pub index_log: Vec<IndexCommand>,
    /// The write concern of each write the range ran.
    pub concerns: Vec<teseladb_range::ack::WriteConcern>,
    /// Operations that ended.
    pub ended: usize,
    /// How many times a running operation asked whether it goes on (`Backend::interrupted`).
    pub asked: std::cell::Cell<usize>,
    /// Reads of the indexes since the last operation ended: a server pins each until then (009 FR-006).
    pub open_index_reads: usize,
    /// Where a second range starts: a write whose outcome reaches the other side of it from its
    /// first key is refused as the range refuses it (009 FR-003).
    pub split: Option<Vec<u8>>,
    /// The transactions across ranges that committed: their identifier and writes.
    pub txns: Vec<(Option<teseladb_range::intents::TxnId>, Vec<Vec<u8>>)>,
    /// The next this many transactions find a conflict.
    pub conflicts: usize,
    /// The transactions a conflict aborted: as a range's record, an aborted one never commits
    /// again, whatever its coordinator sends with its identifier.
    pub aborted: Vec<teseladb_range::intents::TxnId>,
    /// Once this many reads of this key have been answered, these versions (with their
    /// value type, `None` for a deletion) are written: an earlier send of a statement that
    /// commits meanwhile.
    pub after_look: Option<(Vec<u8>, usize, Versions)>,
    /// Group 0's settings that `group0_settings` reads and writes (018 zones).
    pub group0: BTreeMap<Vec<u8>, Vec<u8>>,
    /// The next this many writes of Group 0's settings find a concurrent change.
    pub group0_conflicts: usize,
    /// The write fences of the ranges (018): a write or an intent with a key in one is refused.
    pub fences: Vec<(Vec<u8>, Vec<u8>)>,
    /// The next pause lifts every fence (the critical section ended meanwhile).
    pub lift_on_pause: bool,
    /// The intents of client transactions, by transaction (008).
    pub intents: BTreeMap<u128, Vec<(Vec<u8>, teseladb_range::intents::IntentOp)>>,
    /// The next `PutIntents` fail with this error.
    pub intent_errors: Vec<teseladb_range::host::RangeError>,
    /// How many `PutIntents` succeed before those of `intent_errors` fail.
    pub intents_before_error: usize,
    /// The next commits of a record fail with this error.
    pub commit_errors: Vec<teseladb_range::host::RangeError>,
    /// The coordinator's memory budget for a client transaction, when not the node's.
    pub txn_budget: Option<usize>,
    /// The oldest mark the history keeps: a transaction's read below it is `SnapshotTooOld`.
    pub history_from: Option<Hlc>,
    /// The mark of the last read of a client transaction.
    pub txn_read_at: Option<Hlc>,
    /// A version the next read of a client transaction meets in its uncertainty window.
    pub uncertain_once: Option<Hlc>,
    /// The mark the running command's reads are served at (008 FR-012).
    pub read_mark: Option<teseladb_txn::causal::ReadMark>,
    /// The mark of the last scan.
    pub scanned_at: Option<Option<Hlc>>,
    /// Whether a command over several partitions fixes its one mark ([`Backend::fix_read_mark`],
    /// 005 FR-044), as a node's backend does: the documents as they were then, kept in `fixed`.
    pub fixes_marks: bool,
    /// The mark a command fixed and the documents at it: the scans at that mark read them, and
    /// what `on_scan_data` writes meanwhile is past the mark.
    pub fixed: Option<(Hlc, BTreeMap<Vec<u8>, Vec<u8>>)>,
    /// A version the next scan outside a transaction meets in its uncertainty window: the scan
    /// reads again at its mark and raises the command's, as a node's backend does (008 FR-008).
    pub uncertain_scan: Option<Hlc>,
    /// Value types other than a document's, by key (written by transactions).
    pub types: BTreeMap<Vec<u8>, u8>,
    /// How many times a command read a collection's catalog entry.
    pub catalog_reads: usize,
    /// Rounds of reads inside transactions: one per `txn_get` or `txn_scan`, one per batch of
    /// `txn_points` or `txn_gets`.
    pub txn_rounds: usize,
    /// How many `PutIntents` and one-phase commits the ranges took.
    pub intent_puts: usize,
    /// The next local identifier of a new document (009 FR-023), as a range's leader gives it;
    /// with `unnumbered`, the writes keep none, as before every node read the format.
    pub next_local: u32,
    pub unnumbered: bool,
    pub one_phase: usize,
    /// The catalog of embedding models of Group 0 with its live nodes (026 FR-014).
    pub embed_models: teseladb_wire::commands::embedding_models::EmbedModelsView,
    /// What the node's check of a whole model file gives, by its SHA-256.
    pub embed_files:
        BTreeMap<[u8; 32], Result<teseladb_meta::embedding_models::ModelEntry, String>>,
    /// The node's copies of model files, as `loadEmbeddingModel` wrote them.
    pub embed_copies: BTreeMap<[u8; 32], Vec<u8>>,
    /// Group 0 of the embedding providers (026 FR-062): `setEmbeddingProvider` applies its entries there, and the view
    /// of the models takes the providers from it.
    pub provider_group0: Option<Box<teseladb_meta::group0::Group0Sm>>,
    /// The cluster's archive key the node seals the providers' keys with, as id 1 of `provider_group0`.
    pub provider_archive_key: Option<[u8; 32]>,
    /// The one-phase commits of client transactions, by session and number, with their marks
    /// (008 FR-022), and those a recovery refused.
    pub decided: BTreeMap<(u128, i64), Hlc>,
    pub refused: std::collections::BTreeSet<(u128, i64)>,
    /// Lock requests of transactions that hold their writes.
    pub locks: usize,
    /// Requests to let go of a transaction's locks.
    pub unlocks: usize,
    /// The range refuses the locks as if the keys had moved: the statements put intents.
    pub lock_moved: bool,
    /// Every version written, at its mark: what a change stream reads (014).
    pub history: Vec<teseladb_range::changes::Versioned>,
    /// Runs before each read of the range with its first key and the data: another node's
    /// write meanwhile (009, `prepareUnique`).
    pub on_scan_data: Option<ScanHook>,
    /// The nodes `config.shards` lists, by name.
    pub shards: Vec<String>,
    /// The shards `config.shards` lists as draining.
    pub draining: Vec<String>,
    /// The hosts of the nodes Group 0 holds as non-voting (025 FR-080).
    pub non_voting: Vec<String>,
    /// Group 0 refuses every change of a node's voting state.
    pub voting_refused: bool,
    /// What `config.databases` lists, if set.
    pub databases_docs: Option<Vec<Document>>,
    /// The transactions' records, as their range keeps them (008): session, state and commit mark.
    pub records: BTreeMap<u128, (u128, teseladb_range::intents::TxnStatus, Hlc)>,
    /// The records a coordinator began (a recovery's own record was not).
    pub begun: std::collections::BTreeSet<u128>,
    /// The next pushes of a record fail with this error (its range cannot be reached).
    pub push_errors: Vec<teseladb_range::host::RangeError>,
    /// Versions the reads of client transactions meet in their windows after `uncertain_once`.
    pub uncertain_more: Vec<Hlc>,
    /// Pauses a waiting command takes before its time runs out (none: it runs out at once).
    pub pauses_left: usize,
    /// The node gets its authorization lease back during the next pause.
    pub lease_back_on_pause: bool,
    /// How many reads of the changes still give a resolved mark one millisecond behind the
    /// clock, as a range whose oldest intent is not resolved yet (011 FR-010).
    pub changes_lag: usize,
    /// The next change stream read fails with this error (014).
    pub fail_changes: Option<CommandError>,
    /// The next resolutions of intents fail with this error.
    pub resolve_errors: Vec<teseladb_range::host::RangeError>,
    /// A commit's wait for the clock runs out.
    pub wait_clock_fails: bool,
    /// The node knows no range for any key.
    pub no_route: bool,
    /// The highest feature compatibility version some node runs (007 FR-027).
    pub fcv_limit: Option<String>,
    /// The nodes that still hold or write column pieces (025 FR-056); each wait for them takes one
    /// away, as the compactions would, and fails while some are left.
    pub piece_holders: usize,
    /// How many times `setFeatureCompatibilityVersion` waited for the column pieces.
    pub piece_waits: usize,
    /// Every node keeps the documents of a new collection in `_id` order (D-153).
    pub ordered_ids: bool,
    /// How many partitions a new collection is spread over (D-186); 0 or 1: none.
    pub partitions: u8,
    /// What it answers as the signal of every collection's multikey marks (010 FR-037); `None`:
    /// it cannot tell, as a backend without ranges.
    pub marks_signal: Option<teseladb_wire::commands::MarksSignal>,
    /// Whether it folds the spans of an index scan's document keys where they are stored, as a
    /// node's cores do (`Backend::scatter_groups_runs`, 010 FR-034).
    pub folds_runs: bool,
    /// Calls of `scatter_groups_runs` it took, those it folded and those a span of which held
    /// more documents than its cap.
    pub runs_asked: usize,
    pub runs_folded: usize,
    pub runs_left: usize,
    /// Documents the folds of those spans examined.
    pub runs_examined: usize,
    /// Whether it reads the entries of an index itself to fold the span of their documents, as
    /// a node's cores do (`Backend::scatter_groups_index`, 010 FR-034); without it, it declines.
    pub folds_index: bool,
    /// Calls of `scatter_groups_index` it took and those it folded.
    pub index_asked: usize,
    pub index_folded: usize,
    /// Calls of `write_all` with writes for several ranges at once (D-186).
    pub batches_at_once: usize,
    /// Answers of the other nodes that do not apply the write gates yet (007 FR-029).
    pub gate_lagging: usize,
    /// The tenants Group 0 knows, by number and name (007 FR-025).
    pub tenants: Vec<(u32, String)>,
    /// The tenant the commands run in, the default one unless a test sets it (as `$tenant` does).
    pub running_tenant: u32,
    /// The tenants suspended (007 FR-034).
    pub suspended: Vec<u32>,
    /// Every node of the cluster has `--archive-url` (025 FR-060).
    pub archive_ready: bool,
    /// Why the node cannot share its archive key (encryption at rest without a PKI, 025 FR-066).
    pub archive_unshared: Option<String>,
    /// The id of the cluster's current archive key (`archiveRotateKey`).
    pub archive_key: u16,
    /// The audit events the node wrote, by type and parameter.
    pub audited: Vec<(teseladb_auth::audit::AuditType, Document)>,
    /// A node of the cluster runs a version without the SQL frames (025 FR-056).
    pub old_sql_node: bool,
    /// The node reports the section `sql` of `serverStatus`, as a node of the server does (025 FR-086).
    pub sql_section: bool,
    /// The places of the queue of SQL statements taken (025 FR-038).
    pub sql_places: usize,
    /// The flag of `killOp` each SQL statement the node ran came with (025 FR-025).
    pub sql_interrupts: Vec<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>>,
    /// With `Some(n)`, a statement opened for a cursor gives its rows `n` at a time as the cursor asks, as a node's
    /// statement does ([`ScriptedRows`]); without, it runs whole (025 T229).
    pub sql_stream_rows: Option<usize>,
    /// With `true`, the next statement opened finds its first table's schema record taken away after it was planned,
    /// and fails as a fragment that finds a newer version does (F013); the flag goes back to `false`.
    pub sql_schema_changes_at_open: bool,
    /// The schema versions of the tables of each statement opened, in order.
    pub sql_open_versions: Vec<Vec<u64>>,
    /// What the cursors asked of their statements, in order.
    pub sql_asks: std::sync::Arc<std::sync::Mutex<Vec<teseladb_wire::commands::sql::SqlWant>>>,
    /// The statements opened for a cursor that ended (their handle dropped).
    pub sql_streams_ended: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The tenants whose `archiveEnabled` switch is on (025 FR-079).
    pub archive_tenants: Vec<u32>,
    /// The access list of every tenant (007 FR-035).
    pub sources: Vec<String>,
    /// The catalog changes, at the node's clock (014 FR-014).
    pub ddl: teseladb_meta::ddl_log::DdlLog,
    /// How far behind the clock the ranges' resolved mark goes, in milliseconds (014 FR-004).
    pub resolved_lag_ms: u64,
    /// The most a read of the changes goes past its start, in milliseconds: a range's leader
    /// answers part of what was asked when its budget of bytes runs out (014 FR-004,
    /// `teseladb_range::changes::ANSWER_BYTES`); zero: no limit. A read from zero has none.
    pub changes_window_ms: u64,
    /// Milliseconds the clock moves on at each pause of a waiting command.
    pub pause_ms: u64,
    /// What a node announces of its inference during the next pause of a waiting command, as a node that has just
    /// joined does once its announcement reaches Group 0 (026 FR-014).
    pub announce_on_pause:
        Option<(teseladb_types::NodeId, teseladb_meta::embedding_models::NodeInference)>,
    /// The change stream reads of ranges so far (014 FR-012).
    pub change_reads: usize,
    /// The versions the reads of the ranges' changes gave so far (`range_changes`).
    pub change_rows: usize,
    /// The documents of `config.settings` Group 0 keeps (007 FR-017), if the node is part of a
    /// cluster that keeps them (`None`: it refuses, as a node alone does).
    pub settings: Option<Vec<Document>>,
    /// Changes of `config.settings` that find another change before them: each answers that a
    /// document is no longer as it was read.
    pub settings_conflicts: usize,
    /// The ranges the router knows (018 chunks); the chunk commands' orders apply to them at
    /// once.
    pub routes: Vec<teseladb_router::table::RouteEntry>,
    /// Whether the router does not answer: asking for the ranges fails.
    pub routes_fail: bool,
    /// The range orders sent to Group 0, in order.
    pub range_orders: Vec<teseladb_meta::command::Group0Command>,
    /// Range orders Group 0 refuses, with this error.
    pub refuse_orders: Option<CommandError>,
    /// Range orders Group 0 takes but has not applied yet: they are kept in `range_orders` and the
    /// routes stay as they were.
    pub hold_orders: bool,
    /// The live bytes the state machines of these ranges keep; a range left out has those of
    /// the versions in its bounds.
    pub range_live: BTreeMap<teseladb_types::GroupId, u64>,
    /// Documents the scans gave.
    pub scanned_rows: usize,
    /// Reads of one interval ([`Backend::scan`]): each is a trip to the interval's ranges.
    pub scans: usize,
    /// Reads of several spans at once ([`Backend::scan_spans`]), each a trip to the ranges.
    pub span_reads: usize,
    /// The spans those reads read, each also counted by `on_scan`.
    pub spans_batched: usize,
    /// Runs before each read of the changes (another client's writes while a resharding reads
    /// the history, 018).
    pub on_changes: Option<NodeHook>,
    /// Runs after each catalog write with its command (another client's DDL right after it).
    pub after_catalog_write: Option<CatalogHook>,
    /// Runs before each change of the indexes with its command (another client's index DDL that
    /// reaches Group 0 just before it).
    pub before_index_write: Option<IndexHook>,
    /// Runs at each pause of a waiting command (another client's work that goes on meanwhile).
    pub on_pause: Option<NodeHook>,
    /// The objects of the archive store: each file's `(key, stored document)` rows (025 T157).
    pub archive_files: BTreeMap<String, Vec<(Vec<u8>, Vec<u8>)>>,
    /// The archive store does not answer.
    pub archive_store_down: bool,
    /// Files the reads took from the store.
    pub archive_file_reads: usize,
    /// Reads that went through [`teseladb_wire::archive_reads`].
    pub archive_reads: usize,
    /// The embedding models the tenant sees (026 FR-030).
    pub embed_catalog: teseladb_wire::commands::search_indexes::EmbedCatalog,
    /// The tenants whose catalog of embedding models was asked for.
    pub embed_catalog_asked: Vec<u32>,
    /// The query texts asked to be embedded, with their model (026 FR-039).
    pub embedded: Vec<(String, String)>,
    /// What an embedding of a query text answers on a node with an embedder: the vector and the
    /// milliseconds the clock moves while it embeds. `None`: the node has no embedder.
    pub embed_answer: Option<(Vec<f32>, u64)>,
    /// The tenant and the pins of the index of each query text asked to be embedded.
    pub embed_asked: Vec<(u32, Vec<teseladb_meta::indexes::SearchModelPin>)>,
    /// Whether the node's cache of embedded queries answers.
    pub embed_cache_hit: bool,
    /// The rerank calls (026 FR-086): the tenant, the model, the query and the texts of each.
    pub reranked: Vec<(u32, String, String, Vec<String>)>,
    /// The error every rerank call answers (the tenant's token cap, a provider that does not answer).
    pub rerank_refuse: Option<CommandError>,
    /// The rerank calls after which `interrupted` answers `MaxTimeMSExpired`, as an operation whose `maxTimeMS` ran
    /// out while it scored.
    pub rerank_time_after: Option<usize>,
    /// Whether the node embeds the documents of its indexes with automatic embedding fields, with [`Keywords`].
    pub embeds_documents: bool,
    /// The pins of each batch of versions the node was asked to embed (026 FR-028, FR-047).
    pub embed_documents_asked: Vec<Vec<teseladb_meta::indexes::SearchModelPin>>,
}

/// The words [`Keywords`] gives a component each, in this order; the last component is a constant, so that no text
/// with a token has a vector of norm 0.
pub const KEYWORDS: [&str; 3] = ["gato", "perro", "pez"];

/// The test node's document embedder: a vector of the field's dimensions whose first components count the
/// [`KEYWORDS`] of the text, the next one is 0.1, and the rest 0.
pub struct Keywords;

/// A job of [`Keywords`].
pub struct KeywordsJob {
    dims: usize,
    counts: [u32; KEYWORDS.len()],
    words: u64,
}

impl teseladb_search::embed_source::EmbedJob for KeywordsJob {
    fn start(&mut self) {
        self.counts = [0; KEYWORDS.len()];
        self.words = 0;
    }

    fn step(&mut self, text: &str, _: u32) -> teseladb_search::embed_source::Progress {
        for w in text.split_whitespace() {
            self.words += 1;
            if let Some(i) = KEYWORDS.iter().position(|k| *k == w) {
                self.counts[i] += 1;
            }
        }
        teseladb_search::embed_source::Progress::Done
    }

    fn finish(&mut self, out: &mut Vec<f32>) -> bool {
        out.clear();
        out.resize(self.dims, 0.0);
        for (o, c) in out.iter_mut().zip(self.counts) {
            *o = c as f32;
        }
        if let Some(o) = out.get_mut(KEYWORDS.len()) {
            *o = 0.1;
        }
        self.words > 0
    }

    fn tokens(&self) -> u64 {
        self.words
    }
}

impl teseladb_search::embed_source::EmbedSource for Keywords {
    type Job = KeywordsJob;

    fn job(&mut self, field: &teseladb_search::definition::AutoEmbedField) -> KeywordsJob {
        let dims = field.dimensions.and_then(|d| usize::try_from(d).ok()).unwrap_or(0);
        KeywordsJob { dims, counts: [0; KEYWORDS.len()], words: 0 }
    }

    fn step_tokens(&self) -> u32 {
        64
    }
}

/// The error of the test node, which has no embedder, to a query text.
pub const NO_EMBEDDER: &str = "the test node has no embedder";

/// The two sides of a read of a collection with released windows, over the node's map and its
/// store.
struct MemSides<'a> {
    mem: &'a mut Mem,
    /// The transaction's read, when the read is one: its mark, view and window.
    txn: Option<(Hlc, &'a teseladb_range::push::TxnView, Option<Hlc>)>,
}

impl teseladb_wire::archive_reads::ArchiveSides for MemSides<'_> {
    fn local(
        &mut self,
        (start, end): (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        match self.txn {
            Some((at, view, window)) => {
                let mut rows = self.mem.txn_scan_local(start, end, usize::MAX, at, view, window)?;
                if backward {
                    rows.reverse();
                }
                rows.truncate(limit);
                Ok(rows)
            }
            None => self.mem.scan_dir(start, end, limit, backward),
        }
    }

    fn file_rows(
        &mut self,
        file: &teseladb_wire::archive_reads::ReleasedFile,
    ) -> Result<teseladb_wire::archive_reads::FileRows, CommandError> {
        if self.mem.archive_store_down {
            return Err(teseladb_wire::archive_reads::unreachable_store(&file.object, "down"));
        }
        self.mem.archive_file_reads += 1;
        match self.mem.archive_files.get(&file.object) {
            Some(rows) => Ok(std::sync::Arc::new(rows.clone())),
            None => Err(teseladb_wire::archive_reads::damaged_file(&file.object, "missing")),
        }
    }
}

/// The two sides of a read of an index's entries in a collection with released windows: the
/// node's local entries, and those the documents of the store's files give.
struct MemIndexSides<'a> {
    mem: &'a mut Mem,
    /// `01 · tenant · collection · index` of the read's index.
    prefix: Vec<u8>,
    /// The collection's rules, its indexes among them.
    rules: teseladb_wire::commands::mutation::Rules,
    /// The released entries of the collection's documents and the read's mark.
    documents: (teseladb_wire::archive_reads::Released, Option<Hlc>),
}

impl teseladb_wire::archive_reads::IndexSides for MemIndexSides<'_> {
    fn local(
        &mut self,
        (start, end): (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        self.mem.scan_dir(start, end, limit, backward)
    }

    fn file_entries(
        &mut self,
        file: &teseladb_wire::archive_reads::ReleasedFile,
    ) -> Result<teseladb_wire::archive_reads::FileEntries, CommandError> {
        let mut sides = MemSides { mem: &mut *self.mem, txn: None };
        let rows = teseladb_wire::archive_reads::ArchiveSides::file_rows(&mut sides, file)?;
        let entries = teseladb_wire::archive_reads::file_entries(&self.rules, &self.prefix, &rows)?;
        Ok(std::sync::Arc::new(entries))
    }

    fn rewritten(&mut self, docs: &[Vec<u8>]) -> Result<Vec<bool>, CommandError> {
        let (released, read) = &self.documents;
        Ok(docs
            .iter()
            .map(|k| self.mem.data.get(k).is_some_and(|doc| !released.hides(k, doc, *read)))
            .collect())
    }
}

/// What a read of an index's entries needs of its collection beyond the released files.
struct MemIndexRead {
    /// The collection's rules, its indexes among them.
    rules: teseladb_wire::commands::mutation::Rules,
    /// The released entries of its documents.
    documents: teseladb_wire::archive_reads::Released,
}

impl Mem {
    /// The released windows of the collection whose index holds `key`, the index's prefix and
    /// what else the read needs, when it has some (025 T157).
    fn released_index_for(
        &mut self,
        key: &[u8],
    ) -> Option<(teseladb_wire::archive_reads::Released, Vec<u8>, MemIndexRead)> {
        let (released, prefix) =
            teseladb_wire::archive_reads::released_of_index(&self.catalog, key).ok()??;
        let number = teseladb_keys::space::collection_id_of(key)?;
        let (ns, coll) = self.catalog.by_number(number).map(|(n, c)| (n.clone(), c.clone()))?;
        let indexes = teseladb_wire::commands::crud::index_rules(self, &coll).ok()?;
        let rules =
            teseladb_wire::commands::crud::rules_of(&ns, &coll, true, None, indexes).ok()?;
        let docs = teseladb_wire::commands::query::documents_of(&coll);
        let documents = teseladb_wire::archive_reads::Released::of_key(&self.catalog, &docs.0)
            .ok()
            .flatten()?;
        self.archive_reads += 1;
        Some((released, prefix, MemIndexRead { rules, documents }))
    }

    /// A scan of the entries of an index of a collection with released windows (025 T157).
    fn index_scan(
        &mut self,
        (released, prefix, read): (teseladb_wire::archive_reads::Released, Vec<u8>, MemIndexRead),
        span: (&[u8], &[u8], usize),
        backward: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let mark = self.read_mark.map(|m| m.at);
        let documents = (read.documents, mark);
        let mut sides = MemIndexSides { mem: self, prefix, rules: read.rules, documents };
        teseladb_wire::archive_reads::index_scan(&mut sides, &released, mark, span, backward)
    }

    /// The released windows of the collection of `key`, when it has some (025 T157).
    fn released_for(&mut self, key: &[u8]) -> Option<teseladb_wire::archive_reads::Released> {
        let found = teseladb_wire::archive_reads::Released::of_key(&self.catalog, key).ok()?;
        if found.is_some() {
            self.archive_reads += 1;
        }
        found
    }
}

/// A change of the node by another client.
pub type NodeHook = Box<dyn FnMut(&mut Mem)>;
/// A change of the node by another client after a catalog write.
pub type CatalogHook = Box<dyn FnMut(&mut Mem, &CatalogCommand)>;
/// What runs before a change of the indexes, with its command.
pub type IndexHook = Box<dyn FnMut(&mut Mem, &IndexCommand)>;

/// A change of the data before a read of `[start, …)`.
pub type ScanHook = Box<dyn FnMut(&[u8], &mut BTreeMap<Vec<u8>, Vec<u8>>)>;

impl Mem {
    pub fn new() -> Mem {
        Mem { now: 1_700_000_000_000, replicas: 3, ..Mem::default() }
    }

    /// Refuses keys a fence holds, as the ranges do (018).
    pub fn check_fences(&self, keys: &[Vec<u8>]) -> Result<(), CommandError> {
        let held = |k: &Vec<u8>| self.fences.iter().any(|(s, e)| s <= k && k < e);
        match keys.iter().any(held) {
            true => Err(teseladb_wire::error::from_range(
                &teseladb_range::host::RangeError::Fenced,
                Default::default(),
            )),
            false => Ok(()),
        }
    }

    /// The node's mark now: its clock, as its writes and catalog changes get it.
    pub fn mark(&self) -> Hlc {
        Hlc { physical: self.now, logical: 0 }
    }

    /// Notes a version of `key` written at `ts` for the change streams.
    fn record(&mut self, key: &[u8], ts: Hlc, value: Option<(u8, Vec<u8>)>) {
        self.history.push(teseladb_range::changes::Versioned { key: key.to_vec(), ts, value });
    }

    /// Applies a committed write of a transaction at `ts`.
    fn apply_committed(&mut self, k: Vec<u8>, w: teseladb_range::intents::IntentOp, ts: Hlc) {
        match w {
            teseladb_range::intents::IntentOp::Put { value_type, value } => {
                self.record(&k, ts, Some((value_type, value.clone())));
                self.types.insert(k.clone(), value_type);
                self.data.insert(k, value);
            }
            teseladb_range::intents::IntentOp::Delete => {
                self.record(&k, ts, None);
                self.types.remove(&k);
                self.data.remove(&k);
            }
        }
    }

    /// The stored versions of the keys in `range` a range's scans return: all but those that only
    /// serve the history of a document (014).
    pub fn stored(
        &self,
        range: impl std::ops::RangeBounds<Vec<u8>>,
    ) -> BTreeMap<&Vec<u8>, &Vec<u8>> {
        let history = |k: &Vec<u8>| self.types.get(k) == Some(&teseladb_range::HISTORY_VALUE);
        self.data.range(range).filter(|(k, _)| !history(k)).collect()
    }

    /// Runs `cmd` on database `db`; the reply or the error document.
    pub fn run(&mut self, db: &str, cmd: Document) -> Document {
        let shared = std::mem::take(&mut self.shared);
        let mut ctx = Ctx { backend: self, shared: &shared, db, cmd: &cmd };
        let r = run(&mut ctx).expect("a command of the module");
        self.shared = shared;
        match r {
            Ok(d) => d,
            Err(e) => e.to_document(),
        }
    }
}

impl Mem {
    /// A read of a client transaction at `at`: what the range answers below the history.
    fn txn_read(&mut self, at: Hlc, window: Option<Hlc>) -> Result<(), CommandError> {
        self.txn_read_at = Some(at);
        if self.uncertain_once.is_none() && !self.uncertain_more.is_empty() {
            self.uncertain_once = Some(self.uncertain_more.remove(0));
        }
        if let (Some(ts), Some(end)) = (self.uncertain_once, window)
            && at < ts
            && ts <= end
        {
            self.uncertain_once = None;
            let e = teseladb_range::host::RangeError::ReadUncertain { ts };
            let ctx = teseladb_wire::error::RangeContext {
                retryable_write: false,
                max_time_expired: false,
            };
            return Err(teseladb_wire::error::from_range(&e, ctx));
        }
        if self.history_from.is_some_and(|from| at < from) {
            let e = teseladb_range::host::RangeError::SnapshotTooOld;
            let ctx = teseladb_wire::error::RangeContext {
                retryable_write: false,
                max_time_expired: false,
            };
            return Err(teseladb_wire::error::from_range(&e, ctx));
        }
        Ok(())
    }

    /// A scan in key order, or from the last key down (H-003), with the hooks of the tests.
    fn scan_dir(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        backward: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        if let (Some(version), Some(mut m)) = (self.uncertain_scan.take(), self.read_mark) {
            m.at = m.at.max(version);
            self.read_mark = Some(m);
        }
        self.scanned_at = Some(self.read_mark.map(|m| m.at));
        if let Some(m) = self.read_mark {
            self.txn_read(m.at, m.uncertain_to)?;
        }
        self.now += self.tick;
        if let Some(f) = self.on_scan.as_mut() {
            f();
        }
        if let Some(f) = self.on_scan_data.as_mut() {
            f(start, &mut self.data);
        }
        // As a range's scan: the versions that only serve the history are no documents.
        if start >= end {
            return Ok(Vec::new());
        }
        // At the mark the command fixed: the documents as they were then (005 FR-044).
        let at_fixed = match (self.read_mark, &self.fixed) {
            (Some(m), Some((at, docs))) if m.at == *at => Some(docs),
            _ => None,
        };
        let history = |k: &Vec<u8>| self.types.get(k) == Some(&teseladb_range::HISTORY_VALUE);
        let stored: BTreeMap<&Vec<u8>, &Vec<u8>> = match at_fixed {
            Some(docs) => {
                docs.range(start.to_vec()..end.to_vec()).filter(|(k, _)| !history(k)).collect()
            }
            None => self.stored(start.to_vec()..end.to_vec()),
        };
        let pairs: Box<dyn Iterator<Item = (&Vec<u8>, &Vec<u8>)>> = match backward {
            true => Box::new(stored.into_iter().rev()),
            false => Box::new(stored.into_iter()),
        };
        let rows: Vec<(Vec<u8>, Vec<u8>)> =
            pairs.take(limit).map(|(k, v)| (k.clone(), v.clone())).collect();
        self.scanned_rows += rows.len();
        Ok(rows)
    }
}

/// The reads of documents as stored, under the trait's methods that hand the commands their
/// BSON (003 FR-021), as the server's backend does.
impl Mem {
    fn scan_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        _: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let rows = match self.released_for(start) {
            Some(released) => {
                let read = self.read_mark.map(|m| m.at);
                let mut sides = MemSides { mem: self, txn: None };
                let span = (start, end, limit);
                teseladb_wire::archive_reads::scan(&mut sides, &released, read, span, false)?
            }
            None => match self.released_index_for(start) {
                Some(index) => self.index_scan(index, (start, end, limit), false)?,
                None => self.scan_dir(start, end, limit, false)?,
            },
        };
        self.rows_scanned += rows.len();
        Ok(rows)
    }

    fn scan_back_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        _: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        match self.released_for(start) {
            Some(released) => {
                let read = self.read_mark.map(|m| m.at);
                let mut sides = MemSides { mem: self, txn: None };
                let span = (start, end, limit);
                teseladb_wire::archive_reads::scan(&mut sides, &released, read, span, true)
            }
            None => match self.released_index_for(start) {
                Some(index) => self.index_scan(index, (start, end, limit), true),
                None => self.scan_dir(start, end, limit, true),
            },
        }
    }

    fn scan_spans_stored(
        &mut self,
        spans: &[teseladb_wire::commands::Span],
        concern: ReadConcern,
    ) -> Result<Vec<teseladb_wire::commands::Rows>, CommandError> {
        self.span_reads += 1;
        self.spans_batched += spans.len();
        spans
            .iter()
            .map(|s| match s.backward {
                true => self.scan_back(&s.start, &s.end, s.limit, concern),
                false => self.scan(&s.start, &s.end, s.limit, concern),
            })
            .collect()
    }

    fn txn_get_stored(
        &mut self,
        key: &[u8],
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Option<(u8, Vec<u8>)>, CommandError> {
        use teseladb_range::intents::IntentOp;
        if let Some(released) = self.released_for(key) {
            let mut sides = MemSides { mem: self, txn: Some((at, view, uncertain_to)) };
            let found = teseladb_wire::archive_reads::point(&mut sides, &released, Some(at), key)?;
            return Ok(found.map(|doc| (teseladb_wire::commands::mutation::DOCUMENT, doc)));
        }
        self.txn_rounds += 1;
        self.txn_read(at, uncertain_to)?;
        let own = view.own.and_then(|t| self.intents.get(&t.0));
        if let Some((_, w)) = own.and_then(|o| o.iter().find(|(k, _)| k.as_slice() == key)) {
            return Ok(match w {
                IntentOp::Put { value_type, value } => Some((*value_type, value.clone())),
                IntentOp::Delete => None,
            });
        }
        let type_of = self.types.get(key).copied().unwrap_or(1);
        // A version written after `at` hides the current one: the read goes to the history.
        let newer = self.history.iter().any(|v| v.key.as_slice() == key && v.ts > at);
        if let Some(v) = self.data.get(key).filter(|_| !newer) {
            return Ok(Some((type_of, v.clone())));
        }
        // A document gone or changed since: its version at `at`, as a range's MVCC keeps it.
        Ok(self
            .history
            .iter()
            .rev()
            .find(|v| v.key.as_slice() == key && v.ts <= at)
            .and_then(|v| v.value.clone()))
    }

    fn txn_scan_stored(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        match self.released_for(start) {
            Some(released) => {
                let mut sides = MemSides { mem: self, txn: Some((at, view, uncertain_to)) };
                let span = (start, end, limit);
                teseladb_wire::archive_reads::scan(&mut sides, &released, Some(at), span, false)
            }
            None => self.txn_scan_local(start, end, limit, at, view, uncertain_to),
        }
    }

    fn txn_scan_local(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        use teseladb_range::intents::IntentOp;
        self.txn_rounds += 1;
        self.txn_read(at, uncertain_to)?;
        // As a range's scan: the versions that only serve the history are no documents.
        let history = teseladb_range::HISTORY_VALUE;
        let mut rows: BTreeMap<Vec<u8>, Vec<u8>> = self
            .data
            .range(start.to_vec()..end.to_vec())
            .filter(|(k, _)| self.types.get(*k) != Some(&history))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let own = view.own.and_then(|t| self.intents.get(&t.0)).cloned().unwrap_or_default();
        for (k, w) in own.into_iter().filter(|(k, _)| start <= k.as_slice() && k.as_slice() < end) {
            match w {
                IntentOp::Put { value_type, .. } if value_type == history => None,
                IntentOp::Put { value, .. } => rows.insert(k, value),
                IntentOp::Delete => rows.remove(&k),
            };
        }
        Ok(rows.into_iter().take(limit).collect())
    }

    fn txn_gets_stored(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<Option<(u8, Vec<u8>)>>, CommandError> {
        let rounds = self.txn_rounds;
        let out = keys
            .iter()
            .map(|k| self.txn_get(k, at, view, uncertain_to))
            .collect::<Result<Vec<_>, _>>()?;
        self.txn_rounds = rounds + 1;
        Ok(out)
    }

    fn txn_points_stored(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        let rounds = self.txn_rounds;
        let mut out = Vec::new();
        for k in keys {
            let end = teseladb_wire::commands::point_end(k);
            out.push(self.txn_scan(k, &end, 1, at, view, uncertain_to)?.pop().map(|(_, v)| v));
        }
        self.txn_rounds = rounds + 1;
        Ok(out)
    }
}

/// A statement whose rows, computed whole, a cursor takes a batch per ask, as a node's statement gives them: an ask
/// after the last batch finds the end (025 T229).
#[derive(Debug)]
pub struct ScriptedRows {
    /// Each batch as rows and as Arrow messages.
    batches: std::sync::Mutex<std::collections::VecDeque<(Vec<Document>, Vec<Document>)>>,
    /// The schema's message, until the first ask for Arrow takes it.
    schema_message: std::sync::Mutex<Option<Document>>,
    asks: std::sync::Arc<std::sync::Mutex<Vec<teseladb_wire::commands::sql::SqlWant>>>,
    ended: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl teseladb_wire::commands::sql::SqlStream for ScriptedRows {
    fn more(
        &self,
        want: teseladb_wire::commands::sql::SqlWant,
        _limits: teseladb_wire::commands::sql::SqlLimits,
    ) -> Result<teseladb_wire::commands::sql::SqlPart, CommandError> {
        use teseladb_wire::commands::sql::SqlPart;
        self.asks.lock().unwrap().push(want);
        if want.empty {
            return Ok(SqlPart::default());
        }
        let mut documents = Vec::new();
        if want.arrow
            && let Some(schema) = self.schema_message.lock().unwrap().take()
        {
            documents.push(schema);
        }
        Ok(match self.batches.lock().unwrap().pop_front() {
            Some((rows, arrow)) => {
                documents.extend(if want.arrow { arrow } else { rows });
                SqlPart { documents, done: false }
            }
            None => SqlPart { documents, done: true },
        })
    }
}

impl Drop for ScriptedRows {
    fn drop(&mut self) {
        self.ended.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Backend for Mem {
    fn collection(&mut self, ns: &Namespace) -> Result<Option<CollectionEntry>, CommandError> {
        self.catalog_reads += 1;
        Ok(self.catalog.get(ns).cloned())
    }

    fn field_numbers(
        &mut self,
        collection: u32,
    ) -> Option<std::sync::Arc<teseladb_keys::fields::FieldNumbers>> {
        self.catalog.fields_of(collection).cloned()
    }

    fn collections(&mut self) -> Result<Vec<(Namespace, CollectionEntry)>, CommandError> {
        Ok(self.catalog.collections.iter().map(|(n, c)| (n.clone(), c.clone())).collect())
    }

    fn databases(&mut self) -> Result<Vec<String>, CommandError> {
        Ok(self.catalog.databases_by_creation())
    }

    fn database_mark(&mut self, db: &str) -> Result<Option<Hlc>, CommandError> {
        self.database_marks += 1;
        Ok(self.catalog.db_marks.get(db).copied())
    }

    fn catalog_write(
        &mut self,
        cmd: CatalogCommand,
    ) -> Result<Option<CollectionEntry>, CommandError> {
        self.index += 1;
        let changes = teseladb_meta::ddl_log::catalog_changes(&self.catalog, &cmd);
        let r = self.catalog.apply(self.index, &cmd).map_err(|e| match e {
            CatalogError::NamespaceExists => CommandError::new(NAMESPACE_EXISTS, "exists"),
            CatalogError::NamespaceNotFound => CommandError::new(NAMESPACE_NOT_FOUND, "not found"),
            CatalogError::DatabaseDifferCase => CommandError::new(DATABASE_DIFFER_CASE, "case"),
            other => CommandError::new(INTERNAL_ERROR, format!("{other:?}")),
        })?;
        self.ddl.record_applied(self.mark(), changes, r.as_ref());
        // The hook is out while it runs: its own catalog writes do not call it again.
        if let Some(mut hook) = self.after_catalog_write.take() {
            hook(self, &cmd);
            self.after_catalog_write = Some(hook);
        }
        Ok(r)
    }

    fn indexes(&mut self, collection: u32) -> Result<Vec<IndexEntry>, CommandError> {
        self.open_index_reads += 1;
        Ok(self.indexes.of(collection).cloned().collect())
    }

    fn search_indexes(
        &mut self,
        collection: u32,
    ) -> Result<Vec<teseladb_meta::indexes::SearchIndexEntry>, CommandError> {
        Ok(self.indexes.search_of(collection).cloned().collect())
    }

    fn voters(&mut self, _: &[u8], _: &[u8]) -> Result<usize, CommandError> {
        Ok(self.replicas as usize)
    }

    fn note_plan(&mut self, _: Document) {}

    fn note_plan_lazy(&mut self, _: teseladb_wire::ops::PendingPlan) {}

    fn not_examined(&mut self, _docs: u64) {}

    fn op_reads(&mut self) -> teseladb_wire::ops::OpReads {
        teseladb_wire::ops::OpReads::default()
    }

    fn op_client(&mut self) -> Option<Document> {
        None
    }

    fn op_plan(&mut self) -> Option<Document> {
        None
    }

    fn end_operation(&mut self) {
        self.ended += 1;
        self.open_index_reads = 0;
    }

    fn release_index_reads(&mut self) {
        self.open_index_reads = 0;
    }

    fn fence(&mut self, start: &[u8], end: &[u8], on: bool) -> Result<Hlc, CommandError> {
        let span = (start.to_vec(), end.to_vec());
        self.fences.retain(|f| *f != span);
        if on {
            self.fences.push(span);
        }
        self.now += 1;
        Ok(Hlc { physical: self.now, logical: 0 })
    }

    fn pause(&mut self) -> bool {
        if let Some(mut hook) = self.on_pause.take() {
            hook(self);
            self.on_pause = Some(hook);
        }
        if self.lease_back_on_pause {
            self.lease_lost = false;
        }
        if let Some((node, inference)) = self.announce_on_pause.take() {
            self.embed_models.models.announce(node, inference);
        }
        // The critical section ends during the pause: the fences go.
        if self.lift_on_pause && !self.fences.is_empty() {
            self.fences.clear();
            self.lift_on_pause = false;
            return true;
        }
        self.txn_pause()
    }

    fn changes(
        &mut self,
        start: &[u8],
        end: &[u8],
        from: Hlc,
    ) -> Result<teseladb_wire::commands::ChangeBatch, CommandError> {
        self.change_reads += 1;
        if let Some(mut hook) = self.on_changes.take() {
            hook(self);
            self.on_changes = Some(hook);
        }
        if let Some(e) = self.fail_changes.take() {
            return Err(e);
        }
        // Every write of this node is applied at once: resolved up to its clock, less the lag
        // asked for (in milliseconds, or one millisecond for the next `changes_lag` reads).
        let lag = u64::from(self.changes_lag > 0);
        self.changes_lag = self.changes_lag.saturating_sub(1);
        let rows: Vec<teseladb_range::changes::Versioned> = self
            .history
            .iter()
            .filter(|v| v.ts > from && start <= v.key.as_slice() && v.key.as_slice() < end)
            .cloned()
            .collect();
        let behind = self.resolved_lag_ms.saturating_add(lag);
        let resolved = Hlc { physical: self.now.saturating_sub(behind), logical: 0 };
        let windowed = self.changes_window_ms > 0 && from.physical > 0;
        let resolved = match windowed {
            true => resolved.min(Hlc {
                physical: from.physical.saturating_add(self.changes_window_ms),
                logical: 0,
            }),
            false => resolved,
        };
        let rows = rows.into_iter().filter(|v| v.ts <= resolved).collect();
        Ok((rows, resolved))
    }

    fn holds_data_in(&mut self, _start: &[u8], _end: &[u8]) -> bool {
        !self.holds_no_data
    }

    // One range: up to its resolved mark, or with `at` up to that mark as a read at it (every
    // write of this node is applied at once), within the window of a read. An intent not yet
    // resolved (`changes_lag`) keeps the mark below it either way.
    fn range_changes(
        &mut self,
        start: &[u8],
        end: &[u8],
        from: Hlc,
        at: Option<Hlc>,
    ) -> Result<Vec<teseladb_wire::commands::RangeBatch>, CommandError> {
        let intent = self.changes_lag > 0;
        let (rows, resolved) = self.changes(start, end, from)?;
        let wanted = at.filter(|a| !intent && *a > resolved && a.physical <= self.now);
        let wanted = match (wanted, self.changes_window_ms > 0 && from.physical > 0) {
            (Some(a), true) => Some(a.min(Hlc {
                physical: from.physical.saturating_add(self.changes_window_ms),
                logical: 0,
            })),
            (w, _) => w,
        };
        let (rows, resolved) = match wanted {
            Some(a) => {
                let rows = self
                    .history
                    .iter()
                    .filter(|v| v.ts > from && v.ts <= a)
                    .filter(|v| start <= v.key.as_slice() && v.key.as_slice() < end)
                    .cloned()
                    .collect();
                (rows, a.max(resolved))
            }
            None => (rows, resolved),
        };
        self.change_rows += rows.len();
        Ok(vec![teseladb_wire::commands::RangeBatch {
            start: start.to_vec(),
            end: end.to_vec(),
            rows,
            resolved,
        }])
    }

    fn catalog_changes(
        &mut self,
        from: Hlc,
    ) -> Result<teseladb_wire::commands::DdlBatch, CommandError> {
        Ok(teseladb_wire::commands::DdlBatch {
            records: self.ddl.after(from),
            floor: self.ddl.floor,
            resolved: self.mark(),
        })
    }

    fn tenant(&self) -> u32 {
        self.running_tenant
    }

    fn tenant_named(&mut self, name: &str) -> Result<Option<u32>, CommandError> {
        Ok(self.tenants.iter().find(|(_, n)| n == name).map(|(id, _)| *id))
    }

    fn tenant_state(&mut self, tenant: u32) -> Option<teseladb_meta::tenants::TenantState> {
        self.tenants.iter().any(|(id, _)| *id == tenant).then(|| {
            teseladb_meta::tenants::TenantState {
                suspended: self.suspended.contains(&tenant),
                allowed_sources: self.sources.clone(),
                limits: teseladb_meta::tenants::TenantLimits {
                    archive_enabled: self.archive_tenants.contains(&tenant),
                    ..Default::default()
                },
            }
        })
    }

    fn embed_catalog(
        &mut self,
        tenant: u32,
    ) -> Result<teseladb_wire::commands::search_indexes::EmbedCatalog, CommandError> {
        self.embed_catalog_asked.push(tenant);
        Ok(self.embed_catalog.clone())
    }

    fn embed_models(
        &mut self,
    ) -> Result<teseladb_wire::commands::embedding_models::EmbedModelsView, CommandError> {
        let mut view = self.embed_models.clone();
        if let Some(g) = &self.provider_group0 {
            view.providers = (*g.embedding_providers).clone();
            view.models.provider_models = g.embedding_models.provider_models.clone();
        }
        Ok(view)
    }

    fn embed_provider_change(
        &mut self,
        cmd: teseladb_meta::command::Group0Command,
    ) -> Result<Result<(), teseladb_meta::group0::Group0Error>, CommandError> {
        use teseladb_meta::group0::Group0Result;
        let g = self.provider_group0.as_mut().expect("a Group 0 of the providers");
        let at = g.applied + 1;
        Ok(match g.apply_command(at, &cmd) {
            Group0Result::Err(e) => Err(e),
            _ => Ok(()),
        })
    }

    fn seal_provider_key(
        &mut self,
        tenant: u32,
        provider: &str,
        key: teseladb_meta::embedding_providers::KeyUse,
        plain: &[u8],
    ) -> Result<teseladb_meta::embedding_providers::SealedSecret, CommandError> {
        use teseladb_meta::embedding_providers::{SealedSecret, seal_secret, secret_aad};
        let Some(archive) = self.provider_archive_key else {
            return Err(CommandError::new(teseladb_wire::error::INVALID_OPTIONS, "no cluster key"));
        };
        let ring = teseladb_crypto::at_rest::KeyRing::new(
            &archive,
            teseladb_crypto::at_rest::CipherMode::Gcm,
            |out| {
                out.fill(7);
                Ok(())
            },
            "teseladb",
        );
        let aad = secret_aad(tenant, provider, key);
        let sealed = seal_secret(&ring, &aad, plain)
            .map_err(|e| CommandError::new(teseladb_wire::error::INTERNAL_ERROR, e.to_string()))?;
        Ok(SealedSecret { key_id: 1, sealed })
    }

    fn embed_model_change(
        &mut self,
        cmd: teseladb_meta::command::Group0Command,
    ) -> Result<Result<(), teseladb_meta::embedding_models::ModelError>, CommandError> {
        use teseladb_meta::command::Group0Command as C;
        let live = self.embed_models.live.clone();
        let m = &mut self.embed_models.models;
        Ok(match cmd {
            C::RegisterEmbeddingModel(e) => m.register(&e, &live),
            C::SetEmbeddingModelState { model, change } => m.set_state(&model, change, &live),
            other => panic!("not a change of the catalog of models: {other:?}"),
        })
    }

    fn embed_copy_put(
        &mut self,
        sha: &[u8; 32],
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CommandError> {
        let copy = self.embed_copies.entry(*sha).or_default();
        let at = usize::try_from(offset).unwrap();
        copy.truncate(at);
        copy.extend_from_slice(bytes);
        Ok(())
    }

    fn embed_copy_check(
        &mut self,
        sha: &[u8; 32],
        total: u64,
    ) -> Result<Result<teseladb_meta::embedding_models::ModelEntry, String>, CommandError> {
        let whole = self.embed_copies.get(sha).is_some_and(|c| c.len() as u64 == total);
        Ok(match self.embed_files.get(sha) {
            Some(r) if whole => r.clone(),
            Some(_) => Err("the copy is not whole".to_owned()),
            None => Err("not a model file".to_owned()),
        })
    }

    fn embed_query(
        &mut self,
        ask: &teseladb_wire::commands::QueryToEmbed<'_>,
    ) -> Result<teseladb_wire::commands::EmbeddedQuery, CommandError> {
        self.embedded.push((ask.field.model.clone(), ask.text.text.clone()));
        self.embed_asked.push((ask.tenant, ask.pins.to_vec()));
        let Some((vector, ms)) = self.embed_answer.clone() else {
            return Err(CommandError::new(teseladb_wire::error::INTERNAL_ERROR, NO_EMBEDDER));
        };
        self.mono = Some(self.mono.unwrap_or(self.now).saturating_add(ms));
        Ok(teseladb_wire::commands::EmbeddedQuery { vector, cache_hit: self.embed_cache_hit })
    }

    fn embed_documents(
        &mut self,
        _tenant: u32,
        pins: &[teseladb_meta::indexes::SearchModelPin],
        apply: &mut teseladb_wire::commands::ApplyEmbedded<'_>,
    ) -> Result<(), CommandError> {
        self.embed_documents_asked.push(pins.to_vec());
        match self.embeds_documents {
            true => apply(Some(&mut Keywords)),
            false => apply(None),
        }
    }

    fn archive_state(&mut self, collection: u32) -> Option<teseladb_meta::archive::ArchiveState> {
        self.catalog.archive_of(collection).cloned()
    }

    fn sql_schema(&mut self, collection: u32) -> Option<teseladb_meta::catalog::SqlSchemaEntry> {
        self.catalog.sql_schema(collection).cloned()
    }

    fn archive_ready(&mut self) -> bool {
        self.archive_ready
    }

    fn archive_keys_unshared(&mut self) -> Option<String> {
        self.archive_unshared.clone()
    }

    fn archive_rotate_key(&mut self) -> Result<u16, CommandError> {
        if !self.archive_ready {
            return Err(CommandError::new(teseladb_wire::error::ILLEGAL_OPERATION, "no archive"));
        }
        self.archive_key += 1;
        Ok(self.archive_key)
    }

    fn audit_event(&mut self, atype: teseladb_auth::audit::AuditType, param: Document) {
        self.audited.push((atype, param));
    }

    fn non_voting_hosts(&mut self) -> Result<Vec<String>, CommandError> {
        Ok(self.non_voting.clone())
    }

    fn set_host_voting(&mut self, host: &str, voting: bool) -> Result<(), CommandError> {
        if self.voting_refused {
            return Err(CommandError::new(
                teseladb_wire::error::OPERATION_FAILED,
                "Group 0 refused the change: NotEveryNodeRunsIt",
            ));
        }
        self.non_voting.retain(|h| h != host);
        if !voting {
            self.non_voting.push(host.to_owned());
        }
        Ok(())
    }

    fn sql_frames(&mut self) -> bool {
        !self.old_sql_node
    }

    fn sql_status(&mut self) -> Option<Document> {
        self.sql_section.then(|| Document::new().with("cursors", Value::Int64(0)))
    }

    fn sql_shares_changed(&mut self, params: &teseladb_wire::commands::server_params::SqlParams) {
        self.sql_shares.push(params.shares);
    }

    fn sql_place(
        &mut self,
        _params: &teseladb_wire::commands::server_params::SqlParams,
    ) -> Result<Option<teseladb_wire::commands::sql::SqlPlace>, CommandError> {
        self.sql_places += 1;
        Ok(Some(Box::new(())))
    }

    fn sql_run(
        &mut self,
        job: teseladb_wire::commands::sql::SqlJob,
    ) -> Result<teseladb_wire::commands::sql::SqlAnswer, CommandError> {
        self.sql_interrupts.push(job.interrupt.clone());
        teseladb_wire::commands::sql::run_job(job, &mut teseladb_wire::commands::sql::PlainRunner)
    }

    fn sql_open(
        &mut self,
        job: teseladb_wire::commands::sql::SqlJob,
    ) -> Result<teseladb_wire::commands::sql::SqlOpened, CommandError> {
        use teseladb_wire::commands::sql::{
            Opened, PlainRunner, SqlOpened, SqlRows, SqlShape, SqlWant, arrow_schema_document,
            open_job,
        };
        self.sql_open_versions
            .push(job.tables.iter().map(|t| t.schema.as_ref().map_or(0, |s| s.version)).collect());
        if std::mem::take(&mut self.sql_schema_changes_at_open)
            && let Some(table) = job.tables.first()
        {
            let version = table.schema.as_ref().map_or(0, |s| s.version);
            let take_away = teseladb_meta::catalog::CatalogCommand::SetSqlSchema {
                collection: table.collection,
                expected_version: version,
                schema: None,
            };
            self.index += 1;
            self.catalog.apply(self.index, &take_away).expect("the record taken away");
            return Err(CommandError::new(
                teseladb_wire::error::COMMAND_NOT_SUPPORTED,
                format!(
                    "the schema of {} is not at the version {version} {}",
                    table.name.namespace(),
                    teseladb_sql::schema_gate::PLANNED_WITH
                ),
            ));
        }
        let Some(rows) = self.sql_stream_rows else {
            return self.sql_run(job).map(SqlOpened::Whole);
        };
        self.sql_interrupts.push(job.interrupt.clone());
        let Opened::Batches { schema, batches } = open_job(job, &mut PlainRunner)? else {
            return Err(CommandError::new(INTERNAL_ERROR, "a statement answered whole"));
        };
        // Each batch cut in pieces of `rows` rows, as rows and as Arrow, made here: a batch does not cross threads.
        let mut shape = SqlShape::of(&schema);
        let schema_message = arrow_schema_document(&shape.arrow)?;
        let as_rows = SqlWant { arrow: false, empty: false };
        let as_arrow = SqlWant { arrow: true, empty: false };
        let _ = shape.part(as_arrow, None, false)?;
        let mut pieces = std::collections::VecDeque::new();
        for batch in &batches {
            let mut at = 0;
            while at < batch.num_rows() {
                let piece = batch.slice(at, rows.max(1).min(batch.num_rows() - at));
                at += piece.num_rows();
                let documents = shape.part(as_rows, Some(&piece), false)?.documents;
                let arrow = shape.part(as_arrow, Some(&piece), false)?.documents;
                pieces.push_back((documents, arrow));
            }
        }
        let stream = ScriptedRows {
            batches: std::sync::Mutex::new(pieces),
            schema_message: std::sync::Mutex::new(Some(schema_message)),
            asks: std::sync::Arc::clone(&self.sql_asks),
            ended: std::sync::Arc::clone(&self.sql_streams_ended),
        };
        let rows = SqlRows(std::sync::Arc::new(stream));
        Ok(SqlOpened::Stream { columns: shape.columns, rows })
    }

    fn gate_everywhere(
        &mut self,
        _want: teseladb_wire::commands::write_block::WriteGate,
    ) -> Result<bool, CommandError> {
        let behind = self.gate_lagging > 0;
        self.gate_lagging = self.gate_lagging.saturating_sub(1);
        Ok(!behind)
    }

    fn interrupted(&self) -> Result<(), CommandError> {
        self.asked.set(self.asked.get() + 1);
        match self.rerank_time_after {
            Some(n) if self.reranked.len() >= n => Err(CommandError::new(
                teseladb_wire::error::MAX_TIME_MS_EXPIRED,
                "operation exceeded time limit",
            )),
            _ => Ok(()),
        }
    }

    /// Scores each text by how many words of the query it holds.
    fn rerank(
        &mut self,
        tenant: u32,
        ask: &teseladb_exec::pipeline::rerank::RerankAsk<'_>,
    ) -> Result<Vec<f64>, CommandError> {
        let texts = ask.texts.iter().map(|t| (*t).to_owned()).collect();
        self.reranked.push((tenant, ask.model.to_owned(), ask.query.to_owned(), texts));
        if let Some(e) = &self.rerank_refuse {
            return Err(e.clone());
        }
        let words: Vec<&str> = ask.query.split_whitespace().collect();
        Ok(ask
            .texts
            .iter()
            .map(|t| t.split_whitespace().filter(|w| words.contains(w)).count() as f64)
            .collect())
    }

    // One range, with no intents: a read sees the committed documents.
    fn txn_pause(&mut self) -> bool {
        let left = self.pauses_left > 0;
        self.pauses_left = self.pauses_left.saturating_sub(1);
        self.now += self.pause_ms;
        left
    }

    /// The clock jumps to the commit's mark: the wait is over at once.
    fn txn_wait_clock(&mut self, until_ms: u64) -> bool {
        self.now = self.now.max(until_ms);
        !self.wait_clock_fails
    }

    fn txn_route(&self, _key: &[u8]) -> Option<teseladb_types::GroupId> {
        (!self.no_route).then_some(teseladb_types::GroupId(1))
    }

    fn txn_ranges(&self) -> Vec<(teseladb_types::GroupId, Vec<u8>)> {
        match self.no_route {
            true => Vec::new(),
            false => vec![(teseladb_types::GroupId(1), Vec::new())],
        }
    }

    fn cluster_mark(&self) -> Hlc {
        Hlc { physical: self.now + self.mark_ahead, logical: 0 }
    }

    fn observe_mark(&mut self, mark: Hlc) {
        self.observed.push(mark);
    }

    fn last_commit(&self) -> Option<Hlc> {
        self.committed
    }

    fn txn_memory_budget(&self) -> usize {
        self.txn_budget.unwrap_or(teseladb_txn::coordinator::MEMORY_BUDGET)
    }

    fn txn_send(
        &mut self,
        _g: teseladb_types::GroupId,
        op: teseladb_range::host::TxnOp,
    ) -> Result<teseladb_range::host::Reply, teseladb_range::host::RangeError> {
        use teseladb_range::host::{Reply, TxnOp};
        use teseladb_range::intents::{RecordOp, TxnRecord, TxnStatus};
        self.now += 1;
        let ts = Hlc { physical: self.now, logical: 0 };
        let record = |txn, status, commit_ts| TxnRecord {
            txn,
            lsid: 0,
            txn_number: 0,
            status,
            read_ts: ts,
            min_commit_ts: ts,
            commit_ts,
            heartbeat_ts: ts,
            spans: Vec::new(),
            sql: None,
        };
        match op {
            TxnOp::PutIntents { txn, writes, .. } => {
                self.intent_puts += 1;
                if !self.intent_errors.is_empty() {
                    if self.intents_before_error == 0 {
                        return Err(self.intent_errors.remove(0));
                    }
                    self.intents_before_error -= 1;
                }
                let keys: Vec<Vec<u8>> = writes.iter().map(|(k, _)| k.clone()).collect();
                if self.check_fences(&keys).is_err() {
                    return Err(teseladb_range::host::RangeError::Fenced);
                }
                let mine = self.intents.entry(txn.0).or_default();
                for (k, w) in writes {
                    mine.retain(|(m, _)| *m != k);
                    mine.push((k, w));
                }
                Ok(Reply::Intents { ts })
            }
            // Before the commit (008 FR-021): every key holds an intent of the transaction.
            TxnOp::CheckIntents { txn, keys } => {
                let mine = self.intents.get(&txn.0);
                let held = keys.iter().all(|k| mine.is_some_and(|m| m.iter().any(|(w, _)| w == k)));
                match held {
                    true => Ok(Reply::Intents { ts }),
                    false => Err(teseladb_range::host::RangeError::NoSuchTransaction),
                }
            }
            TxnOp::EndTxn { txn, op: RecordOp::Commit { ts: at, .. } } => {
                if !self.commit_errors.is_empty() {
                    return Err(self.commit_errors.remove(0));
                }
                // A recovery aborted it first.
                let kept = self.records.get(&txn.0).copied();
                if kept.is_some_and(|(_, s, _)| s == TxnStatus::Aborted) {
                    return Err(teseladb_range::host::RangeError::NoSuchTransaction);
                }
                let lsid = kept.map_or(0, |(l, ..)| l);
                self.records.insert(txn.0, (lsid, TxnStatus::Committed, at.max(ts)));
                Ok(Reply::Record(record(txn, TxnStatus::Committed, at.max(ts))))
            }
            TxnOp::EndTxn { txn, op: RecordOp::Abort { .. } } => {
                let lsid = self.records.get(&txn.0).map_or(0, |(l, ..)| *l);
                self.records
                    .insert(txn.0, (lsid, TxnStatus::Aborted, Hlc { physical: 0, logical: 0 }));
                Ok(Reply::Record(record(txn, TxnStatus::Aborted, ts)))
            }
            TxnOp::EndTxn { txn, op: RecordOp::Begin { lsid, .. } } => {
                self.begun.insert(txn.0);
                self.records.entry(txn.0).or_insert((
                    lsid,
                    TxnStatus::Pending,
                    Hlc { physical: 0, logical: 0 },
                ));
                Ok(Reply::Record(record(txn, TxnStatus::Pending, ts)))
            }
            TxnOp::PushTxn { txn, push: teseladb_range::intents::Push::Abort { .. } } => {
                if !self.push_errors.is_empty() {
                    return Err(self.push_errors.remove(0));
                }
                let (lsid, status, at) =
                    self.records.get(&txn.0).copied().unwrap_or((0, TxnStatus::Pending, ts));
                let status = match status {
                    TxnStatus::Pending => TxnStatus::Aborted,
                    s => s,
                };
                self.records.insert(txn.0, (lsid, status, at));
                let read_ts = match self.begun.contains(&txn.0) {
                    true => ts,
                    false => Hlc { physical: 0, logical: 0 },
                };
                Ok(Reply::Record(TxnRecord { lsid, read_ts, ..record(txn, status, at) }))
            }
            TxnOp::EndTxn { txn, .. }
            | TxnOp::PushTxn { txn, .. }
            | TxnOp::PushByRead { txn, .. } => {
                Ok(Reply::Record(record(txn, TxnStatus::Pending, ts)))
            }
            TxnOp::ResolveIntents { txn, status, commit_ts, .. } => {
                if !self.resolve_errors.is_empty() {
                    return Err(self.resolve_errors.remove(0));
                }
                for (k, w) in self.intents.remove(&txn.0).unwrap_or_default() {
                    if status == TxnStatus::Committed {
                        self.apply_committed(k, w, commit_ts);
                    }
                }
                Ok(Reply::Intents { ts })
            }
            TxnOp::OnePhase { writes, session, .. } => {
                // Sent again, or refused by a recovery: answered from its record (008 FR-022).
                if let Some(at) = session.and_then(|s| self.decided.get(&s)) {
                    return Ok(Reply::Intents { ts: *at });
                }
                if session.is_some_and(|s| self.refused.contains(&s)) {
                    return Err(teseladb_range::host::RangeError::NoSuchTransaction);
                }
                self.one_phase += 1;
                // It is the write and the commit: their failures are its own.
                if !self.commit_errors.is_empty() {
                    return Err(self.commit_errors.remove(0));
                }
                if !self.intent_errors.is_empty() {
                    if self.intents_before_error == 0 {
                        return Err(self.intent_errors.remove(0));
                    }
                    self.intents_before_error -= 1;
                }
                let keys: Vec<Vec<u8>> = writes.iter().map(|(k, _)| k.clone()).collect();
                if self.check_fences(&keys).is_err() {
                    return Err(teseladb_range::host::RangeError::Fenced);
                }
                for (k, w) in writes {
                    self.apply_committed(k, w, ts);
                }
                if let Some(s) = session {
                    self.decided.insert(s, ts);
                }
                Ok(Reply::Intents { ts })
            }
            TxnOp::DecideOnePhase { lsid, txn_number, .. } => {
                match self.decided.get(&(lsid, txn_number)) {
                    Some(at) => Ok(Reply::Intents { ts: *at }),
                    None if self.refused.insert((lsid, txn_number)) => Ok(Reply::Batch(Vec::new())),
                    None => Err(teseladb_range::host::RangeError::NoSuchTransaction),
                }
            }
            // One range and no other transaction: a lock is granted, unless the test injects
            // the failure of the statement's write (008 FR-022).
            TxnOp::LockKeys { read_ts, .. } => {
                if self.lock_moved {
                    return Err(teseladb_range::host::RangeError::OutOfRange);
                }
                self.locks += 1;
                if !self.intent_errors.is_empty() {
                    if self.intents_before_error == 0 {
                        return Err(self.intent_errors.remove(0));
                    }
                    self.intents_before_error -= 1;
                }
                Ok(Reply::Intents { ts: read_ts })
            }
            TxnOp::UnlockKeys { .. } => {
                self.unlocks += 1;
                Ok(Reply::Intents { ts })
            }
            // The commands of documents send none.
            TxnOp::Rows(_) => Err(teseladb_range::host::RangeError::Unavailable),
            // Only the reaper sends these, and this node has none.
            TxnOp::FindIntents { .. } => Ok(Reply::Batch(Vec::new())),
            TxnOp::ForgetRecord { .. } => Err(teseladb_range::host::RangeError::WriteConflict),
            TxnOp::ReadRecord { txn } => match self.records.get(&txn.0) {
                Some((_, status, at)) => Ok(Reply::Record(record(txn, *status, *at))),
                None => Err(teseladb_range::host::RangeError::NoSuchTransaction),
            },
        }
    }

    // The committed documents, under the reader's own intents.
    fn txn_get(
        &mut self,
        key: &[u8],
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Option<(u8, Vec<u8>)>, CommandError> {
        self.txn_get_stored(key, at, view, uncertain_to)
            .map(|found| found.map(|(t, v)| (t, stored::document_value(key, v))))
    }

    fn txn_points(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<Option<Vec<u8>>>, CommandError> {
        self.txn_points_stored(keys, at, view, uncertain_to).map(|found| {
            keys.iter().zip(found).map(|(k, v)| v.map(|v| stored::document_value(k, v))).collect()
        })
    }

    fn txn_gets(
        &mut self,
        keys: &[Vec<u8>],
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<Option<(u8, Vec<u8>)>>, CommandError> {
        self.txn_gets_stored(keys, at, view, uncertain_to).map(|found| {
            keys.iter()
                .zip(found)
                .map(|(k, v)| v.map(|(t, v)| (t, stored::document_value(k, v))))
                .collect()
        })
    }

    fn txn_scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        at: Hlc,
        view: &teseladb_range::push::TxnView,
        uncertain_to: Option<teseladb_hlc::Hlc>,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        self.txn_scan_stored(start, end, limit, at, view, uncertain_to).map(stored::document_rows)
    }

    fn read_versions(
        &mut self,
        keys: &[Vec<u8>],
    ) -> Result<teseladb_wire::commands::Versions, CommandError> {
        self.now += 1;
        let ts = Hlc { physical: self.now, logical: 0 };
        let type_of = |k: &[u8]| self.types.get(k).copied().unwrap_or(1);
        let found =
            keys.iter().map(|k| self.data.get(k).map(|v| (type_of(k), v.clone()))).collect();
        if let Some((key, looks, _)) = self.after_look.as_mut()
            && keys.contains(key)
        {
            *looks = looks.saturating_sub(1);
            if *looks == 0 {
                let (_, _, writes) = self.after_look.take().unwrap_or_default();
                self.now += 1;
                let at = Hlc { physical: self.now, logical: 0 };
                for (k, version) in writes {
                    self.record(&k, at, version.clone());
                    match version {
                        Some((t, v)) => {
                            self.types.insert(k.clone(), t);
                            self.data.insert(k, v);
                        }
                        None => {
                            self.types.remove(&k);
                            self.data.remove(&k);
                        }
                    }
                }
            }
        }
        Ok((ts, found))
    }

    fn transact(
        &mut self,
        read_ts: Hlc,
        writes: Vec<(Vec<u8>, teseladb_range::intents::IntentOp)>,
        txn: Option<teseladb_range::intents::TxnId>,
    ) -> Result<Hlc, CommandError> {
        // A version committed above the read mark of a key it writes, as a range finds it.
        let newer =
            self.history.iter().any(|v| v.ts > read_ts && writes.iter().any(|(k, _)| *k == v.key));
        if newer || self.conflicts > 0 || txn.is_some_and(|t| self.aborted.contains(&t)) {
            self.conflicts = self.conflicts.saturating_sub(1);
            self.aborted.extend(txn);
            return Err(CommandError::new(teseladb_wire::error::WRITE_CONFLICT, "conflict"));
        }
        self.check_fences(&writes.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>())?;
        self.now += 1;
        let ts = Hlc { physical: self.now, logical: 0 };
        let keys = writes.iter().map(|(k, _)| k.clone()).collect();
        for (k, op) in writes {
            match op {
                teseladb_range::intents::IntentOp::Put { value_type, value } => {
                    self.record(&k, ts, Some((value_type, value.clone())));
                    self.types.insert(k.clone(), value_type);
                    self.data.insert(k, value);
                }
                teseladb_range::intents::IntentOp::Delete => {
                    self.record(&k, ts, None);
                    self.types.remove(&k);
                    self.data.remove(&k);
                }
            }
        }
        self.txns.push((txn, keys));
        Ok(Hlc { physical: self.now, logical: 0 })
    }

    fn index_write(&mut self, cmd: IndexCommand) -> Result<(), CommandError> {
        if let Some(mut hook) = self.before_index_write.take() {
            hook(self, &cmd);
            self.before_index_write = Some(hook);
        }
        // A node's change of the indexes lets go of those its operation read (009 FR-006).
        self.open_index_reads = 0;
        self.index_log.push(cmd.clone());
        let changes = teseladb_meta::ddl_log::index_changes(&self.catalog, &self.indexes, &cmd);
        let live: Vec<u32> = self.catalog.collections.values().map(|c| c.id).collect();
        self.indexes.apply(&cmd, |c| live.contains(&c)).map(drop).map_err(|e| match e {
            CatalogError::NamespaceNotFound => CommandError::new(NAMESPACE_NOT_FOUND, "not found"),
            // As a node's Group 0 refuses an index whose name another request created first.
            CatalogError::IndexExists => CommandError::new(
                teseladb_wire::error::INDEX_ALREADY_EXISTS,
                teseladb_wire::commands::indexes::INDEX_EXISTS_MESSAGE,
            ),
            CatalogError::IndexNotFound => {
                CommandError::new(teseladb_wire::error::INDEX_NOT_FOUND, "index not found")
            }
            other => CommandError::new(INTERNAL_ERROR, format!("{other:?}")),
        })?;
        self.ddl.record_applied(self.mark(), changes, None);
        Ok(())
    }

    fn begin_statements(&mut self) -> bool {
        self.open_statements = true;
        true
    }

    /// Applied writes are confirmed at once: the barrier records its write concern.
    fn statement_barrier(
        &mut self,
        wc: teseladb_range::ack::WriteConcern,
    ) -> Result<(), CommandError> {
        assert!(self.open_statements, "a barrier ends the statements a command began");
        self.open_statements = false;
        self.statement_barriers.push(wc);
        if let Some(e) = self.fail_barrier.take() {
            return Err(e);
        }
        match wc.w {
            teseladb_range::ack::W::Nodes(n) if n > self.replicas => {
                Err(CommandError::new(UNSATISFIABLE_WRITE_CONCERN, "unsatisfiable"))
            }
            _ => Ok(()),
        }
    }

    /// Every write goes through [`Backend::write`], where the test backend applies it.
    fn write_unchanged(&mut self, _op: &WriteOp) -> Option<Vec<u8>> {
        None
    }

    fn write_all(&mut self, ops: Vec<WriteOp>) -> Vec<Result<Vec<u8>, CommandError>> {
        if ops.len() > 1 {
            self.batches_at_once += 1;
        }
        ops.into_iter().map(|op| self.write(op)).collect()
    }

    fn write(&mut self, op: WriteOp) -> Result<Vec<u8>, CommandError> {
        if let Some(e) = self.fail_next.take() {
            return Err(e);
        }
        match self.fail_write_at.take() {
            Some((0, e)) => return Err(e),
            Some((n, e)) => self.fail_write_at = Some((n - 1, e)),
            None => {}
        }
        if let teseladb_range::ack::W::Nodes(n) = op.wc.w
            && n > self.replicas
        {
            return Err(CommandError::new(UNSATISFIABLE_WRITE_CONCERN, "unsatisfiable"));
        }
        if let Some(k) = op.dedup
            && let Some(r) = self.dedup.get(&k)
        {
            return Ok(r.clone());
        }
        self.check_fences(&op.keys)?;
        let bound = Bound::decode(&op.mutation)?;
        assert_eq!(bound.latch_keys(), op.keys);
        self.concerns.push(op.wc);
        self.now += 1;
        let ts = Hlc { physical: self.now, logical: 0 };
        self.committed = Some(ts);
        // As the range host does: the keys the mutation asks to read join its keys, and it is
        // evaluated again with their current versions.
        let mut keys = op.keys.clone();
        let out = loop {
            let values: Vec<Option<Vec<u8>>> =
                keys.iter().map(|k| self.data.get(k).cloned()).collect();
            let current: Vec<Option<(u8, &[u8])>> =
                values.iter().map(|v| v.as_deref().map(|b| (1u8, b))).collect();
            let mut out = bound
                .eval_with(&keys, &current, ts)
                .map_err(|e| CommandError::from_mutation(&e))?;
            match self.unnumbered {
                true => teseladb_range::local_ids::settle(&mut out.puts),
                false => {
                    self.next_local =
                        teseladb_range::local_ids::fill(&mut out.puts, self.next_local);
                }
            }
            let unread: Vec<Vec<u8>> =
                bound.reads(&out).into_iter().filter(|k| !keys.contains(k)).collect();
            if unread.is_empty() {
                break out;
            }
            keys.extend(unread);
        };
        if let Some(split) = &self.split {
            let side = |k: &[u8]| k >= split.as_slice();
            let home = keys.first().is_some_and(|k| side(k));
            let reached = out
                .puts
                .iter()
                .map(|p| p.key.as_slice())
                .chain(out.deletes.iter().map(Vec::as_slice));
            if reached.into_iter().any(|k| side(k) != home) {
                let msg = format!("{}: past the split", teseladb_range::host::CROSSES_RANGES);
                return Err(CommandError::new(INTERNAL_ERROR, msg));
            }
        }
        self.writes += 1;
        for p in out.puts {
            self.record(&p.key, ts, Some((p.value_type, p.value.clone())));
            self.types.insert(p.key.clone(), p.value_type);
            self.data.insert(p.key, p.value);
        }
        for d in out.deletes {
            self.record(&d, ts, None);
            self.types.remove(&d);
            self.data.remove(&d);
        }
        if let Some(k) = op.dedup {
            self.dedup.insert(k, out.result.clone());
        }
        Ok(out.result)
    }

    fn scan_spans(
        &mut self,
        spans: &[teseladb_wire::commands::Span],
        concern: ReadConcern,
    ) -> Result<Vec<teseladb_wire::commands::Rows>, CommandError> {
        self.scan_spans_stored(spans, concern)
            .map(|all| all.into_iter().map(stored::document_rows).collect())
    }

    fn folds_runs(&self) -> bool {
        self.folds_runs
    }

    fn scatter_groups_index(
        &mut self,
        spans: &[(Vec<u8>, Vec<u8>)],
        keys: &teseladb_wire::commands::EntryKeys,
        program: &std::sync::Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<teseladb_wire::commands::RunsFold, CommandError> {
        use teseladb_wire::commands::RunsFold;
        if !self.folds_index {
            return Ok(RunsFold::Declined);
        }
        self.index_asked += 1;
        let mut all = teseladb_wire::commands::Scattered::default();
        for (start, end) in spans {
            // As a core: the entries of its interval, one more than it may read.
            let entries = self.scan_stored(start, end, keys.most + 1, concern)?;
            if entries.len() > keys.most {
                return Ok(RunsFold::Declined);
            }
            let Some(span) = keys.span_of(entries.iter().map(|(k, _)| k.as_slice())) else {
                return Ok(RunsFold::Declined);
            };
            // A partition without entries has no document of the scan.
            let Some(run) = span else { continue };
            let rows = self.scan_stored(&run.start, &run.end, usize::MAX, concern)?;
            if rows.len() > run.most {
                self.runs_left += 1;
                return Ok(RunsFold::Left);
            }
            let Some(groups) = program.run(&rows) else { return Ok(RunsFold::Declined) };
            all.examined += rows.len();
            all.parts.push(groups);
        }
        self.index_folded += 1;
        self.runs_examined += all.examined;
        Ok(RunsFold::Folded(all))
    }

    fn scatter_groups_runs(
        &mut self,
        runs: &[teseladb_wire::commands::Run],
        program: &std::sync::Arc<teseladb_exec::pipeline::Program>,
        concern: ReadConcern,
    ) -> Result<teseladb_wire::commands::RunsFold, CommandError> {
        use teseladb_wire::commands::RunsFold;
        self.runs_asked += 1;
        let mut all = teseladb_wire::commands::Scattered::default();
        for run in runs {
            let rows = self.scan_stored(&run.start, &run.end, usize::MAX, concern)?;
            // The cores of a span leave it once they examined more documents than its cap.
            if rows.len() > run.most {
                self.runs_left += 1;
                return Ok(RunsFold::Left);
            }
            let Some(groups) = program.run(&rows) else { return Ok(RunsFold::Declined) };
            all.examined += rows.len();
            all.parts.push(groups);
        }
        self.runs_folded += 1;
        self.runs_examined += all.examined;
        Ok(RunsFold::Folded(all))
    }

    fn scan(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        self.scans += 1;
        self.scan_stored(start, end, limit, concern).map(stored::document_rows)
    }

    fn scan_back(
        &mut self,
        start: &[u8],
        end: &[u8],
        limit: usize,
        concern: ReadConcern,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        self.scan_back_stored(start, end, limit, concern).map(stored::document_rows)
    }

    fn scan_matching(
        &mut self,
        start: &[u8],
        end: &[u8],
        examine: usize,
        concern: ReadConcern,
        keep: &mut teseladb_wire::commands::Keep<'_>,
        _block: &dyn Fn(&dyn teseladb_keys::zone::Zones) -> bool,
        _sent: Option<&[u8]>,
    ) -> Result<teseladb_wire::commands::Matching, CommandError> {
        let range = (start, end);
        let out = teseladb_wire::commands::matching_by_scan(self, range, examine, concern, keep)?;
        self.matched += out.rows.len();
        Ok(out)
    }

    fn route_entries(&mut self) -> Result<Vec<teseladb_router::table::RouteEntry>, CommandError> {
        if self.routes_fail {
            let msg = "the routes do not answer";
            return Err(CommandError::new(teseladb_wire::error::INTERNAL_ERROR, msg));
        }
        Ok(self.routes.clone())
    }

    fn range_live_bytes(
        &mut self,
        e: &teseladb_router::table::RouteEntry,
    ) -> Result<u64, CommandError> {
        // As a range's state machine counts them, without a scan.
        let live = |(k, v): (&Vec<u8>, &Vec<u8>)| (k.len() + 1 + v.len()) as u64;
        Ok(match (self.range_live.get(&e.group), e.end.is_empty()) {
            (Some(bytes), _) => *bytes,
            (None, true) => self.stored(e.start.clone()..).into_iter().map(live).sum(),
            (None, false) => {
                self.stored(e.start.clone()..e.end.clone()).into_iter().map(live).sum()
            }
        })
    }

    fn range_order(
        &mut self,
        cmd: teseladb_meta::command::Group0Command,
    ) -> Result<(), CommandError> {
        use teseladb_meta::command::Group0Command as C;
        if let Some(e) = self.refuse_orders.clone() {
            return Err(e);
        }
        self.range_orders.push(cmd.clone());
        if self.hold_orders {
            return Ok(());
        }
        let at = |routes: &[teseladb_router::table::RouteEntry], g| {
            routes.iter().position(|e| e.group == g)
        };
        match cmd {
            C::SplitRange { group, at: key } => {
                if let Some(i) = at(&self.routes, group) {
                    let next = self.routes.iter().map(|e| e.group.0).max().unwrap_or(0) + 1;
                    let mut right = self.routes[i].clone();
                    right.group = teseladb_types::GroupId(next);
                    right.start = key.clone();
                    right.moved_ms = self.now;
                    right.generation = 1;
                    self.routes[i].end = key;
                    self.routes[i].moved_ms = self.now;
                    self.routes[i].generation += 1;
                    self.routes.insert(i + 1, right);
                }
            }
            C::MergeRanges { left, right } => {
                if let (Some(l), Some(r)) = (at(&self.routes, left), at(&self.routes, right)) {
                    self.routes[l].end = self.routes[r].end.clone();
                    self.routes[l].moved_ms = self.routes[l].moved_ms.max(self.routes[r].moved_ms);
                    self.routes[l].generation += 1;
                    self.routes.remove(r);
                }
            }
            C::SetLeaderHint { group, node, .. } => {
                if let Some(i) = at(&self.routes, group) {
                    let e = &mut self.routes[i];
                    if e.leader_hint != Some(node) {
                        e.moved_ms = self.now;
                    }
                    e.leader_hint = Some(node);
                }
            }
            C::SetReplicas { group, epoch, add, remove } => {
                if let Some(i) = at(&self.routes, group) {
                    let e = &mut self.routes[i];
                    // Group 0 refuses a change named with another epoch (`RangeBusy`).
                    if e.replica_epoch != epoch {
                        return Err(CommandError::new(
                            teseladb_wire::error::CONFLICTING_OPERATION_IN_PROGRESS,
                            "Group 0 refused the change of the ranges: RangeBusy",
                        ));
                    }
                    e.replica_epoch += 1;
                    e.moved_ms = self.now;
                    e.voters.retain(|n| !remove.contains(n));
                    e.voters.extend(add);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn config_documents(&mut self, coll: &str) -> Result<Vec<Document>, CommandError> {
        Ok(match coll {
            teseladb_wire::commands::config_db::SHARDS => {
                // As Group 0 lists them: the name and the address of the node.
                let host = |s: &str| format!("{s}.cluster:27018");
                let shard = |s: &String| {
                    let d = Document::new().with("_id", s.as_str()).with("host", host(s));
                    if self.draining.contains(s) { d.with("draining", true) } else { d }
                };
                self.shards.iter().map(shard).collect()
            }
            teseladb_wire::commands::config_settings::SETTINGS => {
                self.settings.clone().unwrap_or_default()
            }
            "databases" => self.databases_docs.clone().unwrap_or_default(),
            teseladb_wire::commands::query_analysis::QUERY_ANALYZERS => {
                teseladb_wire::commands::query_analysis::of_settings(&self.group0)
            }
            COLLECTIONS => {
                let mut out = Vec::new();
                for (ns, c) in &self.catalog.collections {
                    out.extend(sharding::tracked_entry(ns, c)?);
                }
                out
            }
            _ => Vec::new(),
        })
    }

    fn group0_settings(
        &mut self,
        prefix: &[u8],
    ) -> Result<BTreeMap<Vec<u8>, Vec<u8>>, CommandError> {
        let all = self.group0.iter().filter(|(k, _)| k.starts_with(prefix));
        Ok(all.map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    fn group0_settings_write(
        &mut self,
        changes: Vec<teseladb_meta::command::SettingChange>,
    ) -> Result<bool, CommandError> {
        if self.group0_conflicts > 0 {
            self.group0_conflicts -= 1;
            return Ok(false);
        }
        if changes.iter().any(|c| self.group0.get(&c.key) != c.expect.as_ref()) {
            return Ok(false);
        }
        for c in changes {
            match c.value {
                Some(v) => self.group0.insert(c.key, v),
                None => self.group0.remove(&c.key),
            };
        }
        Ok(true)
    }

    fn config_settings_write(
        &mut self,
        writes: Vec<teseladb_wire::commands::config_settings::SettingsWrite>,
    ) -> Result<bool, CommandError> {
        let Some(settings) = self.settings.as_mut() else {
            let msg = "this node keeps no cluster settings";
            return Err(CommandError::new(teseladb_wire::error::ILLEGAL_OPERATION, msg));
        };
        if self.settings_conflicts > 0 {
            self.settings_conflicts -= 1;
            return Ok(false);
        }
        let at = |settings: &[Document], id: &Value| {
            settings.iter().position(|d| d.get("_id") == Some(id))
        };
        // Every document as it was read, or none of the change goes.
        for w in &writes {
            if at(settings, &w.id).map(|i| &settings[i]) != w.read.as_ref() {
                return Ok(false);
            }
        }
        for w in writes {
            let i = at(settings, &w.id);
            match (i, w.now) {
                (Some(i), Some(d)) => settings[i] = d,
                (Some(i), None) => {
                    settings.remove(i);
                }
                (None, Some(d)) => settings.push(d),
                (None, None) => {}
            }
        }
        Ok(true)
    }

    fn kill_everywhere(&mut self, scope: &KillScope) -> Result<(), CommandError> {
        if let Some(e) = self.fail_kill.take() {
            return Err(e);
        }
        self.killed.push(scope.clone());
        Ok(())
    }

    fn other_operations(&mut self) -> Result<Vec<Document>, CommandError> {
        Ok(self.other_ops.clone())
    }

    fn cluster_parameters(&mut self) -> Result<BTreeMap<String, Vec<u8>>, CommandError> {
        Ok(self.params.clone())
    }

    fn set_cluster_parameter(&mut self, name: &str, value: Vec<u8>) -> Result<(), CommandError> {
        self.params.insert(name.to_owned(), value);
        Ok(())
    }

    fn fcv_limit(&mut self) -> Result<Option<String>, CommandError> {
        Ok(self.fcv_limit.clone())
    }

    fn wait_column_pieces_rewritten(&mut self) -> Result<(), CommandError> {
        self.piece_waits += 1;
        if self.piece_holders == 0 {
            return Ok(());
        }
        self.piece_holders -= 1;
        Err(CommandError::new(
            teseladb_wire::error::CONFLICTING_OPERATION_IN_PROGRESS,
            "column pieces left",
        ))
    }

    fn ordered_ids(&mut self) -> Result<bool, CommandError> {
        Ok(self.ordered_ids)
    }

    fn new_partitions(&mut self) -> u8 {
        self.partitions.max(1)
    }

    fn partitions_at(
        &mut self,
        _tenant: u32,
        number: u32,
    ) -> Option<teseladb_keys::partition::Partitions> {
        self.catalog
            .by_number(number)
            .and_then(|(_, c)| c.partitions().ok())
            .filter(|p| p.count() > 1)
    }

    fn marks_signal(
        &mut self,
        _tenant: u32,
        _collection: u32,
    ) -> Option<teseladb_wire::commands::MarksSignal> {
        self.marks_signal.clone()
    }

    fn set_read_mark(&mut self, at: Option<teseladb_txn::causal::ReadMark>) {
        self.read_mark = at;
    }

    fn read_mark(&self) -> Option<teseladb_txn::causal::ReadMark> {
        self.read_mark
    }

    fn fix_read_mark(&mut self, _spans: &[(Vec<u8>, Vec<u8>)], _concern: ReadConcern) {
        if !self.fixes_marks || self.read_mark.is_some() {
            return;
        }
        let at = self.mark();
        self.read_mark =
            Some(teseladb_txn::causal::ReadMark { at, learned: false, uncertain_to: None });
        self.fixed = Some((at, self.data.clone()));
    }

    fn set_deadline(&mut self, at_ms: Option<u64>) {
        self.deadline = at_ms;
        self.last_deadline = at_ms.or(self.last_deadline);
    }

    fn now_ms(&self) -> u64 {
        self.now
    }

    fn wall_ms(&self) -> u64 {
        self.now
    }

    fn now_micros(&self) -> u64 {
        self.mono.unwrap_or(self.now).saturating_mul(1000)
    }

    fn random(&mut self) -> u64 {
        self.rnd = self.rnd.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.rnd
    }

    fn node(&self) -> u64 {
        1
    }

    fn principal(
        &mut self,
        kind: Principal,
        db: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, CommandError> {
        let table = if self.stale_security { &self.seen_security } else { &self.security };
        Ok(table.get(kind, db, name).map(<[u8]>::to_vec))
    }

    fn catalog_barrier(&mut self) -> Result<(), CommandError> {
        self.barriers += 1;
        self.seen_security = self.security.clone();
        Ok(())
    }

    fn principals(
        &mut self,
        kind: Principal,
        db: Option<&str>,
    ) -> Result<Vec<Vec<u8>>, CommandError> {
        let table = if self.stale_security { &self.seen_security } else { &self.security };
        Ok(table.list(kind, db).into_iter().map(<[u8]>::to_vec).collect())
    }

    fn security_write(
        &mut self,
        ops: Vec<SecurityOp>,
    ) -> Result<Result<(), SecurityError>, CommandError> {
        if self.fail_security_writes > 0 {
            if self.fail_security_writes != usize::MAX {
                self.fail_security_writes -= 1;
            }
            return Ok(Err(SecurityError::Conflict));
        }
        if let Some(n) = self.drop_before_write.take() {
            self.security.remove(Principal::User, &n.db, &n.user);
        }
        if let Some(k) = self.drop_role_before_write.take() {
            self.security.remove(Principal::Role, &k.0, &k.1);
        }
        Ok(self.security.apply(&ops))
    }

    fn authorization_lease(&self) -> bool {
        !self.lease_lost
    }

    fn authenticated_user(&self) -> Option<UserName> {
        self.user.clone()
    }

    fn privileges(&self) -> Option<Vec<teseladb_auth::privileges::Privilege>> {
        self.user_privileges.clone()
    }

    /// Deterministic bytes: the tests need nonces, not secrecy.
    fn invalidate_user_cache(&mut self) {
        self.invalidations += 1;
    }

    fn oidc_providers(&self) -> teseladb_auth::oidc::Providers {
        self.oidc
            .as_ref()
            .map(|(p, _)| teseladb_auth::oidc::Providers::parse(p).unwrap())
            .unwrap_or_default()
    }

    fn oidc_keys(
        &mut self,
        _issuer: &str,
        refresh: bool,
    ) -> Result<teseladb_auth::oidc::KeySet, CommandError> {
        self.jwks_reads.push(refresh);
        let (_, jwks) = self.oidc.as_ref().ok_or_else(|| {
            CommandError::new(teseladb_wire::error::OPERATION_FAILED, "no provider")
        })?;
        Ok(teseladb_auth::oidc::KeySet::parse(jwks).unwrap())
    }

    fn kerberos_keys(&self) -> Vec<teseladb_auth::kerberos::ServiceKey> {
        self.kerberos.clone()
    }

    fn aws_sts_url(&self) -> String {
        "https://sts.test:8443".to_owned()
    }

    fn aws_sts(
        &mut self,
        req: &teseladb_auth::aws::StsRequest,
    ) -> Result<(u16, Vec<u8>), CommandError> {
        self.sts_requests.push(req.clone());
        self.sts
            .clone()
            .ok_or_else(|| CommandError::new(teseladb_wire::error::OPERATION_FAILED, "unreachable"))
    }

    fn ldap_login(&mut self, user: &str, password: &[u8]) -> Result<LdapLogin, CommandError> {
        if !self.ldap.iter().any(|(u, p)| u == user && p == password) {
            return Ok(LdapLogin::Refused);
        }
        Ok(match &self.ldap_groups {
            None => LdapLogin::LoggedIn,
            Some(groups) => LdapLogin::Authorized(
                groups.iter().find(|(u, _)| u == user).map(|(_, g)| g.clone()).unwrap_or_default(),
            ),
        })
    }

    fn ldap_groups(&mut self, user: &str) -> Result<Option<Vec<RoleName>>, CommandError> {
        Ok(self.ldap_groups.as_ref().map(|groups| {
            groups.iter().find(|(u, _)| u == user).map(|(_, g)| g.clone()).unwrap_or_default()
        }))
    }

    fn secure_random(&mut self, out: &mut [u8]) -> Result<(), CommandError> {
        for b in out.iter_mut() {
            *b = self.random().to_le_bytes()[7];
        }
        Ok(())
    }

    fn log_warning(&mut self, id: i32, msg: &str, attr: &Document) {
        self.logged.push((id, msg.to_owned(), attr.clone()));
    }

    fn log_slow_query(&mut self, attr: &Document) {
        self.logged.push((
            teseladb_wire::commands::profile::SLOW_QUERY_ID,
            "Slow query".to_owned(),
            attr.clone(),
        ));
    }

    fn host_port(&mut self) -> String {
        format!("{}:{}", self.facts.host.hostname, self.facts.port)
    }

    fn process(&mut self) -> teseladb_wire::commands::diagnostics::ProcessFacts {
        self.facts.clone()
    }

    fn rotate_certificates(&mut self, message: Option<&str>) -> Result<(), CommandError> {
        if let Some(e) = self.fail_rotation.take() {
            return Err(e);
        }
        self.rotations.push(message.map(str::to_owned));
        Ok(())
    }
}

/// `{k: v, …}` from pairs.
pub fn doc(pairs: &[(&str, Value)]) -> Document {
    let mut d = Document::new();
    for (k, v) in pairs {
        d.push(*k, v.clone());
    }
    d
}

/// A field of a reply.
pub fn field<'a>(d: &'a Document, path: &str) -> &'a Value {
    let mut cur = d;
    let parts: Vec<&str> = path.split('.').collect();
    for (i, p) in parts.iter().enumerate() {
        let v = cur.get(p).unwrap_or_else(|| panic!("no {path} in {d:?}"));
        if i + 1 == parts.len() {
            return v;
        }
        match v {
            Value::Document(x) => cur = x,
            Value::Array(a) => {
                let idx: usize = parts[i + 1].parse().expect("an index");
                let rest = parts[i + 2..].join(".");
                let item = &a[idx];
                return match item {
                    Value::Document(x) if !rest.is_empty() => field(x, &rest),
                    other => other,
                };
            }
            _ => panic!("{path} crosses a scalar in {d:?}"),
        }
    }
    unreachable!("a path has a field")
}
