//! What the archive job of a range's leader does next (025 FR-061, FR-065, T149, T150), decided again on each pass
//! from the replicated state alone, so that a new leader takes the job up where the old one left it: the cut of the
//! rule, `Freeze` before anything is read when the rule releases, the next window no entry covers, `Release` of an
//! entry the manifest holds and the range has not released, the old copies a release replaces, and the objects no
//! entry names, which a pass deletes an hour after they were written.

use teseladb_bson::{Document, Value};
use teseladb_keys::Hlc;
use teseladb_meta::archive::{ArchiveRule, ArchiveState, ManifestEntry};
use teseladb_range::archive::{Archive, FIRST, Released, Span};
use teseladb_sql::archive::job::{
    DAY_MS, Next, OBJECT_SUFFIX, PassInput, SEALED_OBJECT_SUFFIX, bucket_in_window, cut,
    frozen_field, garbage, in_window, is_object, next_step, object_name, split_files,
};

const COLLECTION: (&[u8], &[u8]) = (b"c", b"d");

fn span() -> Span {
    (COLLECTION.0.to_vec(), COLLECTION.1.to_vec())
}

fn rule(release: bool) -> ArchiveRule {
    ArchiveRule { field: "createdAt".into(), after_seconds: 10 * 86_400, release }
}

fn entry(id: u64, window: (i64, i64), released: bool) -> ManifestEntry {
    ManifestEntry {
        id,
        object: format!("p/cl/7/1-{id}-0.parquet"),
        range: 1,
        span: span(),
        window,
        released,
        ..ManifestEntry::default()
    }
}

fn manifest(entries: Vec<ManifestEntry>) -> ArchiveState {
    let mut state = ArchiveState::default();
    for e in entries {
        state.next_entry = state.next_entry.max(e.id + 1);
        state.entries.insert(e.id, e);
    }
    state
}

fn input<'a>(
    rule: &'a ArchiveRule,
    manifest: &'a ArchiveState,
    range: &'a Archive,
    now: i64,
) -> PassInput<'a> {
    PassInput {
        rule,
        manifest,
        range,
        span: span(),
        now_ms: now,
        range_reads_archive_commands: true,
        has_indexes: false,
    }
}

/// Day 100 at noon.
const NOW: i64 = 100 * DAY_MS + DAY_MS / 2;

#[test]
fn the_cut_is_the_start_of_the_utc_day_of_the_mark_less_the_rule_s_age() {
    assert_eq!(cut(NOW, 10 * 86_400), 90 * DAY_MS);
    assert_eq!(cut(100 * DAY_MS, 0), 100 * DAY_MS);
    assert_eq!(cut(-1, 0), -DAY_MS, "before 1970 too");
}

#[test]
fn a_copy_archives_the_first_window_no_entry_covers() {
    let (rule, range) = (rule(false), Archive::default());
    let none = manifest(vec![]);
    assert_eq!(
        next_step(&input(&rule, &none, &range, NOW)),
        Next::Archive { window: (FIRST, 90 * DAY_MS) }
    );
    let first = manifest(vec![entry(1, (FIRST, 80 * DAY_MS), false)]);
    assert_eq!(
        next_step(&input(&rule, &first, &range, NOW)),
        Next::Archive { window: (80 * DAY_MS, 90 * DAY_MS) }
    );
    let all = manifest(vec![entry(1, (FIRST, 90 * DAY_MS), false)]);
    assert_eq!(next_step(&input(&rule, &all, &range, NOW)), Next::Nothing);
}

#[test]
fn a_release_freezes_first_and_reads_only_below_the_cut_of_the_freeze() {
    let rule = rule(true);
    let none = manifest(vec![]);
    let thawed = Archive::default();
    assert_eq!(next_step(&input(&rule, &none, &thawed, NOW)), Next::Freeze { below: 90 * DAY_MS });

    let frozen = thawed.freeze(&span(), "createdAt", 85 * DAY_MS).unwrap();
    assert_eq!(
        next_step(&input(&rule, &none, &frozen, NOW)),
        Next::Freeze { below: 90 * DAY_MS },
        "the cut rose since: freeze again first"
    );
    let frozen = frozen.freeze(&span(), "createdAt", 90 * DAY_MS).unwrap();
    assert_eq!(
        next_step(&input(&rule, &none, &frozen, NOW)),
        Next::Archive { window: (FIRST, 90 * DAY_MS) }
    );
}

#[test]
fn freeze_and_release_wait_until_every_node_reads_them() {
    let rule = rule(true);
    let none = manifest(vec![]);
    let range = Archive::default();
    let mut pass = input(&rule, &none, &range, NOW);
    pass.range_reads_archive_commands = false;
    assert_eq!(next_step(&pass), Next::NotEveryNodeReadsIt);
    // A copy proposes no range command: it goes on.
    let copy = self::rule(false);
    let mut pass = input(&copy, &none, &range, NOW);
    pass.range_reads_archive_commands = false;
    assert!(matches!(next_step(&pass), Next::Archive { .. }));
}

#[test]
fn an_entry_written_to_be_released_is_released_then_the_next_window_follows() {
    let rule = rule(true);
    let frozen = Archive::default().freeze(&span(), "createdAt", 90 * DAY_MS).unwrap();
    let written = manifest(vec![entry(1, (FIRST, 90 * DAY_MS), true)]);
    let mut pass = input(&rule, &written, &frozen, NOW);
    assert_eq!(
        next_step(&pass),
        Next::Release { entry: 1, window: (FIRST, 90 * DAY_MS), no_indexes: true }
    );
    pass.has_indexes = true;
    assert_eq!(
        next_step(&pass),
        Next::Release { entry: 1, window: (FIRST, 90 * DAY_MS), no_indexes: false }
    );
    let released = frozen
        .release(
            &span(),
            Released {
                span: span(),
                low: FIRST,
                high: 90 * DAY_MS,
                entry: 1,
                mark: Hlc { physical: 5, logical: 0 },
                indexes_cleared: true,
            },
        )
        .unwrap();
    assert_eq!(next_step(&input(&rule, &written, &released, NOW)), Next::Nothing);
}

/// FR-068: the entries of a restored backup (`foreign`) belong to the original cluster. The restored range, which
/// has no cut, freezes and archives what they do not cover, but never proposes `Release` of one nor removes one of
/// its copies: the original released them, and a `Release` the range refused would take the entry out.
#[test]
fn a_restored_range_never_releases_nor_removes_the_entries_of_the_original_cluster() {
    let rule = rule(true);
    let foreign = |e: ManifestEntry| ManifestEntry { foreign: true, ..e };
    let restored = manifest(vec![
        foreign(entry(1, (FIRST, 80 * DAY_MS), false)),
        foreign(entry(2, (FIRST, 80 * DAY_MS), true)),
    ]);
    let thawed = Archive::default();
    assert_eq!(
        next_step(&input(&rule, &restored, &thawed, NOW)),
        Next::Freeze { below: 90 * DAY_MS }
    );
    let frozen = thawed.freeze(&span(), "createdAt", 90 * DAY_MS).unwrap();
    assert_eq!(
        next_step(&input(&rule, &restored, &frozen, NOW)),
        Next::Archive { window: (80 * DAY_MS, 90 * DAY_MS) },
        "the original's released entry covers its window: no Release of it, the next window follows"
    );
    let mut written = restored.clone();
    written.entries.insert(3, entry(3, (80 * DAY_MS, 90 * DAY_MS), true));
    // The range released nothing of the original's windows: its first own release starts at FIRST, which the
    // range accepts (a release from 80 days would not follow any window of its own), and hides the local copies
    // of the original's windows that the backup brought.
    let Next::Release { entry: 3, window, no_indexes: true } =
        next_step(&input(&rule, &written, &frozen, NOW))
    else {
        panic!("the own entry is released");
    };
    assert_eq!(window, (FIRST, 90 * DAY_MS));
    let released = frozen
        .release(
            &span(),
            Released {
                span: span(),
                low: FIRST,
                high: 90 * DAY_MS,
                entry: 3,
                mark: Hlc { physical: 5, logical: 0 },
                indexes_cleared: true,
            },
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        next_step(&input(&rule, &written, &released, NOW)),
        Next::Nothing,
        "the original's copy stays"
    );
}

#[test]
fn a_collection_that_moves_from_copy_to_release_writes_its_windows_again_and_removes_the_old_entries()
 {
    let rule = rule(true);
    let frozen = Archive::default().freeze(&span(), "createdAt", 90 * DAY_MS).unwrap();
    let copies = manifest(vec![entry(1, (FIRST, 90 * DAY_MS), false)]);
    assert_eq!(
        next_step(&input(&rule, &copies, &frozen, NOW)),
        Next::Archive { window: (FIRST, 90 * DAY_MS) },
        "a copy does not count for a release"
    );
    let rewritten =
        manifest(vec![entry(1, (FIRST, 90 * DAY_MS), false), entry(2, (FIRST, 90 * DAY_MS), true)]);
    let released = frozen
        .release(
            &span(),
            Released {
                span: span(),
                low: FIRST,
                high: 90 * DAY_MS,
                entry: 2,
                mark: Hlc { physical: 5, logical: 0 },
                indexes_cleared: true,
            },
        )
        .unwrap();
    assert_eq!(next_step(&input(&rule, &rewritten, &released, NOW)), Next::Remove { entry: 1 });
}

#[test]
fn only_documents_whose_field_is_a_date_of_the_window_are_archived() {
    let window = (10 * DAY_MS, 20 * DAY_MS);
    let doc = |v: Value| Document::new().with("_id", 1).with("createdAt", v).to_bytes().unwrap();
    assert!(in_window(&doc(Value::DateTime(15 * DAY_MS)), "createdAt", window));
    assert!(
        !in_window(&doc(Value::DateTime(20 * DAY_MS)), "createdAt", window),
        "the window is open above"
    );
    assert!(
        !in_window(&doc(Value::String("2020-01-01".into())), "createdAt", window),
        "not a date: stays local"
    );
    assert!(!in_window(&Document::new().with("_id", 2).to_bytes().unwrap(), "createdAt", window));
    let nested = Document::new()
        .with("meta", Document::new().with("at", Value::DateTime(11 * DAY_MS)))
        .to_bytes()
        .unwrap();
    assert!(in_window(&nested, "meta.at", window), "a dotted path");
    assert!(!in_window(&doc(Value::DateTime(5 * DAY_MS)), "createdAt", window), "before it");
    // A step of the path that is not a subdocument, or a path that ends at one.
    let flat = Document::new().with("meta", 3_i64).to_bytes().unwrap();
    assert!(!in_window(&flat, "meta.at", window));
    assert!(!in_window(&nested, "meta", window));
    assert!(!in_window(&[1, 2, 3], "createdAt", window), "not a document");
}

#[test]
fn a_window_inside_one_already_covered_adds_nothing() {
    let (rule, range) = (rule(false), Archive::default());
    let inside = manifest(vec![
        entry(1, (FIRST, 80 * DAY_MS), false),
        entry(2, (10 * DAY_MS, 20 * DAY_MS), false),
    ]);
    assert_eq!(
        next_step(&input(&rule, &inside, &range, NOW)),
        Next::Archive { window: (80 * DAY_MS, 90 * DAY_MS) }
    );
}

#[test]
fn the_entries_of_another_span_are_neither_released_nor_removed() {
    let rule = rule(true);
    let other = |e: ManifestEntry| ManifestEntry { span: (b"x".to_vec(), b"y".to_vec()), ..e };
    let entries = manifest(vec![
        other(entry(1, (FIRST, 90 * DAY_MS), true)),
        other(entry(2, (FIRST, 90 * DAY_MS), false)),
        entry(3, (FIRST, 90 * DAY_MS), false),
        entry(4, (FIRST, 90 * DAY_MS), true),
    ]);
    let released = Archive::default()
        .freeze(&span(), "createdAt", 90 * DAY_MS)
        .unwrap()
        .release(
            &span(),
            Released {
                span: span(),
                low: FIRST,
                high: 90 * DAY_MS,
                entry: 4,
                mark: Hlc { physical: 5, logical: 0 },
                indexes_cleared: true,
            },
        )
        .unwrap();
    assert_eq!(next_step(&input(&rule, &entries, &released, NOW)), Next::Remove { entry: 3 });
}

#[test]
fn a_bucket_of_a_time_series_is_archived_when_all_its_measurements_are_below_the_cut() {
    let bucket = |min: i64, max: i64| {
        Document::new()
            .with(
                "control",
                Document::new()
                    .with("min", Document::new().with("t", Value::DateTime(min)))
                    .with("max", Document::new().with("t", Value::DateTime(max))),
            )
            .to_bytes()
            .unwrap()
    };
    let window = (FIRST, 90 * DAY_MS);
    assert!(bucket_in_window(&bucket(80 * DAY_MS, 89 * DAY_MS), "t", window));
    assert!(
        !bucket_in_window(&bucket(80 * DAY_MS, 95 * DAY_MS), "t", window),
        "one measurement above"
    );
    // A bucket goes with the window of its last measurement, even when its first one lies in an
    // earlier window: every bucket lands in exactly one window.
    let later = (75 * DAY_MS, 90 * DAY_MS);
    assert!(bucket_in_window(&bucket(70 * DAY_MS, 80 * DAY_MS), "t", later));
    assert!(!bucket_in_window(&bucket(70 * DAY_MS, 80 * DAY_MS), "t", (FIRST, 75 * DAY_MS)));
}

#[test]
fn a_time_series_is_frozen_on_the_last_measurement_of_its_buckets() {
    assert_eq!(frozen_field("t", true), "control.max.t");
    assert_eq!(frozen_field("createdAt", false), "createdAt");
    // The range's own predicate on that field agrees with the job's choice of window.
    let bucket = Document::new()
        .with(
            "control",
            Document::new()
                .with("min", Document::new().with("t", Value::DateTime(10)))
                .with("max", Document::new().with("t", Value::DateTime(40))),
        )
        .to_bytes()
        .unwrap();
    let raw = teseladb_bson::RawDoc::from_bytes(&bucket).unwrap();
    assert_eq!(teseladb_range::archive::date_of(raw, &frozen_field("t", true)), Some(40));
    assert!(bucket_in_window(&bucket, "t", (20, 50)));
}

#[test]
fn a_window_s_documents_are_cut_into_files_below_the_most_bytes_of_a_file() {
    let sizes = [40_u64, 40, 40, 100, 10];
    assert_eq!(split_files(&sizes, 100), vec![0..2, 2..3, 3..4, 4..5]);
    assert_eq!(split_files(&sizes, 1_000), vec![0..5]);
    assert_eq!(split_files(&[], 100), Vec::<std::ops::Range<usize>>::new());
}

#[test]
fn objects_are_named_by_cluster_collection_range_mark_and_sequence() {
    let name = object_name("archive", "cl1", 7, (12, Hlc { physical: 99, logical: 3 }, 2), false);
    assert_eq!(name, "archive/cl1/7/12-99.3-2.parquet");
    assert_eq!(
        object_name("", "cl1", 7, (12, Hlc { physical: 99, logical: 0 }, 0), false),
        "cl1/7/12-99.0-0.parquet"
    );
}

#[test]
fn a_sealed_object_s_name_says_it_is_not_a_parquet_file_of_its_own() {
    let mark = Hlc { physical: 99, logical: 3 };
    let sealed = object_name("archive", "cl1", 7, (12, mark, 2), true);
    assert_eq!(sealed, "archive/cl1/7/12-99.3-2.parquet.sealed");
    assert!(sealed.ends_with(SEALED_OBJECT_SUFFIX));
    // Both names are archive objects; anything else in the folder is not.
    assert!(is_object(&sealed));
    assert!(is_object(&object_name("archive", "cl1", 7, (12, mark, 2), false)));
    assert!(!is_object("archive/cl1/7/12-99.3-2.tmp"));
}

#[test]
fn garbage_takes_objects_of_both_names_and_keeps_those_an_entry_names() {
    // An entry written before sealed objects had their own name keeps its `.parquet` object.
    let manifest = manifest(vec![entry(1, (FIRST, 90 * DAY_MS), false)]);
    let kept = manifest.entries.values().next().unwrap().object.clone();
    assert!(kept.ends_with(OBJECT_SUFFIX));
    let old = NOW - 2 * 3_600_000;
    let listed = vec![
        (kept.clone(), old),
        ("p/cl/7/1-9-0.parquet".to_owned(), old),
        ("p/cl/7/1-9-1.parquet.sealed".to_owned(), old),
        ("p/cl/7/1-9-2.parquet.sealed".to_owned(), NOW - 60_000),
    ];
    assert_eq!(
        garbage(&listed, &manifest, NOW),
        vec!["p/cl/7/1-9-0.parquet".to_owned(), "p/cl/7/1-9-1.parquet.sealed".to_owned()]
    );
    // A sealed object an entry names is never garbage.
    let manifest_with_sealed = |sealed: ManifestEntry| {
        crate::manifest(vec![entry(1, (FIRST, 90 * DAY_MS), false), sealed])
    };
    let mut sealed_entry = entry(2, (90 * DAY_MS, 91 * DAY_MS), false);
    sealed_entry.object = "p/cl/7/1-9-1.parquet.sealed".into();
    let both = manifest_with_sealed(sealed_entry);
    assert_eq!(garbage(&listed, &both, NOW), vec!["p/cl/7/1-9-0.parquet".to_owned()]);
}

#[test]
fn an_object_without_entry_is_garbage_an_hour_after_it_was_written() {
    let manifest = manifest(vec![entry(1, (FIRST, 90 * DAY_MS), false)]);
    let listed = vec![
        ("p/cl/7/1-1-0.parquet".to_owned(), NOW - 2 * 3_600_000),
        ("p/cl/7/1-9-0.parquet".to_owned(), NOW - 2 * 3_600_000),
        ("p/cl/7/1-8-0.parquet".to_owned(), NOW - 60_000),
    ];
    assert_eq!(garbage(&listed, &manifest, NOW), vec!["p/cl/7/1-9-0.parquet".to_owned()]);
}
