//! The cold tier's figures of the node (025 FR-086): what its archive job did since the node
//! started. They carry no name of an object and no credential of the store.

use std::sync::atomic::{AtomicU64, Ordering};

use teseladb_bson::Document;

use crate::archive_job::PassReport;

/// The figures, in the order of [`PassReport`]'s fields.
static FIGURES: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The names the figures go by.
pub const NAMES: [&str; 10] = [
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
];

fn values(r: &PassReport) -> [u64; 10] {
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

/// The figures as a document, by [`NAMES`], and `lastError` once a pass failed.
pub fn document() -> Document {
    let mut d = Document::new();
    for (name, slot) in NAMES.iter().zip(&FIGURES) {
        d = d.with(*name, i64::try_from(slot.load(Ordering::Relaxed)).unwrap_or(i64::MAX));
    }
    match LAST_ERROR.lock().map(|e| e.clone()) {
        Ok(e) if !e.is_empty() => d.with("lastError", e),
        _ => d,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_job_totals_are_shown_by_name() {
        record(&PassReport { files: 2, rows: 7, bytes: 900, ..PassReport::default() });
        let d = document();
        assert_eq!(d.get("filesWritten"), Some(&teseladb_bson::Value::Int64(2)));
        assert_eq!(d.get("rowsWritten"), Some(&teseladb_bson::Value::Int64(7)));
        assert_eq!(d.len(), NAMES.len());
    }
}
