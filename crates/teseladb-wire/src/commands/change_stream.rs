//! `$changeStream` (014 FR-001, FR-002, FR-013): an `aggregate` whose first stage is
//! `$changeStream` opens a tailable `awaitData` cursor that `getMore` continues. Each `getMore`
//! reads the changes of the collections in its scope after the mark the cursor read up to, up to
//! the lowest resolved mark of their ranges (`Backend::changes`), turns them into events in the
//! merge order, runs the stages after `$changeStream` on each event and returns them with the
//! `postBatchResumeToken`. The replies, waits and errors are those of the reference router 9.0.4
//! (measured on 01-11): the first batch is always empty, an empty `getMore` waits 1 s or its
//! `maxTimeMS`, and an event whose `_id` the stages changed kills the cursor with
//! `ChangeStreamFatalError`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_bson::{Document, RawDoc, RawValue, Value};
use teseladb_changestream::changes::{Change, Versioned, changes, collection_of, gives_event};
use teseladb_changestream::cursor::StreamPosition;
use teseladb_changestream::ddl::{ddl_key, invalidate_of};
use teseladb_changestream::event::{ChangeEvent, Namespace as EventNs};
use teseladb_changestream::order::EventKey;
use teseladb_changestream::pushdown::Pushdown;
use teseladb_changestream::resolved::below;
use teseladb_changestream::stage::{
    BeforeChange, CHANGE_STREAM, ChangeStreamSpec, FullDocument, SPLIT_LARGE_EVENT, Scope,
    StageError, Start, check_rest,
};
use teseladb_changestream::token::{EventKind, Position, ResumeToken};
use teseladb_hlc::Hlc;
use teseladb_meta::catalog::{CollectionEntry, Namespace};
use teseladb_meta::collection_types::CollectionKind;
use teseladb_meta::ddl_log::{DdlChange, DdlRecord};
use teseladb_range::read::ReadConcern;

use super::change_stream_ddl::Watch;
use super::query::{QueryCursor, documents_of, keep};
use super::{Backend, Ctx, kinds, names};
use crate::error::{self, CommandError};

/// What an empty `getMore` waits without `maxTimeMS` (measured: 1 s).
pub const DEFAULT_AWAIT_MS: u64 = 1_000;
/// The database a cluster-wide stream is opened on.
const ADMIN: &str = "admin";
/// The database of the cluster's configuration.
const CONFIG: &str = "config";
/// The databases whose collections a cluster-wide stream leaves out.
pub(crate) const INTERNAL_DBS: [&str; 3] = [ADMIN, CONFIG, "local"];
/// The prefix of a system collection.
pub(crate) const SYSTEM_PREFIX: &str = "system.";
/// The read concern a change stream accepts.
const MAJORITY: &str = "majority";
/// Characters of a string a fatal error's message shows before `...` (measured).
const SHOWN_STRING: usize = 150;

/// Change stream cursors open on this node (014 FR-018).
static OPEN_STREAMS: AtomicU64 = AtomicU64::new(0);
/// Events this node's change stream cursors returned (014 FR-018).
static EVENTS_RETURNED: AtomicU64 = AtomicU64::new(0);

/// The change stream metrics of the node (014 FR-018): cursors open and events returned.
pub fn stream_metrics() -> (u64, u64) {
    (OPEN_STREAMS.load(Ordering::Relaxed), EVENTS_RETURNED.load(Ordering::Relaxed))
}

/// Counts a cursor among the open ones while it exists.
#[derive(Debug)]
struct OpenGuard;

impl OpenGuard {
    fn new() -> OpenGuard {
        OPEN_STREAMS.fetch_add(1, Ordering::Relaxed);
        OpenGuard
    }
}

impl Clone for OpenGuard {
    fn clone(&self) -> OpenGuard {
        OpenGuard::new()
    }
}

impl PartialEq for OpenGuard {
    fn eq(&self, _: &OpenGuard) -> bool {
        true
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        OPEN_STREAMS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A change stream cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeStream {
    _open: OpenGuard,
    scope: Scope,
    /// Database it was opened on (empty for the cluster).
    db: String,
    /// Collection, for a stream of one.
    coll: Option<String>,
    spec: ChangeStreamSpec,
    position: StreamPosition,
    /// Events read and not returned yet, with their tokens.
    pending: VecDeque<(ResumeToken, Document)>,
    /// How many events at the front of `pending` make the shard batch being given ([`fill`]):
    /// the others start the next one.
    shard_left: usize,
    /// The stages after `$changeStream`, without `$changeStreamSplitLargeEvent`.
    stages: Vec<Document>,
    /// `$changeStreamSplitLargeEvent` ends the pipeline (014 FR-011).
    split: bool,
    /// What the first `$match` lets the reads of the ranges leave out (014 FR-012).
    pushdown: Pushdown,
    /// The mark the stream starts at, which `ChangeStreamHistoryLost` names.
    resume_ts: Hlc,
    /// The stream resumes after this fragment of this event.
    resume_fragment: Option<(EventKey, u32)>,
    /// The token `resumeAfter` names, until the read reaches its event: the stages must keep it,
    /// or the stream cannot find where to resume (measured on the reference router 9.0.4).
    resume_check: Option<ResumeToken>,
    /// The token of the `invalidate` that ended the stream: nothing is read after it, and the
    /// cursor closes once the events before it are returned, with it as `postBatchResumeToken`.
    invalidated: Option<ResumeToken>,
    /// The error of a read that failed on an event after queueing the events before it: it is
    /// the answer once those are returned, instead of reading again (the read would give them
    /// again, as the stream's mark stays below them).
    failed: Option<CommandError>,
}

fn stage_error(e: StageError) -> CommandError {
    let code = error::code(e.code).unwrap_or(error::INTERNAL_ERROR);
    CommandError::new(code, e.message)
}

/// The name of the first stage of `stages`.
pub fn first_stage<'a>(stages: &[RawValue<'a>]) -> Option<&'a str> {
    match stages.first() {
        Some(RawValue::Document(d)) => d.iter().next().map(|(k, _)| k),
        _ => None,
    }
}

/// Refuses a `$changeStream` after the first stage of a pipeline (measured).
pub fn not_first(stages: &[RawValue<'_>]) -> Result<(), CommandError> {
    let later = stages.iter().skip(1).any(|s| {
        matches!(s, RawValue::Document(d) if d.iter().next().is_some_and(|(k, _)| k == CHANGE_STREAM))
    });
    if later {
        // `check_rest` refuses a `$changeStream` with the error of one that is not first.
        check_rest(&[CHANGE_STREAM]).map_err(stage_error)?;
    }
    Ok(())
}

/// Whether `cmd` is an `aggregate` that opens a change stream.
pub fn opens(cmd: &Document) -> bool {
    let is_aggregate = cmd.iter().next().is_some_and(|(k, _)| k == super::aggregate::AGGREGATE);
    let first = match cmd.get("pipeline") {
        Some(Value::Array(stages)) => stages.first(),
        _ => None,
    };
    let opens = matches!(first, Some(Value::Document(d)) if d.iter().next().is_some_and(|(k, _)| k == CHANGE_STREAM));
    is_aggregate && opens
}

/// Refuses a read concern other than `majority`, as the reference router 9.0.4 does.
fn check_read_concern(cmd: &Document) -> Result<(), CommandError> {
    let Some(Value::Document(rc)) = cmd.get("readConcern") else { return Ok(()) };
    match rc.get("level") {
        Some(Value::String(level)) if level != MAJORITY => Err(CommandError::new(
            error::INVALID_OPTIONS,
            format!(
                "Command aggregate does not support {{ readConcern: {{ level: \"{level}\", provenance: \"clientSupplied\" }} }} :: caused by :: Aggregation stage $changeStream cannot run with a readConcern other than 'majority'. Current readConcern: {level}"
            ),
        )),
        _ => Ok(()),
    }
}

/// Refuses the internal namespaces.
fn check_namespace(ns: &Namespace, scope: Scope) -> Result<(), CommandError> {
    let internal = |what: String| {
        CommandError::new(
            error::INVALID_NAMESPACE,
            format!("$changeStream may not be opened on the internal {what}"),
        )
    };
    if (ns.db == ADMIN && scope != Scope::Cluster) || ns.db == CONFIG {
        return Err(internal(format!("{} database", ns.db)));
    }
    if scope == Scope::Collection && ns.coll.starts_with(SYSTEM_PREFIX) {
        return Err(internal(format!("{} collection", names::full(ns))));
    }
    Ok(())
}

/// Refuses a view and a time series.
fn check_collection<B: Backend + ?Sized>(
    backend: &mut B,
    ns: &Namespace,
) -> Result<(), CommandError> {
    let Some(c) = backend.collection(ns)? else { return Ok(()) };
    kinds::not_a_view(ns, &c)?;
    if matches!(kinds::kind_of(&c)?, CollectionKind::TimeSeries(_)) {
        return Err(CommandError::new(
            error::COMMAND_NOT_SUPPORTED,
            format!("Cannot run aggregation on timeseries with namespace {}", names::full(ns)),
        ));
    }
    Ok(())
}

/// The stages after `$changeStream`, checked; `$changeStreamSplitLargeEvent` left out, and
/// whether it was there.
fn rest_stages(stages: &[RawValue<'_>]) -> Result<(Vec<Document>, bool), CommandError> {
    let mut names_of = Vec::new();
    let mut out = Vec::new();
    for s in stages.iter().skip(1) {
        let RawValue::Document(d) = s else {
            return Err(CommandError::new(
                error::TYPE_MISMATCH,
                "Each element of the 'pipeline' array must be an object",
            ));
        };
        let Some((name, arg)) = d.iter().next() else {
            return Err(CommandError::new(
                error::STAGE_ONE_FIELD,
                "A pipeline stage specification object must contain exactly one field.",
            ));
        };
        names_of.push(name);
        if name == SPLIT_LARGE_EVENT {
            if !matches!(arg, RawValue::Document(a) if a.iter().next().is_none()) {
                return Err(CommandError::new(
                    error::CS_SPLIT_SPEC,
                    "$changeStreamSplitLargeEvent spec should be an empty object",
                ));
            }
            continue;
        }
        out.push(Document::from(*d));
    }
    check_rest(&names_of).map_err(stage_error)?;
    parse_rest(&out)?;
    Ok((out, names_of.contains(&SPLIT_LARGE_EVENT)))
}

fn parse_rest(stages: &[Document]) -> Result<teseladb_exec::pipeline::Pipeline, CommandError> {
    let bytes: Vec<Vec<u8>> = stages.iter().map(Document::to_bytes).collect::<Result<_, _>>()?;
    let raw: Vec<RawValue<'_>> = bytes
        .iter()
        .map(|b| RawDoc::from_bytes(b).map(RawValue::Document))
        .collect::<Result<_, _>>()?;
    let ctx = teseladb_exec::expr::Ctx::checked(std::iter::empty::<&str>());
    teseladb_exec::pipeline::Pipeline::parse_command(&raw, &ctx, true)
        .map_err(super::mutation::from_mql)
}

/// Opens a change stream: `aggregate` on `ns` (`on_collection` false for `aggregate: 1`) with
/// pipeline `stages`, whose first stage is `$changeStream`.
pub fn open<B: Backend + ?Sized>(
    ctx: &mut Ctx<'_, B>,
    ns: &Namespace,
    on_collection: bool,
    stages: &[RawValue<'_>],
) -> Result<Document, CommandError> {
    check_read_concern(ctx.cmd)?;
    let ns_text = names::full(ns);
    let scope = match (on_collection, ns.db == ADMIN) {
        (true, _) => Scope::Collection,
        (false, true) => Scope::Cluster,
        (false, false) => Scope::Database,
    };
    let arg = match stages.first() {
        Some(RawValue::Document(d)) => d.get(CHANGE_STREAM).map(Value::from).unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let spec = ChangeStreamSpec::parse(&arg, scope, &ns_text).map_err(stage_error)?;
    // `aggregate: 1` on `admin` watches the cluster only with `allChangesForCluster`.
    let scope = match scope {
        Scope::Cluster if !spec.all_for_cluster => Scope::Database,
        other => other,
    };
    check_namespace(ns, scope)?;
    if scope == Scope::Collection {
        check_collection(&mut *ctx.backend, ns)?;
    }
    let (rest, split) = rest_stages(stages)?;
    let resume_fragment = match &spec.start {
        Start::ResumeAfter(Position::Event(t)) | Start::StartAfter(Position::Event(t)) => {
            t.fragment.map(|f| (t.event.clone(), f))
        }
        _ => None,
    };
    if resume_fragment.is_some() && !split {
        return Err(CommandError::new(
            error::CHANGE_STREAM_FATAL,
            "To resume from a split event, the $changeStream pipeline must include a $changeStreamSplitLargeEvent stage",
        )
        // The reference router 9.0.4 marks it so that a driver does not resume (measured on
        // 04-11-2026).
        .with_label(NON_RESUMABLE_LABEL));
    }
    let resume_event = match &spec.start {
        Start::ResumeAfter(Position::Event(t)) => Some(t.clone()),
        _ => None,
    };
    let position = StreamPosition::new(&spec.start, ctx.backend.cluster_mark());
    // A resume point the cluster no longer keeps fails at the first `getMore` (measured).
    let resume_ts = match &spec.start {
        Start::Now => ctx.backend.cluster_mark(),
        Start::At(ts) => *ts,
        Start::ResumeAfter(p) | Start::StartAfter(p) => p.ts(),
    };
    let token = position.token().encode();
    let mut stream = ChangeStream {
        _open: OpenGuard::new(),
        scope,
        db: if scope == Scope::Cluster { String::new() } else { ns.db.clone() },
        coll: on_collection.then(|| ns.coll.clone()),
        spec,
        position,
        pending: VecDeque::new(),
        shard_left: 0,
        pushdown: Pushdown::of(&rest),
        stages: rest,
        split,
        resume_fragment,
        resume_check: resume_event,
        resume_ts,
        invalidated: None,
        failed: None,
    };
    resumed_on_end(&mut stream, ctx.backend.random())?;
    let mut state = QueryCursor::buffered(Vec::new());
    state.stream = Some(Box::new(stream));
    let id = keep(ctx, &ns_text, state, false, false)?;
    let cursor = Document::new()
        .with("firstBatch", Vec::<Value>::new())
        .with("postBatchResumeToken", Document::new().with("_data", token))
        .with("id", id)
        .with("ns", ns_text);
    Ok(Document::new().with("cursor", cursor).with("ok", 1.0))
}

/// A batch of a change stream: its events, its `postBatchResumeToken` and whether the stream
/// ended (an `invalidate`: the cursor closes).
pub type StreamBatch = (Vec<Document>, Document, bool);

/// The next batch of a change stream cursor and its `postBatchResumeToken`: at most `batch`
/// events (`None`: no limit) and 16 MiB, waiting for some up to `max_time` (1 s by default).
/// Like the reference router, a batch with events holds every event written before the `getMore`:
/// it reads on, within the same wait, until the resolved mark passes the node's clock at its start,
/// which goes some 200 ms ahead of it (014 FR-004).
pub fn more<B: Backend + ?Sized>(
    backend: &mut B,
    stream: &mut ChangeStream,
    batch: Option<usize>,
    max_time: Option<u64>,
) -> Result<StreamBatch, CommandError> {
    let deadline = backend.now_ms().saturating_add(max_time.unwrap_or(DEFAULT_AWAIT_MS));
    // The `getMore` after the one that gave the `invalidate` closes the cursor with an empty
    // batch (measured on the reference router 9.0.4 on 02-11).
    if let Some(end) = stream.invalidated.as_ref().filter(|_| stream.pending.is_empty()) {
        return Ok((Vec::new(), Document::new().with("_data", end.encode()), true));
    }
    let started = backend.cluster_mark();
    let mut out = Vec::new();
    let mut last = None;
    // The bytes of the batch, across every read of the ranges this `getMore` makes.
    let mut bytes = 0usize;
    loop {
        let mut failure = None;
        if stream.shard_left == 0 && stream.failed.is_some() {
            failure = stream.failed.take();
        } else if stream.shard_left == 0 {
            match fill(backend, stream, started, deadline) {
                Ok(()) => {}
                // The wait ran out while the node read the ranges: an empty `getMore` answers
                // with what it has, it does not fail (the reference router never answers
                // `MaxTimeMSExpired` to the `getMore` of a stream).
                Err(e) if e.code.code == error::MAX_TIME_MS_EXPIRED.code => break,
                // An event too large to serialize fails the shard batch being filled, and
                // every event of it is lost ([`fill`]).
                Err(e) if e.code.code == error::BSON_OBJECT_TOO_LARGE.code => {
                    stream.pending.clear();
                    stream.shard_left = 0;
                    failure = Some(from_shard(&super::host_port(backend), e));
                }
                Err(e) => failure = Some(e),
            }
        }
        while batch.is_none_or(|b| out.len() < b) && stream.shard_left > 0 {
            let Some((token, doc)) = stream.pending.pop_front() else { break };
            let n = teseladb_changestream::split_large::size(&doc).unwrap_or(usize::MAX);
            if bytes + n > super::query::MAX_BATCH_BYTES && !out.is_empty() {
                stream.pending.push_front((token, doc));
                break;
            }
            stream.shard_left -= 1;
            bytes += n;
            out.push(doc);
            last = Some(token);
        }
        // Events left waiting: the batch is full (or the stream ended with them still to give).
        let full = !stream.pending.is_empty();
        if let Some(e) = failure {
            // The batch filled (its size or its bytes) before the failing event, which waits
            // for a later `getMore`.
            if full || batch.is_some_and(|b| out.len() >= b) {
                stream.failed = Some(e);
                break;
            }
            return Err(resumable(e));
        }
        let ended = stream.invalidated.is_some() && !full;
        let caught_up = !out.is_empty() && stream.position.from() >= started;
        if full || ended || caught_up || backend.now_ms() >= deadline || !backend.pause() {
            break;
        }
    }
    EVENTS_RETURNED.fetch_add(out.len() as u64, Ordering::Relaxed);
    if let Some(end) = stream.invalidated.as_ref().filter(|_| stream.pending.is_empty()) {
        let pbrt = Document::new().with("_data", end.encode());
        return Ok((out, pbrt, false));
    }
    stream.position.batch_ended(last.as_ref(), stream.pending.is_empty());
    let pbrt = Document::new().with("_data", stream.position.token().encode());
    Ok((out, pbrt, false))
}

/// The bytes of an event as a batch counts them.
fn event_bytes(doc: &Document) -> usize {
    teseladb_changestream::split_large::size(doc).unwrap_or(usize::MAX)
}

/// Fills the next shard batch as a shard fills one for the reference router 9.0.4 (measured on
/// 04-11-2026): the events in order, the ones left from the last batch first, until the next one
/// does not fit in what is left of 16 MiB, which starts the batch after. It reads on while the
/// queue holds less than 16 MiB and the mark is below `until` (the node's clock when the
/// `getMore` began): a read of a range stops at 4 MiB (014 FR-003), and one read alone may stop
/// before an event too large to serialize that the shard's batch meets (`cs-split-large`,
/// battery of 04-11-2026). A read that does not move the mark, because the ranges' resolved mark
/// lags behind the writes, waits for it until `deadline` (the `getMore`'s wait): the shard batch
/// holds every event written before the `getMore` (native battery of 15-11-2026 under load). Such
/// an event fails the read with every event of the batch, which the queue held under 16 MiB. A
/// read that runs out of time after some events gives those.
fn fill<B: Backend + ?Sized>(
    backend: &mut B,
    stream: &mut ChangeStream,
    until: Hlc,
    deadline: u64,
) -> Result<(), CommandError> {
    loop {
        let queued =
            stream.pending.iter().map(|(_, d)| event_bytes(d)).fold(0, usize::saturating_add);
        if queued >= super::query::MAX_BATCH_BYTES || stream.invalidated.is_some() {
            break;
        }
        let before = stream.position.from();
        match poll(backend, stream) {
            Ok(()) => {}
            Err(e)
                if e.code.code == error::MAX_TIME_MS_EXPIRED.code && !stream.pending.is_empty() =>
            {
                break;
            }
            Err(e) => return Err(e),
        }
        let mark = stream.position.from();
        if mark >= until {
            break;
        }
        if mark <= before && (backend.now_ms() >= deadline || !backend.pause()) {
            break;
        }
    }
    // The batch: the events that fit in 16 MiB, at least one.
    let mut bytes = 0usize;
    let mut n = 0;
    for (_, d) in &stream.pending {
        let size = event_bytes(d);
        if n > 0 && bytes.saturating_add(size) > super::query::MAX_BATCH_BYTES {
            break;
        }
        bytes = bytes.saturating_add(size);
        n += 1;
    }
    stream.shard_left = n;
    Ok(())
}

/// Error `e` as the reference router 9.0.4 relays it from the shard `host` that met it.
fn from_shard(host: &str, e: CommandError) -> CommandError {
    let errmsg = format!("Error on remote shard {host} :: caused by :: {}", e.errmsg);
    CommandError { errmsg, ..e }
}

/// The codes after which a driver resumes the stream (`ResumableChangeStreamError`): the node or
/// the network failed, or a range moved, as the reference server's `isResumableChangeStreamError`
/// lists them.
const RESUMABLE: [i32; 18] = [
    6, 7, 63, 89, 91, 133, 134, 150, 189, 234, 262, 9001, 10107, 11600, 11602, 13388, 13435, 13436,
];
/// The label of an error after which a driver resumes the stream.
pub const RESUMABLE_LABEL: &str = "ResumableChangeStreamError";

/// `e` with `ResumableChangeStreamError` if a driver resumes after it (014 FR-006).
fn resumable(e: CommandError) -> CommandError {
    match RESUMABLE.contains(&e.code.code) && !e.labels.contains(&RESUMABLE_LABEL) {
        true => e.with_label(RESUMABLE_LABEL),
        false => e,
    }
}

/// Refuses a stream that would read from `from` when the ranges no longer keep the versions of
/// that mark: below the wall clock less the history retention (`teselaHistoryRetention`, 24 h by
/// default, D-020) (014 FR-006, FR-007).
pub(crate) fn history_floor<B: Backend + ?Sized>(backend: &mut B) -> Result<u64, CommandError> {
    let params = backend.cluster_parameters()?;
    let stored = params.get(super::parameters::HISTORY_RETENTION).map(Vec::as_slice);
    let retention = super::parameters::history_retention_ms(stored);
    Ok(backend.wall_ms().saturating_sub(retention))
}

fn check_history<B: Backend + ?Sized>(
    backend: &mut B,
    from: Hlc,
    resume: Hlc,
) -> Result<(), CommandError> {
    let floor = history_floor(backend)?;
    if from.physical < floor {
        return Err(history_lost(resume));
    }
    Ok(())
}

/// The label of an error after which a driver does not resume the stream.
pub const NON_RESUMABLE_LABEL: &str = "NonResumableChangeStreamError";

/// `ChangeStreamHistoryLost` of a stream resuming at `resume`, as the reference router 9.0.4
/// answers a `getMore` (measured on 01-11 after the oplog rolled over).
fn history_lost(resume: Hlc) -> CommandError {
    let (time, increment) = teseladb_hlc::to_timestamp(resume);
    CommandError::new(
        error::CHANGE_STREAM_HISTORY_LOST,
        format!(
            "Executor error during getMore :: caused by :: Resume of change stream was not possible, as the resume point may no longer be in the oplog (resumeTimestamp: Timestamp({time}, {increment}))"
        ),
    )
    .with_label(NON_RESUMABLE_LABEL)
}

/// Whether namespace `ns` is one `stream` reads.
fn ns_in_scope(stream: &ChangeStream, ns: &Namespace) -> bool {
    match stream.scope {
        Scope::Collection => ns.db == stream.db && Some(&ns.coll) == stream.coll.as_ref(),
        Scope::Database => ns.db == stream.db && !ns.coll.starts_with(SYSTEM_PREFIX),
        Scope::Cluster => {
            !INTERNAL_DBS.contains(&ns.db.as_str()) && !ns.coll.starts_with(SYSTEM_PREFIX)
        }
    }
}

/// Whether collection `c` has documents a stream reads.
fn has_documents(c: &CollectionEntry) -> bool {
    matches!(kinds::kind_of(c), Ok(CollectionKind::Normal | CollectionKind::Capped { .. }))
}

/// What a read of the stream knows of a collection over the marks it reads: its name now (or
/// when it was dropped), its renames and its drop (014 FR-014). A change of a collection dropped
/// since the stream's mark is still read, up to the drop.
pub(crate) struct Watched {
    pub(crate) ns: Namespace,
    pub(crate) entry: CollectionEntry,
    /// Each rename: where it is in the merge, and the names before and after.
    renames: Vec<(EventKey, Namespace, Namespace)>,
    /// Where its drop is in the merge.
    pub(crate) dropped: Option<EventKey>,
    /// Each `collMod`: where it is in the merge, and the options before it.
    modifies: Vec<(EventKey, Vec<u8>)>,
}

impl Watched {
    /// The collection's name at event `key`.
    pub(crate) fn ns_at(&self, key: &EventKey) -> &Namespace {
        self.renames.iter().find(|(at, ..)| at > key).map_or(&self.ns, |(_, from, _)| from)
    }

    /// Whether the collection kept pre- and post-images (`changeStreamPreAndPostImages`) when
    /// the event at `key` was written (014 FR-008).
    fn images_at(&self, key: &EventKey) -> bool {
        let options = self
            .modifies
            .iter()
            .find(|(at, _)| at > key)
            .map_or(self.entry.options.as_slice(), |(_, before)| before.as_slice());
        images_enabled(options)
    }

    /// Its names in the window: the one it has now and those of its renames.
    fn names(&self) -> impl Iterator<Item = &Namespace> {
        std::iter::once(&self.ns).chain(self.renames.iter().flat_map(|(_, a, b)| [a, b]))
    }

    /// Whether any of its names is one `stream` reads.
    fn ever_in(&self, stream: &ChangeStream) -> bool {
        self.names().any(|ns| ns_in_scope(stream, ns))
    }
}

fn entry_key(c: &CollectionEntry) -> (u32, u32) {
    (c.tenant, c.id)
}

/// Whether options `options` keep pre- and post-images.
fn images_enabled(options: &[u8]) -> bool {
    let Ok(o) = RawDoc::from_bytes(options) else { return false };
    match o.get("changeStreamPreAndPostImages") {
        Some(RawValue::Document(d)) => matches!(d.get("enabled"), Some(RawValue::Boolean(true))),
        _ => false,
    }
}

/// The collection `c` (named `ns` if it is new) among `by_id`.
fn watched<'a>(
    by_id: &'a mut BTreeMap<(u32, u32), Watched>,
    ns: &Namespace,
    c: &CollectionEntry,
) -> &'a mut Watched {
    by_id.entry(entry_key(c)).or_insert_with(|| Watched {
        ns: ns.clone(),
        entry: c.clone(),
        renames: Vec::new(),
        dropped: None,
        modifies: Vec::new(),
    })
}

/// The collections a read of `stream` reads: those of the catalog now and those the catalog
/// changes in `records` dropped, with their renames.
fn watched_of(
    stream: &ChangeStream,
    now: Vec<(Namespace, CollectionEntry)>,
    records: &[DdlRecord],
) -> Vec<Watched> {
    watched_all(now, records).into_iter().filter(|w| w.ever_in(stream)).collect()
}

/// The intervals of the documents of `w`. A collection spread over partitions (003 FR-012,
/// D-186) keeps its documents under each partition's number: a read of its changes reads every
/// one of them, or it misses those of all but the first (the REST streams of a two-core node lost
/// three of five inserts, and the oplog two of three).
pub(crate) fn document_spans<B: Backend + ?Sized>(
    backend: &mut B,
    w: &Watched,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let (start, end) = documents_of(&w.entry);
    super::partition_spans(backend, &start, &end).unwrap_or(vec![(start, end)])
}

/// The collections of `colls` by the numbers their documents' keys carry: each collection's
/// own and, for one spread over partitions, each partition's.
pub(crate) fn watched_by_id<'w, B: Backend + ?Sized>(
    backend: &mut B,
    colls: &'w [Watched],
) -> BTreeMap<(u32, u32), &'w Watched> {
    let mut by_id = BTreeMap::new();
    for w in colls {
        let (tenant, id) = (w.entry.tenant, w.entry.id);
        by_id.insert((tenant, id), w);
        for n in backend.partitions_at(tenant, id).into_iter().flat_map(|p| p.numbers()) {
            by_id.insert((tenant, n), w);
        }
    }
    by_id
}

/// The collections with documents of the catalog now and those the catalog changes in
/// `records` dropped, with their renames.
pub(crate) fn watched_all(
    now: Vec<(Namespace, CollectionEntry)>,
    records: &[DdlRecord],
) -> Vec<Watched> {
    let mut by_id: BTreeMap<(u32, u32), Watched> = now
        .into_iter()
        .map(|(ns, entry)| {
            let w = Watched { ns, entry, renames: Vec::new(), dropped: None, modifies: Vec::new() };
            ((entry_key(&w.entry)), w)
        })
        .collect();
    for r in records {
        let key = ddl_key(r.mark, r.op);
        match &r.change {
            // A dropped collection's name is the one it had when it was dropped.
            DdlChange::Drop { ns, collection } => {
                let w = watched(&mut by_id, ns, collection);
                w.dropped = Some(key);
                w.ns = ns.clone();
            }
            DdlChange::Rename { from, to, collection, target } => {
                if let Some(t) = target {
                    let w = watched(&mut by_id, to, t);
                    w.dropped = Some(key.clone());
                    w.ns = to.clone();
                }
                watched(&mut by_id, to, collection).renames.push((key, from.clone(), to.clone()));
            }
            DdlChange::Modify { ns, collection, .. } => {
                watched(&mut by_id, ns, collection)
                    .modifies
                    .push((key, collection.options.clone()));
            }
            _ => {}
        }
    }
    by_id.into_values().filter(|w| has_documents(&w.entry)).collect()
}

/// Reads the changes after the stream's mark into its pending events: the documents' changes
/// and the catalog's, merged by their place, up to the lowest resolved mark; an `invalidate`
/// ends the read (014 FR-005, FR-014). An invalidated stream is never read again: its next
/// `getMore` closes it.
fn poll<B: Backend + ?Sized>(
    backend: &mut B,
    stream: &mut ChangeStream,
) -> Result<(), CommandError> {
    let from = stream.position.from();
    let resume = stream.resume_ts.max(from);
    check_history(backend, from, resume)?;
    // The catalog changes first: a collection of the catalog read after them was created at or
    // below their mark, or its changes come above it.
    let ddl = backend.catalog_changes(from)?;
    if from < ddl.floor {
        return Err(history_lost(resume));
    }
    let tenant = backend.tenant();
    let now: Vec<(Namespace, CollectionEntry)> =
        backend.collections()?.into_iter().filter(|(_, c)| c.tenant == tenant).collect();
    let records: Vec<DdlRecord> =
        ddl.records.into_iter().filter(|r| r.mark <= ddl.resolved).collect();
    let colls = watched_of(stream, now, &records);
    let mut resolved = ddl.resolved;
    let mut rows = Vec::new();
    // The ranges of the collections the first `$match` leaves out are not read (FR-012).
    let pushed = &stream.pushdown;
    let read = |w: &&Watched| {
        pushed.reads_documents() && w.names().any(|ns| pushed.reads(&ns.db, &ns.coll))
    };
    for w in colls.iter().filter(read) {
        for (start, end) in document_spans(backend, w) {
            let (more, mark) = backend.changes(&start, &end, from)?;
            resolved = resolved.min(mark);
            rows.extend(more);
        }
    }
    if resolved <= from {
        return Ok(());
    }
    let by_id = watched_by_id(backend, &colls);
    let versions = rows.into_iter().filter(|r| r.ts <= resolved).map(|r| Versioned {
        key: r.key,
        ts: r.ts,
        value: r.value,
    });
    let found = changes(versions).map_err(|e| {
        CommandError::new(error::INTERNAL_ERROR, format!("a change stream read a bad meta: {e:?}"))
    })?;
    let mut events: Vec<(ChangeEvent, bool)> = Vec::new();
    // `changeStreamOptions` (007 FR-019): past `expireAfterSeconds` an event has no images, as
    // once the reference server removed its pre-image, from which it builds the post-image too.
    let options = backend.cluster_parameters()?;
    let expire = super::parameters::images_expire_after_ms(
        options.get(super::parameters::CHANGE_STREAM_OPTIONS).map(Vec::as_slice),
    );
    let now_ms = backend.now_ms();
    let fresh =
        |at: &EventKey| expire.is_none_or(|ttl| now_ms.saturating_sub(at.ts.physical) <= ttl);
    // The document each key's last change left, for the pre-image of a later write of the same
    // transaction.
    let mut left: BTreeMap<&[u8], (&EventKey, Option<&Vec<u8>>)> = BTreeMap::new();
    for change in found.iter().filter(|c| gives_event(c)) {
        let key = change.event.key.as_slice();
        let prior = left.insert(key, (&change.event, change.doc.as_ref()));
        let Some(w) = collection_of(key).and_then(|id| by_id.get(&id)) else {
            continue;
        };
        let ns = w.ns_at(&change.event);
        if w.dropped.as_ref().is_some_and(|d| change.event > *d) || !ns_in_scope(stream, ns) {
            continue;
        }
        let same_txn = prior.filter(|(at, _)| {
            at.ts == change.event.ts && at.txn == change.event.txn && at.txn != 0
        });
        let on = w.images_at(&change.event) && fresh(&change.event);
        let images = Images { on, prior: same_txn.map(|(_, d)| d) };
        events.push((event_of(backend, stream, change, ns, &w.entry, images)?, false));
    }
    let watch = Watch {
        scope: stream.scope,
        db: &stream.db,
        coll: stream.coll.as_deref(),
        expanded: stream.spec.expanded,
    };
    for r in records.iter().filter(|r| r.mark <= resolved) {
        let ends = super::change_stream_ddl::ends(&watch, r);
        match super::change_stream_ddl::event_of(&watch, r)? {
            Some(e) => events.push((e, ends)),
            None if ends => {
                let token = ResumeToken::new(ddl_key(r.mark, r.op), EventKind::Drop);
                events.push((invalidate_event(&token), true));
            }
            None => {}
        }
    }
    events.sort_by(|a, b| a.0.token.event.cmp(&b.0.token.event));
    for (event, ends) in events {
        let resumes_inside =
            stream.resume_fragment.as_ref().is_some_and(|(at, _)| *at == event.token.event);
        if stream.resume_check.as_ref().is_some_and(|t| t.event == event.token.event) {
            check_resume_event(stream, &event, backend.random())?;
        }
        if !stream.position.wants(&event.token.event) && !resumes_inside {
            continue;
        }
        if event.kind() != EventKind::Invalidate {
            let doc = event.to_document(stream.spec.expanded);
            for out in run_stages(stream, doc, backend.random())? {
                queue(stream, &event.token, out)?;
            }
        }
        if ends {
            let ts = event.token.event.ts;
            push_invalidate(stream, &event.token, backend.random())?;
            stream.position.read_to(below(ts).unwrap_or(ts));
            return Ok(());
        }
    }
    stream.position.read_to(resolved);
    Ok(())
}

/// The event a stream resumed after with `resumeAfter`: once its stages leave it out, the stream
/// cannot find where to resume and fails with 280 (measured on the reference router 9.0.4 on
/// 04-11-2026, a `$match` that drops the event).
fn check_resume_event(
    stream: &mut ChangeStream,
    event: &ChangeEvent,
    seed: u64,
) -> Result<(), CommandError> {
    let Some(token) = stream.resume_check.take() else { return Ok(()) };
    let doc = event.to_document(stream.spec.expanded);
    if run_stages(stream, doc, seed)?.is_empty() {
        return Err(CommandError::new(
            error::CHANGE_STREAM_FATAL,
            format!(
                "cannot resume stream; the resume token was not found. {{_data: \"{}\"}}",
                token.encode()
            ),
        )
        .with_label(NON_RESUMABLE_LABEL));
    }
    Ok(())
}

/// Queues event `doc` of token `token`: in fragments with `$changeStreamSplitLargeEvent`, after
/// the fragment the stream resumed from (014 FR-011); without it, an event too large to
/// serialize fails as on the reference router 9.0.4 (measured on 01-11).
fn queue(
    stream: &mut ChangeStream,
    token: &ResumeToken,
    doc: Document,
) -> Result<(), CommandError> {
    use teseladb_changestream::split_large::{MAX_SERIALIZED_BYTES, SplitError, size, split};
    let too_large = |n: usize| {
        CommandError::new(
            error::BSON_OBJECT_TOO_LARGE,
            format!(
                "Executor error during getMore :: caused by :: Serializing Document failed :: caused by :: Size {n} exceeds maximum {MAX_SERIALIZED_BYTES}"
            ),
        )
    };
    if !stream.split {
        let n = size(&doc)?;
        if n > MAX_SERIALIZED_BYTES {
            return Err(too_large(n));
        }
        stream.pending.push_back((token.clone(), doc));
        return Ok(());
    }
    let parts = split(&doc, token).map_err(|e| match e {
        SplitError::Bson(e) => CommandError::from(e),
        SplitError::FieldTooLarge(n) => too_large(n),
    })?;
    let done = match stream.resume_fragment.take() {
        Some((at, f)) if at == token.event => f,
        other => {
            stream.resume_fragment = other;
            0
        }
    };
    for (t, d) in parts.into_iter().filter(|(t, _)| t.fragment.is_none_or(|n| n > done)) {
        stream.pending.push_back((t, d));
    }
    Ok(())
}

/// The `invalidate` after the event of `token`.
fn invalidate_event(token: &ResumeToken) -> ChangeEvent {
    let inv = invalidate_of(token);
    ChangeEvent::catalog(inv, EventNs { db: String::new(), coll: None })
}

/// Ends `stream` with the `invalidate` after the event of `token`: the stages after
/// `$changeStream` may filter it out, and the cursor closes all the same (measured on 01-11).
fn push_invalidate(
    stream: &mut ChangeStream,
    token: &ResumeToken,
    seed: u64,
) -> Result<(), CommandError> {
    let event = invalidate_event(token);
    let doc = event.to_document(stream.spec.expanded);
    for out in run_stages(stream, doc, seed)? {
        queue(stream, &event.token, out)?;
    }
    stream.invalidated = Some(event.token);
    Ok(())
}

/// A stream resumed after the `drop` or `rename` of its collection, or the `dropDatabase` of its
/// database, starts with the `invalidate` after it (measured on 01-11).
fn resumed_on_end(stream: &mut ChangeStream, seed: u64) -> Result<(), CommandError> {
    let (Start::ResumeAfter(Position::Event(t)) | Start::StartAfter(Position::Event(t))) =
        &stream.spec.start
    else {
        return Ok(());
    };
    let ends = match stream.scope {
        Scope::Collection => matches!(t.kind, EventKind::Drop | EventKind::Rename),
        Scope::Database => t.kind == EventKind::DropDatabase,
        Scope::Cluster => false,
    };
    if ends {
        let t = t.clone();
        push_invalidate(stream, &t, seed)?;
    }
    Ok(())
}

/// What the images of an event come from: whether its collection kept them when it was written,
/// and, for a later write of a document in the same transaction, the document the write before
/// it left.
struct Images<'a> {
    on: bool,
    prior: Option<Option<&'a Vec<u8>>>,
}

/// The event of `change` of collection `ns`, with the images its stream asks for (014 FR-008):
/// the pre-image is the version before the change and the post-image the change's document,
/// when the collection kept images at the write; otherwise `null`, or `NoMatchingDocument` with
/// `required` (measured on 01-11).
fn event_of<B: Backend + ?Sized>(
    backend: &mut B,
    stream: &ChangeStream,
    change: &Change,
    ns: &Namespace,
    entry: &CollectionEntry,
    images: Images<'_>,
) -> Result<ChangeEvent, CommandError> {
    let key = &change.event.key;
    // A document that moved with its shard key was at another key before (018 FR-001).
    let from = match change.meta.as_ref().and_then(|m| m.moved.as_ref()) {
        Some(teseladb_changestream::meta::Moved::From(k)) => Some(k),
        _ => None,
    };
    let earlier = match (images.prior, from) {
        (Some(doc), _) => doc.cloned(),
        (None, Some(k)) => previous(backend, k, change.event.ts)?,
        (None, None) if change.doc.is_some() && stream.spec.before == BeforeChange::Off => None,
        (None, None) if change.kind == EventKind::Insert => None,
        (None, None) => previous(backend, key, change.event.ts)?,
    };
    let doc_bytes = match (&change.doc, &earlier) {
        (Some(d), _) | (None, Some(d)) => d.clone(),
        (None, None) => {
            return Err(CommandError::new(
                error::INTERNAL_ERROR,
                "a deleted document's version is gone",
            ));
        }
    };
    // A collection with a shard key gives the fields of it the document has (018 FR-001); a
    // document that moved, those of the version it left, as the reference router 9.0.4 keys the
    // event (measured on 02-11-2026).
    let keyed = match (from, &earlier) {
        (Some(_), Some(before)) => before,
        _ => &doc_bytes,
    };
    let document_key =
        super::sharding::event_key(entry, &Document::from(RawDoc::from_bytes(keyed)?))?;
    let event_ns = EventNs { db: ns.db.clone(), coll: Some(ns.coll.clone()) };
    let mut event = ChangeEvent::of(change, event_ns, Some(document_key), stream.spec.expanded)?;
    event.collection_uuid = Some(entry.uuid);
    let as_value = |d: Option<&Vec<u8>>| -> Result<Value, CommandError> {
        match d {
            Some(b) => Ok(Value::Document(Document::from(RawDoc::from_bytes(b)?))),
            None => Ok(Value::Null),
        }
    };
    if change.kind == EventKind::Update {
        event.full_document = match stream.spec.full_document {
            FullDocument::Default => None,
            FullDocument::UpdateLookup => Some(current(backend, key)?),
            FullDocument::WhenAvailable | FullDocument::Required if images.on => {
                Some(as_value(change.doc.as_ref())?)
            }
            FullDocument::WhenAvailable => Some(Value::Null),
            FullDocument::Required => return Err(no_image(backend, &event, "post", "update")),
        };
    }
    if change.kind != EventKind::Insert {
        event.before = match stream.spec.before {
            BeforeChange::Off => None,
            BeforeChange::WhenAvailable | BeforeChange::Required
                if images.on && earlier.is_some() =>
            {
                Some(as_value(earlier.as_ref())?)
            }
            BeforeChange::WhenAvailable => Some(Value::Null),
            BeforeChange::Required => {
                return Err(no_image(backend, &event, "pre", "update, delete and replace"));
            }
        };
    }
    Ok(event)
}

/// The error of a stream that requires an image its event has not (measured on 01-11).
/// Error 47 of a required image that is not there, with the shard prefix the reference router 9.0.4
/// puts before it (measured on 01-11): the node that read the event names itself.
fn no_image<B: Backend + ?Sized>(
    backend: &mut B,
    event: &ChangeEvent,
    which: &str,
    kinds: &str,
) -> CommandError {
    let (time, increment) = teseladb_hlc::to_timestamp(event.cluster_time);
    let coll = event.ns.coll.as_deref().unwrap_or_default();
    let host = super::host_port(backend);
    CommandError::new(
        error::NO_MATCHING_DOCUMENT,
        format!(
            "Error on remote shard {host} :: caused by :: Executor error during getMore :: caused by :: Change stream was configured to require a {which}-image for all {kinds} events, but the {which}-image was not found for event: {{operationType: \"{}\", ns: {{db: \"{}\", coll: \"{coll}\"}}, clusterTime: Timestamp({time}, {increment})}}",
            teseladb_changestream::event::operation_type(event.kind()),
            event.ns.db,
        ),
    )
}

/// The version of `key` just below mark `ts`: the document a change at `ts` replaced, if any.
pub(crate) fn previous<B: Backend + ?Sized>(
    backend: &mut B,
    key: &[u8],
    ts: Hlc,
) -> Result<Option<Vec<u8>>, CommandError> {
    let Some(at) = below(ts) else { return Ok(None) };
    let view = teseladb_range::push::TxnView::default();
    match backend.txn_get(key, at, &view, None)? {
        Some((teseladb_changestream::DOCUMENT_VALUE, bytes)) => {
            Ok(Some(teseladb_keys::stored::strip(bytes)))
        }
        _ => Ok(None),
    }
}

/// The document at `key` now (`fullDocument: "updateLookup"`), or `null`.
fn current<B: Backend + ?Sized>(backend: &mut B, key: &[u8]) -> Result<Value, CommandError> {
    let mut end = key.to_vec();
    end.push(0);
    let rows = backend.scan(key, &end, 1, ReadConcern::Majority)?;
    match rows.into_iter().find(|(k, _)| k == key) {
        Some((_, bytes)) => Ok(Value::Document(Document::from(RawDoc::from_bytes(
            teseladb_keys::stored::bson(&bytes)?,
        )?))),
        None => Ok(Value::Null),
    }
}

/// Runs the stages after `$changeStream` on event `doc`; an output whose `_id` changed is
/// `ChangeStreamFatalError`.
fn run_stages(
    stream: &ChangeStream,
    doc: Document,
    seed: u64,
) -> Result<Vec<Document>, CommandError> {
    if stream.stages.is_empty() {
        return Ok(vec![doc]);
    }
    let pipeline = parse_rest(&stream.stages)?;
    let env = EventEnv { seed: std::cell::Cell::new(seed) };
    let id = doc.get("_id").cloned();
    let out = pipeline.run_in(vec![doc], &env, true).map_err(|e| {
        let mut e = super::mutation::from_mql(e);
        e.errmsg = format!("Executor error during getMore :: caused by :: {}", e.errmsg);
        e
    })?;
    for d in &out {
        if d.get("_id") != id.as_ref() {
            return Err(fatal_id(id.as_ref(), d.get("_id")));
        }
    }
    Ok(out)
}

/// What the stages after `$changeStream` read besides the event: nothing but `$rand`'s numbers
/// (the stages that read a collection cannot follow `$changeStream`).
struct EventEnv {
    seed: std::cell::Cell<u64>,
}

impl teseladb_exec::pipeline::Env for EventEnv {
    fn ext(&self) -> &dyn teseladb_mql::Extensions {
        &super::engines::NodeExtensions
    }

    fn vars(&self) -> Option<&Document> {
        None
    }

    fn collection(&self, name: &str) -> Result<Vec<Document>, teseladb_mql::MqlError> {
        Err(teseladb_mql::MqlError::new(
            teseladb_mql::ErrorCode { code: 20, name: "IllegalOperation" },
            format!("{name} cannot be read in a $changeStream pipeline"),
        ))
    }

    fn js(&self) -> Option<std::rc::Rc<dyn teseladb_exec::expr::js::JsEngine>> {
        Some(super::js::engine())
    }

    fn random(&self) -> f64 {
        let s = self.seed.get().wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        self.seed.set(s);
        (s >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The error of an event whose `_id` the stages changed.
fn fatal_id(expected: Option<&Value>, found: Option<&Value>) -> CommandError {
    let show = |v: Option<&Value>| match v {
        None => String::from("{}"),
        Some(v) => format!("{{ _id: {} }}", shown(v)),
    };
    CommandError::new(
        error::CHANGE_STREAM_FATAL,
        format!(
            "Executor error during getMore :: caused by :: Encountered an event whose _id field, which contains the resume token, was modified by the pipeline. Modifying the _id field of an event makes it impossible to resume the stream from that point. Only transformations that retain the unmodified _id field are allowed. Expected: {} but found: {}",
            show(expected),
            show(found)
        ),
    )
}

/// `v` as the message writes it, with long strings cut.
fn shown(v: &Value) -> String {
    let cut = |v: &Value| match v {
        Value::String(s) if s.len() > SHOWN_STRING => {
            Value::String(format!("{}...", &s[..SHOWN_STRING]))
        }
        other => other.clone(),
    };
    let v = match v {
        Value::Document(d) => {
            Value::Document(d.iter().fold(Document::new(), |acc, (k, v)| acc.with(k, cut(v))))
        }
        other => cut(other),
    };
    let wrapped = Document::new().with("v", v);
    match wrapped.to_bytes() {
        Ok(bytes) => RawDoc::from_bytes(&bytes)
            .ok()
            .and_then(|d| d.get("v"))
            .map_or_else(String::new, teseladb_bson::shell::shell_value),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_copied_cursor_counts_as_open_too() {
        let first = OpenGuard::new();
        let second = first.clone();
        // Other tests open streams at the same time: the count holds these two at least.
        assert!(stream_metrics().0 >= 2);
        assert_eq!(first, second, "the guard says nothing of the cursor's contents");
    }

    #[test]
    fn options_that_do_not_read_keep_no_images() {
        assert!(!images_enabled(&[1, 2, 3]));
    }

    #[test]
    fn the_stages_after_the_stream_read_no_collection() {
        use teseladb_exec::pipeline::Env;
        let env = EventEnv { seed: std::cell::Cell::new(1) };
        let e = env.collection("o").expect_err("no collection");
        assert_eq!(e.code.code, 20);
        assert_eq!(e.message, "o cannot be read in a $changeStream pipeline");
    }
}
