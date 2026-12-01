//! The cleanup of the index entries of released windows (025 FR-065, T156, contracts/archive.md,
//! «El borrado físico llega después y empieza por los índices», steps 1 to 4).
//!
//! A compaction sees an index entry alone and cannot know its document is released, and once it
//! drops the documents nobody can compute their index keys. So the owner of a range's archive job,
//! before a window reaches the range's LSM:
//!
//! 1. waits until the range's GC threshold passes the window's `Release`, then reads the window's
//!    span at that threshold and keeps the documents the range hides there
//!    (`Archive::hides`, the predicate of the compaction);
//! 2. computes the keys of each index of the collection (ready or being built) with the delete
//!    path's own function (`mutation::delete_entry_keys`), and deletes them with ordinary writes
//!    (`DocMutation::Erase`, unlogged: no oplog entry; index keys are no data keys, so no change
//!    event), in batches, at marks above the threshold. The cut refuses only documents, so these
//!    deletes pass;
//! 3. proposes `ClearedIndexes`: from it the window reaches the compaction.
//!
//! A new owner does it again: deleting an entry that is not there changes nothing. Step 4 (an
//! index read that meets an entry of a hidden document treats it as no match) is the reads' part
//! (`archive_read`).

use teseladb_meta::catalog::{CollectionEntry, Namespace};
use teseladb_range::archive::{Released, Span};
use teseladb_range::command::Command;
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::crud::{Writer, index_rules, rules_of};
use teseladb_wire::commands::mutation::{Bound, DocMutation, delete_entry_keys};
use teseladb_wire::error::CommandError;

use crate::backend::ServerBackend;

/// The documents a read of the window takes at a time.
const SCAN_BATCH: usize = 1_000;
/// The most index keys one delete carries: well under the bound of a range's command.
const ERASE_BATCH: usize = 4_096;

/// What a cleanup did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// Windows whose index entries were deleted and `ClearedIndexes` proposed.
    pub windows: u64,
    /// Documents of those windows.
    pub documents: u64,
    /// Index keys deleted.
    pub keys: u64,
}

/// The windows of `span` the range released whose entries are still to be cleaned once its GC
/// threshold `gc` passed their `Release`.
pub fn due<'a>(
    frozen: &'a [teseladb_range::archive::Frozen],
    span: &Span,
    gc: teseladb_hlc::Hlc,
) -> Vec<&'a Released> {
    frozen
        .iter()
        .filter(|f| &f.span == span)
        .flat_map(|f| f.released.iter())
        .filter(|r| !r.indexes_cleared && r.mark <= gc)
        .collect()
}

/// Cleans the index entries of every window of `span` (the documents of collection `coll` in
/// one range) that is due, and proposes `ClearedIndexes` for each.
///
/// # Errors
///
/// The ranges' and the writes' errors: the window is cleaned again at the next pass.
pub fn clean(
    backend: &mut ServerBackend,
    (ns, coll): (&Namespace, &CollectionEntry),
    span: &Span,
) -> Result<Cleaned, CommandError> {
    let mut done = Cleaned::default();
    let ra = backend.range_archive(&span.0)?;
    let windows: Vec<Released> =
        due(ra.archive.frozen(), span, ra.gc).into_iter().cloned().collect();
    if windows.is_empty() {
        return Ok(done);
    }
    let indexes = index_rules(backend, coll)?;
    let mut rules = rules_of(ns, coll, true, None, indexes)?;
    rules.unlogged = true;
    for w in windows {
        let (documents, keys) = clean_window(backend, &rules, (&ra.archive, &w), ra.gc, coll.id)?;
        let cmd = Command::ClearedIndexes {
            start: span.0.clone(),
            end: span.1.clone(),
            from: w.span.0.clone(),
            to: w.span.1.clone(),
            low: w.low,
            high: w.high,
        };
        backend.archive_command(&span.0, &cmd)?;
        done.windows += 1;
        done.documents += documents;
        done.keys += keys;
    }
    Ok(done)
}

/// The document of a value a scan gave, read as every reader of stored documents reads it (003 FR-021,
/// `teseladb_keys::stored`): its BSON, with or without the table of its fields after it. The scans of the archive's
/// passes strip the table today; a value that still carries it (a scan that keeps the stored form) reads the same,
/// where `RawDoc::from_bytes` would refuse it and the pass would count every document as corrupt.
///
/// # Errors
///
/// A value whose BSON does not hold.
pub(crate) fn stored_document(
    value: &[u8],
) -> Result<teseladb_bson::RawDoc<'_>, teseladb_bson::BsonError> {
    teseladb_keys::stored::raw(value)
}

/// Deletes the index entries of the documents of window `w` hidden at the GC threshold `gc`:
/// how many documents and keys.
fn clean_window(
    backend: &mut ServerBackend,
    rules: &teseladb_wire::commands::mutation::Rules,
    (archive, w): (&teseladb_range::archive::Archive, &Released),
    gc: teseladb_hlc::Hlc,
    collection: u32,
) -> Result<(u64, u64), CommandError> {
    let field = archive.cut_of(&w.span.0).map(|(f, _)| f.to_owned()).unwrap_or_default();
    let (mut documents, mut pending): (u64, Vec<Vec<u8>>) = (0, Vec::new());
    let mut keys = 0;
    let mut from = w.span.0.clone();
    let mut writer = Writer::internal();
    loop {
        let rows = backend.scan_at_mark((&from, &w.span.1), gc, SCAN_BATCH)?;
        let Some((last, _)) = rows.last() else { break };
        from = [last.as_slice(), &[0]].concat();
        let full = rows.len() == SCAN_BATCH;
        for (key, doc) in rows {
            // A stored document that does not read as one keeps its index entries: it is counted and logged, and
            // the pass goes on with the others.
            let date = match stored_document(&doc) {
                Ok(d) => teseladb_range::archive::date_of(d, &field),
                Err(e) => {
                    crate::archive_metrics::corrupt_skipped(collection, &key, &e);
                    continue;
                }
            };
            if !date.is_some_and(|at| archive.hides(&key, at, gc)) {
                continue;
            }
            documents += 1;
            pending.extend(delete_entry_keys(rules, &key, &doc)?);
            if pending.len() >= ERASE_BATCH {
                keys += erase(backend, &mut writer, rules, std::mem::take(&mut pending))?;
            }
        }
        if !full {
            break;
        }
    }
    keys += erase(backend, &mut writer, rules, pending)?;
    Ok((documents, keys))
}

/// Deletes `keys` (index entries) in one write.
fn erase(
    backend: &mut ServerBackend,
    writer: &mut Writer,
    rules: &teseladb_wire::commands::mutation::Rules,
    mut keys: Vec<Vec<u8>>,
) -> Result<u64, CommandError> {
    if keys.is_empty() {
        return Ok(0);
    }
    keys.sort();
    keys.dedup();
    let n = keys.len() as u64;
    let mutation = DocMutation::Erase { rules: rules.clone() };
    writer.write(backend, &Bound { mutation, keys }, 0)?;
    backend.end_operation();
    Ok(n)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_hlc::Hlc;
    use teseladb_range::archive::{Archive, FIRST};

    fn ts(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    #[test]
    fn a_window_is_due_once_the_gc_threshold_passes_its_release_and_until_it_is_cleaned() {
        let span: Span = (vec![1, 1], vec![1, 9]);
        let a = Archive::default().freeze(&span, "t", 100).unwrap();
        let released = Released {
            span: span.clone(),
            low: FIRST,
            high: 100,
            entry: 3,
            mark: ts(50),
            indexes_cleared: false,
        };
        let a = a.release(&span, released.clone()).unwrap();
        assert!(due(a.frozen(), &span, ts(49)).is_empty(), "the threshold is below the release");
        assert_eq!(due(a.frozen(), &span, ts(50)).len(), 1);
        assert!(due(a.frozen(), &(vec![2], vec![3]), ts(60)).is_empty(), "another collection");
        let cleaned = a.clear_indexes(&span, &span, FIRST, 100).unwrap();
        assert!(due(cleaned.frozen(), &span, ts(60)).is_empty(), "cleaned once");
    }

    /// The passes read a value as a reader of stored documents does: the value as a range stores it, with the table
    /// of its fields numbered by the collection's dictionary (003 FR-021, FR-022), and as a scan gives it, the table
    /// stripped, both give the document and its date; none is counted as corrupt.
    #[test]
    fn a_stored_value_with_its_numbered_table_reads_as_its_document() {
        use teseladb_bson::{Document, Value};
        // Enough fields for a table (`MIN_TABLE_FIELDS`).
        let mut doc = Document::new().with("t", Value::DateTime(1_234));
        for i in 0..10 {
            doc.push(format!("f{i}").as_str(), i);
        }
        let bson = doc.to_bytes().unwrap();
        let names: Vec<Vec<u8>> = doc.iter().map(|(k, _)| k.as_bytes().to_vec()).collect();
        let numbers =
            teseladb_keys::fields::FieldNumbers::from_names(7, names.iter().map(Vec::as_slice));
        let stored = teseladb_keys::stored::encode_numbered(bson.clone(), &numbers, None);
        assert!(stored.len() > bson.len(), "the value carries its table");
        let before = crate::archive_metrics::document();

        for value in [stored.clone(), teseladb_keys::stored::strip(stored)] {
            let read = stored_document(&value).expect("a stored value reads as its document");
            assert_eq!(teseladb_range::archive::date_of(read, "t"), Some(1_234));
        }

        assert_eq!(
            before.get("corruptSkipped"),
            crate::archive_metrics::document().get("corruptSkipped"),
            "nothing counted as corrupt"
        );
    }
}
