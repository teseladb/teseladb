//! The planner at work on a node (010 FR-001, T019): the indexes of a collection as the planner
//! sees them, the plans of a read, their trial on the node's own documents and the run of the
//! plan that wins, as the reference server's classic engine does (measured on the reference router
//! 9.0.4, 01-11-2026). An index scan reads the entries within the plan's intervals in key order
//! (backwards when the plan reads the index the other way), takes each document once and keeps
//! those the rest of the filter matches.

use teseladb_bson::{Document, RawDoc, RawValue, Value};
use teseladb_index::planner_api::{CatalogIndex, IndexCatalog, IndexState};
use teseladb_index::spec::catalog_index;
use teseladb_keys::{
    DOCUMENT_BUCKETS, DOCUMENTS, Direction, FieldBounds, Hlc, Interval, KeyBuilder, KeyRange,
    next_prefix, partition::after_number,
};
use teseladb_meta::catalog::CollectionEntry;
use teseladb_meta::collection_types::CollectionKind;
use teseladb_meta::indexes::{IndexEntry, IndexState as EntryState};
use teseladb_plan::checker::{FieldWalk, Walker};
use teseladb_plan::cost::{TRIAL_RESULTS, TRIAL_WORKS, Trial, ranked, score, trial_works};
use teseladb_plan::logical::Bound;
use teseladb_plan::rules::{
    Access, IndexMeta, IndexScan, Request, branch_scans, candidates, joined_or,
};
use teseladb_plan::stats::{Choice, RangeStats, cheaper_intersection, choose as choose_by_cost};
use teseladb_range::read::ReadConcern;

use super::index_maintenance::MULTIKEY_MARKS;
use super::mutation::from_mql;
use super::plan_fetch::{Fetched, Fetcher};
use super::{Backend, Span, query};
use crate::error::{CommandError, INTERNAL_ERROR, QUERY_PLAN_KILLED};

mod scan;

pub(crate) use scan::index_values;
use scan::{MOST_PULLED, RangeCursor, Scanned};

/// The entries an index scan reads at a time.
const KEY_CHUNK: usize = 256;

/// The field of the profiler that holds how long planning took (`planningTimeMicros`).
pub(crate) const PLANNING_TIME: &str = "planningTimeMicros";

/// The field of a noted plan that lists the indexes its winner scans, for `$indexStats`
/// ([`crate::ops::OpReport::used`]) of a write, which knows no namespace but the command's:
/// `{names}`. A control character starts it, so that no field of the reference server's can be it.
pub(crate) const USED_INDEXES: &str = "\u{1}used";

/// The field of a noted plan that says several plans competed (`fromMultiPlanner` of
/// `$queryStats`); a control character starts it, as [`USED_INDEXES`].
pub(crate) const MULTI_PLANNED: &str = "\u{1}multi";
/// The field of a noted plan that says its plan came from the plan cache (`fromPlanCache` of
/// `$queryStats`), as [`USED_INDEXES`].
pub(crate) const FROM_CACHE: &str = "\u{1}cached";
/// The field of a noted plan that holds why its cached plan was dropped (`replanReason`), as
/// [`USED_INDEXES`]; `null` when it was not.
pub(crate) const REPLANNED: &str = "\u{1}replanned";
/// How many times the works of its entry's trial a cached plan may work before it gives a batch
/// or ends; past that, the plans compete again (`internalQueryCacheEvictionRatio`).
const EVICTION_RATIO: u64 = 10;
/// The field of a noted plan that says its index reads in the order of the read's sort.
pub(crate) const SORT_SERVED: &str = "\u{1}sorted";

/// What a read or write of one `_id` notes: the index of `_id`, used without planning (with
/// `planned`, the time it spent planning, none, as a write's plan).
pub(crate) fn used_id_index(planned: bool) -> Document {
    let names = vec![Value::from(ID_INDEX)];
    let used = Document::new().with(USED_INDEXES, Document::new().with("names", names));
    match planned {
        true => used.with(PLANNING_TIME, 0i64),
        false => used,
    }
}

/// The names of the indexes `access` scans.
pub(crate) fn scanned(indexes: &[PlanIndex], access: &Access) -> Vec<String> {
    let scans: Vec<&IndexScan> = match access {
        Access::Collscan => Vec::new(),
        Access::Index(s) => vec![s],
        Access::Or(list) => list.iter().collect(),
        Access::AndHash { scans, .. } => scans.iter().collect(),
    };
    let mut names: Vec<String> = Vec::new();
    for s in scans {
        let name = indexes[s.index].entry.name.clone();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// The name of the index of `_id`.
const ID_INDEX: &str = "_id_";

/// An index of a collection as the planner and `explain` see it.
#[derive(Clone, Debug)]
pub(crate) struct PlanIndex {
    /// The catalog's entry.
    pub entry: IndexEntry,
    /// Its key pattern as written.
    pub pattern: Document,
    /// The paths through arrays of each field (`multiKeyPaths`).
    pub multikey_paths: Vec<(String, Vec<String>)>,
    /// What the planner knows of it.
    pub meta: IndexMeta,
    /// Its definition for key intervals.
    catalog: CatalogIndex,
    /// The directions of its fields.
    dirs: Vec<Direction>,
    /// The index of `_id`, whose entries are the collection's documents.
    id_index: bool,
    /// The collection keeps its documents in `_id` order without hash bucket (a clustered
    /// collection, 015 FR-009, or one created in that order, D-153): the entries of its index of
    /// `_id` are read as an interval.
    ordered: bool,
    /// The collection is clustered: `explain` shows the scans of its `_id` as a clustered scan.
    clustered: bool,
}

impl PlanIndex {
    /// Unique.
    pub fn unique(&self) -> bool {
        self.catalog.unique
    }

    /// The index of `_id` of a clustered collection, whose entries are its documents (015
    /// FR-009): `explain` shows its scans as the reference server's `CLUSTERED_IXSCAN`. A
    /// collection created in `_id` order (D-153) shows the index `_id_` of any collection.
    pub fn clustered(&self) -> bool {
        self.clustered
    }

    /// Sparse.
    pub fn sparse(&self) -> bool {
        self.catalog.sparse
    }

    /// Partial.
    pub fn partial(&self) -> bool {
        self.catalog.partial
    }

    /// The index as the plan cache key sees it (H-028): a hidden one counts too (measured on
    /// the reference router 9.0.4).
    pub(crate) fn key_index(&self) -> super::plan_hash::KeyIndex {
        let collation = RawDoc::from_bytes(&self.entry.spec).ok().and_then(|spec| {
            let c = match Document::from(spec).get("collation") {
                Some(Value::Document(c)) => c.clone(),
                _ => return None,
            };
            super::views::spec_of(Some(&c)).ok().flatten()
        });
        super::plan_hash::KeyIndex {
            fields: self.pattern.iter().map(|(k, _)| k.to_owned()).collect(),
            sparse: self.catalog.sparse,
            collation,
            hidden: self.catalog.hidden,
        }
    }
}

/// The indexes of a read as the plan cache key sees them (H-028).
pub(crate) fn key_indexes(indexes: &[PlanIndex]) -> Vec<super::plan_hash::KeyIndex> {
    indexes.iter().map(PlanIndex::key_index).collect()
}

std::thread_local! {
    /// The indexes query settings allow on one collection while a command runs (010 FR-023):
    /// the collection's identifier and the allowed names or key patterns.
    static ALLOWED: std::cell::RefCell<Option<(u32, Vec<Value>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The indexes query settings allow for the command running on this thread, taken, for
/// [`super::context`].
pub(crate) fn take_allowed() -> Option<(u32, Vec<Value>)> {
    ALLOWED.with(|a| a.borrow_mut().take())
}

/// Puts back what [`take_allowed`] took.
pub(crate) fn put_allowed(v: Option<(u32, Vec<Value>)>) {
    ALLOWED.with(|a| *a.borrow_mut() = v);
}

/// Runs `f` with only the indexes `allowed` (names or key patterns) plannable on collection
/// `coll`.
pub(crate) fn with_allowed_indexes<R>(coll: u32, allowed: Vec<Value>, f: impl FnOnce() -> R) -> R {
    ALLOWED.with(|a| *a.borrow_mut() = Some((coll, allowed)));
    let out = f();
    ALLOWED.with(|a| *a.borrow_mut() = None);
    out
}

/// Whether query settings let the planner use index `name` with key `pattern` of `coll`.
fn allowed_by_settings(coll: u32, name: &str, pattern: &Document) -> bool {
    ALLOWED.with(|a| match &*a.borrow() {
        Some((c, allowed)) if *c == coll => allowed.iter().any(|v| match v {
            Value::String(n) => n == name,
            Value::Document(k) => k == pattern,
            _ => false,
        }),
        _ => true,
    })
}

/// The ready indexes of `coll` the planner may consider, in the catalog's order: the index of
/// `_id` first, as the reference server lists it; none for a collection that is not a plain one
/// (its documents' keys are not those of their `_id`).
pub(crate) fn plan_indexes<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
) -> Result<Vec<PlanIndex>, CommandError> {
    if !plannable_kind(coll)? {
        return Ok(Vec::new());
    }
    stored_indexes(backend, coll)
}

/// Whether the planner considers the indexes of `coll`: a plain or clustered collection, which
/// always has its index of `_id` ([`plan_indexes`] gives none otherwise).
pub(crate) fn plannable_kind(coll: &CollectionEntry) -> Result<bool, CommandError> {
    Ok(matches!(
        super::kinds::kind_of(coll)?,
        CollectionKind::Normal | CollectionKind::Clustered { .. }
    ))
}

/// The parts of an index that its catalog entries alone decide, with those entries: the
/// collection's and the index's (the reference server keeps an `IndexCatalog` per collection, built
/// when an index is created or dropped, instead of parsing the definitions on every query).
#[derive(Clone)]
struct BuiltIndex {
    coll: CollectionEntry,
    /// The catalog's entry; `None` for the index of `_id`, which the collection's entry decides.
    entry: Option<IndexEntry>,
    index: PlanIndex,
    /// Plannable as far as its definition goes; the query settings decide the rest.
    plannable: bool,
    /// The index of `_id`, unique without saying so and without paths through arrays.
    of_id: bool,
}

/// A built index as a query takes it: the index, whether its definition lets it be planned, and
/// whether it is the index of `_id`.
type Kept = (PlanIndex, bool, bool);

/// The most indexes a thread keeps built.
const MAX_BUILT: usize = 4_096;

thread_local! {
    /// The indexes this thread built, by collection and index: a query builds one again only
    /// when its collection's or its own catalog entry changed.
    static BUILT: std::cell::RefCell<std::collections::HashMap<(u32, Option<u32>), BuiltIndex>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The indexes of `coll` as they are stored, whatever its kind: those of a time series index
/// its buckets (015 FR-008).
pub(crate) fn stored_indexes<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
) -> Result<Vec<PlanIndex>, CommandError> {
    let mut built: Vec<Kept> = built_index(coll, None)?.into_iter().collect();
    for entry in backend.indexes(coll.id)? {
        if entry.state != EntryState::Ready {
            continue;
        }
        built.extend(built_index(coll, Some(entry))?);
    }
    // Asked before any mark is read: the marks read under a signal are the collection's while
    // the signal is the same (010 FR-037).
    let signal = backend.marks_signal(coll.tenant, coll.id);
    // An index of a collection with released windows stays plannable: the backend completes
    // its entries with those the files' documents give (025 T157, `archive_reads::index_scan`).
    let mut out = Vec::with_capacity(built.len());
    for (mut index, plannable, of_id) in built {
        index.meta.plannable =
            plannable && allowed_by_settings(coll.id, &index.entry.name, &index.pattern);
        if !of_id {
            let found = marks_of(backend, coll, (&index.entry, &index.pattern), signal.as_ref())?;
            index.meta.multikey = found.iter().any(|(_, p)| !p.is_empty());
            index.multikey_paths = found;
        }
        out.push(index);
    }
    Ok(out)
}

/// The paths through arrays of each field of an index, as [`multikey_paths`] gives them.
type MarkedPaths = Vec<(String, Vec<String>)>;

/// The marks of an index as a thread last read them (010 FR-037).
struct KeptMarks {
    /// The index they are of.
    of: IndexEntry,
    /// The signal of the collection's marks they were read under.
    under: super::MarksSignal,
    paths: MarkedPaths,
}

thread_local! {
    /// The marks this thread keeps, by tenant, collection and index.
    static MARKS: std::cell::RefCell<std::collections::HashMap<(u32, u32, u32), KeptMarks>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The multikey marks of index `entry` of `coll`: those this thread read under `signal` when
/// the collection's signal is still that one, or read now and kept beside it. Without a signal
/// they are read each time (010 FR-037).
fn marks_of<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    (entry, pattern): (&IndexEntry, &Document),
    signal: Option<&super::MarksSignal>,
) -> Result<MarkedPaths, CommandError> {
    let key = (coll.tenant, coll.id, entry.id);
    let kept = signal.and_then(|signal| {
        MARKS.with(|m| {
            m.borrow()
                .get(&key)
                .filter(|k| k.of == *entry && k.under == *signal)
                .map(|k| k.paths.clone())
        })
    });
    if let Some(paths) = kept {
        return Ok(paths);
    }
    let found = multikey_paths(backend, (coll.tenant, coll.id), entry, pattern)?;
    MARKS.with(|m| {
        let mut m = m.borrow_mut();
        // As the indexes a thread keeps built: emptied rather than let grow with the dropped.
        if m.len() >= MAX_BUILT {
            m.clear();
        }
        match signal {
            Some(under) => {
                let kept =
                    KeptMarks { of: entry.clone(), under: under.clone(), paths: found.clone() };
                m.insert(key, kept);
            }
            None => {
                m.remove(&key);
            }
        }
    });
    Ok(found)
}

/// The index of `entry` of `coll` (`None`: its index of `_id`) as its catalog entries decide
/// it, from this thread's memory when they did not change; `None` for one the planner does not
/// read (its definition is not one of a catalog index).
fn built_index(
    coll: &CollectionEntry,
    entry: Option<IndexEntry>,
) -> Result<Option<Kept>, CommandError> {
    let key = (coll.id, entry.as_ref().map(|e| e.id));
    // Only what a query takes is copied out: the entries it is checked against stay.
    let kept = BUILT.with(|b| {
        b.borrow()
            .get(&key)
            .filter(|k| k.coll == *coll && k.entry == entry)
            .map(|k| (k.index.clone(), k.plannable, k.of_id))
    });
    if let Some(k) = kept {
        return Ok(Some(k));
    }
    let Some(b) = build_index(coll, entry)? else { return Ok(None) };
    BUILT.with(|m| {
        let mut m = m.borrow_mut();
        // Dropped collections never come back (their ids are not reused): the memory is emptied
        // rather than let grow with them.
        if m.len() >= MAX_BUILT {
            m.clear();
        }
        m.insert(key, b.clone());
    });
    Ok(Some((b.index, b.plannable, b.of_id)))
}

/// [`built_index`] built from the catalog entries.
fn build_index(
    coll: &CollectionEntry,
    entry: Option<IndexEntry>,
) -> Result<Option<BuiltIndex>, CommandError> {
    // A collection with a shard key keeps `_id` in an index of its own (018 FR-001).
    let sharded = super::sharding::is_sharded(coll);
    let in_order = in_id_order(coll)?;
    let is_clustered = matches!(super::kinds::kind_of(coll)?, CollectionKind::Clustered { .. });
    let kept_entry = entry.clone();
    let entry = match entry {
        Some(e) => e,
        None => IndexEntry {
            id: if sharded { teseladb_range::capped::ID_INDEX } else { DOCUMENTS },
            collection: coll.id,
            name: ID_INDEX.to_owned(),
            spec: super::catalog::id_index(coll)?.to_bytes()?,
            buckets: 0,
            state: EntryState::Ready,
        },
    };
    let id_index = entry.id == DOCUMENTS;
    let spec = RawDoc::from_bytes(&entry.spec)?;
    let ready = IndexState::Ready(Hlc { physical: 0, logical: 0 });
    let catalog = catalog_index(spec, entry.id, entry.buckets, ready)
        .map_err(|e| CommandError::new(INTERNAL_ERROR, e.reason))?;
    let Some(mut catalog) = catalog else { return Ok(None) };
    // The index of `_id` is unique without saying so in its definition.
    let of_id = id_index || (sharded && entry.id == teseladb_range::capped::ID_INDEX);
    catalog.unique |= of_id;
    let pattern = Document::from(RawDoc::from_bytes(&catalog.key_pattern)?);
    // An ordered field, or a hashed one, which an equality scans by its hash (010 T048).
    let ordered = pattern.iter().all(|(_, v)| {
        matches!(v, Value::Int32(_) | Value::Int64(_) | Value::Double(_) | Value::Decimal128(_))
            || is_hashed(v)
    });
    let plannable = ordered
        && entry.buckets == 0
        && !catalog.hidden
        && !catalog.partial
        && !catalog.sparse
        && spec.get("collation").is_none()
        && pattern.iter().all(|(k, _)| !k.contains('$'));
    // The index of `_id` has no paths through arrays; another's are read on every query.
    let multikey_paths: Vec<(String, Vec<String>)> =
        pattern.iter().map(|(k, _)| (k.to_owned(), Vec::new())).collect();
    let key = pattern
        .iter()
        .map(|(k, v)| {
            let dir = match v {
                _ if is_hashed(v) => teseladb_plan::rules::HASHED,
                _ if query_number(v) < 0.0 => -1,
                _ => 1,
            };
            (k.to_owned(), dir)
        })
        .collect();
    let meta = IndexMeta { name: entry.name.clone(), key, multikey: false, plannable };
    let dirs = catalog.def.key_spec().fields.iter().map(|f| f.direction).collect();
    let (ordered, clustered) = (in_order && id_index, is_clustered && id_index);
    let index = PlanIndex {
        entry,
        pattern,
        multikey_paths,
        meta,
        catalog,
        dirs,
        id_index,
        ordered,
        clustered,
    };
    Ok(Some(BuiltIndex { coll: coll.clone(), entry: kept_entry, index, plannable, of_id }))
}

/// Whether an index of key `pattern` keeps the paths through arrays of its fields: btree and
/// `2dsphere` indexes do, the others (hashed, text, 2d, wildcard) do not (the reference server
/// r9.0.4 `collection_impl.cpp`, `indexTypeSupportsPathLevelMultikeyTracking`).
pub(crate) fn tracks_multikey_paths(pattern: &Document) -> bool {
    pattern
        .iter()
        .all(|(k, v)| !k.ends_with("$**") && !matches!(v, Value::String(s) if s != GEO_2DSPHERE))
}

/// Whether the `IXSCAN` of an index of key `pattern` shows `multiKeyPaths`: those that keep the
/// paths, and wildcard indexes, whose stage names the path it expanded.
pub(crate) fn shows_multikey_paths(pattern: &Document) -> bool {
    !pattern.iter().any(|(_, v)| matches!(v, Value::String(s) if s != GEO_2DSPHERE))
}

/// The index type that keeps the paths through arrays besides btree.
const GEO_2DSPHERE: &str = "2dsphere";

/// Whether an index field is hashed.
fn is_hashed(v: &Value) -> bool {
    matches!(v, Value::String(s) if s == "hashed")
}

fn query_number(v: &Value) -> f64 {
    match v {
        Value::Int32(n) => f64::from(*n),
        Value::Int64(n) => *n as f64,
        Value::Double(x) => *x,
        _ => 1.0,
    }
}

/// The paths through arrays of each field of index `entry`, from the marks its writes left.
pub(crate) fn multikey_paths<B: Backend + ?Sized>(
    backend: &mut B,
    (tenant, collection): (u32, u32),
    entry: &IndexEntry,
    pattern: &Document,
) -> Result<Vec<(String, Vec<String>)>, CommandError> {
    let mut out: Vec<(String, Vec<String>)> =
        pattern.iter().map(|(k, _)| (k.to_owned(), Vec::new())).collect();
    let start = KeyBuilder::index_prefix(tenant, collection, MULTIKEY_MARKS + entry.id);
    let end = KeyBuilder::index_prefix(tenant, collection, MULTIKEY_MARKS + entry.id + 1);
    let head = start.as_bytes().len();
    let rows = backend.scan(start.as_bytes(), end.as_bytes(), usize::MAX, ReadConcern::Local)?;
    // A mark is the field, a zero byte and the path, for a field of the index: the writes of the
    // index leave no other.
    for (key, _) in rows {
        let mut parts = key.get(head..).unwrap_or_default().splitn(2, |b| *b == 0);
        let field = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
        let path = String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
        out.iter_mut().filter(|(f, _)| *f == field).for_each(|(_, paths)| paths.push(path.clone()));
    }
    Ok(out)
}

/// What a read asks of the planner.
pub(crate) struct ReadPlan<'a> {
    /// The filter as given (what matches).
    pub filter: &'a Document,
    /// The filter as the reference server writes it back after parsing it.
    pub parsed: &'a Document,
    /// The sort.
    pub sort: Vec<(String, i32)>,
    /// The documents the read takes at most after its skip (`None`: all).
    pub limit: Option<u64>,
    /// The index `hint` names, by position.
    pub hint: Option<usize>,
    /// The command's variables.
    pub vars: Option<&'a Document>,
    /// The read concern.
    pub concern: ReadConcern,
    /// Whether plans may intersect index scans (`internalQueryPlannerEnableHashIntersection`).
    pub intersect: bool,
    /// Whether the read wants the index key each document was found by (`{$meta: "indexKey"}`).
    pub index_keys: bool,
    /// Whether it gives out the index key alone (`returnKey`): a plan whose filter its bounds
    /// answer and whose index has the sort's fields reads no document, and the reference server's
    /// score gives it the bonus of a plan without `FETCH` (measured on the reference router 9.0.4
    /// on 05-11-2026).
    pub key_only: bool,
    /// The documents a `find` takes for its first batch, its skip included, when the cursor may
    /// read the rest later (010 FR-035): a plan over one index in its intervals, with no sort
    /// in memory and an index that gives each document once, stops there and says where it goes
    /// on ([`Ran::resume`]). `None`: the plan runs to its end.
    pub batch: Option<u64>,
}

/// A plan and what running it counted.
#[derive(Clone, Debug)]
pub(crate) struct Ran {
    /// How it reads.
    pub access: Access,
    /// Its trial (or its run, for the winner).
    pub trial: Trial,
    /// Index entries read.
    pub keys: u64,
    /// The entries among them outside the plan's intervals, read on the way to the next interval
    /// or to the end of a scan of several intervals.
    pub past: u64,
    /// Documents read.
    pub docs: u64,
    /// Documents found, in order.
    pub found: Vec<(Vec<u8>, Vec<u8>)>,
    /// The index key each of them was found by, when the read wants them
    /// ([`ReadPlan::index_keys`]): none for a collection scan or an intersection.
    pub index_keys: Vec<Option<Document>>,
    /// The unit of work at which the plan gave each document.
    given_at: Vec<u64>,
    /// What its trial counted, when plans competed.
    pub tried: Option<Tried>,
    /// The unit of work at which the plan read each document.
    docs_at: Vec<u64>,
    /// The entries each scan of an intersection read, in its order.
    pub child_keys: Vec<u64>,
    /// The entries each of those scans read outside its intervals.
    pub child_past: Vec<u64>,
    /// The entries each of those scans dropped as repeats of a document it gave (a multikey
    /// index, `dupsDropped`).
    pub child_dups: Vec<u64>,
    /// What each scan of a `$or` gave the `OR`: its entries, or the documents its own filter
    /// kept.
    pub child_given: Vec<u64>,
    /// Seeks of its scans: one each, and one more for each key outside the intervals of a scan
    /// that checks its keys.
    pub seeks: u64,
    /// The key of the entry after which its scan goes on, when it stopped at its read's batch
    /// ([`ReadPlan::batch`]).
    pub resume: Option<Vec<u8>>,
    /// The documents its last scan gave, so far: one its cursor's next batch reads again under
    /// another entry is not given twice.
    pub given: Given,
}

/// The primary keys of the documents a scan over an index gave ([`Ran::given`]).
pub(crate) type Given = std::collections::BTreeSet<Vec<u8>>;

/// What a plan counted at the end of the trial, and its score.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tried {
    /// Index entries read.
    pub keys: u64,
    /// Documents read.
    pub docs: u64,
    /// Documents given.
    pub returned: u64,
    /// The reference server's score.
    pub score: f64,
    /// Units of work of the trial.
    pub works: u64,
}

impl Ran {
    /// The plan as trial `t` left it (`allPlansExecution`).
    pub fn at_trial(&self, t: Tried) -> Ran {
        let mut r = self.clone();
        r.keys = t.keys;
        r.docs = t.docs;
        // The scans of an intersection read one after the other.
        let mut left = t.keys;
        for k in &mut r.child_keys {
            let took = (*k).min(left);
            *k = took;
            left -= took;
        }
        let kept = usize::try_from(t.returned).unwrap_or(usize::MAX);
        r.found = self.found.iter().take(kept).cloned().collect();
        r.index_keys.truncate(kept);
        r
    }

    /// The plan as its trial left it, or as it ran when it had no trial.
    pub fn tried_view(&self) -> Ran {
        self.tried.map_or_else(|| self.clone(), |t| self.at_trial(t))
    }
}

/// The plans of `read` on `coll` with `indexes`, the winner first, each with its trial; `None`
/// when no index serves and the collection scan is the one plan (the caller scans).
pub(crate) fn choose<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
) -> Result<Option<Chosen>, CommandError> {
    let started = backend.now_micros();
    let metas: Vec<IndexMeta> = indexes.iter().map(|i| i.meta.clone()).collect();
    let request = Request {
        parsed: Some(read.parsed),
        sort: &read.sort,
        hint: read.hint,
        intersect: read.intersect,
    };
    let mut plans = candidates(&request, &metas);
    if let [Access::Or(_)] = plans.as_slice()
        && let Some(branches) = branch_scans(&request, &metas)
    {
        // The clauses' scans join in the order of their indexes (measured).
        let scans = subplanned(backend, coll, indexes, read, branches)?;
        plans = vec![Access::Or(joined_or(scans, &metas, &read.sort))];
    }
    if read.hint.is_none() {
        let key = query::documents_of(coll).0;
        let stats = teseladb_keys::space::collection_of(&key)
            .and_then(teseladb_plan::stats::collection_stats);
        let stats = stats.as_ref().map(|(_, s)| &**s);
        // Without hash intersection, an intersection of the sets of local identifiers of two
        // indexes is planned when the statistics find it far cheaper than any other plan (009
        // FR-023).
        let numbered = match (read.intersect, stats) {
            (false, Some(st)) => {
                let pairs = teseladb_plan::rules::intersections_of(&request, &metas);
                cheaper_intersection(&plans, pairs, st, &metas, !read.sort.is_empty())
            }
            _ => None,
        };
        plans = match numbered {
            Some(pair) => vec![pair],
            None => by_estimate(plans, stats, &metas, &read.sort),
        };
    }
    if plans.len() < 2 {
        let Some(access) = plans.pop().filter(|a| *a != Access::Collscan) else {
            return Ok(None);
        };
        let planning_micros = backend.now_micros().saturating_sub(started);
        let winner = run(backend, coll, indexes, read, access, None)?;
        return Ok(Some(Chosen { winner, others: Vec::new(), planning_micros }));
    }
    let mut trials = trial(backend, coll, indexes, read, &plans)?;
    // The trial ends at the round where a plan gave a batch of documents or reached its end.
    let stop = trials.iter().map(|t| t.trial.works).min().unwrap_or(0);
    for t in &mut trials {
        t.trial = at_round(t, stop);
        t.tried = Some(Tried {
            keys: t.keys.min(stop),
            docs: u64::try_from(t.docs_at.iter().filter(|w| **w <= stop).count())
                .unwrap_or(u64::MAX),
            returned: t.trial.advanced,
            score: score(&t.trial),
            works: t.trial.works,
        });
    }
    // Two plans or more: the first of the order wins, and runs again without a budget.
    let order = ranked(&trials.iter().map(|t| t.trial).collect::<Vec<_>>());
    let best = &trials[order[0]];
    let planning_micros = backend.now_micros().saturating_sub(started);
    let mut winner = run(backend, coll, indexes, read, best.access.clone(), None)?;
    winner.tried = best.tried;
    let others = order[1..].iter().map(|i| trials[*i].clone()).collect();
    Ok(Some(Chosen { winner, others, planning_micros }))
}

/// Whether `read`, of an aggregation that can split over the ranges (010 FR-034), costs less as
/// a scan of the collection its ranges run than by any plan of its indexes, by the collection's
/// statistics (FR-029). `false` without statistics, with a hint or with no index: the read is
/// planned as any other. It looks at this read's own values, so it comes before the cached plan
/// of its shape: `{g: 3}` may match a quarter of the collection and `{g: 5}` nothing.
pub(crate) fn pushed_scan_wins<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    read: &ReadPlan<'_>,
) -> Result<bool, CommandError> {
    if read.hint.is_some() {
        return Ok(false);
    }
    let indexes = plan_indexes(backend, coll)?;
    let metas: Vec<IndexMeta> = indexes.iter().map(|i| i.meta.clone()).collect();
    let request = Request {
        parsed: Some(read.parsed),
        sort: &read.sort,
        hint: None,
        intersect: read.intersect,
    };
    let plans = candidates(&request, &metas);
    let key = query::documents_of(coll).0;
    let stats =
        teseladb_keys::space::collection_of(&key).and_then(teseladb_plan::stats::collection_stats);
    Ok(stats.is_some_and(|(_, st)| st.pushed_scan_wins(&plans, &metas)))
}

/// The most entries of an index scan whose spans of document keys are folded on the cores
/// ([`RunsPlan::keys`]): a scan with more is left to its plan, which reads them by pulls.
const MOST_RUN_KEYS: usize = 1 << 20;

/// The entries one pull of that read asks for: the scan is read to its end, so each pull takes
/// in one trip to the ranges what four full pulls of a cursor would.
const RUN_PULL: usize = 4 * MOST_PULLED;

/// The most entries of its interval of an index that a core reads to fold the span of their
/// documents ([`RunsPlan::span`]): with more it declines, and the entries are read here by
/// pulls, as before.
const MOST_CORE_ENTRIES: usize = 8192;

/// An interval of an index's keys, its first key and the first key past it, with what a core
/// needs to find the documents of the entries it reads there ([`RunsPlan::span`]).
pub(crate) type IndexSpan = ((Vec<u8>, Vec<u8>), super::EntryKeys);

/// The index scan of an aggregation that folds the spans of its entries' document keys on the
/// cores (010 FR-034), planned and not read yet ([`runs_plan`]).
pub(crate) struct RunsPlan {
    coll: CollectionEntry,
    indexes: Vec<PlanIndex>,
    scan: IndexScan,
    /// Whether the collection's documents are stored under their primary keys alone.
    unbucketed: bool,
}

/// The plan of `read` when its documents may be folded on the cores by the spans of their keys
/// (010 FR-034): only when the plan is the read's one candidate and a scan of one index other
/// than the one of `_id` (whose entries are the documents), with no hint, sort, limit or batch
/// and no stage that reads the index key, on a collection whose document keys follow their
/// primary keys. `None` otherwise, and when `skips` says the index is left to its plan for now,
/// which is asked once, before any entry is read.
pub(crate) fn runs_plan<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    read: &ReadPlan<'_>,
    skips: &dyn Fn(u32) -> bool,
) -> Result<Option<RunsPlan>, CommandError> {
    let shaped = read.hint.is_some()
        || read.index_keys
        || read.key_only
        || !read.sort.is_empty()
        || read.limit.is_some()
        || read.batch.is_some();
    if shaped {
        return Ok(None);
    }
    let indexes = plan_indexes(backend, coll)?;
    let metas: Vec<IndexMeta> = indexes.iter().map(|i| i.meta.clone()).collect();
    let request = Request {
        parsed: Some(read.parsed),
        sort: &read.sort,
        hint: None,
        intersect: read.intersect,
    };
    let plans = candidates(&request, &metas);
    let [Access::Index(scan)] = plans.as_slice() else { return Ok(None) };
    let scan = scan.clone();
    let index = &indexes[scan.index];
    // Under a hash bucket the documents of neighbouring entries lie apart: only the keys of a
    // collection spread over partitions, or kept in `_id` order, follow their primary keys.
    let unbucketed = unbucketed(coll)?;
    let follows_keys = unbucketed || coll.partitions().ok().is_some_and(|p| p.count() > 1);
    if index.id_index || !follows_keys || skips(index.entry.id) {
        return Ok(None);
    }
    Ok(Some(RunsPlan { coll: coll.clone(), indexes, scan, unbucketed }))
}

impl RunsPlan {
    fn index(&self) -> &PlanIndex {
        &self.indexes[self.scan.index]
    }

    /// The catalog number of its index.
    pub(crate) fn index_id(&self) -> u32 {
        self.index().entry.id
    }

    /// The interval of its index's keys that holds every entry of the scan, and what a core
    /// needs to find the documents of the entries it reads there, for a read that asks the
    /// cores for both in one trip ([`Backend::scatter_groups_index`]). The entries only choose
    /// the span each core folds, whose documents the program's `$match`es decide one by one,
    /// so an interval that holds more than the scan's entries gives the same answer. `None`
    /// when the collection is in one place, the index is unique (its entries keep the primary
    /// key in their value), the scan checks its keys or has several intervals.
    pub(crate) fn span(&self) -> Result<Option<IndexSpan>, CommandError> {
        let index = self.index();
        let spread = self.coll.partitions().ok().is_some_and(|p| p.count() > 1);
        if !spread || index.catalog.unique || self.scan.backward || checks_keys(&self.scan) {
            return Ok(None);
        }
        let at = (self.coll.tenant, self.coll.id);
        let ranges = key_ranges(at, index, &self.scan.bounds)?;
        let [range] = ranges.as_slice() else { return Ok(None) };
        let prefix = KeyBuilder::index_prefix(at.0, at.1, index.entry.id);
        let Some(end) = range.end.clone().or_else(|| next_prefix(prefix.as_bytes())) else {
            return Ok(None);
        };
        let keys = super::EntryKeys {
            head: prefix.as_bytes().len(),
            dirs: index.dirs.clone(),
            most: MOST_CORE_ENTRIES,
            a_key: super::index_runs::EXAMINED_A_KEY,
            over: super::index_runs::EXAMINED_OVER,
        };
        Ok(Some(((range.start.clone(), end), keys)))
    }

    /// The document keys of the scan's entries, read without any document. `None` when the scan
    /// has fewer than [`super::index_runs::FEWEST_KEYS`] entries or more than [`MOST_RUN_KEYS`].
    pub(crate) fn keys<B: Backend + ?Sized>(
        &self,
        backend: &mut B,
        concern: ReadConcern,
    ) -> Result<Option<Vec<Vec<u8>>>, CommandError> {
        let index = self.index();
        let at = (self.coll.tenant, self.coll.id);
        let mut scanned = entries(backend, at, index, &self.scan, (concern, false), None)?;
        while !scanned.read_all() {
            scanned.pull(backend, RUN_PULL)?;
            if scanned.ready_len() > MOST_RUN_KEYS {
                return Ok(None);
            }
        }
        let mut keys = Vec::with_capacity(scanned.ready_len());
        while let Some(entry) = scanned.take() {
            // An entry outside the scan's intervals names no document of it.
            let Some(Entry { pk, doc, .. }) = entry else { continue };
            keys.push(match doc {
                Some((key, _)) => key,
                None => super::plan_fetch::document_key(&self.coll, self.unbucketed, &pk),
            });
        }
        Ok((keys.len() >= super::index_runs::FEWEST_KEYS).then_some(keys))
    }
}

/// The plans that go on after their estimates (010 FR-029): the one the statistics of the
/// collection (`stats`) find cheapest by more than twice, alone, or those within twice the best
/// estimate, which run a trial. Without statistics, or when a plan reads a field that has none,
/// every plan runs the trial, as the reference server's planner does.
fn by_estimate(
    plans: Vec<Access>,
    stats: Option<&RangeStats>,
    metas: &[IndexMeta],
    sort: &[(String, i32)],
) -> Vec<Access> {
    let Some(stats) = stats.filter(|_| plans.len() > 1) else { return plans };
    let keep = match choose_by_cost(&plans, stats, metas, !sort.is_empty()) {
        Choice::Pick(i) => vec![i],
        Choice::Trial(ids) if ids.is_empty() => return plans,
        Choice::Trial(ids) => ids,
    };
    let mut slots: Vec<Option<Access>> = plans.into_iter().map(Some).collect();
    keep.into_iter().filter_map(|i| slots.get_mut(i).and_then(Option::take)).collect()
}

/// The works the first round of a trial gives each plan; each round doubles them.
const FIRST_ROUND_WORKS: u64 = 128;

/// The documents that end the trial of `read`'s plans: the reference server's [`TRIAL_RESULTS`], or
/// the read's limit when it is smaller (`getTrialPeriodNumToReturn`, measured on a reference
/// replica set member 9.0.4: a `findOne` ends its trial, and keeps its cached plan, at its first
/// document).
fn trial_results(read: &ReadPlan<'_>) -> u64 {
    read.limit.filter(|l| *l > 0).map_or(TRIAL_RESULTS, |l| l.min(TRIAL_RESULTS))
}

/// Whether a plan's trial ended before its budget: it gave the trial's documents (`results`) or
/// reached its end.
fn ended(t: &Ran, results: u64) -> bool {
    t.trial.eof || t.trial.advanced >= results
}

/// The trials of `plans` up to the round where one of them ends. The reference server alternates
/// the plans and stops at that round; here every plan runs again with twice the works until one
/// ends, so none reads more than twice that round whatever the order of the plans (a plan of a
/// broad index tried before one that ends at once read the whole budget, 157.000 entries, on the
/// internal cluster of TeselaDB Cloud). The budget is the reference server's, [`trial_works`] of
/// the collection's documents, which passes its least, [`TRIAL_WORKS`], only past 33.333 documents:
/// they are counted, which reads them all, only when no plan ended within that least.
fn trial<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
    plans: &[Access],
) -> Result<Vec<Ran>, CommandError> {
    let mut budget = TRIAL_WORKS;
    let mut counted = false;
    let mut works = FIRST_ROUND_WORKS;
    loop {
        let mut trials = Vec::with_capacity(plans.len());
        for access in plans {
            trials.push(run(backend, coll, indexes, read, access.clone(), Some(works))?);
        }
        if trials.iter().any(|t| ended(t, trial_results(read))) {
            return Ok(trials);
        }
        if works >= budget && !counted {
            budget = trial_works(count_documents(backend, coll, read.concern)?);
            counted = true;
        }
        if works >= budget {
            return Ok(trials);
        }
        works = works.saturating_mul(2).min(budget);
    }
}

/// The plan the planner chose, and the others it tried, best first.
pub(crate) struct Chosen {
    pub(crate) winner: Ran,
    pub(crate) others: Vec<Ran>,
    /// How long choosing the winner took, its trials included, in microseconds
    /// (`planningTimeMicros`).
    pub(crate) planning_micros: u64,
}

/// The scan of each clause of a rooted `$or` that wins its own trial (`SUBPLAN`).
fn subplanned<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
    branches: Vec<Vec<IndexScan>>,
) -> Result<Vec<IndexScan>, CommandError> {
    let mut out = Vec::new();
    let branch_read = ReadPlan {
        filter: read.filter,
        parsed: read.parsed,
        sort: Vec::new(),
        limit: None,
        hint: None,
        vars: read.vars,
        concern: read.concern,
        intersect: false,
        index_keys: false,
        key_only: false,
        batch: None,
    };
    for scans in branches {
        if scans.len() < 2 {
            out.extend(scans);
            continue;
        }
        let plans: Vec<Access> = scans.iter().cloned().map(Access::Index).collect();
        let trials = trial(backend, coll, indexes, &branch_read, &plans)?;
        let stop = trials.iter().map(|t| t.trial.works).min().unwrap_or(0);
        let cut: Vec<Trial> = trials.iter().map(|t| at_round(t, stop)).collect();
        let best = ranked(&cut).first().copied().unwrap_or(0);
        out.push(scans[best].clone());
    }
    Ok(out)
}

/// The documents of `coll`: the counts its ranges keep (007 FR-039) when every one is exact and
/// the read sees the committed data, or else counted by reading them a chunk at a time. Reading
/// them all in one call held every document of the collection in memory to count them.
fn count_documents<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    concern: ReadConcern,
) -> Result<u64, CommandError> {
    let kept = match concern {
        ReadConcern::Local | ReadConcern::Majority => backend.doc_count(coll.tenant, coll.id)?,
        ReadConcern::Linearizable | ReadConcern::Available => None,
    };
    if let Some(n) = kept {
        return Ok(n);
    }
    let (mut from, end) = query::documents_of(coll);
    let mut n = 0u64;
    loop {
        let rows = backend.scan(&from, &end, query::SCAN_CHUNK, concern)?;
        n += u64::try_from(rows.len()).unwrap_or(u64::MAX);
        match rows.last() {
            Some((k, _)) if rows.len() == query::SCAN_CHUNK => from = [k.as_slice(), &[0]].concat(),
            _ => return Ok(n),
        }
    }
}

/// The trial of `t` cut at round `stop`: the works up to it and the documents given by then.
fn at_round(t: &Ran, stop: u64) -> Trial {
    let given = t.given_at.iter().filter(|w| **w <= stop).count();
    Trial {
        works: stop.min(t.trial.works),
        advanced: u64::try_from(given).unwrap_or(u64::MAX),
        eof: t.trial.eof && t.trial.works <= stop,
        ..t.trial
    }
}

/// Whether scans `scans` give a key-only read (`returnKey`) without reading a document: no
/// filter is left over the bounds, and each index has the fields of the sort.
fn reads_keys_only(read: &ReadPlan<'_>, scans: &[IndexScan], indexes: &[PlanIndex]) -> bool {
    read.key_only
        && scans.iter().all(|s| {
            s.residual.is_none()
                && read.sort.iter().all(|(f, _)| indexes[s.index].pattern.get(f).is_some())
        })
}

/// The most index entries the run of a read with a limit reads first (fewer when the limit is
/// smaller); each further pull takes four times as many.
const FIRST_LIMITED_ENTRIES: usize = 16;

/// The entries the first pull of a scan of `access` for `read` reads: a trial's budget and one
/// more, or a read with a limit that needs no sort, or whose index scan already gives the sort's
/// order, a few, as the reference server's index scan reads them, so that it stops near its
/// limit: before, a `findOne` by an index of equality read every entry of its value to give one
/// document, and a YCSB scan (`_id` from a value, by `_id`, with a limit) read every document
/// after that value. A scan in the read's order with nothing left to filter gives exactly what it
/// reads: its first pull takes the whole limit. Each further pull takes four times as many, and
/// none more than [`MOST_PULLED`].
fn first_pull(read: &ReadPlan<'_>, access: &Access, budget: Option<u64>) -> usize {
    let in_order = read.sort.is_empty() || matches!(access, Access::Index(s) if s.sorts);
    let exact = matches!(access, Access::Index(s)
        if s.residual.is_none() && (read.sort.is_empty() || s.sorts));
    let size = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    // A read that stops at its first batch reads the entries of that batch first.
    let limit = match (read.limit, read.batch) {
        (Some(l), Some(b)) => Some(l.min(b)),
        (l, b) => l.or(b),
    };
    let first = match (budget, limit) {
        (Some(b), _) => size(b.saturating_add(1)),
        (None, Some(l)) if exact => size(l).max(1),
        (None, Some(l)) if in_order => size(l).clamp(1, FIRST_LIMITED_ENTRIES),
        (None, _) => MOST_PULLED,
    };
    first.min(MOST_PULLED)
}

/// Runs `access` for `read`: for a trial (`budget` works at most), until it gives a batch, or
/// to its end. Each index scan reads its entries as the run takes them ([`first_pull`]), and the
/// documents of the entries ahead go by batches ([`Fetcher`]).
fn run<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
    access: Access,
    budget: Option<u64>,
) -> Result<Ran, CommandError> {
    let first = first_pull(read, &access, budget);
    run_reading(backend, coll, indexes, read, access, (budget, first), None)
}

/// [`run`], whose index scans read `first` entries first; with `after`, the scan of a plan over
/// one index goes on after the entry of that key (010 FR-035).
fn run_reading<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
    access: Access,
    (budget, first): (Option<u64>, usize),
    resumed: Option<(&[u8], Given)>,
) -> Result<Ran, CommandError> {
    // A cursor's next batch goes on after its entry, with the documents it gave.
    let (after, mut prior) = match resumed {
        Some((at, given)) => (Some(at), Some(given)),
        None => (None, None),
    };
    let collation = None;
    let plan_filter = |f: &Document| -> Result<teseladb_mql::Filter, CommandError> {
        let bytes = super::query::raw_bytes(f)?;
        let raw = RawDoc::from_bytes_with(&bytes, crate::msg::command_limits())?;
        let f =
            teseladb_mql::Filter::parse(raw, teseladb_mql::FilterUse::Query).map_err(from_mql)?;
        Ok(super::query::by_statistics(f, coll))
    };
    let ext = super::engines::NodeExtensions;
    let ctx = teseladb_mql::MatchContext { collation, ext: &ext, vars: read.vars };
    let mut ran = Ran {
        access: access.clone(),
        trial: Trial::default(),
        keys: 0,
        past: 0,
        docs: 0,
        found: Vec::new(),
        index_keys: Vec::new(),
        given_at: Vec::new(),
        tried: None,
        docs_at: Vec::new(),
        child_keys: Vec::new(),
        child_past: Vec::new(),
        child_dups: Vec::new(),
        child_given: Vec::new(),
        seeks: 0,
        resume: None,
        given: Given::new(),
    };
    let scans: Vec<IndexScan> = match &access {
        Access::Collscan => {
            let limit = read.limit.filter(|_| read.sort.is_empty());
            let examined = query::for_each_match_counted(
                backend,
                query::documents_of(coll),
                read.filter,
                None,
                read.vars,
                read.concern,
                |key, bytes| {
                    ran.found.push((key, bytes.to_vec()));
                    Ok(limit.is_none_or(|l| (ran.found.len() as u64) < l))
                },
            )?;
            ran.docs = examined;
            let advanced = u64::try_from(ran.found.len()).unwrap_or(u64::MAX);
            ran.trial = Trial {
                works: examined + 1,
                advanced,
                fetches: false,
                sorts: !read.sort.is_empty(),
                intersects: false,
                eof: limit.is_none_or(|l| advanced < l),
            };
            return Ok(ran);
        }
        Access::Index(s) => vec![s.clone()],
        Access::Or(list) => list.clone(),
        Access::AndHash { scans, filter } => {
            return intersected(backend, coll, indexes, read, (scans, filter.as_ref()), ran);
        }
    };
    // A plan whose order is not the sort's gives nothing until it has read everything.
    let blocking = !read.sort.is_empty() && !scans.iter().all(|s| s.sorts);
    let batch = if blocking { None } else { budget.map(|_| TRIAL_RESULTS) };
    let limit = if blocking { None } else { read.limit };
    // A run (not a trial) of one scan, in the order the read wants, of an index that gives each
    // document once, stops at the read's batch and leaves the rest for its cursor (FR-035).
    let stop = read.batch.filter(|_| {
        budget.is_none()
            && !blocking
            && scans.len() == 1
            && !read.index_keys
            && !read.key_only
            && !indexes[scans[0].index].meta.multikey
    });
    let fetch_limit = match (limit, stop) {
        (Some(l), Some(s)) => Some(l.min(s)),
        (l, s) => l.or(s),
    };
    let unbucketed = unbucketed(coll)?;
    let mut seen = teseladb_index::docset::Seen::new();
    // Only an `OR` of several scans can give a document twice: a scan gives each document once,
    // and a multikey one drops its repeats itself (`own` below).
    let several = scans.len() > 1;
    let mut ended = true;
    let mut last_past = false;
    // The collection's dictionary of field names, whose numbers the residuals compare (003 FR-022).
    let fields = backend.field_numbers(coll.id);
    for s in &scans {
        let index = &indexes[s.index];
        // This scan's counters: the last of each list.
        let child = ran.child_keys.len();
        ran.child_keys.push(0);
        ran.child_past.push(0);
        ran.child_dups.push(0);
        ran.child_given.push(0);
        let residual = s.residual.as_ref().map(&plan_filter).transpose()?;
        let residual = residual.map(|f| f.with_fields(fields.clone()));
        let decode = read.index_keys && !index.id_index;
        let mut scanned =
            entries(backend, (coll.tenant, coll.id), index, s, (read.concern, decode), after)?;
        // The documents of the entries go by batches, with the residual filter when the leaders
        // may evaluate it (010 FR-027); a plan's residual never runs with a collation.
        let sent = match (&s.residual, &residual) {
            (Some(doc), Some(parsed)) => {
                super::pushed_filter::sendable(doc, parsed, None, fields.as_deref())?
            }
            _ => None,
        };
        let pending = scanned.ready_pending();
        let mut fetcher =
            Fetcher::new((coll, unbucketed), pending, sent, (read.concern, fetch_limit));
        let mut pull = first;
        // A multikey scan drops the other entries of a document it gave before fetching it
        // again (`dupsDropped` of its `IXSCAN`, measured on a reference replica set member 9.0.4).
        let mut own = teseladb_index::docset::Seen::new();
        // Another client's write between two reads of the index may move a document from an
        // entry the scan gave to one it reads later, also in its cursor's next batch: the
        // primary keys it gave, so that it gives each once.
        let mut given = prior.take().unwrap_or_default();
        // The index as a write keeps it: whether a document read after its entry still has that
        // entry. An entry of the index of `_id` comes with its document; in a collection with a
        // shard key, `_id` has an index of its own whose entries name a primary key that ends
        // with that `_id` (018 FR-001), which no write changes: the document found there still
        // has its entry. Rebuilt from the planner's definition, which lacks the `unique` the
        // writes keep it with, that index gave entries of another form, and every document read
        // through it was left out (reshard tests of lane KV, 08-12-2026).
        let keeper = match index.id_index || index.entry.id == teseladb_range::capped::ID_INDEX {
            true => None,
            false => Some(entry_keeper(coll, index)?),
        };
        loop {
            if budget.is_some_and(|b| ran.keys >= b) {
                ended = false;
                break;
            }
            // The next pull once the entries read run out, as the reads that stopped at a limit
            // or a budget read them before; a trial reads no more than its budget and one more
            // entry. The documents of a pull go by batches within it.
            if scanned.ready_len() == 0 && !scanned.read_all() {
                let left = budget.map(|b| b.saturating_add(1).saturating_sub(ran.keys));
                let want = left.map_or(pull, |l| pull.min(usize::try_from(l).unwrap_or(pull)));
                fetcher.extend(scanned.pull(backend, want)?);
                pull = pull.saturating_mul(4).min(MOST_PULLED);
            }
            let Some(entry) = scanned.take() else { break };
            ran.keys += 1;
            ran.child_keys[child] += 1;
            last_past = entry.is_none();
            let Some(Entry { pk, local, values, at, doc }) = entry else {
                ran.past += 1;
                ran.child_past[child] += 1;
                continue;
            };
            let again = match index.meta.multikey {
                true => !own.insert(&pk, local),
                false => given.contains(&pk),
            };
            if again {
                ran.child_dups[child] += 1;
                fetcher.skip(&pk);
                continue;
            }
            // A scan without filter gives its entries to the `OR`, which drops those it has
            // seen; one with a filter fetches each document first.
            let seen_before = several && seen.contains(&pk, local);
            if residual.is_none() {
                ran.child_given[child] += 1;
                if seen_before {
                    fetcher.skip(&pk);
                    continue;
                }
            }
            // A document read with its entry (an entry of the index of `_id`) is the entry.
            let apart = doc.is_none();
            let (dk, found) = match doc {
                Some((dk, bytes)) => (dk, Fetched::Doc(bytes)),
                None => {
                    // What is left of a trial's budget caps the batch asked for now.
                    let most = budget
                        .map(|b| usize::try_from(b.saturating_sub(ran.keys)).unwrap_or(usize::MAX));
                    fetcher.fetch(backend, &pk, most)?
                }
            };
            let (bytes, decided) = match found {
                Fetched::Missing => continue,
                Fetched::Doc(bytes) => (Some(bytes), None),
                Fetched::Kept(bytes) => (Some(bytes), Some(true)),
                Fetched::Refused => (None, Some(false)),
            };
            ran.docs += 1;
            ran.docs_at.push(ran.keys);
            // A document the leader's filter refused was examined and is not kept.
            let Some(bytes) = bytes else { continue };
            let keep = match (decided, &residual) {
                (Some(kept), _) => kept,
                (None, Some(f)) => {
                    f.matches(teseladb_keys::stored::split(&bytes)?, &ctx).map_err(from_mql)?
                }
                (None, None) => true,
            };
            // A document read after its entry may have changed since the index was read: one
            // that no longer has the entry is left out, as the reference server's `FETCH` leaves
            // out a document whose key changed while the read yielded. Its new entry, if the scan
            // reaches it, gives it (F006 of the 026 tester: the read answered `InternalError`
            // «a matched document matches no more», or gave a document twice).
            let keep = keep
                && match (&keeper, apart) {
                    (Some(k), true) => holds_entry(k, &bytes, &pk, &at)?,
                    _ => true,
                };
            if keep && !index.meta.multikey {
                given.insert(pk.clone());
            }
            if keep && residual.is_some() {
                ran.child_given[child] += 1;
            }
            if keep && !seen_before {
                if several {
                    seen.insert(&pk, local);
                }
                if read.index_keys {
                    let key = match index.id_index {
                        true => id_key(&bytes)?,
                        false => values.map(|v| index.key_from(&v)),
                    };
                    ran.index_keys.push(key);
                }
                ran.found.push((dk, bytes));
                ran.given_at.push(ran.keys);
                let n = u64::try_from(ran.found.len()).unwrap_or(u64::MAX);
                if batch.is_some_and(|b| n >= b) || limit.is_some_and(|l| n >= l) {
                    ended = false;
                    break;
                }
                if stop.is_some_and(|b| n >= b) && scanned.resumable() {
                    // The cursor goes on after this entry at its next batch.
                    ran.resume = Some(at);
                    ended = false;
                    break;
                }
            }
        }
        // The seeks of the entries the scan examined; a stop ends the plan's scans.
        ran.seeks += scanned.seeks();
        ran.given = given;
        if !ended {
            break;
        }
    }
    // A key read past the last interval is the work that ends the scan (measured).
    let ends_past = ended && last_past;
    let input = ran.keys + u64::from(ended && !ends_past);
    let advanced = u64::try_from(ran.found.len()).unwrap_or(u64::MAX);
    let works = if blocking {
        let out = read.limit.map_or(advanced, |l| advanced.min(l));
        ran.given_at = (1..=out).map(|k| input + k).collect();
        if ended { input + out } else { input }
    } else {
        input
    };
    ran.trial = Trial {
        works,
        advanced,
        fetches: !reads_keys_only(read, &scans, indexes),
        sorts: blocking,
        intersects: false,
        eof: ended,
    };
    Ok(ran)
}

/// Whether `coll` keeps its documents in `_id` order without hash bucket (a clustered collection,
/// 015 FR-009, or one created in that order, D-153): its document keys are the keys of its index
/// of `_id`.
pub(crate) fn in_id_order(coll: &CollectionEntry) -> Result<bool, CommandError> {
    super::catalog::in_id_order(coll)
}

/// Index `index` of `coll` as a write keeps it (009 FR-003): what [`holds_entry`] asks.
fn entry_keeper(
    coll: &CollectionEntry,
    index: &PlanIndex,
) -> Result<super::index_maintenance::Maintainer, CommandError> {
    use super::index_maintenance::{IndexRule, Maintainer};
    let spec = Document::from(RawDoc::from_bytes(&index.entry.spec)?);
    let rule =
        IndexRule { id: index.entry.id, spec, buckets: index.entry.buckets, delete_only: false };
    let parts =
        coll.partitions().unwrap_or_else(|_| teseladb_keys::partition::Partitions::single(coll.id));
    // Without its prepared guards: only the entries are asked for.
    Ok(Maintainer::new("", (coll.tenant, parts), &[rule])?.with_probes(Vec::new(), false))
}

/// Whether the stored document `bytes`, of primary key `pk`, has the index entry stored at `key`
/// among those `keeper` gives it now: a document a write changed after the scan read the entry
/// may have another (010 FR-001).
fn holds_entry(
    keeper: &super::index_maintenance::Maintainer,
    bytes: &[u8],
    pk: &[u8],
    key: &[u8],
) -> Result<bool, CommandError> {
    let doc = teseladb_keys::stored::raw(bytes)?;
    let pk = teseladb_keys::PrimaryKey::from_bytes(pk.to_vec());
    let mut guard = teseladb_index::unique::UniqueGuard::default();
    let none = |_: &[u8]| None;
    let (puts, _) = keeper.changes(
        None,
        Some(doc),
        (Some(&pk), teseladb_keys::local_id::NO_LOCAL_ID),
        &mut guard,
        &none,
    )?;
    Ok(puts.iter().any(|p| p.value_type == super::index_maintenance::INDEX_ENTRY && p.key == key))
}

/// The document an index entry with primary key `pk` names, with its key. An index entry and its
/// document are written in the same write, but a read that is not at a snapshot reads the index
/// and the documents one after the other: a delete in between leaves an entry whose document is
/// gone (`None`), which the read skips, as the reference server skips a record deleted while a read
/// yields.
fn indexed_document<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    unbucketed: bool,
    pk: &[u8],
    concern: ReadConcern,
) -> Result<Option<(Vec<u8>, Vec<u8>)>, CommandError> {
    let key = super::plan_fetch::document_key(coll, unbucketed, pk);
    let next = [key.as_slice(), &[0]].concat();
    Ok(backend.scan(&key, &next, 1, concern)?.into_iter().next())
}

/// Whether the document keys of `coll` carry no hash bucket: the buckets of a time series are
/// kept in `_id` order without one, as the documents of a collection with a shard key (015
/// FR-008). Asked once per scan, not per document.
fn unbucketed(coll: &CollectionEntry) -> Result<bool, CommandError> {
    Ok(super::sharding::is_sharded(coll)
        || in_id_order(coll)?
        || matches!(super::kinds::kind_of(coll)?, CollectionKind::TimeSeries(_)))
}

/// The document of an entry: the one it was read with, or [`indexed_document`].
fn fetched<B: Backend + ?Sized>(
    backend: &mut B,
    (coll, unbucketed): (&CollectionEntry, bool),
    (pk, doc): (&[u8], Option<(Vec<u8>, Vec<u8>)>),
    concern: ReadConcern,
) -> Result<Option<(Vec<u8>, Vec<u8>)>, CommandError> {
    match doc {
        Some(read) => Ok(Some(read)),
        None => indexed_document(backend, coll, unbucketed, pk, concern),
    }
}

/// Runs an intersection of index scans (`AND_HASH`): the primary keys of all but the last scan
/// held, the last one's entries streamed in its order, and each document found in all of them
/// read and filtered.
fn intersected<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
    (scans, filter): (&[IndexScan], Option<&Document>),
    mut ran: Ran,
) -> Result<Ran, CommandError> {
    let ext = super::engines::NodeExtensions;
    let ctx = teseladb_mql::MatchContext { collation: None, ext: &ext, vars: read.vars };
    let filter = match filter {
        Some(f) => {
            let bytes = super::query::raw_bytes(f)?;
            let f = teseladb_mql::Filter::parse(
                RawDoc::from_bytes_with(&bytes, crate::msg::command_limits())?,
                teseladb_mql::FilterUse::Query,
            )
            .map_err(from_mql)?;
            Some(super::query::by_statistics(f, coll))
        }
        None => None,
    };
    let (last, held) = scans
        .split_last()
        .ok_or_else(|| CommandError::new(INTERNAL_ERROR, "an intersection without scans"))?;
    let mut sets: Vec<teseladb_index::docset::Held> = Vec::new();
    for s in held {
        let read_entries = entries(
            backend,
            (coll.tenant, coll.id),
            &indexes[s.index],
            s,
            (read.concern, false),
            None,
        )?
        .all(backend)?;
        let n = u64::try_from(read_entries.len()).unwrap_or(u64::MAX);
        let outside = read_entries.iter().filter(|e| e.is_none()).count();
        let past = u64::try_from(outside).unwrap_or(u64::MAX);
        let pks = teseladb_index::docset::Held::of(
            read_entries.iter().flatten().map(|e| (e.pk.as_slice(), e.local)),
        );
        ran.keys += n;
        ran.past += past;
        ran.child_keys.push(n);
        ran.child_past.push(past);
        sets.push(pks);
    }
    let unbucketed = unbucketed(coll)?;
    let (mut last_keys, mut last_past) = (0, 0);
    let last_index = &indexes[last.index];
    let scanned =
        entries(backend, (coll.tenant, coll.id), last_index, last, (read.concern, false), None)?
            .all(backend)?;
    // Which entries every held set may hold, walked with prefetch (009 FR-024).
    let walk: Vec<(&[u8], Option<u32>)> =
        scanned.iter().flatten().map(|e| (e.pk.as_slice(), e.local)).collect();
    let mut held_by_all = vec![true; walk.len()];
    for set in &sets {
        for (all, may) in held_by_all.iter_mut().zip(set.may_hold_each(&walk)) {
            *all &= may;
        }
    }
    drop(walk);
    let mut held_by_all = held_by_all.into_iter();
    for entry in scanned {
        ran.keys += 1;
        last_keys += 1;
        let Some(Entry { pk, doc, .. }) = entry else {
            ran.past += 1;
            last_past += 1;
            continue;
        };
        // A document with no number in some scan is read and the whole filter decides.
        if !held_by_all.next().unwrap_or(true) {
            continue;
        }
        let Some((dk, bytes)) = fetched(backend, (coll, unbucketed), (&pk, doc), read.concern)?
        else {
            continue;
        };
        // A document both scans hold comes out of the intersection one unit of work later.
        ran.docs += 1;
        ran.docs_at.push(ran.keys + 1);
        let keep = match &filter {
            Some(f) => f.matches(teseladb_keys::stored::split(&bytes)?, &ctx).map_err(from_mql)?,
            None => true,
        };
        if keep {
            ran.found.push((dk, bytes));
            ran.given_at.push(ran.keys + 1);
        }
    }
    ran.child_keys.push(last_keys);
    ran.child_past.push(last_past);
    let advanced = u64::try_from(ran.found.len()).unwrap_or(u64::MAX);
    let sorts = !read.sort.is_empty() && !last.sorts;
    ran.trial =
        Trial { works: ran.keys + 1, advanced, fetches: true, sorts, intersects: true, eof: true };
    Ok(ran)
}

/// The entries of `index` a scan of `scan` examines, in its order: the primary key of each
/// entry within its intervals, and `None` for an entry outside them. A scan of one interval stops
/// at its end; a scan of several reads, after each interval, the next entry, which is outside
/// them when it lies before the next interval or after the last (measured on the reference router
/// 9.0.4: `_id` in `[2, 5, 7]` over `_id` 1 to 8 examines 6 keys). A scan of intervals reads them
/// as its caller pulls them ([`Scanned::pull`]), from each interval's end down when it goes
/// backward (H-003): a trial or a read with a limit reads no more of a range than it takes (every
/// unexpired session of a TTL index made each trial as long as the range).
fn entries<'a, B: Backend + ?Sized>(
    backend: &mut B,
    (tenant, collection): (u32, u32),
    index: &'a PlanIndex,
    scan: &IndexScan,
    (concern, decode): (ReadConcern, bool),
    after: Option<&[u8]>,
) -> Result<Scanned<'a>, CommandError> {
    if checks_keys(scan) {
        return walked((tenant, collection), index, scan, concern, decode);
    }
    let ranges = key_ranges((tenant, collection), index, &scan.bounds)?;
    // A scan that goes on from where a batch stopped reads the rest of its intervals (FR-035).
    if let Some(at) = after {
        // The entry's key carries the number of the partition that holds it (D-186); the
        // intervals carry the collection's own, and the partitions' reads take either as start.
        let at =
            teseladb_keys::partition::with_collection_number(at, collection).ok_or_else(|| {
                CommandError::new(INTERNAL_ERROR, "a cursor's position that is not a data key")
            })?;
        let rest = from_position(ranges, &at, scan.backward);
        let read = (concern, decode);
        return Ok(scan::intervals((tenant, collection), index, rest, read, scan.backward));
    }
    let points = (ranges.as_slice(), scan.backward);
    if let Some(read) = point_entries(backend, (tenant, collection), index, points, concern)? {
        return Ok(read);
    }
    if let Some(read) = ordered_points(backend, (tenant, collection), index, points, concern)? {
        return Ok(read);
    }
    let read = (concern, decode);
    Ok(scan::intervals((tenant, collection), index, ranges, read, scan.backward))
}

/// What is left of the key intervals `ranges` of a scan after its entry at key `at` (010
/// FR-035): forward, the intervals past it, the one that holds it from just after it; backward,
/// those below it, the one that holds it up to it.
fn from_position(ranges: Vec<KeyRange>, at: &[u8], backward: bool) -> Vec<KeyRange> {
    if backward {
        let below = |r: &KeyRange| r.start.as_slice() < at;
        let cut = |r: KeyRange| {
            let end = r.end.filter(|e| e.as_slice() < at).unwrap_or_else(|| at.to_vec());
            KeyRange { start: r.start, end: Some(end) }
        };
        return ranges.into_iter().filter(below).map(cut).collect();
    }
    let next = [at, &[0]].concat();
    let past = |r: &KeyRange| r.end.as_ref().is_none_or(|e| *e > next);
    let cut = |r: KeyRange| KeyRange { start: r.start.max(next.clone()), end: r.end };
    ranges.into_iter().filter(past).map(cut).collect()
}

/// Where a `find` over one index goes on at its next batch (010 FR-035): its scan, the catalog
/// number of its index and the key of the entry it stopped after.
#[derive(Clone, Debug, PartialEq)]
pub struct Resume {
    scan: IndexScan,
    index: u32,
    at: Vec<u8>,
    /// The documents its batches gave: a write between two of them may move one to an entry
    /// past `at`, and it is not given again.
    given: Given,
}

/// The next documents, at most `want`, of the `find` that stopped at `resume`, in its order, and
/// where it goes on after them; `None` once its scan reached its end. The documents `resume`
/// gave go on in the next one. The cursor of an index dropped since its last batch ends with the
/// error of a plan killed.
pub(crate) fn resumed<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    resume: &mut Resume,
    (concern, vars): (ReadConcern, Option<&Document>),
    want: u64,
) -> Result<(Vec<Vec<u8>>, Option<Resume>), CommandError> {
    let indexes = plan_indexes(backend, coll)?;
    let Some(at) = indexes.iter().position(|i| i.entry.id == resume.index) else {
        let msg = "the index the cursor read was dropped";
        return Err(CommandError::new(QUERY_PLAN_KILLED, msg));
    };
    let mut scan = resume.scan.clone();
    scan.index = at;
    let empty = Document::new();
    let read = ReadPlan {
        filter: &empty,
        parsed: &empty,
        sort: Vec::new(),
        limit: None,
        hint: None,
        vars,
        concern,
        intersect: false,
        index_keys: false,
        key_only: false,
        batch: Some(want.max(1)),
    };
    let access = Access::Index(scan);
    let first = first_pull(&read, &access, None);
    let given = Some((resume.at.as_slice(), std::mem::take(&mut resume.given)));
    let mut ran = run_reading(backend, coll, &indexes, &read, access, (None, first), given)?;
    let given = std::mem::take(&mut ran.given);
    let next =
        ran.resume.map(|at| Resume { at, given, scan: resume.scan.clone(), index: resume.index });
    Ok((ran.found.into_iter().map(|(_, d)| d).collect(), next))
}

/// Whether a scan of `scan` checks each key against the intervals of a field after one with a
/// range, which its key ranges cannot hold.
fn checks_keys(scan: &IndexScan) -> bool {
    let all = vec![Bound::all()];
    let range = scan.bounds.iter().position(|(_, b)| !b.iter().all(Bound::is_point));
    range.is_some_and(|i| scan.bounds[i + 1..].iter().any(|(_, b)| *b != all))
}

/// The entries of a scan that checks its keys ([`checks_keys`]): every entry from its first
/// interval to its last, walked as the reference server's index bounds checker walks them
/// ([`teseladb_plan::checker`]), and the next entry of the index when the walk runs out of
/// them, which is outside the leading field's intervals. The entries are read and walked as the
/// caller pulls them.
fn walked<'a>(
    (tenant, collection): (u32, u32),
    index: &'a PlanIndex,
    scan: &IndexScan,
    concern: ReadConcern,
    decode: bool,
) -> Result<Scanned<'a>, CommandError> {
    let ranges = key_ranges((tenant, collection), index, &scan.bounds)?;
    let (first, past) = index_span((tenant, collection), index);
    let (Some(low), Some(high)) = (ranges.first(), ranges.last()) else {
        return Ok(Scanned::listed(Vec::new(), 1));
    };
    let span = KeyRange { start: low.start.clone(), end: high.end.clone() };
    let fields: Vec<FieldWalk> = scan
        .bounds
        .iter()
        .zip(&index.meta.key)
        .map(|((_, b), (_, dir))| FieldWalk {
            bounds: b.clone(),
            ascending: (*dir < 0) == scan.backward,
        })
        .collect();
    // When the walk runs out of keys, the next key of the index past the span ends the scan.
    let after = match scan.backward {
        false => (span.end.clone().unwrap_or_else(|| past.clone()), past),
        true => (first, span.start.clone()),
    };
    let cursor =
        RangeCursor::open((tenant, collection), index, &span, (concern, true), scan.backward);
    Ok(scan::walked(cursor, Walker::new(&fields), decode, after))
}

/// Whether `index` has an entry after the last interval of `scan`, a forward scan.
pub(crate) fn key_after<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    index: &PlanIndex,
    scan: &IndexScan,
) -> Result<bool, CommandError> {
    // A `distinct` has no sort: its scan goes forward, to the end of the index.
    let ranges = key_ranges((coll.tenant, coll.id), index, &scan.bounds)?;
    let (_, past) = index_span((coll.tenant, coll.id), index);
    let from = ranges.last().and_then(|r| r.end.clone()).unwrap_or_else(|| past.clone());
    Ok(from < past && any_entry(backend, coll.tenant, index, (&from, &past), ReadConcern::Local)?)
}

/// An entry an index scan reads: the document's primary key and, when the read wants them, the
/// entry's values, from which [`PlanIndex::key_from`] gives its key as `{$meta: "indexKey"}`
/// shows it.
pub(crate) struct Entry {
    pk: Vec<u8>,
    /// The local identifier of its document (009 FR-023), when the range gave it one.
    local: Option<u32>,
    /// The entry's values as stored, when decoded.
    values: Option<Vec<Value>>,
    /// Its key in its scan's interval, after which a scan that stopped there goes on (010
    /// FR-035).
    at: Vec<u8>,
    /// The document's key and bytes, when the entry was read with them: an entry of the index of
    /// `_id` is its document.
    doc: Option<(Vec<u8>, Vec<u8>)>,
}

/// The local identifier a range gave the stored document `value` (009 FR-023), if any.
fn given_document_id(value: &[u8]) -> Option<u32> {
    teseladb_keys::local_id::document_id(value).filter(|id| teseladb_keys::local_id::is_given(*id))
}

/// The key of a document in the index of `_id`: `{_id: value}`.
fn id_key(doc: &[u8]) -> Result<Option<Document>, CommandError> {
    let doc = RawDoc::from_bytes(doc)?;
    Ok(doc.get("_id").map(|id| Document::new().with("_id", Value::from(id))))
}

impl PlanIndex {
    /// The values of an entry of this index whose encoded values are `values` and whose stored
    /// value is `stored` (type bits, after the primary key in a unique index); `None` when they
    /// do not decode (a collation's).
    fn values_of(&self, values: &[u8], stored: &[u8]) -> Option<Vec<Value>> {
        let bits = match self.catalog.unique {
            true => teseladb_keys::space::split_unique_value(stored).ok()?.1,
            false => teseladb_keys::TypeBits::from_bytes(
                teseladb_keys::local_id::entry_rest(stored).to_vec(),
            ),
        };
        teseladb_keys::decode(values, &bits, &self.dirs).ok()
    }

    /// The key of an entry of values `values`, each field with its value as the reference server
    /// gives `{$meta: "indexKey"}`.
    fn key_from(&self, values: &[Value]) -> Document {
        let names = self.pattern.iter().map(|(k, _)| k);
        // The key of an empty array is `undefined`; the reference server gives it back as `null`
        // (measured).
        let shown = values.iter().map(|v| match v {
            Value::Undefined => Value::Null,
            other => other.clone(),
        });
        names.zip(shown).fold(Document::new(), |d, (k, v)| d.with(k, v))
    }
}

impl PlanIndex {
    /// The index of `_id`, whose entries are the collection's documents.
    pub(crate) fn is_id_index(&self) -> bool {
        self.id_index
    }

    /// Whether its definition names a collation: its keys hold the collation's sort keys of
    /// strings, not the strings.
    pub(crate) fn has_collation(&self) -> bool {
        RawDoc::from_bytes(&self.entry.spec)
            .is_ok_and(|spec| matches!(spec.get("collation"), Some(RawValue::Document(_))))
    }

    /// The first key of its entries in collection `coll` (tenant and number) and the first key
    /// after them.
    pub(crate) fn span(&self, coll: (u32, u32)) -> (Vec<u8>, Vec<u8>) {
        index_span(coll, self)
    }
}

/// The first key of `index` and the first key after it.
fn index_span((tenant, collection): (u32, u32), index: &PlanIndex) -> (Vec<u8>, Vec<u8>) {
    let id = index.entry.id;
    (
        KeyBuilder::index_prefix(tenant, collection, id).as_bytes().to_vec(),
        KeyBuilder::index_prefix(tenant, collection, id + 1).as_bytes().to_vec(),
    )
}

/// Whether `index` has an entry in `[from, to)`.
fn any_entry<B: Backend + ?Sized>(
    backend: &mut B,
    tenant: u32,
    index: &PlanIndex,
    (from, to): (&[u8], &[u8]),
    concern: ReadConcern,
) -> Result<bool, CommandError> {
    // A collection kept in `_id` order holds its keys in order, without hash buckets (D-153):
    // the stretch is read as it is. Probing the buckets there found nothing, so `$in` counted
    // fewer keys than the reference server examines and read 16 spans per stretch (H-011 of the
    // native tests).
    if !index.id_index || index.ordered {
        return Ok(!backend.scan(from, to, 1, concern)?.is_empty());
    }
    let spans = gap_spans(tenant, index.entry.collection, (from, to));
    Ok(backend.scan_spans(&spans, concern)?.iter().any(|rows| !rows.is_empty()))
}

/// The spans that hold the keys of the index of `_id` in `[from, to)`: one in each bucket of the
/// documents, of one key, which a read takes in one trip.
fn gap_spans(tenant: u32, collection: u32, (from, to): (&[u8], &[u8])) -> Vec<Span> {
    let docs = KeyBuilder::index_prefix(tenant, collection, DOCUMENTS);
    (0..DOCUMENT_BUCKETS)
        .map(|bucket| {
            let (start, end) = in_bucket(docs.as_bytes(), bucket, (from, to));
            Span { start, end, limit: 1, backward: false }
        })
        .collect()
}

/// The entries of a scan of the index of `_id` of a collection in `_id` order whose intervals
/// are all single values (H-011 of the native tests): for each value, in the scan's order, one
/// read of at most two keys over the value and the stretch up to the next one gives its document
/// and whether that stretch holds a key, as a B-tree cursor positions once and steps. The keys
/// examined are those [`entries`] counts reading the value and its stretch apart, in two reads.
fn ordered_points<B: Backend + ?Sized>(
    backend: &mut B,
    (tenant, collection): (u32, u32),
    index: &PlanIndex,
    (ranges, backward): (&[KeyRange], bool),
    concern: ReadConcern,
) -> Result<Option<Scanned<'static>>, CommandError> {
    if !index.id_index || !index.ordered || ranges.len() < 2 {
        return Ok(None);
    }
    let docs = KeyBuilder::index_prefix(tenant, collection, DOCUMENTS);
    let (first, past) = index_span((tenant, collection), index);
    let end_of = |r: &KeyRange| r.end.clone().unwrap_or_else(|| past.clone());
    if ranges.iter().any(|r| point_pk(docs.as_bytes(), (&r.start, &end_of(r))).is_none()) {
        return Ok(None);
    }
    let order: Vec<usize> = match backward {
        true => (0..ranges.len()).rev().collect(),
        false => (0..ranges.len()).collect(),
    };
    let head = docs.as_bytes().len();
    let mut out = Vec::new();
    for (step, &i) in order.iter().enumerate() {
        let (r, end) = (&ranges[i], end_of(&ranges[i]));
        let next = order.get(step + 1).copied();
        // The value first, then the nearest key of the stretch past it in the scan's order.
        let rows = match backward {
            true => {
                let from = next.map_or_else(|| first.clone(), |n| end_of(&ranges[n]));
                backend.scan_back(&from, &end, 2, concern)?
            }
            false => {
                let to = next.map_or_else(|| past.clone(), |n| ranges[n].start.clone());
                backend.scan(&r.start, &to, 2, concern)?
            }
        };
        let mut held = false;
        for (key, value) in rows {
            // A key of a collection spread over partitions carries its partition's number, the
            // interval the collection's own (D-186): compared under that number, a document of any
            // partition but the first fell outside its value and the read lost it (F017 of the
            // 026 tester: `$in`, `$lookup` and multi-document writes by `_id`).
            let own = after_number(&key);
            if after_number(&r.start) <= own && own < after_number(&end) {
                let pk = key.get(head..).unwrap_or_default().to_vec();
                let local = given_document_id(&value);
                let at = key.clone();
                out.push(Some(Entry { pk, local, values: None, at, doc: Some((key, value)) }));
            } else {
                held = true;
            }
        }
        if held {
            out.push(None);
        }
    }
    Ok(Some(Scanned::listed(out, 1)))
}

/// The pk of the one document of the index of `_id` in `[from, to)`, when that range is one
/// value (see [`id_point`]).
fn point_pk<'a>(docs: &[u8], (from, to): (&'a [u8], &[u8])) -> Option<&'a [u8]> {
    let pk = from.strip_prefix(docs)?;
    (next_prefix(from).as_deref() == Some(to)).then_some(pk)
}

/// The entries of a scan of the index of `_id` whose intervals are all single values, with the
/// stretch after each as [`entries`] reads it; `None` for another scan.
///
/// The documents go by the hash of their `_id`, so whether a stretch holds an entry is asked of
/// the 16 buckets. One read of each bucket covers the stretches between the values, up to
/// [`stretch_limit`] entries, and the stretch after the last value, which may run to the end of
/// the collection, takes one entry of each bucket (010 T054). They go in one trip with the
/// values. A bucket that holds more entries than its read took leaves the stretches past its last
/// entry open, and those take one entry of that bucket each in a second trip.
fn point_entries<B: Backend + ?Sized>(
    backend: &mut B,
    (tenant, collection): (u32, u32),
    index: &PlanIndex,
    (ranges, backward): (&[KeyRange], bool),
    concern: ReadConcern,
) -> Result<Option<Scanned<'static>>, CommandError> {
    // In `_id` order, each value's interval is read as one, without buckets.
    if !index.id_index || index.ordered || ranges.len() < 2 {
        return Ok(None);
    }
    let docs = KeyBuilder::index_prefix(tenant, collection, DOCUMENTS);
    let (first, past) = index_span((tenant, collection), index);
    let end_of = |r: &KeyRange| r.end.clone().unwrap_or_else(|| past.clone());
    let Some(pks) = ranges
        .iter()
        .map(|r| point_pk(docs.as_bytes(), (&r.start, &end_of(r))).map(<[u8]>::to_vec))
        .collect::<Option<Vec<Vec<u8>>>>()
    else {
        return Ok(None);
    };
    let order: Vec<usize> = match backward {
        true => (0..ranges.len()).rev().collect(),
        false => (0..ranges.len()).collect(),
    };
    // The stretch after each value in the scan's order, as `entries` reads it, in key order.
    let stretches: Vec<Option<(Vec<u8>, Vec<u8>)>> = order
        .iter()
        .enumerate()
        .map(|(step, &i)| {
            let (from, to) = match (backward, order.get(step + 1).copied()) {
                (false, Some(n)) => (end_of(&ranges[i]), ranges[n].start.clone()),
                (false, None) => (end_of(&ranges[i]), past.clone()),
                (true, Some(n)) => (end_of(&ranges[n]), ranges[i].start.clone()),
                (true, None) => (first.clone(), ranges[i].start.clone()),
            };
            (from < to).then_some((from, to))
        })
        .collect();
    let mut spans: Vec<Span> = pks
        .iter()
        .map(|pk| {
            let key = KeyBuilder::document_of_pk(tenant, collection, pk).as_bytes().to_vec();
            let end = [key.as_slice(), &[0]].concat();
            Span { start: key, end, limit: 1, backward: false }
        })
        .collect();
    let last = order.len() - 1;
    let outer_at = spans.len();
    if let Some((from, to)) = &stretches[last] {
        spans.extend(gap_spans(tenant, collection, (from, to)));
    }
    let outer_end = spans.len();
    let between = Between::new(&stretches[..last]);
    let limit = stretch_limit(ranges.len());
    if let Some((lo, hi)) = between.bounds() {
        spans.extend((0..DOCUMENT_BUCKETS).map(|bucket| {
            let (start, end) = in_bucket(docs.as_bytes(), bucket, (lo, hi));
            Span { start, end, limit, backward: false }
        }));
    }
    let rows = backend.scan_spans(&spans, concern)?;
    let mut held = vec![false; order.len()];
    held[last] = rows.get(outer_at..outer_end).is_some_and(|r| r.iter().any(|r| !r.is_empty()));
    let head = docs.as_bytes().len();
    let mut open = Vec::new();
    for (bucket, read) in (0..DOCUMENT_BUCKETS).zip(rows.iter().skip(outer_end)) {
        let keys: Vec<Vec<u8>> = read
            .iter()
            .map(|(k, _)| [docs.as_bytes(), k.get(head + 1..).unwrap_or_default()].concat())
            .collect();
        for k in &keys {
            if let Some(step) = between.holding(k) {
                held[step] = true;
            }
        }
        // A read that took all it could leaves open the stretches past its last entry.
        if let (true, Some(reached)) = (read.len() >= limit, keys.last()) {
            open.extend(between.past(reached).map(|step| (step, bucket)));
        }
    }
    open.retain(|(step, _)| !held[*step]);
    if !open.is_empty() {
        let probes: Vec<Span> = open
            .iter()
            .filter_map(|&(step, bucket)| {
                let (from, to) = stretches[step].as_ref()?;
                let (start, end) = in_bucket(docs.as_bytes(), bucket, (from, to));
                Some(Span { start, end, limit: 1, backward: false })
            })
            .collect();
        let found = backend.scan_spans(&probes, concern)?;
        for (&(step, _), r) in open.iter().zip(&found) {
            held[step] |= !r.is_empty();
        }
    }
    let mut out = Vec::new();
    for (step, &i) in order.iter().enumerate() {
        let found = rows.get(i).into_iter().flatten().map(|(k, v)| Entry {
            pk: pks[i].clone(),
            local: given_document_id(v),
            values: None,
            at: k.clone(),
            doc: Some((k.clone(), v.clone())),
        });
        out.extend(found.map(Some));
        if held[step] {
            out.push(None);
        }
    }
    Ok(Some(Scanned::listed(out, 1)))
}

/// The most entries one read of a bucket takes for the stretches between `values` single values:
/// with the documents dense around the values, a bucket holds a few between each two, and with
/// them sparse the read stops there and the open stretches take one entry each.
fn stretch_limit(values: usize) -> usize {
    2 * values + 1
}

/// The stretches between the values of a scan, by the step of the value they follow, in key
/// order: they do not overlap, since the values are distinct and sorted.
struct Between<'a> {
    /// `(from, to, step)` of each stretch that is not empty, sorted by `from`.
    sorted: Vec<(&'a [u8], &'a [u8], usize)>,
}

impl<'a> Between<'a> {
    fn new(stretches: &'a [Option<(Vec<u8>, Vec<u8>)>]) -> Between<'a> {
        let mut sorted: Vec<_> = stretches
            .iter()
            .enumerate()
            .filter_map(|(step, s)| s.as_ref().map(|(f, t)| (f.as_slice(), t.as_slice(), step)))
            .collect();
        sorted.sort_unstable();
        Between { sorted }
    }

    /// The keys from the start of the first stretch to the end of the last.
    fn bounds(&self) -> Option<(&'a [u8], &'a [u8])> {
        Some((self.sorted.first()?.0, self.sorted.last()?.1))
    }

    /// The step of the stretch that holds `key`, if any.
    fn holding(&self, key: &[u8]) -> Option<usize> {
        let at = self.sorted.partition_point(|(from, _, _)| *from <= key);
        let (_, to, step) = self.sorted.get(at.checked_sub(1)?)?;
        (key < *to).then_some(*step)
    }

    /// The steps of the stretches with keys past `key`.
    fn past(&self, key: &[u8]) -> impl Iterator<Item = usize> + '_ {
        let key = key.to_vec();
        self.sorted.iter().filter(move |(_, to, _)| *to > key.as_slice()).map(|(_, _, s)| *s)
    }
}

/// Key range `[from, to)` of the index of `_id`, whose keys follow the documents' prefix
/// `docs`, as the keys of the documents of `bucket`; a key past that prefix ends the bucket.
fn in_bucket(docs: &[u8], bucket: u8, (from, to): (&[u8], &[u8])) -> (Vec<u8>, Vec<u8>) {
    let at = |k: &[u8]| -> Vec<u8> {
        match k.strip_prefix(docs) {
            Some(rest) => [docs, &[bucket], rest].concat(),
            // The span of the index ends at the next index's prefix, after every bucket.
            None => [docs, &[bucket + 1]].concat(),
        }
    };
    (at(from), at(to))
}

/// The key intervals of `index` for `bounds`.
fn key_ranges(
    (tenant, collection): (u32, u32),
    index: &PlanIndex,
    bounds: &[(String, Vec<Bound>)],
) -> Result<Vec<KeyRange>, CommandError> {
    let mut holder = Document::new();
    for (i, (_, list)) in bounds.iter().enumerate() {
        for (j, b) in list.iter().enumerate() {
            holder.push(format!("{i}_{j}_l"), b.low.clone());
            holder.push(format!("{i}_{j}_h"), b.high.clone());
        }
    }
    let bytes = holder.to_bytes()?;
    let raw = RawDoc::from_bytes(&bytes)?;
    let mut fields: Vec<Vec<Interval<'_>>> = Vec::new();
    for (i, (_, list)) in bounds.iter().enumerate() {
        let mut intervals = Vec::new();
        for (j, b) in list.iter().enumerate() {
            let low = raw.get(&format!("{i}_{j}_l")).unwrap_or(RawValue::MinKey);
            let high = raw.get(&format!("{i}_{j}_h")).unwrap_or(RawValue::MaxKey);
            intervals.push(Interval {
                low,
                low_inclusive: b.low_inclusive,
                high,
                high_inclusive: b.high_inclusive,
            });
        }
        fields.push(intervals);
    }
    let catalog = IndexCatalog { tenant, collection, indexes: vec![index.catalog.clone()] };
    Ok(catalog.bounds(&index.catalog, &FieldBounds { fields }, None))
}

/// The keys of the documents a write of `coll` takes through the index plan that wins, in its
/// order (the first alone unless `multi`); `None` when the collection scan wins, no index
/// serves or the statement has a collation (the caller scans).
pub(crate) fn planned_keys<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    m: &super::crud::Modify,
) -> Result<Option<Vec<Vec<u8>>>, CommandError> {
    if m.collation.is_some() {
        return Ok(None);
    }
    let indexes = plan_indexes(backend, coll)?;
    if indexes.is_empty() {
        return Ok(None);
    }
    let parsed = parsed_filter(&m.filter, m.vars.as_ref())?;
    let read = ReadPlan {
        filter: &m.filter,
        parsed: &parsed,
        sort: Vec::new(),
        // Plans compete without the limit of one (measured).
        limit: None,
        hint: super::hints::position(m.hint.as_ref(), &indexes)?,
        vars: m.vars.as_ref(),
        concern: ReadConcern::Local,
        intersect: false,
        index_keys: false,
        key_only: false,
        batch: None,
    };
    let take = if m.multi { usize::MAX } else { 1 };
    let started = backend.now_micros();
    let chosen = choose(backend, coll, &indexes, &read)?;
    let planning = chosen
        .as_ref()
        .map_or_else(|| backend.now_micros().saturating_sub(started), |c| c.planning_micros);
    let mut noted =
        Document::new().with(PLANNING_TIME, i64::try_from(planning).unwrap_or(i64::MAX));
    if let Some(c) = &chosen {
        let names: Vec<Value> =
            scanned(&indexes, &c.winner.access).into_iter().map(Value::from).collect();
        noted.push(USED_INDEXES, Document::new().with("names", names));
    }
    backend.note_plan(noted);
    Ok(chosen.map(|c| c.winner.found.into_iter().take(take).map(|(k, _)| k).collect()))
}

/// Filter `filter` as the reference server writes it back after parsing it, each `$expr` optimised.
pub(crate) fn parsed_filter(
    filter: &Document,
    vars: Option<&Document>,
) -> Result<Document, CommandError> {
    let filter = teseladb_exec::expr::optimize::optimize_filter(filter, vars).map_err(from_mql)?;
    parsed_of_optimized(&filter)
}

/// [`parsed_filter`] of a filter whose `$expr`s are already optimised.
pub(crate) fn parsed_of_optimized(filter: &Document) -> Result<Document, CommandError> {
    let bytes = super::query::raw_bytes(filter)?;
    let raw = RawDoc::from_bytes_with(&bytes, crate::msg::command_limits())?;
    let f = teseladb_mql::Filter::parse(raw, teseladb_mql::FilterUse::Query).map_err(from_mql)?;
    Ok(f.parsed_query())
}

/// Where a read leaves what its plans' trial learned (010 FR-002): the node, the collection
/// and `createdFromQuery` with the read's shape.
pub(crate) struct CacheNote<'a> {
    /// The node.
    pub shared: &'a super::Shared,
    /// The collection.
    pub ns: &'a teseladb_meta::catalog::Namespace,
    /// `createdFromQuery`.
    pub from: Document,
    /// The read's shape.
    pub shape: String,
}

/// The documents a read of `coll` finds through the index plan that wins, in its order; `None`
/// when the collection scan wins or no index serves (the caller scans). When plans competed, the
/// node's plan cache learns of it (`note`).
pub(crate) fn planned_documents<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    read: &ReadPlan<'_>,
    note: CacheNote<'_>,
) -> Result<Option<Vec<Vec<u8>>>, CommandError> {
    Ok(planned_keyed(backend, coll, read, note)?.map(|(docs, _, _)| docs))
}

/// [`planned_documents`] with the index key each document was found by, when `read` wants them
/// ([`ReadPlan::index_keys`]; empty otherwise).
pub(crate) fn planned_keyed<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    read: &ReadPlan<'_>,
    note: CacheNote<'_>,
) -> Result<Option<Planned>, CommandError> {
    Ok(planned_resumable(backend, coll, read, note)?.map(|(p, _)| p))
}

/// [`planned_keyed`], with where the plan's scan goes on when it stopped at the read's batch
/// ([`ReadPlan::batch`], 010 FR-035).
pub(crate) fn planned_resumable<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    read: &ReadPlan<'_>,
    note: CacheNote<'_>,
) -> Result<Option<(Planned, Option<Resume>)>, CommandError> {
    let indexes = plan_indexes(backend, coll)?;
    let ns = super::names::full(note.ns);
    let started = backend.now_micros();
    if indexes.is_empty() {
        let planning = backend.now_micros().saturating_sub(started);
        let shown = Shown { ns: note.ns.clone(), shape: note.shape, parsed: read.parsed.clone() };
        backend.note_plan_lazy(shown.pending(Vec::new(), None, planning));
        return Ok(None);
    }
    // A hinted read plans nothing and never takes the cached plan (measured).
    let catalog = super::plan_cache::catalog_signature(coll, &indexes);
    let cached = match read.hint {
        Some(_) => None,
        None => super::lock(note.shared).plan_cache.cached(&ns, &note.shape, &catalog),
    };
    // The entry keeps the plan of the read that learned it, with that read's values: the plan
    // runs with the bounds and residual this read gives it, or the read plans from scratch.
    let outcome = match cached
        .and_then(|(access, works)| Some((rebound(&access, &indexes, read)?, works)))
    {
        Some((access, works)) => Some(cached_run(backend, coll, &indexes, read, access, works)?),
        None => None,
    };
    let (chosen, from_cache, replanned) = match outcome {
        Some(Cached::Kept(c)) => (Some(*c), true, None),
        Some(Cached::Replan(expected, reached)) => {
            // The cached plan worked too much: its entry goes, the plans compete again and
            // what they learn is not kept (measured).
            super::lock(note.shared).plan_cache.clear(&ns, Some(&note.shape));
            let reason = format!(
                "cached plan was less efficient than expected: expected trial execution to \
                 take {expected} works but it took at least {reached} works"
            );
            (choose(backend, coll, &indexes, read)?, false, Some(reason))
        }
        None => (choose(backend, coll, &indexes, read)?, false, None),
    };
    let Some(mut chosen) = chosen else {
        let planning = backend.now_micros().saturating_sub(started);
        let shown = Shown { ns: note.ns.clone(), shape: note.shape, parsed: read.parsed.clone() };
        backend.note_plan_lazy(shown.pending(indexes, None, planning));
        return Ok(None);
    };
    let now = i64::try_from(backend.wall_ms()).unwrap_or(i64::MAX);
    let usage = &super::hot::of(note.shared).index_usage;
    for name in scanned(&indexes, &chosen.winner.access) {
        usage.used(&ns, &name, now);
    }
    let shape = note.shape.clone();
    // A replanned read leaves no entry (measured).
    if replanned.is_none()
        && let Some(mut learned) = super::explain::learned(
            note.ns,
            read.parsed,
            &indexes,
            &chosen,
            (note.from, note.shape),
        )
    {
        learned.catalog = catalog;
        let digits = super::plan_hash::indexability(read.parsed, &key_indexes(&indexes), None);
        learned.key = super::plan_hash::cache_key_hash(&shape, &digits);
        let now = i64::try_from(backend.now_ms()).unwrap_or(i64::MAX);
        super::lock(note.shared).plan_cache.learn(&ns, learned, now);
    }
    let resume = match (chosen.winner.resume.take(), &chosen.winner.access) {
        (Some(at), Access::Index(s)) => {
            let given = std::mem::take(&mut chosen.winner.given);
            Some(Resume { scan: s.clone(), index: indexes[s.index].entry.id, at, given })
        }
        _ => None,
    };
    // The documents go to the caller; the report keeps how many there were.
    let found = std::mem::take(&mut chosen.winner.found);
    chosen.winner.found = vec![(Vec::new(), Vec::new()); found.len()];
    let keys = std::mem::take(&mut chosen.winner.index_keys);
    let in_order = super::explain::sorted(&chosen.winner);
    let ran = Box::new((chosen, from_cache, replanned));
    let shown = Shown { ns: note.ns.clone(), shape, parsed: read.parsed.clone() };
    let planning = ran.0.planning_micros;
    backend.note_plan_lazy(shown.pending(indexes, Some(ran), planning));
    Ok(Some(((found.into_iter().map(|(_, d)| d).collect(), keys, in_order), resume)))
}

/// What a read's plan report shows, kept to build it when something reads it ([`Shown::pending`]).
struct Shown {
    ns: teseladb_meta::catalog::Namespace,
    /// The read's shape, which its hashes come from.
    shape: String,
    /// The read's filter as the reference server writes it back after parsing it.
    parsed: Document,
}

impl Shown {
    /// The report of a read planned with `indexes` in `planning` microseconds, whose plan `ran`
    /// won (with whether it came from the cache and why it was planned again), or none (a
    /// collection scan), built when something reads it: its shape's hashes, its filter, the
    /// plan and the planning time.
    fn pending(
        self,
        indexes: Vec<PlanIndex>,
        ran: Option<Box<(Chosen, bool, Option<String>)>>,
        planning: u64,
    ) -> crate::ops::PendingPlan {
        crate::ops::PendingPlan::new(move || {
            let hash = super::plan_hash::shape_hash(&self.shape);
            let digits = super::plan_hash::indexability(&self.parsed, &key_indexes(&indexes), None);
            let mut d = Document::new()
                .with("planCacheShapeHash", hash.clone())
                .with("queryHash", hash)
                .with("planCacheKey", super::plan_hash::cache_key_hash(&self.shape, &digits))
                .with("filter", self.parsed.clone());
            if let Some(ran) = &ran {
                let (chosen, from_cache, replanned) = &**ran;
                let plan =
                    super::explain::plan_report(&self.ns, &self.parsed, &indexes, &chosen.winner)
                        .with(MULTI_PLANNED, !chosen.others.is_empty())
                        .with(FROM_CACHE, *from_cache)
                        .with(REPLANNED, replanned.clone().map_or(Value::Null, Value::from))
                        .with(SORT_SERVED, super::explain::sorted(&chosen.winner));
                for (k, v) in plan.iter() {
                    d.push(k, v.clone());
                }
            }
            d.push(PLANNING_TIME, i64::try_from(planning).unwrap_or(i64::MAX));
            d
        })
    }
}

/// The plan of `read` with the shape of `cached`: the candidate of this read that scans the same
/// indexes the same way, with this read's bounds and residual; `None` when none does.
fn rebound(cached: &Access, indexes: &[PlanIndex], read: &ReadPlan<'_>) -> Option<Access> {
    let metas: Vec<IndexMeta> = indexes.iter().map(|i| i.meta.clone()).collect();
    let request = Request {
        parsed: Some(read.parsed),
        sort: &read.sort,
        hint: read.hint,
        intersect: read.intersect,
    };
    candidates(&request, &metas).into_iter().find(|a| same_shape(a, cached))
}

/// Whether two plans scan the same indexes the same way, whatever their values.
fn same_shape(a: &Access, b: &Access) -> bool {
    let scans = |x: &[IndexScan], y: &[IndexScan]| {
        x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_scan(x, y))
    };
    match (a, b) {
        (Access::Collscan, Access::Collscan) => true,
        (Access::Index(x), Access::Index(y)) => same_scan(x, y),
        (Access::Or(x), Access::Or(y)) => scans(x, y),
        (Access::AndHash { scans: x, .. }, Access::AndHash { scans: y, .. }) => scans(x, y),
        _ => false,
    }
}

fn same_scan(a: &IndexScan, b: &IndexScan) -> bool {
    a.index == b.index
        && a.backward == b.backward
        && a.sorts == b.sorts
        && a.assigned == b.assigned
        && a.preds == b.preds
        && a.bounds.iter().map(|(f, _)| f).eq(b.bounds.iter().map(|(f, _)| f))
}

/// What became of the plan the cache holds for a read.
enum Cached {
    /// It gave a batch or ended within [`EVICTION_RATIO`] times its entry's works: its run.
    Kept(Box<Chosen>),
    /// It did not: the works its entry expected and those it reached, after which the reference
    /// server plans again (`replanReason`).
    Replan(u64, u64),
}

/// The run of `access`, the plan the cache holds for `read`, whose entry's trial worked `works`,
/// as the reference server's cached plan runs: a trial of [`EVICTION_RATIO`] times those works that
/// keeps the plan when it gives a batch or ends.
fn cached_run<B: Backend + ?Sized>(
    backend: &mut B,
    coll: &CollectionEntry,
    indexes: &[PlanIndex],
    read: &ReadPlan<'_>,
    access: Access,
    works: u64,
) -> Result<Cached, CommandError> {
    let started = backend.now_micros();
    let limit = works.saturating_mul(EVICTION_RATIO).max(1);
    let trial = run(backend, coll, indexes, read, access.clone(), Some(limit))?;
    let winner = if trial.trial.eof {
        trial
    } else if trial.trial.advanced >= trial_results(read) {
        run(backend, coll, indexes, read, access, None)?
    } else {
        return Ok(Cached::Replan(works, limit));
    };
    let planning_micros = backend.now_micros().saturating_sub(started);
    Ok(Cached::Kept(Box::new(Chosen { winner, others: Vec::new(), planning_micros })))
}

/// The documents a plan found, in order, and the index key of each when the read wants them.
pub(crate) type Planned = (Vec<Vec<u8>>, Vec<Option<Document>>, bool);

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn scan(index: usize, field: &str, at: i32) -> IndexScan {
        let v = Value::Int32(at);
        let bound = Bound { low: v.clone(), low_inclusive: true, high: v, high_inclusive: true };
        IndexScan {
            index,
            bounds: vec![(field.to_owned(), vec![bound])],
            backward: false,
            residual: None,
            sorts: false,
            assigned: 1,
            preds: vec![0],
        }
    }

    #[test]
    fn the_shape_of_a_plan_is_its_indexes_and_their_use_not_its_values() {
        assert!(same_shape(&Access::Collscan, &Access::Collscan));
        assert!(same_shape(&Access::Index(scan(1, "a", 1)), &Access::Index(scan(1, "a", 2))));
        assert!(!same_shape(&Access::Index(scan(1, "a", 1)), &Access::Index(scan(2, "a", 1))));
        assert!(!same_shape(&Access::Index(scan(1, "a", 1)), &Access::Index(scan(1, "b", 1))));
        let backward = IndexScan { backward: true, ..scan(1, "a", 1) };
        assert!(!same_shape(&Access::Index(backward), &Access::Index(scan(1, "a", 1))));
        let or = |x, y| Access::Or(vec![scan(1, "a", x), scan(2, "b", y)]);
        assert!(same_shape(&or(1, 2), &or(3, 4)));
        assert!(!same_shape(&or(1, 2), &Access::Or(vec![scan(1, "a", 1)])));
        let hash =
            |x| Access::AndHash { scans: vec![scan(1, "a", x), scan(2, "b", x)], filter: None };
        assert!(same_shape(&hash(1), &hash(2)));
        assert!(!same_shape(&hash(1), &or(1, 1)));
        assert!(!same_shape(&Access::Collscan, &Access::Index(scan(1, "a", 1))));
    }

    fn stats_of(fields: &[(&str, Vec<Value>)]) -> RangeStats {
        RangeStats {
            documents: 10_000,
            fields: fields
                .iter()
                .map(|(f, v)| ((*f).to_owned(), teseladb_plan::stats::FieldStats::build(v.clone())))
                .collect(),
        }
    }

    fn meta(name: &str, field: &str) -> IndexMeta {
        IndexMeta {
            name: name.into(),
            key: vec![(field.into(), 1)],
            multikey: false,
            plannable: true,
        }
    }

    #[test]
    fn statistics_pick_a_plan_far_cheaper_than_the_others_without_a_trial() {
        // `a` is unique, `b` holds one value: `{a: 1, b: 1}` reads one key by `a`.
        let a: Vec<Value> = (0..10_000).map(Value::Int32).collect();
        let b: Vec<Value> = std::iter::repeat_n(Value::Int32(1), 10_000).collect();
        let stats = stats_of(&[("a", a), ("b", b)]);
        let metas = [meta("a_1", "a"), meta("b_1", "b")];
        let plans = vec![Access::Index(scan(0, "a", 1)), Access::Index(scan(1, "b", 1))];
        let kept = by_estimate(plans.clone(), Some(&stats), &metas, &[]);
        assert_eq!(kept, vec![plans[0].clone()]);
    }

    #[test]
    fn a_scan_the_ranges_run_wins_over_an_index_that_would_fetch_a_quarter() {
        // `g` holds four values, a quarter of the documents each, and `u` is unique (002 runs
        // p51 and p52: an aggregation by `g` fetched 12,500 documents one by one, 130-180 ms,
        // where the scan of its collection through the ranges took 50).
        let g: Vec<Value> = (0..10_000).map(|i| Value::Int32(i % 4)).collect();
        let u: Vec<Value> = (0..10_000).map(Value::Int32).collect();
        let stats = stats_of(&[("g", g), ("u", u)]);
        let metas = [meta("g_1", "g"), meta("u_1", "u")];
        let by_g = Access::Index(scan(0, "g", 1));
        assert!(stats.pushed_scan_wins(std::slice::from_ref(&by_g), &metas));
        // A value no document holds, or one document in ten thousand: the index.
        assert!(!stats.pushed_scan_wins(&[Access::Index(scan(0, "g", 9))], &metas));
        let by_u = Access::Index(scan(1, "u", 7));
        assert!(!stats.pushed_scan_wins(std::slice::from_ref(&by_u), &metas));
        // One cheap plan among them keeps the indexes; so does a field with no statistics, and
        // a read with no plan at all.
        assert!(!stats.pushed_scan_wins(&[by_g, by_u], &metas));
        assert!(!stats.pushed_scan_wins(&[Access::Index(scan(0, "c", 1))], &metas));
        assert!(!stats.pushed_scan_wins(&[], &metas));
    }

    #[test]
    fn plans_within_twice_each_other_or_without_statistics_all_run_the_trial() {
        let a: Vec<Value> = (0..10_000).map(|i| Value::Int32(i % 100)).collect();
        let stats = stats_of(&[("a", a.clone()), ("b", a)]);
        let metas = [meta("a_1", "a"), meta("b_1", "b")];
        let plans = vec![Access::Index(scan(0, "a", 1)), Access::Index(scan(1, "b", 1))];
        assert_eq!(by_estimate(plans.clone(), Some(&stats), &metas, &[]), plans);
        // No statistics at all, or none for `c`: every plan.
        assert_eq!(by_estimate(plans.clone(), None, &metas, &[]), plans);
        let with_c = vec![plans[0].clone(), Access::Index(scan(1, "c", 1))];
        assert_eq!(by_estimate(with_c.clone(), Some(&stats), &metas, &[]), with_c);
    }
}
