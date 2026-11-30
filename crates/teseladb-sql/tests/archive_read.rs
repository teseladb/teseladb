//! The reading of the cold tier (025 FR-064, SC-010, T152): without `release` the archive is not read; with it, each
//! range unites its local documents with the files of the windows it released at or below the read's mark, each
//! taken only for the keys of its released span the scan asks for.
//!
//! That the rows of a file are those the cluster gave for its window at the file's mark is the archive job's to
//! keep (T149, T150) and is checked there; the local documents those windows hide are the range's (`Archive::hides`,
//! tested in `teseladb-range`).

use teseladb_keys::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::{ArchiveError, FileRead, files_to_read};

fn mark(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

fn span(start: &[u8], end: &[u8]) -> Span {
    (start.to_vec(), end.to_vec())
}

fn rule(release: bool) -> ArchiveRule {
    ArchiveRule { field: "createdAt".into(), after_seconds: 86_400, release }
}

fn entry(id: u64, at: u64) -> ManifestEntry {
    ManifestEntry {
        id,
        object: format!("prefix/cluster/7/1-{at}-{id}.parquet"),
        range: 1,
        mark: mark(at),
        schema_version: 3,
        released: true,
        ..ManifestEntry::default()
    }
}

/// A range over keys `[a, z)` with two windows released: `[FIRST, 100)` at mark 10 and `[100, 200)` at mark 20.
fn released_range() -> (Archive, ArchiveState) {
    let collection = span(b"a", b"z");
    let archive = Archive::default().freeze(&collection, "createdAt", 300).expect("freeze");
    let window = |low, high, entry, at| Released {
        span: collection.clone(),
        low,
        high,
        entry,
        mark: mark(at),
        indexes_cleared: false,
    };
    let first = window(FIRST, 100, 1, 10);
    let second = window(100, 200, 2, 20);
    let archive = archive.release(&collection, first).expect("first window");
    let archive = archive.release(&collection, second).expect("second window");
    let mut manifest = ArchiveState { rule: Some(rule(true)), ..ArchiveState::default() };
    manifest.entries.insert(1, entry(1, 9));
    manifest.entries.insert(2, entry(2, 19));
    (archive, manifest)
}

#[test]
fn without_release_the_archive_is_a_copy_reads_never_touch() {
    let (archive, mut manifest) = released_range();
    manifest.rule = Some(rule(false));
    let files = files_to_read(Some(&rule(false)), &archive, &manifest, mark(99), &span(b"a", b"z"));
    assert_eq!(files, Ok(Vec::new()));
    assert_eq!(
        files_to_read(None, &archive, &manifest, mark(99), &span(b"a", b"z")),
        Ok(Vec::new())
    );
}

#[test]
fn a_read_takes_the_files_of_the_windows_released_at_or_below_its_mark() {
    let (archive, manifest) = released_range();
    let all = span(b"a", b"z");
    let before = files_to_read(Some(&rule(true)), &archive, &manifest, mark(9), &all).unwrap();
    assert!(before.is_empty(), "nothing released yet at mark 9");
    let between = files_to_read(Some(&rule(true)), &archive, &manifest, mark(10), &all).unwrap();
    assert_eq!(between.len(), 1, "the first window, released at the mark itself");
    let after = files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &all).unwrap();
    assert_eq!(
        after,
        vec![
            FileRead {
                entry: 1,
                object: "prefix/cluster/7/1-9-1.parquet".into(),
                keys: all.clone(),
                window: (FIRST, 100),
                file_mark: mark(9),
                schema_version: 3,
            },
            FileRead {
                entry: 2,
                object: "prefix/cluster/7/1-19-2.parquet".into(),
                keys: all,
                window: (100, 200),
                file_mark: mark(19),
                schema_version: 3,
            },
        ]
    );
}

#[test]
fn each_file_is_taken_only_for_the_keys_the_scan_asks_for() {
    let (archive, manifest) = released_range();
    let files =
        files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &span(b"m", b"")).unwrap();
    assert!(files.iter().all(|file| file.keys == span(b"m", b"z")), "{files:?}");
    let outside =
        files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &span(b"z", b"")).unwrap();
    assert!(outside.is_empty(), "keys past the collection's");
}

#[test]
fn a_released_window_without_its_manifest_entry_is_an_error_not_a_silent_gap() {
    let (archive, mut manifest) = released_range();
    manifest.entries.remove(&2);
    let read = files_to_read(Some(&rule(true)), &archive, &manifest, mark(25), &span(b"a", b"z"));
    assert_eq!(read, Err(ArchiveError::MissingEntry(2)));
}
