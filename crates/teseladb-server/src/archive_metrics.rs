//! The cold tier's figures of the node (025 FR-086): what its archive job did since the node
//! started. They carry no name of an object and no credential of the store.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_bson::Document;

use crate::archive_job::PassReport;

/// The figures, in the order of [`PassReport`]'s fields.
static FIGURES: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// The names the figures go by.
pub const NAMES: [&str; 11] = [
    "freezes",
    "filesWritten",
    "rowsWritten",
    "bytesWritten",
    "releases",
    "entriesRemoved",
    "garbageDeleted",
    "windowsCleaned",
    "windowsWaitingForIntents",
    "storeErrors",
    "droppedObjectsDeleted",
];

fn values(r: &PassReport) -> [u64; 11] {
    [
        r.frozen,
        r.files,
        r.rows,
        r.bytes,
        r.released,
        r.removed,
        r.garbage,
        r.cleaned,
        r.waited,
        r.store_errors,
        r.dropped,
    ]
}

/// Records the job's totals since the node started.
pub fn record(total: &PassReport) {
    for (slot, v) in FIGURES.iter().zip(values(total)) {
        slot.store(v, Ordering::Relaxed);
    }
}

/// The last failure of a pass, without any credential (the store's errors carry none).
static LAST_ERROR: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Records the last failure of a pass.
pub fn record_error(e: &str) {
    if let Ok(mut last) = LAST_ERROR.lock() {
        e.clone_into(&mut last);
    }
}

/// The stored documents the archive's passes skipped because they do not read as documents (`corruptSkipped`).
static CORRUPT_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// A stored document of collection `collection` at `key` that does not read as a document, with `error`: counted
/// in `corruptSkipped` and logged at warn with the collection and the key; the pass goes on without it.
pub fn corrupt_skipped(collection: u32, key: &[u8], error: &dyn std::fmt::Display) {
    CORRUPT_SKIPPED.fetch_add(1, Ordering::Relaxed);
    let key: String = key.iter().map(|b| format!("{b:02x}")).collect();
    let what = format!(
        "An archive pass skipped a stored document that does not read (collection {collection}, key {key})"
    );
    crate::log::defer_failure(crate::log::Level::Warn, &what, error);
}

/// The stored documents skipped as unreadable since the node started.
#[must_use]
pub fn corrupt_skipped_count() -> u64 {
    CORRUPT_SKIPPED.load(Ordering::Relaxed)
}

/// The figures as a document, by [`NAMES`], `corruptSkipped`, and `lastError` once a pass failed.
pub fn document() -> Document {
    let mut d = Document::new();
    for (name, slot) in NAMES.iter().zip(&FIGURES) {
        d = d.with(*name, i64::try_from(slot.load(Ordering::Relaxed)).unwrap_or(i64::MAX));
    }
    d = d.with("corruptSkipped", i64::try_from(corrupt_skipped_count()).unwrap_or(i64::MAX));
    match LAST_ERROR.lock().map(|e| e.clone()) {
        Ok(e) if !e.is_empty() => d.with("lastError", e),
        _ => d,
    }
}

/// The kinds of request to the object store, as the metrics label them (`op`).
pub const OPS: [&str; 9] = [
    "put",
    "get",
    "head",
    "list",
    "delete",
    "create_upload",
    "upload_part",
    "complete_upload",
    "abort_upload",
];

/// The upper bounds, in microseconds, of the buckets of the requests' durations.
const MICROS_BOUNDS: [u64; 6] = [1_000, 10_000, 100_000, 1_000_000, 10_000_000, 60_000_000];

/// Requests by kind and result (`ok`, `error`).
static REQUESTS: [[AtomicU64; 2]; 9] = [const { [const { AtomicU64::new(0) }; 2] }; 9];
/// Requests by kind and duration bucket (the last one: past every bound).
static MICROS: [[AtomicU64; 7]; 9] = [const { [const { AtomicU64::new(0) }; 7] }; 9];
/// The microseconds of the requests by kind.
static MICROS_SUM: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// The kind of `op`: its place in [`OPS`].
#[must_use]
pub fn op_kind(op: &teseladb_objstore::client::Op) -> usize {
    use teseladb_objstore::client::Op;
    match op {
        Op::Put { .. } => 0,
        Op::Get { .. } => 1,
        Op::Head { .. } => 2,
        Op::List { .. } => 3,
        Op::Delete { .. } => 4,
        Op::CreateUpload { .. } => 5,
        Op::UploadPart { .. } => 6,
        Op::CompleteUpload { .. } => 7,
        Op::AbortUpload { .. } => 8,
    }
}

/// Counts a request of kind `kind` ([`op_kind`]) that took `took`.
pub fn note_request(kind: usize, ok: bool, took: std::time::Duration) {
    let Some(results) = REQUESTS.get(kind) else { return };
    results[usize::from(!ok)].fetch_add(1, Ordering::Relaxed);
    let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
    let bucket = MICROS_BOUNDS.iter().position(|b| micros <= *b).unwrap_or(MICROS_BOUNDS.len());
    MICROS[kind][bucket].fetch_add(1, Ordering::Relaxed);
    MICROS_SUM[kind].fetch_add(micros, Ordering::Relaxed);
}

/// Writes refused below a release cut, by collection number.
static FROZEN_WRITES: std::sync::Mutex<std::collections::BTreeMap<u32, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Whether `e` is the refusal of a write below a release cut (`IllegalOperation`, 20, with the
/// range's message).
#[must_use]
pub fn is_frozen(e: &teseladb_wire::error::CommandError) -> bool {
    e.code.code == teseladb_range::archive::FROZEN_CODE
        && e.errmsg == teseladb_range::archive::FROZEN_MESSAGE
}

/// Whether `e`, a range's answer to a transaction's intents or one-phase commit, is the refusal
/// of a write below a release cut ([`teseladb_range::archive::frozen_refusal`]), read without
/// making the refusal's text.
#[must_use]
pub fn is_frozen_range(e: &teseladb_range::host::RangeError) -> bool {
    let teseladb_range::host::RangeError::Mutation(m) = e else { return false };
    m.0.strip_suffix(teseladb_range::archive::FROZEN_MESSAGE)
        .and_then(|head| head.strip_suffix('\u{0}'))
        .is_some_and(|code| code.parse::<i32>() == Ok(teseladb_range::archive::FROZEN_CODE))
}

/// Counts a write refused below a release cut, of the collection of its first key `key`.
pub fn note_frozen_write(key: &[u8]) {
    if let Some(collection) = teseladb_keys::space::collection_id_of(key) {
        note_frozen_in(collection);
    }
}

/// Counts a write refused below a release cut of collection number `collection`: a plain
/// write, or a transaction's intents or one-phase commit (025 FR-086).
pub fn note_frozen_in(collection: u32) {
    if let Ok(mut m) = FROZEN_WRITES.lock() {
        *m.entry(collection).or_insert(0) += 1;
    }
}

/// The writes refused below a release cut that this node counted for collection `collection`.
#[must_use]
pub fn frozen_writes_of(collection: u32) -> u64 {
    FROZEN_WRITES.lock().map(|m| m.get(&collection).copied().unwrap_or(0)).unwrap_or(0)
}

/// The writes refused below a release cut that this node counted, of every collection.
#[must_use]
pub fn frozen_writes_total() -> u64 {
    FROZEN_WRITES.lock().map(|m| m.values().sum()).unwrap_or(0)
}

/// The most collections the per-collection series name (those with the most archived bytes):
/// the cardinality limit of the per-collection metrics.
pub const MOST_COLLECTIONS: usize = 100;

/// One collection's archive figures: its label, files, bytes, rows, released bytes and refused
/// writes.
type CollectionFigures = (String, u64, u64, u64, u64, u64);

/// The archive figures of the collections of `routes`' catalog with a manifest, by bytes, at most
/// [`MOST_COLLECTIONS`].
fn collections(routes: &crate::routes::SharedRoutes) -> Vec<CollectionFigures> {
    let Some(catalog) = routes.catalog() else { return Vec::new() };
    let frozen = FROZEN_WRITES.lock().map(|m| m.clone()).unwrap_or_default();
    let mut out: Vec<CollectionFigures> = catalog
        .collections
        .iter()
        .filter_map(|(ns, c)| {
            let s = catalog.archive_of(c.id)?;
            let rows = s.entries.values().map(|e| e.rows).sum();
            let released = s.entries.values().filter(|e| e.released).map(|e| e.bytes).sum();
            let refused = frozen.get(&c.id).copied().unwrap_or(0);
            let name = crate::tenant_limits::label(&format!("{}.{}", ns.db, ns.coll));
            Some((name, s.files(), s.bytes(), rows, released, refused))
        })
        .collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    out.truncate(MOST_COLLECTIONS);
    out
}

/// The cold tier's series for Prometheus (`contracts/options-metrics.md`): the job's figures,
/// each collection's archive and refused writes, and the object store's requests. No series
/// carries an object's name, a value or a credential.
pub fn prometheus(routes: &crate::routes::SharedRoutes, out: &mut String) {
    use std::fmt::Write as _;
    let name = "teseladb_archive_job_total";
    let _ = writeln!(out, "# HELP {name} What the node's archive job did since it started.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (figure, slot) in NAMES.iter().zip(&FIGURES) {
        let _ = writeln!(out, "{name}{{figure=\"{figure}\"}} {}", slot.load(Ordering::Relaxed));
    }
    let series: [(&str, &str, &str); 5] = [
        ("teseladb_archive_files", "gauge", "Files of the collection's archive."),
        ("teseladb_archive_bytes", "gauge", "Bytes of the collection's archive."),
        ("teseladb_archive_rows_total", "counter", "Rows archived of the collection."),
        (
            "teseladb_archive_released_bytes_total",
            "counter",
            "Bytes of the collection's files released from local storage.",
        ),
        (
            "teseladb_archive_frozen_writes_total",
            "counter",
            "Writes of the collection this node saw refused below its release cut.",
        ),
    ];
    let rows = collections(routes);
    for (i, (name, kind, help)) in series.iter().enumerate() {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for (coll, files, bytes, archived, released, refused) in &rows {
            let value = [files, bytes, archived, released, refused][i];
            let _ = writeln!(out, "{name}{{collection=\"{coll}\"}} {value}");
        }
    }
    let name = "teseladb_objstore_requests_total";
    let _ = writeln!(out, "# HELP {name} Requests to the archive's object store.");
    let _ = writeln!(out, "# TYPE {name} counter");
    for (op, results) in OPS.iter().zip(&REQUESTS) {
        for (result, n) in ["ok", "error"].iter().zip(results) {
            let n = n.load(Ordering::Relaxed);
            let _ = writeln!(out, "{name}{{op=\"{op}\",result=\"{result}\"}} {n}");
        }
    }
    let name = "teseladb_objstore_request_micros";
    let _ = writeln!(out, "# HELP {name} How long the requests to the object store took.");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for (kind, op) in OPS.iter().enumerate() {
        let mut seen = 0_u64;
        for (i, slot) in MICROS[kind].iter().enumerate() {
            seen += slot.load(Ordering::Relaxed);
            let le = MICROS_BOUNDS.get(i).map_or("+Inf".to_owned(), u64::to_string);
            let _ = writeln!(out, "{name}_bucket{{op=\"{op}\",le=\"{le}\"}} {seen}");
        }
        let sum = MICROS_SUM[kind].load(Ordering::Relaxed);
        let _ = writeln!(out, "{name}_sum{{op=\"{op}\"}} {sum}");
        let _ = writeln!(out, "{name}_count{{op=\"{op}\"}} {seen}");
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_store_s_requests_are_counted_by_kind_result_and_duration() {
        let get = op_kind(&teseladb_objstore::client::Op::Get { key: "k".into(), range: None });
        note_request(get, true, std::time::Duration::from_millis(5));
        note_request(get, false, std::time::Duration::from_secs(120));
        let routes = crate::routes::SharedRoutes::default();
        let mut out = String::new();
        prometheus(&routes, &mut out);
        assert!(
            out.contains("teseladb_objstore_requests_total{op=\"get\",result=\"ok\"} "),
            "{out}"
        );
        assert!(out.contains("teseladb_objstore_request_micros_bucket{op=\"get\",le=\"10000\"} "));
        assert!(out.contains("teseladb_objstore_request_micros_bucket{op=\"get\",le=\"+Inf\"} "));
        assert!(out.contains("teseladb_archive_job_total{figure=\"droppedObjectsDeleted\"} "));
        assert!(!out.contains("\"k\""), "no object name in a series");
    }

    #[test]
    fn a_refusal_below_the_cut_is_told_from_other_errors() {
        let frozen = teseladb_wire::error::CommandError::from_mutation(
            &teseladb_range::archive::frozen_refusal(),
        );
        assert!(is_frozen(&frozen));
        let other = teseladb_wire::error::CommandError::new(
            teseladb_wire::error::INTERNAL_ERROR,
            teseladb_range::archive::FROZEN_MESSAGE,
        );
        assert!(!is_frozen(&other));
    }

    /// A transaction's intents or one-phase commit refused below the cut come back from the range
    /// as its mutation refusal, which counts by collection as a plain write's does (025 FR-086).
    #[test]
    fn a_range_s_refusal_of_intents_below_the_cut_is_told_and_counted() {
        use teseladb_range::host::{MutationError, RangeError};
        assert!(is_frozen_range(&RangeError::Mutation(teseladb_range::archive::frozen_refusal())));
        let other_code = format!("72\u{0}{}", teseladb_range::archive::FROZEN_MESSAGE);
        assert!(!is_frozen_range(&RangeError::Mutation(MutationError(other_code))));
        assert!(!is_frozen_range(&RangeError::Mutation(MutationError("20\u{0}other".into()))));
        assert!(!is_frozen_range(&RangeError::Fenced));
        // A collection number no other test of this process counts.
        let collection = 4_000_123;
        let before = frozen_writes_total();
        note_frozen_in(collection);
        note_frozen_in(collection);
        assert_eq!(frozen_writes_of(collection), 2);
        assert!(frozen_writes_total() >= before + 2);
    }

    #[test]
    fn the_job_totals_are_shown_by_name() {
        record(&PassReport { files: 2, rows: 7, bytes: 900, ..PassReport::default() });
        let d = document();
        assert_eq!(d.get("filesWritten"), Some(&teseladb_bson::Value::Int64(2)));
        assert_eq!(d.get("rowsWritten"), Some(&teseladb_bson::Value::Int64(7)));
        // The figures by name and the count of the documents skipped as unreadable.
        assert_eq!(d.len(), NAMES.len() + 1);
    }

    #[test]
    fn a_stored_document_that_does_not_read_is_counted_in_corrupt_skipped() {
        let before = corrupt_skipped_count();
        corrupt_skipped(7, &[0x01, 0xab], &"the document ends early");
        assert!(corrupt_skipped_count() > before);
        let shown = document().get("corruptSkipped").cloned();
        assert!(matches!(shown, Some(teseladb_bson::Value::Int64(n)) if n >= 1), "{shown:?}");
    }
}
