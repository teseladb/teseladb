//! Index DDL that meets another request's (009 FR-006, F020 of the 026 probe): a `createIndexes`
//! of an index another request is building, or starts building first, waits for that build and
//! answers ok; one that conflicts with it answers the conflict's code; a `createSearchIndexes` of
//! the same index another request created first gives that index back; and a `dropIndexes` of an
//! index being built stops the build, whose `createIndexes` answers that it was aborted.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, RawDoc, Value};
use teseladb_meta::indexes::{IndexCommand, IndexState};

const DB: &str = "b";
const DOCS: i32 = 300;
/// Pauses a waiting command may take in these tests.
const PAUSES: usize = 50;

/// A node with collection `c` holding `n` documents `{_id: i, a: i % 7}`.
fn seeded(n: i32) -> Mem {
    let mut m = Mem::new();
    let docs: Vec<Value> =
        (0..n).map(|i| Value::Document(Document::new().with("_id", i).with("a", i % 7))).collect();
    let r = m.run(DB, Document::new().with("insert", "c").with("documents", Value::Array(docs)));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    m.pauses_left = PAUSES;
    m
}

fn create_a() -> Document {
    let spec = Document::new().with("key", Document::new().with("a", 1)).with("name", "a_1");
    Document::new().with("createIndexes", "c").with("indexes", Value::Array(vec![spec.into()]))
}

fn collection(m: &Mem) -> u32 {
    m.catalog.collections.values().next().expect("c").id
}

/// Another request's creation of `cmd` reaching Group 0, and its build starting: the index, in
/// state `Building`.
fn other_starts(m: &mut Mem, cmd: &IndexCommand) -> u32 {
    let entry = m.indexes.apply(cmd, |_| true).expect("created").expect("an index");
    let building = IndexCommand::SetState { id: entry.id, state: IndexState::Building };
    m.indexes.apply(&building, |_| true).expect("building");
    entry.id
}

/// The `Create` of index `a_1` this command sends, as stored (taken from a node that built it).
fn stored_create(m: &Mem) -> IndexCommand {
    let mut probe = seeded(1);
    let r = probe.run(DB, create_a());
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let create = probe.index_log.into_iter().find(|c| matches!(c, IndexCommand::Create { .. }));
    match create.expect("a creation") {
        IndexCommand::Create { name, spec, buckets, .. } => {
            IndexCommand::Create { collection: collection(m), name, spec, buckets }
        }
        _ => unreachable!(),
    }
}

/// The indexes named `a_1` of the node, with their states.
fn states(m: &Mem) -> Vec<IndexState> {
    m.indexes.indexes.values().filter(|i| i.name == "a_1").map(|i| i.state).collect()
}

/// The other request's creation of the same index reaches Group 0 just before this one's.
fn other_creates_first(m: &mut Mem, change: impl Fn(IndexCommand) -> IndexCommand + 'static) {
    let mut fired = false;
    m.before_index_write = Some(Box::new(move |m, cmd| {
        if fired || !matches!(cmd, IndexCommand::Create { .. }) {
            return;
        }
        fired = true;
        other_starts(m, &change(cmd.clone()));
    }));
}

/// Whether another request's change of the indexes can reach Group 0 now: a node's change waits until no running
/// operation holds indexes it read (009 FR-006), so a command that waits with its reads held keeps it out for good.
fn others_may_change_indexes(m: &Mem) -> bool {
    m.open_index_reads == 0
}

/// The other request's build ends at the first pause where it may change the indexes: ready, or failed (`false`),
/// its index gone.
fn other_ends_at_pause(m: &mut Mem, ready: bool) {
    m.on_pause = Some(Box::new(move |m| {
        if !others_may_change_indexes(m) {
            return;
        }
        let building = m
            .indexes
            .indexes
            .values()
            .find(|i| i.name == "a_1" && i.state == IndexState::Building)
            .map(|i| i.id);
        let Some(id) = building else { return };
        let end = match ready {
            true => IndexCommand::SetState { id, state: IndexState::Ready },
            false => IndexCommand::Drop { id },
        };
        m.indexes.apply(&end, |_| true).expect("the other build ends");
    }));
}

fn code(r: &Document) -> Option<&Value> {
    r.get("code")
}

#[test]
fn a_create_that_meets_the_same_index_starting_first_waits_for_it_and_answers_ok() {
    let mut m = seeded(DOCS);
    other_creates_first(&mut m, |cmd| cmd);
    other_ends_at_pause(&mut m, true);
    let r = m.run(DB, create_a());
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(states(&m), [IndexState::Ready], "one index, built by the other request");
}

#[test]
fn a_create_that_finds_the_same_index_building_answers_once_it_is_ready() {
    let mut m = seeded(DOCS);
    let cmd = stored_create(&m);
    let id = other_starts(&mut m, &cmd);
    let mut seen_building = 0;
    m.on_pause = Some(Box::new(move |m| {
        if m.indexes.indexes[&id].state == IndexState::Building {
            seen_building += 1;
        }
        if seen_building >= 2 && others_may_change_indexes(m) {
            let ready = IndexCommand::SetState { id, state: IndexState::Ready };
            m.indexes.apply(&ready, |_| true).expect("ready");
        }
    }));
    let before = m.pauses_left;
    let r = m.run(DB, create_a());
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(r.get("note"), Some(&Value::from("all indexes already exist")), "{r:?}");
    assert!(m.pauses_left < before, "the create waited for the build: {r:?}");
    assert_eq!(states(&m), [IndexState::Ready]);
}

#[test]
fn a_create_whose_concurrent_identical_build_fails_builds_the_index_itself() {
    let mut m = seeded(DOCS);
    other_creates_first(&mut m, |cmd| cmd);
    other_ends_at_pause(&mut m, false);
    let r = m.run(DB, create_a());
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    assert_eq!(states(&m), [IndexState::Ready], "{r:?}");
}

#[test]
fn a_create_that_meets_a_conflicting_index_starting_first_answers_its_code() {
    let mut m = seeded(DOCS);
    // The other request asks for the same name with `unique: true`.
    other_creates_first(&mut m, |cmd| match cmd {
        IndexCommand::Create { collection, name, spec, buckets } => {
            let unique = Document::from(RawDoc::from_bytes(&spec).expect("spec"))
                .with("unique", true)
                .to_bytes()
                .expect("bytes");
            IndexCommand::Create { collection, name, spec: unique, buckets }
        }
        other => other,
    });
    other_ends_at_pause(&mut m, true);
    let r = m.run(DB, create_a());
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    assert_eq!(code(&r), Some(&Value::Int32(86)), "IndexKeySpecsConflict: {r:?}");
    assert_eq!(r.get("codeName"), Some(&Value::from("IndexKeySpecsConflict")), "{r:?}");
}

/// The keys under index `id` of collection `c`.
fn entries(m: &Mem, c: u32, id: u32) -> usize {
    let start = teseladb_keys::KeyBuilder::index_prefix(0, c, id).as_bytes().to_vec();
    let end = teseladb_keys::KeyBuilder::index_prefix(0, c, id + 1).as_bytes().to_vec();
    m.data.range(start..end).count()
}

#[test]
fn a_drop_during_the_build_aborts_it_and_leaves_no_entries() {
    let mut m = seeded(DOCS);
    // Another request's `dropIndexes` removes the index once its backfill wrote the entries,
    // just before the build makes it ready.
    m.before_index_write = Some(Box::new(|m, cmd| {
        if let IndexCommand::SetState { id, state: IndexState::Ready } = cmd {
            let dropping = IndexCommand::SetState { id: *id, state: IndexState::Dropping };
            m.indexes.apply(&dropping, |_| true).expect("dropping");
            m.indexes.apply(&IndexCommand::Drop { id: *id }, |_| true).expect("dropped");
        }
    }));
    let r = m.run(DB, create_a());
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    assert_eq!(code(&r), Some(&Value::Int32(276)), "IndexBuildAborted: {r:?}");
    assert_eq!(r.get("codeName"), Some(&Value::from("IndexBuildAborted")), "{r:?}");
    let built = m.index_log.iter().find_map(|c| match c {
        IndexCommand::SetState { id, state: IndexState::Building } => Some(*id),
        _ => None,
    });
    let c = collection(&m);
    assert_eq!(entries(&m, c, built.expect("a build")), 0, "the build's entries are erased");
    assert!(states(&m).is_empty());
}

fn create_search(dynamic: bool) -> Document {
    let mappings = doc(&[("dynamic", Value::Boolean(dynamic))]);
    let definition = doc(&[("mappings", Value::Document(mappings))]);
    let index = doc(&[("name", Value::from("s1")), ("definition", Value::Document(definition))]);
    Document::new()
        .with("createSearchIndexes", "c")
        .with("indexes", Value::Array(vec![index.into()]))
}

/// The `CreateSearch` a node sends for `create_search(dynamic)`.
fn stored_search(dynamic: bool) -> IndexCommand {
    let mut probe = seeded(1);
    let r = probe.run(DB, create_search(dynamic));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let create =
        probe.index_log.into_iter().find(|c| matches!(c, IndexCommand::CreateSearch { .. }));
    create.expect("a creation")
}

/// Another request's `createSearchIndexes` of `s1` reaches Group 0 just before this one's, with
/// identifier `OTHER` and the definition of `like` (this one's when `None`).
fn other_creates_search_first(m: &mut Mem, like: Option<IndexCommand>) {
    let mut fired = false;
    m.before_index_write = Some(Box::new(move |m, cmd| {
        let IndexCommand::CreateSearch {
            at_ms, collection, name, kind, definition, models, ..
        } = cmd.clone()
        else {
            return;
        };
        if fired {
            return;
        }
        fired = true;
        let definition = match &like {
            Some(IndexCommand::CreateSearch { definition, .. }) => definition.clone(),
            _ => definition,
        };
        let other = IndexCommand::CreateSearch {
            id: OTHER,
            at_ms,
            collection,
            name,
            kind,
            definition,
            models,
        };
        m.indexes.apply(&other, |_| true).expect("the other index");
    }));
}

/// The identifier of the other request's search index.
const OTHER: [u8; 12] = [7; 12];

#[test]
fn a_search_create_that_meets_the_same_index_created_first_gives_it_back() {
    let mut m = seeded(DOCS);
    other_creates_search_first(&mut m, None);
    let r = m.run(DB, create_search(true));
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
    let other: String = OTHER.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(field(&r, "indexesCreated.0.id"), &Value::from(other), "{r:?}");
    assert_eq!(field(&r, "indexesCreated.0.name"), &Value::from("s1"), "{r:?}");
    assert_eq!(m.indexes.search_of(collection(&m)).count(), 1);
}

#[test]
fn a_search_create_that_meets_another_definition_created_first_answers_its_code() {
    let mut m = seeded(DOCS);
    other_creates_search_first(&mut m, Some(stored_search(false)));
    let r = m.run(DB, create_search(true));
    assert_eq!(r.get("ok"), Some(&Value::Double(0.0)), "{r:?}");
    assert_eq!(code(&r), Some(&Value::Int32(68)), "IndexAlreadyExists: {r:?}");
    let msg = "Index s1 already exists with a different definition. Drop it first if needed.";
    assert_eq!(r.get("errmsg"), Some(&Value::from(msg)), "{r:?}");
}
