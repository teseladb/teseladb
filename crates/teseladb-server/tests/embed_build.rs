//! 026 T094 and the level-1 path end to end (FR-028, FR-031, FR-032, FR-038, FR-039) on a node in a process of its
//! own: a small static model written by the model file's writer is loaded with `loadEmbeddingModel`; an `autoEmbed`
//! index created over a collection that already has documents goes through the states of 011 FR-008 while the
//! builder embeds them at a mark, shows its embedding in `$listSearchIndexes`, and `$vectorSearch` with a text finds
//! the documents in the order of their vectors, also in a Matryoshka dimension. A write after the build is embedded as
//! it is applied, and after a restart the node serves the index again with its copy of the model. A build shows its
//! progress while it runs, and a restart in the middle of it goes on from the segments it wrote.

#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
use common::{Client, batch, until};
#[cfg(target_os = "linux")]
use embed::{
    MEMORY, MODEL, create, embedding, found, index_ready, insert, listed, load, long,
    passages_embedded, static_file, status, texts, top_two,
};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "an_auto_embed_index_is_built_over_the_collection_and_found_by_text",
                an_auto_embed_index_is_built_over_the_collection_and_found_by_text,
            ),
            (
                "a_restart_in_the_middle_of_a_build_resumes_it",
                a_restart_in_the_middle_of_a_build_resumes_it,
            ),
            (
                "commands_on_the_build_s_core_answer_while_it_builds",
                commands_on_the_build_s_core_answer_while_it_builds,
            ),
            (
                "commands_answer_while_a_changed_vector_index_writes_its_file",
                commands_answer_while_a_changed_vector_index_writes_its_file,
            ),
            (
                "commands_answer_while_a_changed_search_index_writes_its_file",
                commands_answer_while_a_changed_search_index_writes_its_file,
            ),
            (
                "commands_answer_while_a_vector_index_drops_its_tombstones",
                commands_answer_while_a_vector_index_drops_its_tombstones,
            ),
            (
                "commands_answer_while_a_vector_index_follows_a_split_and_a_merge",
                commands_answer_while_a_vector_index_follows_a_split_and_a_merge,
            ),
        ],
        &[("one", node)],
    );
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}

/// Documents of the collection besides the five of [`embed::TEXTS`], so that the build takes several windows.
#[cfg(target_os = "linux")]
const FILLER: i32 = 3000;

#[cfg(target_os = "linux")]
fn node(a: &NodeArgs) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        join_deadline: Duration::from_secs(30),
        inference: teseladb_server::node_versions::inference(&[], MEMORY),
        ..common::config(a.join.clone())
    }
}

#[cfg(target_os = "linux")]
fn an_auto_embed_index_is_built_over_the_collection_and_found_by_text() {
    let d = common::DataDir::new("embed-build");
    let mut n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    // The collection has its documents before the index exists.
    insert(&mut c, texts());
    for chunk in (100..100 + FILLER).collect::<Vec<_>>().chunks(500) {
        insert(
            &mut c,
            chunk.iter().map(|&i| Document::new().with("_id", i).with("t", 7)).collect(),
        );
    }
    create(&mut c, "whole", 4);
    // 011 FR-008: PENDING or BUILDING (not queryable) until the builder has embedded the collection, then READY.
    let mut seen = Vec::new();
    let ready = until("the index READY", || {
        let l = listed(&mut c, "whole");
        let s = status(&l);
        if seen.last() != Some(&s) {
            seen.push(s.clone());
        }
        if s != "READY" {
            assert_eq!(l.get("queryable"), Some(&Value::Boolean(false)), "{l:?}");
        }
        (s == "READY").then_some(l)
    });
    let order = ["PENDING", "BUILDING", "READY"];
    let ranks: Vec<usize> =
        seen.iter().map(|s| order.iter().position(|o| o == s).expect("a state of 011")).collect();
    assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{seen:?}");
    // Its embedding in the listing: the model, and the document whose text gives no vector.
    let Some(Value::Document(e)) = ready.get("embedding") else { panic!("{ready:?}") };
    assert_eq!(e.get("model"), Some(&Value::from(MODEL)), "{e:?}");
    assert_eq!(e.get("level"), Some(&Value::Int32(1)), "{e:?}");
    assert_eq!(long(e, "failedDocuments"), 1, "{e:?}");
    // The build embedded the whole collection: nothing is behind (026 FR-045).
    assert_eq!((long(e, "lagMillis"), long(e, "lagDocuments")), (0, 0), "{e:?}");
    // By the cosine of the normalized sums (dotProduct over unit vectors): «gato» is [0.6, 0.8, 0, 0].
    assert_eq!(found(&mut c, "whole", "gato"), [3, 1, 2, 4]);
    // «perro» is [0, 0, 1, 0]: «gato negro» and «gato» both score 0 against it.
    let perro = found(&mut c, "whole", "Perro");
    assert_eq!((&perro[..2], top_two(&perro[2..])), (&[4, 2][..], [1, 3]), "{perro:?}");
    // A Matryoshka index: the first two components normalized again. «gato» and «gato negro» are the same vector
    // there, and «perro» has none.
    create(&mut c, "short", 2);
    until("the short index READY", || (status(&listed(&mut c, "short")) == "READY").then_some(()));
    let short = found(&mut c, "short", "gato");
    assert_eq!(short.len(), 3, "{short:?}");
    assert_eq!((top_two(&short), short[2]), ([1, 3], 2));
    // A write after the build is embedded as it is applied, and read by the next query.
    insert(&mut c, vec![Document::new().with("_id", 6).with("t", "gato gato")]);
    // «gato gato» has the vector of «gato»: the two share the first place.
    assert_eq!(top_two(&found(&mut c, "whole", "gato")), [3, 6]);
    // 026 FR-057: `chunks()` in SQL counts with the tokenizer of the model it names (40 tokens in windows of 16); the
    // default model has no table in this binary yet (T061), and a name the catalog lacks is not found.
    let sql = |c: &mut Client, model: &str| {
        let q =
            format!("SELECT count(*) AS n FROM chunks(repeat('gato ', 40), 'fixed', 16, 0{model})");
        c.run("db", Document::new().with("sql", q).with("maxTimeMS", 20_000))
    };
    let r = sql(&mut c, &format!(", '{MODEL}'"));
    let row = batch(&r, "firstBatch");
    let Some(Value::Document(row)) = row.first() else { panic!("{r:?}") };
    assert_eq!(long(row, "n"), 3, "{r:?}");
    let code = |r: &Document| r.get("code").cloned();
    let r = sql(&mut c, "");
    let not_ready = teseladb_wire::error::EMBEDDING_MODEL_NOT_READY.code;
    assert_eq!(code(&r), Some(Value::Int32(not_ready)), "{r:?}");
    let r = sql(&mut c, ", 'acme/none'");
    let not_found = teseladb_wire::error::EMBEDDING_MODEL_NOT_FOUND.code;
    assert_eq!(code(&r), Some(Value::Int32(not_found)), "{r:?}");
    // After a restart the node makes its copy of the model again from the data directory and builds the index again.
    n.terminate();
    n.restart().unwrap();
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    until("the index READY again", || index_ready(&mut c, "whole").then_some(()));
    let again = found(&mut c, "whole", "gato");
    assert_eq!((top_two(&again), &again[2..]), ([3, 6], &[1, 2, 4][..]));
    assert!(n.stop().success());
}

/// Documents of the collection of [`a_restart_in_the_middle_of_a_build_resumes_it`], each with a text: enough for
/// the build to write its segments more than once before it ends.
#[cfg(target_os = "linux")]
const MANY: i32 = 30_000;
/// Times «gato perro » repeats in each text: about 1 KiB a document, so that the build reads the collection in several
/// windows of changes (an answer carries at most `teseladb_range::changes::ANSWER_BYTES`).
#[cfg(target_os = "linux")]
const REPEATS: usize = 90;

/// The segment files under the data directory `dir` (`search/*.seg`).
#[cfg(target_os = "linux")]
fn segment_files(dir: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir.join("search")) else { return 0 };
    entries.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "seg")).count()
}

/// 026 FR-032 (T094): while the initial build runs, `$listSearchIndexes` shows it `BUILDING` with the documents it
/// applied so far, and its segments reach their file before it ends; a restart in the middle takes that file and goes
/// on from its mark instead of starting over, so the node embeds fewer passages than the collection has.
#[cfg(target_os = "linux")]
fn a_restart_in_the_middle_of_a_build_resumes_it() {
    let d = common::DataDir::new("embed-resume");
    let mut n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let text = "gato perro ".repeat(REPEATS);
    for chunk in (1..=MANY).collect::<Vec<_>>().chunks(1_000) {
        let docs = chunk.iter().map(|&i| Document::new().with("_id", i).with("t", text.as_str()));
        insert(&mut c, docs.collect());
    }
    create(&mut c, "big", 4);
    let seen = until("the build's progress and its first file", || {
        let l = listed(&mut c, "big");
        assert_ne!(status(&l), "READY", "the build ended before its progress was seen: {l:?}");
        let applied = embedding(&l).map_or(0, |e| long(&e, "lagDocuments"));
        (status(&l) == "BUILDING" && applied > 0 && segment_files(&d.0) > 0).then_some(applied)
    });
    assert!(seen < i64::from(MANY), "{seen}");
    n.terminate();
    n.restart().unwrap();
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    until("the index READY after the restart", || index_ready(&mut c, "big").then_some(()));
    let embedded = passages_embedded(&n, "big");
    assert!(embedded < MANY as u64, "the build went on from its file: {embedded} of {MANY}");
    assert_eq!(found(&mut c, "big", "gato").len(), 10);
    assert!(n.stop().success());
}

/// Fewest commands of each kind the build has to answer before it ends: enough for a 99th percentile.
#[cfg(target_os = "linux")]
const FEWEST: usize = 200;
/// Commands of each kind timed before the build, for the message of a failure.
#[cfg(target_os = "linux")]
const BEFORE: usize = 50;
/// How much longer the last third of a build's documents may take than the first: a window costs what its own
/// documents cost, whatever the build applied before it (026 FR-028).
#[cfg(target_os = "linux")]
const PACE: u32 = 2;
/// The longest the 99th percentile of a command's answer may take while a build runs on its core. A step of the
/// build holds the core no longer than the engine's task quota, 0.5 ms (026 FR-028, 023 FR-044), and the build runs
/// in the background's share: a command shares the core with it and waits for none of its windows, which take one
/// to three seconds in the test build on a shared host (before: p99 203 ms, the longest 12 s; after: 106 ms, 221 ms).
#[cfg(target_os = "linux")]
const ANSWER_P99: Duration = Duration::from_millis(150);
/// The longest any command may take while a build runs on its core: below a window of the build, so that no command
/// waits for one.
#[cfg(target_os = "linux")]
const ANSWER_LONGEST: Duration = Duration::from_millis(500);
/// The longest any command may take while an index built over [`MANY`] documents applies changes and writes its file
/// again (026 FR-028): a window of changes costs what its own documents cost, not what the index holds, and the file
/// is made off the shard. Measured on 8-12-2026 on two cores, 10 runs: 3.5 to 6.9 ms (before: 200 to 340 ms in each of
/// 69 runs, when each change of a window counted every passage of the index and the file was made on the core under
/// the sessions' lock). The bound leaves room for a loaded host.
#[cfg(target_os = "linux")]
const CHANGES_LONGEST: Duration = Duration::from_millis(50);

/// The 99th percentile of `times`.
#[cfg(target_os = "linux")]
fn p99(times: &mut [Duration]) -> Duration {
    times.sort_unstable();
    times[(times.len() * 99).div_ceil(100).saturating_sub(1)]
}

/// `$listSearchIndexes` of index `name` of `db.c`, as an aggregation.
#[cfg(target_os = "linux")]
fn list_stage(name: &str) -> Document {
    let stage = Document::new().with("$listSearchIndexes", Document::new().with("name", name));
    Document::new()
        .with("aggregate", "c")
        .with("pipeline", Value::Array(vec![Value::Document(stage)]))
        .with("cursor", Document::new())
}

/// Runs `cmd` on `c`: its answer and how long it took.
#[cfg(target_os = "linux")]
fn timed(c: &mut Client, cmd: Document) -> (Document, Duration) {
    let at = std::time::Instant::now();
    let r = c.run("db", cmd);
    (r, at.elapsed())
}

/// A `find` of the document whose `_id` is `id`, which has to be there.
#[cfg(target_os = "linux")]
fn find_one(c: &mut Client, id: i32) -> Duration {
    let (r, took) =
        timed(c, Document::new().with("find", "c").with("filter", Document::new().with("_id", id)));
    assert_eq!(batch(&r, "firstBatch").len(), 1, "{r:?}");
    took
}

/// 026 FR-028: while an `autoEmbed` index is built on the node's only core, `$listSearchIndexes` and a `find` answer
/// within a few of the build's steps, each of which holds the core no longer than the engine's task quota: no command
/// waits for a window of the build (its read of the collection, its file). And a window costs what its documents cost:
/// the last third of the documents takes at most [`PACE`] times what the first third took, so the build does no work
/// that grows with what it already built (lane e026-jl: windows went from 0.9 s to 12.7 s, the file's graph linked
/// again at each write of the file).
#[cfg(target_os = "linux")]
fn commands_on_the_build_s_core_answer_while_it_builds() {
    use std::time::Instant;
    let d = common::DataDir::new("embed-answer");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let text = "gato perro ".repeat(REPEATS);
    for chunk in (1..=MANY).collect::<Vec<_>>().chunks(1_000) {
        let docs = chunk.iter().map(|&i| Document::new().with("_id", i).with("t", text.as_str()));
        insert(&mut c, docs.collect());
    }
    let (mut quiet_lists, mut quiet_finds) = (Vec::new(), Vec::new());
    for i in 1..=BEFORE {
        quiet_lists.push(timed(&mut c, list_stage("big")).1);
        quiet_finds.push(find_one(&mut c, i32::try_from(i).unwrap()));
    }
    let quiet = (p99(&mut quiet_lists), p99(&mut quiet_finds));
    create(&mut c, "big", 4);
    let (mut listings, mut finds) = (Vec::new(), Vec::new());
    // When the build had applied some documents, a third of them, two thirds, and when it was READY, with the
    // documents it had applied then.
    let third = i64::from(MANY) / 3;
    let mut marks: [Option<(Instant, i64)>; 4] = [None; 4];
    let mut i = 0;
    let end = Instant::now() + 4 * common::READY;
    loop {
        assert!(Instant::now() < end, "the build did not end: {marks:?}");
        let (r, took) = timed(&mut c, list_stage("big"));
        let Some(Value::Document(l)) = batch(&r, "firstBatch").into_iter().next() else {
            panic!("{r:?}")
        };
        let now = Instant::now();
        if status(&l) == "READY" {
            marks[3] = Some((now, i64::from(MANY)));
            break;
        }
        // A document of these has one passage: the passages the node embedded for the index are the documents the
        // build applied (`lagDocuments` counts those of the builder's pass, which starts again every few seconds).
        let applied = i64::try_from(passages_embedded(&n, "big")).expect("a count");
        for (k, at) in [0, third, 2 * third].into_iter().enumerate() {
            if status(&l) == "BUILDING" && applied > at && marks[k].is_none() {
                marks[k] = Some((now, applied));
            }
        }
        i = i % MANY + 1;
        let found = find_one(&mut c, i);
        if marks[0].is_some() {
            listings.push(took);
            finds.push(found);
        }
    }
    let seen = (listings.len(), finds.len());
    assert!(seen.0 >= FEWEST, "answered during the build: {seen:?}");
    let (listing_p99, find_p99) = (p99(&mut listings), p99(&mut finds));
    let longest = (listings.last().copied(), finds.last().copied());
    let shown = format!(
        "during the build: p99 of $listSearchIndexes {listing_p99:?}, of find {find_p99:?} over {seen:?}, longest \
         {longest:?}; p99 before the build {quiet:?}"
    );
    assert!(listing_p99 <= ANSWER_P99 && find_p99 <= ANSWER_P99, "{shown}");
    // The percentile alone hides a stall: a few commands that wait for a window among thousands that do not.
    assert!(longest.0.max(longest.1).is_some_and(|l| l <= ANSWER_LONGEST), "{shown}");
    // The time a document took, over the first third and over the last.
    let [Some(start), Some(one), Some(two), Some(ready)] = marks else { panic!("{marks:?}") };
    let per = |(t0, a0): (Instant, i64), (t1, a1): (Instant, i64)| {
        (t1 - t0) / u32::try_from(a1 - a0).expect("documents applied between two marks")
    };
    let (first, last) = (per(start, one), per(two, ready));
    assert!(
        last <= PACE * first,
        "a document of the first third of the build took {first:?}, of the last {last:?}: {marks:?}"
    );
    assert!(n.stop().success());
}

/// Documents deleted and documents given a new text after the build in
/// [`commands_answer_while_a_changed_index_writes_its_file`]: more than the changes after which the index writes its
/// file again (1,024), fewer than the share of tombstones after which a segment is built again (a quarter).
#[cfg(target_os = "linux")]
const DELETED: i32 = 1_500;
#[cfg(target_os = "linux")]
const CHANGED: i32 = 500;

/// When the newest segment file under the data directory `dir` was last written.
#[cfg(target_os = "linux")]
fn newest_file(dir: &std::path::Path) -> Option<std::time::SystemTime> {
    let entries = std::fs::read_dir(dir.join("search")).ok()?;
    let files = entries.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "seg"));
    files.filter_map(|e| e.metadata().ok()?.modified().ok()).max()
}

/// A `search` index named `name` over `t` whose field embeds its value with [`MODEL`] in 4 dimensions.
#[cfg(target_os = "linux")]
fn create_search(c: &mut Client, name: &str) {
    let field = Document::new()
        .with("type", "autoEmbed")
        .with("model", MODEL)
        .with("modality", "text")
        .with("numDimensions", 4);
    let mappings =
        Document::new().with("dynamic", false).with("fields", Document::new().with("t", field));
    let spec = Document::new()
        .with("name", name)
        .with("type", "search")
        .with("definition", Document::new().with("mappings", mappings));
    let r = c.run(
        "db",
        Document::new()
            .with("createSearchIndexes", "c")
            .with("indexes", Value::Array(vec![Value::Document(spec)])),
    );
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
}

/// Runs `cmd` on `db` and checks that it succeeded.
#[cfg(target_os = "linux")]
fn run_ok(c: &mut Client, cmd: Document) {
    let r = c.run("db", cmd);
    assert_eq!(r.get("ok"), Some(&Value::Double(1.0)), "{r:?}");
}

/// 026 FR-028: once an index embedding [`MANY`] documents is built on the node's only core, [`DELETED`] documents are
/// deleted and [`CHANGED`] given a new text, and the index writes its file again with the changes: `$listSearchIndexes`
/// and a `find` timed from the changes until a while after that write answer within the 99th percentile of
/// [`commands_on_the_build_s_core_answer_while_it_builds`] and [`CHANGES_LONGEST`] at most. The write linked the file's
/// graph over every passage again on the core, under the sessions' lock: for a `vectorSearch` index because the
/// segment had tombstones, for a `search` index always (lane e026-jt). Then each change of a window counted every
/// passage of the index, and the file was made on the core (lane e026-km).
#[cfg(target_os = "linux")]
fn commands_answer_while_a_changed_index_writes_its_file(kind: &str) {
    use std::time::Instant;
    let d = common::DataDir::new(&format!("embed-changed-{kind}"));
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let text = "gato perro ".repeat(REPEATS);
    for chunk in (1..=MANY).collect::<Vec<_>>().chunks(1_000) {
        let docs = chunk.iter().map(|&i| Document::new().with("_id", i).with("t", text.as_str()));
        insert(&mut c, docs.collect());
    }
    match kind {
        "search" => create_search(&mut c, "big"),
        _ => create(&mut c, "big", 4),
    }
    let end = Instant::now() + 4 * common::READY;
    until("the index READY with its file", || {
        assert!(Instant::now() < end, "the build did not end");
        (index_ready(&mut c, "big") && newest_file(&d.0).is_some()).then_some(())
    });
    let built = newest_file(&d.0);
    let deleted = Document::new().with("_id", Document::new().with("$lte", DELETED));
    let delete = Document::new().with("q", deleted).with("limit", 0);
    let changed = Document::new()
        .with("_id", Document::new().with("$gt", DELETED).with("$lte", DELETED + CHANGED));
    let new_text = Document::new().with("$set", Document::new().with("t", "perro gato raton"));
    let update = Document::new().with("q", changed).with("u", new_text).with("multi", true);
    run_ok(
        &mut c,
        Document::new()
            .with("delete", "c")
            .with("deletes", Value::Array(vec![Value::Document(delete)])),
    );
    run_ok(
        &mut c,
        Document::new()
            .with("update", "c")
            .with("updates", Value::Array(vec![Value::Document(update)])),
    );
    // Until a while after the index wrote its file again.
    let (mut listings, mut finds) = (Vec::new(), Vec::new());
    let mut written: Option<Instant> = None;
    let mut i = DELETED + CHANGED;
    loop {
        assert!(Instant::now() < end, "the index did not write its file again: {built:?}");
        listings.push(timed(&mut c, list_stage("big")).1);
        i = (i - DELETED - CHANGED) % (MANY - DELETED - CHANGED) + DELETED + CHANGED + 1;
        finds.push(find_one(&mut c, i));
        match written {
            Some(at) if at.elapsed() > Duration::from_secs(2) => break,
            Some(_) => {}
            None => written = (newest_file(&d.0) > built).then(Instant::now),
        }
    }
    let seen = (listings.len(), finds.len());
    let (listing_p99, find_p99) = (p99(&mut listings), p99(&mut finds));
    let longest = (listings.last().copied(), finds.last().copied());
    let shown = format!(
        "after the changes: p99 of $listSearchIndexes {listing_p99:?}, of find {find_p99:?} over {seen:?}, longest \
         {longest:?}"
    );
    note_times(&format!("{kind} index: {shown}"));
    assert!(listing_p99 <= ANSWER_P99 && find_p99 <= ANSWER_P99, "{shown}");
    assert!(longest.0.max(longest.1).is_some_and(|l| l <= CHANGES_LONGEST), "{shown}");
    assert!(n.stop().success());
}

/// Appends `line` to the file `TESELADB_TEST_TIMES` names, when it is set: the times of every run, also of one that
/// passes, whose output the Linux runner does not show, so that runs in a row can be compared.
#[cfg(target_os = "linux")]
fn note_times(line: &str) {
    use std::io::Write;
    let Some(path) = std::env::var_os("TESELADB_TEST_TIMES") else { return };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap_or_else(|e| panic!("cannot open {path:?}: {e}"));
    writeln!(file, "{line}").unwrap_or_else(|e| panic!("cannot write {path:?}: {e}"));
}

/// In [`commands_answer_while_a_vector_index_drops_its_tombstones`] the documents whose `_id` is a multiple of this are
/// deleted, spread over every range of the collection: with those given a new text, the tombstones pass a quarter of
/// the nodes of each segment.
#[cfg(target_os = "linux")]
const DROPPED_ONE_IN: i32 = 3;
/// And those whose `_id` leaves 1 divided by this are given a new text: [`CHANGED`] of them.
#[cfg(target_os = "linux")]
const CHANGED_ONE_IN: i32 = MANY / CHANGED;

/// 026 FR-028: once an index embedding [`MANY`] documents is built on the node's only core, a third of them are deleted
/// and [`CHANGED`] given a new text, so that the tombstones pass a quarter of each segment's nodes while the changes
/// are applied: `$listSearchIndexes` and a `find` timed from the changes until a while after the new texts are
/// embedded answer within the bounds of [`commands_on_the_build_s_core_answer_while_it_builds`]. The segments were
/// built again whole there, every passage linked on the core (lane e026-jw); they now drop the tombstones from their
/// graphs and compare only the nodes next to them.
#[cfg(target_os = "linux")]
fn commands_answer_while_a_vector_index_drops_its_tombstones() {
    use std::time::Instant;
    let d = common::DataDir::new("embed-tombstones");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    let text = "gato perro ".repeat(REPEATS);
    for chunk in (1..=MANY).collect::<Vec<_>>().chunks(1_000) {
        let docs = chunk.iter().map(|&i| Document::new().with("_id", i).with("t", text.as_str()));
        insert(&mut c, docs.collect());
    }
    create(&mut c, "big", 4);
    let end = Instant::now() + 4 * common::READY;
    until("the index READY", || {
        assert!(Instant::now() < end, "the build did not end");
        index_ready(&mut c, "big").then_some(())
    });
    let built = passages_embedded(&n, "big");
    let modulo = |by: i32, rest: i32| {
        let pair = Value::Array(vec![Value::Int32(by), Value::Int32(rest)]);
        Document::new().with("_id", Document::new().with("$mod", pair))
    };
    let delete = Document::new().with("q", modulo(DROPPED_ONE_IN, 0)).with("limit", 0);
    // 60 * k + 1 is never a multiple of 3: no document is both deleted and changed.
    let changed = modulo(CHANGED_ONE_IN, 1);
    let new_text = Document::new().with("$set", Document::new().with("t", "perro gato raton"));
    let update = Document::new().with("q", changed).with("u", new_text).with("multi", true);
    run_ok(
        &mut c,
        Document::new()
            .with("delete", "c")
            .with("deletes", Value::Array(vec![Value::Document(delete)])),
    );
    run_ok(
        &mut c,
        Document::new()
            .with("update", "c")
            .with("updates", Value::Array(vec![Value::Document(update)])),
    );
    // Until a while after the index embedded the new texts, applied after the deletions.
    let (mut listings, mut finds) = (Vec::new(), Vec::new());
    let mut applied: Option<Instant> = None;
    // The documents neither deleted nor changed: 2, 5, 8…
    let mut kept = (1..=MANY).filter(|i| i % DROPPED_ONE_IN == 2).cycle();
    loop {
        assert!(Instant::now() < end, "the index did not apply the changes: {built} passages");
        listings.push(timed(&mut c, list_stage("big")).1);
        finds.push(find_one(&mut c, kept.next().expect("endless")));
        match applied {
            Some(at) if at.elapsed() > Duration::from_secs(2) => break,
            Some(_) => {}
            None => {
                let now = passages_embedded(&n, "big");
                applied = (now >= built + CHANGED as u64).then(Instant::now);
            }
        }
    }
    let seen = (listings.len(), finds.len());
    let (listing_p99, find_p99) = (p99(&mut listings), p99(&mut finds));
    let longest = (listings.last().copied(), finds.last().copied());
    let shown = format!(
        "after the changes: p99 of $listSearchIndexes {listing_p99:?}, of find {find_p99:?} over {seen:?}, longest \
         {longest:?}"
    );
    assert!(listing_p99 <= ANSWER_P99 && find_p99 <= ANSWER_P99, "{shown}");
    assert!(longest.0.max(longest.1).is_some_and(|l| l <= ANSWER_LONGEST), "{shown}");
    assert_eq!(found(&mut c, "big", "gato").len(), 10, "the index finds the documents kept");
    assert!(n.stop().success());
}

/// The ranges of `db.c`, as `config.chunks` lists them.
#[cfg(target_os = "linux")]
fn chunks(c: &mut Client) -> usize {
    let r = c.run("config", Document::new().with("find", "chunks").with("batchSize", 100));
    batch(&r, "firstBatch").len()
}

/// Runs `cmd` on `admin` until it answers `ok` (a range still splitting or merging answers
/// `ConflictingOperationInProgress`, which a client tries again).
#[cfg(target_os = "linux")]
fn admin(c: &mut Client, cmd: &Document) {
    until("the command", || common::ok(&c.run("admin", cmd.clone())).then_some(()));
}

/// How long the commands are timed after the ranges change: several passes of the builder (every 250 ms), the first
/// of which reshapes the segments.
#[cfg(target_os = "linux")]
const AFTER_RESHAPE: Duration = Duration::from_secs(4);

/// Times `$listSearchIndexes` and a `find` on `c` until `ranges` ranges are listed and [`AFTER_RESHAPE`] after, into
/// `listings` and `finds`.
#[cfg(target_os = "linux")]
fn timed_until_reshaped(
    c: &mut Client,
    ranges: usize,
    (listings, finds): (&mut Vec<Duration>, &mut Vec<Duration>),
) {
    use std::time::Instant;
    let end = Instant::now() + common::READY;
    let mut seen: Option<Instant> = None;
    let mut i = 0;
    loop {
        assert!(Instant::now() < end, "the ranges did not change");
        listings.push(timed(c, list_stage("big")).1);
        i = i % MANY + 1;
        finds.push(find_one(c, i));
        match seen {
            Some(at) if at.elapsed() > AFTER_RESHAPE => return,
            Some(_) => {}
            None => seen = (chunks(c) == ranges).then(Instant::now),
        }
    }
}

/// 026 FR-028: once an index embedding [`MANY`] documents is built on the node's only core, its range splits in two and
/// the halves merge again: `$listSearchIndexes` and a `find`, timed from each change of the ranges until a while after
/// the builder reshaped the segments, answer within the bounds of [`commands_on_the_build_s_core_answer_while_it_builds`],
/// and the index still finds the documents without embedding them again. The segments that took documents were built again whole there, every passage
/// linked on the core (lane e026-jw); now a half keeps its nodes of the graph and the merge links the smaller segment
/// into the larger one, giving the core back after each node.
#[cfg(target_os = "linux")]
fn commands_answer_while_a_vector_index_follows_a_split_and_a_merge() {
    use std::time::Instant;
    let d = common::DataDir::new("embed-reshape");
    let n = start_self("one", &[], Some(&d.0), &[]);
    assert!(n.wait_ready(common::READY));
    let mut c = Client::new(&n);
    load(&mut c, &static_file());
    // Sharded while empty, then filled.
    run_ok(&mut c, Document::new().with("create", "c"));
    let key = Document::new().with("_id", 1);
    admin(&mut c, &Document::new().with("shardCollection", "db.c").with("key", key));
    let one = until("the collection's range", || Some(chunks(&mut c)).filter(|n| *n > 0));
    let text = "gato perro ".repeat(REPEATS);
    for chunk in (1..=MANY).collect::<Vec<_>>().chunks(1_000) {
        let docs = chunk.iter().map(|&i| Document::new().with("_id", i).with("t", text.as_str()));
        insert(&mut c, docs.collect());
    }
    create(&mut c, "big", 4);
    let end = Instant::now() + 4 * common::READY;
    until("the index READY", || {
        assert!(Instant::now() < end, "the build did not end");
        index_ready(&mut c, "big").then_some(())
    });
    // Every text is the same: the ten found are ties, in no order to compare.
    assert_eq!(found(&mut c, "big", "gato").len(), 10);
    let embedded = passages_embedded(&n, "big");
    let (mut listings, mut finds) = (Vec::new(), Vec::new());
    let middle = Document::new().with("_id", MANY / 2);
    admin(&mut c, &Document::new().with("split", "db.c").with("middle", middle));
    timed_until_reshaped(&mut c, one + 1, (&mut listings, &mut finds));
    assert_eq!(found(&mut c, "big", "gato").len(), 10, "the halves find the documents");
    let bounds = Value::Array(vec![
        Value::Document(Document::new().with("_id", Value::MinKey)),
        Value::Document(Document::new().with("_id", Value::MaxKey)),
    ]);
    admin(&mut c, &Document::new().with("mergeChunks", "db.c").with("bounds", bounds));
    timed_until_reshaped(&mut c, one, (&mut listings, &mut finds));
    assert_eq!(found(&mut c, "big", "gato").len(), 10, "the joined range finds the documents");
    assert_eq!(passages_embedded(&n, "big"), embedded, "nothing embedded again");
    let seen = (listings.len(), finds.len());
    let (listing_p99, find_p99) = (p99(&mut listings), p99(&mut finds));
    let longest = (listings.last().copied(), finds.last().copied());
    let shown = format!(
        "through a split and a merge: p99 of $listSearchIndexes {listing_p99:?}, of find {find_p99:?} over \
         {seen:?}, longest {longest:?}"
    );
    assert!(listing_p99 <= ANSWER_P99 && find_p99 <= ANSWER_P99, "{shown}");
    assert!(longest.0.max(longest.1).is_some_and(|l| l <= ANSWER_LONGEST), "{shown}");
    assert!(n.stop().success());
}

#[cfg(target_os = "linux")]
fn commands_answer_while_a_changed_vector_index_writes_its_file() {
    commands_answer_while_a_changed_index_writes_its_file("vector");
}

#[cfg(target_os = "linux")]
fn commands_answer_while_a_changed_search_index_writes_its_file() {
    commands_answer_while_a_changed_index_writes_its_file("search");
}
