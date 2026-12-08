//! The search of vector indexes by SQL statements on a running node (026 FR-042, FR-043, FR-053): an `ORDER BY` a
//! distance with a `LIMIT` searches the index of each range instead of reading it whole, finds the nearest rows in the
//! exact order with at least the recall `$vectorSearch` has with the same candidates, keeps the prefilter, waits for
//! the index to embed what came before its mark, and under `vector_read_at = 'indexed'` reads the whole statement at
//! the mark the index already embedded. A vector goes out of the `sql` command as a BSON vector and comes in as a
//! parameter in the form of each protocol (026 FR-050, FR-059).

#[cfg(target_os = "linux")]
#[path = "common/blocking_tls.rs"]
mod blocking_tls;
#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/fake_provider.rs"]
mod fake_provider;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
mod secured;

#[cfg(target_os = "linux")]
use common::{Client, READY, batch, config, ok, until};
#[cfg(target_os = "linux")]
use teseladb_bson::{Document, Value};
#[cfg(target_os = "linux")]
use teseladb_io::engine::disk::DiskPlace;
#[cfg(target_os = "linux")]
use teseladb_server::node::{Node, NodeConfig};
#[cfg(target_os = "linux")]
use teseladb_server::sql_host::vector_searches;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "an_order_by_a_distance_with_a_limit_searches_the_index_of_each_range",
                an_order_by_a_distance_with_a_limit_searches_the_index_of_each_range,
            ),
            (
                "a_search_waits_for_the_index_to_embed_what_came_before_its_mark",
                a_search_waits_for_the_index_to_embed_what_came_before_its_mark,
            ),
            (
                "under_indexed_the_statement_reads_where_the_index_embedded",
                under_indexed_the_statement_reads_where_the_index_embedded,
            ),
            ("the_vector_file_passes_on_a_node", the_vector_file_passes_on_a_node),
            (
                "the_search_functions_give_the_rows_of_their_stages",
                the_search_functions_give_the_rows_of_their_stages,
            ),
            (
                "a_vector_goes_out_as_a_bson_vector_and_comes_in_as_each_protocol_sends_it",
                a_vector_goes_out_as_a_bson_vector_and_comes_in_as_each_protocol_sends_it,
            ),
            (
                "reading_or_searching_a_vector_by_sql_needs_find_on_its_collection",
                reading_or_searching_a_vector_by_sql_needs_find_on_its_collection,
            ),
            (
                "the_examples_of_the_native_sql_page_run_on_a_node",
                the_examples_of_the_native_sql_page_run_on_a_node,
            ),
            (
                "the_plan_does_not_change_the_rows_when_fewer_than_k_have_a_distance",
                the_plan_does_not_change_the_rows_when_fewer_than_k_have_a_distance,
            ),
            (
                "embed_gives_the_vector_of_a_static_model_of_the_node",
                embed_gives_the_vector_of_a_static_model_of_the_node,
            ),
            (
                "embed_with_a_providers_model_asks_the_provider_with_the_query_key",
                embed_with_a_providers_model_asks_the_provider_with_the_query_key,
            ),
            (
                "sessions_with_embed_and_without_run_at_once_on_a_node",
                sessions_with_embed_and_without_run_at_once_on_a_node,
            ),
        ],
        &[("node", |a| config(a.join.clone())), ("secured", |a| secured::config(a.join.clone()))],
    );
}

#[cfg(target_os = "linux")]
const DB: &str = "vectors";
#[cfg(target_os = "linux")]
const TABLE: &str = "v";
#[cfg(target_os = "linux")]
const INDEX: &str = "vi";
#[cfg(target_os = "linux")]
const ROWS: i32 = 2000;
#[cfg(target_os = "linux")]
const DIMS: usize = 16;
#[cfg(target_os = "linux")]
const CATEGORIES: i32 = 4;
#[cfg(target_os = "linux")]
const K: usize = 10;
/// The candidates of `$vectorSearch` the recall of the SQL search is held to: those the planner gives a top 10 by
/// default (`vector_candidates = 0`, ten times k).
#[cfg(target_os = "linux")]
const CANDIDATES: usize = 100;
#[cfg(target_os = "linux")]
const QUERIES: u64 = 20;

/// A vector of `DIMS` components in [-1, 1), the same for the same seed.
#[cfg(target_os = "linux")]
fn vector(seed: u64) -> Vec<f64> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..DIMS)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            // Three decimals: the text of the query and the stored doubles are the same numbers.
            let unit = (state % 2000) as f64 / 1000.0 - 1.0;
            (unit * 1000.0).round() / 1000.0
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn array(v: &[f64]) -> Value {
    Value::Array(v.iter().map(|x| Value::Double(*x)).collect())
}

#[cfg(target_os = "linux")]
fn row(id: i32, v: &[f64]) -> Value {
    let colour = COLOURS[usize::try_from(id % CATEGORIES).expect("a category")];
    Value::Document(
        Document::new()
            .with("_id", id)
            .with("emb", array(v))
            .with("cat", id % CATEGORIES)
            .with("t", format!("gato {colour} número {id}")),
    )
}

/// The words of the text of each category, which `text_search()` finds.
#[cfg(target_os = "linux")]
const COLOURS: [&str; 4] = ["rojo", "verde", "azul", "negro"];

/// The SQL text of `v` as a `VECTOR(DIMS)`.
#[cfg(target_os = "linux")]
fn literal(v: &[f64]) -> String {
    let parts: Vec<String> = v.iter().map(|x| format!("{x}")).collect();
    format!("CAST('[{}]' AS VECTOR({DIMS}))", parts.join(", "))
}

/// A node of four cores with `ROWS` documents in `TABLE` and the `vectorSearch` index `INDEX` on `emb` with `cat` as a
/// filter, queryable, and `$vectorSearch` answering.
#[cfg(target_os = "linux")]
fn loaded() -> Node {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let r = c.run(DB, Document::new().with("create", TABLE));
    assert!(ok(&r), "{r:?}");
    for from in (0..ROWS).step_by(500) {
        let rows: Vec<Value> = (from..from + 500).map(|i| row(i, &vector(i as u64))).collect();
        let r = c.run(DB, Document::new().with("insert", TABLE).with("documents", rows));
        assert!(ok(&r), "{r:?}");
    }
    let field = |kind: &str, path: &str| Document::new().with("type", kind).with("path", path);
    let emb = field("vector", "emb")
        .with("numDimensions", i32::try_from(DIMS).expect("dims"))
        .with("similarity", "euclidean");
    let fields = vec![Value::Document(emb), Value::Document(field("filter", "cat"))];
    let index = Document::new()
        .with("name", INDEX)
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", Value::Array(fields)));
    let r = c.run(
        DB,
        Document::new()
            .with("createSearchIndexes", TABLE)
            .with("indexes", Value::Array(vec![Value::Document(index)])),
    );
    assert!(ok(&r), "{r:?}");
    until("a queryable vector index", || {
        let r = c.run(DB, Document::new().with("listSearchIndexes", TABLE));
        let ready = batch(&r, "firstBatch").iter().any(|i| {
            matches!(i, Value::Document(d) if d.get("queryable") == Some(&Value::Boolean(true)))
        });
        ready.then_some(())
    });
    node
}

#[cfg(target_os = "linux")]
fn lsid(n: u8) -> Document {
    let id = Value::Binary { subtype: 4, bytes: vec![n; 16] };
    Document::new().with("id", id)
}

/// The reply of `sql` in the session `session`.
#[cfg(target_os = "linux")]
fn run(c: &mut Client, sql: &str, session: u8) -> Document {
    let cmd = Document::new()
        .with("sql", sql)
        .with("batchSize", 100_000)
        .with("maxTimeMS", 60_000)
        .with("lsid", lsid(session));
    c.run(DB, cmd)
}

#[cfg(target_os = "linux")]
fn id_of(v: &Value) -> i64 {
    let Value::Document(d) = v else { panic!("a row: {v:?}") };
    match d.get("_id") {
        Some(Value::Int32(id)) => i64::from(*id),
        Some(Value::Int64(id)) => *id,
        other => panic!("an _id: {other:?}"),
    }
}

/// The `_id` of every row of `reply`, in order.
#[cfg(target_os = "linux")]
fn ids(reply: &Document) -> Vec<i64> {
    assert!(ok(reply), "{reply:?}");
    batch(reply, "firstBatch").iter().map(id_of).collect()
}

/// The nearest `K` rows to `q` by a statement with `filter` (a `WHERE` or nothing).
#[cfg(target_os = "linux")]
fn nearest_sql(c: &mut Client, q: &[f64], filter: &str, session: u8) -> Vec<i64> {
    let sql = format!(
        "SELECT _id FROM {TABLE} {filter} ORDER BY vec_l2_distance(emb, {}) LIMIT {K}",
        literal(q)
    );
    ids(&run(c, &sql, session))
}

/// The `_id` of what `$vectorSearch` finds nearest to `q` with `CANDIDATES` candidates.
#[cfg(target_os = "linux")]
fn nearest_stage(c: &mut Client, q: &[f64], filter: Option<Document>) -> Vec<i64> {
    let mut spec = Document::new()
        .with("index", INDEX)
        .with("path", "emb")
        .with("queryVector", array(q))
        .with("numCandidates", i32::try_from(CANDIDATES).expect("candidates"))
        .with("limit", i32::try_from(K).expect("k"));
    if let Some(filter) = filter {
        spec = spec.with("filter", filter);
    }
    let stage = Value::Document(Document::new().with("$vectorSearch", spec));
    let r = c.run(
        DB,
        Document::new()
            .with("aggregate", TABLE)
            .with("pipeline", Value::Array(vec![stage]))
            .with("cursor", Document::new()),
    );
    ids(&r)
}

/// The share of `exact` that `found` has.
#[cfg(target_os = "linux")]
fn recall(found: &[i64], exact: &[i64]) -> f64 {
    let hits = found.iter().filter(|id| exact.contains(id)).count();
    hits as f64 / exact.len().max(1) as f64
}

/// The squared distance of the document `id` to `q`.
#[cfg(target_os = "linux")]
fn distance(id: i64, q: &[f64]) -> f64 {
    let v = vector(u64::try_from(id).expect("an id"));
    v.iter().zip(q).map(|(a, b)| (a - b) * (a - b)).sum()
}

#[cfg(target_os = "linux")]
fn an_order_by_a_distance_with_a_limit_searches_the_index_of_each_range() {
    let node = loaded();
    let mut c = Client::new(&node);
    // The exact order, read whole, in a session of its own.
    let r = run(&mut c, "SET vector_index_scan = off", 2);
    assert!(ok(&r), "{r:?}");
    let (mut sql_recall, mut stage_recall) = (0.0, 0.0);
    let (mut filtered_recall, mut filtered_stage_recall) = (0.0, 0.0);
    for n in 0..QUERIES {
        let q = vector(1_000_000 + n);
        let exact = nearest_sql(&mut c, &q, "", 2);
        assert_eq!(exact.len(), K);
        let before = vector_searches();
        let found = nearest_sql(&mut c, &q, "", 1);
        assert!(vector_searches() > before, "the statement read its ranges whole");
        assert_eq!(found.len(), K, "{found:?}");
        // The rows found come in the exact order of their distance.
        let distances: Vec<f64> = found.iter().map(|id| distance(*id, &q)).collect();
        assert!(distances.windows(2).all(|w| w[0] <= w[1]), "{found:?} {distances:?}");
        sql_recall += recall(&found, &exact);
        stage_recall += recall(&nearest_stage(&mut c, &q, None), &exact);
        // The prefilter on the index's `filter` field: every row found meets it.
        let category = i64::try_from(n).expect("n") % i64::from(CATEGORIES);
        let filter = format!("WHERE cat = {category}");
        let exact = nearest_sql(&mut c, &q, &filter, 2);
        let found = nearest_sql(&mut c, &q, &filter, 1);
        assert!(found.iter().all(|id| id % i64::from(CATEGORIES) == category), "{found:?}");
        filtered_recall += recall(&found, &exact);
        let by_stage = nearest_stage(&mut c, &q, Some(Document::new().with("cat", category)));
        filtered_stage_recall += recall(&by_stage, &exact);
    }
    let queries = QUERIES as f64;
    let (sql_recall, stage_recall) = (sql_recall / queries, stage_recall / queries);
    let (filtered_recall, filtered_stage_recall) =
        (filtered_recall / queries, filtered_stage_recall / queries);
    // In the form of the lines `scripts/test-linux.sh` shows of a program that passed.
    println!(
        "vector_recall: ok recall@{K} over {QUERIES} queries of {ROWS} vectors of {DIMS} dimensions: SQL \
         {sql_recall:.3}, $vectorSearch {stage_recall:.3}; with a prefilter: SQL {filtered_recall:.3}, \
         $vectorSearch {filtered_stage_recall:.3}"
    );
    assert!(sql_recall >= stage_recall, "SQL {sql_recall} below $vectorSearch {stage_recall}");
    assert!(
        filtered_recall >= filtered_stage_recall,
        "SQL {filtered_recall} below $vectorSearch {filtered_stage_recall} with a prefilter"
    );
    node.stop();
}

/// 026 FR-042: a row written just before the statement is found, as the search waits for the index to embed it.
#[cfg(target_os = "linux")]
fn a_search_waits_for_the_index_to_embed_what_came_before_its_mark() {
    let node = loaded();
    let mut c = Client::new(&node);
    let q = vector(7_777_777);
    // The index serves the collection as it was.
    let first = nearest_sql(&mut c, &q, "", 1);
    assert_eq!(first.len(), K);
    let r = c.run(DB, Document::new().with("insert", TABLE).with("documents", vec![row(ROWS, &q)]));
    assert!(ok(&r), "{r:?}");
    let before = vector_searches();
    let found = nearest_sql(&mut c, &q, "", 1);
    assert!(vector_searches() > before, "the statement read its ranges whole");
    if found.first() != Some(&i64::from(ROWS)) {
        let point = ids(&run(&mut c, &format!("SELECT _id FROM {TABLE} WHERE _id = {ROWS}"), 1));
        let stage = nearest_stage(&mut c, &q, None);
        let again = nearest_sql(&mut c, &q, "", 1);
        panic!(
            "found {found:?}; the row by its _id {point:?}; $vectorSearch {stage:?}; again {again:?}"
        );
    }
    node.stop();
}

/// 026 FR-043: under `vector_read_at = 'indexed'` the statement reads where the index embedded, without waiting: a
/// row written since is in no table of it, also outside the search; under `latest` it is.
#[cfg(target_os = "linux")]
fn under_indexed_the_statement_reads_where_the_index_embedded() {
    let node = loaded();
    let mut c = Client::new(&node);
    let q = vector(8_888_888);
    // A search brings the index up to now.
    let first = nearest_sql(&mut c, &q, "", 1);
    assert_eq!(first.len(), K);
    let r = c.run(DB, Document::new().with("insert", TABLE).with("documents", vec![row(ROWS, &q)]));
    assert!(ok(&r), "{r:?}");
    let r = run(&mut c, "SET vector_read_at = 'indexed'", 1);
    assert!(ok(&r), "{r:?}");
    let found = nearest_sql(&mut c, &q, "", 1);
    assert_eq!(found, first, "the row written after the index embedded is not read");
    let point = format!("SELECT _id FROM {TABLE} WHERE _id = {ROWS}");
    assert!(ids(&run(&mut c, &point, 1)).is_empty(), "the whole statement reads at that mark");
    let r = run(&mut c, "SET vector_read_at = 'latest'", 1);
    assert!(ok(&r), "{r:?}");
    let found = nearest_sql(&mut c, &q, "", 1);
    assert_eq!(found.first(), Some(&i64::from(ROWS)), "{found:?}");
    assert_eq!(ids(&run(&mut c, &point, 1)), [i64::from(ROWS)]);
    node.stop();
}

/// A value of a row of the `sql` command as the sqllogictest runner writes it.
#[cfg(target_os = "linux")]
fn text_of(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::Double(v) => teseladb_sqltest::slt::double(*v),
        Value::Int32(v) => v.to_string(),
        Value::Int64(v) => v.to_string(),
        Value::Boolean(v) => v.to_string(),
        Value::String(v) => v.clone(),
        other => format!("{other:?}"),
    }
}

/// 026 T148's file of the vector functions, run against the node through the `sql` command, as it runs in memory.
#[cfg(target_os = "linux")]
fn the_vector_file_passes_on_a_node() {
    let node = Node::start(config(Vec::new()), DiskPlace::Memory, None).expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../teseladb-sqltest/slt/vector.slt");
    let text = std::fs::read_to_string(path).expect("the file");
    let failures = teseladb_sqltest::slt::run_file(&text, |sql| {
        let r = run(&mut c, sql, 3);
        if !ok(&r) {
            let message = match r.get("errmsg") {
                Some(Value::String(m)) => m.clone(),
                _ => format!("{r:?}"),
            };
            let name = match r.get("codeName") {
                Some(Value::String(n)) => n.clone(),
                _ => String::new(),
            };
            return Err(format!("{name}: {message}"));
        }
        Ok(batch(&r, "firstBatch")
            .iter()
            .map(|row| match row {
                Value::Document(d) => d.iter().map(|(_, v)| text_of(v)).collect(),
                other => vec![text_of(other)],
            })
            .collect())
    });
    assert!(failures.is_empty(), "{failures:#?}");
    node.stop();
}

/// The `_id` and the `score` of every row of `reply`, in order.
#[cfg(target_os = "linux")]
fn scored(reply: &Document) -> Vec<(i64, f64)> {
    assert!(ok(reply), "{reply:?}");
    batch(reply, "firstBatch")
        .iter()
        .map(|row| {
            let Value::Document(d) = row else { panic!("a row: {row:?}") };
            let score = match d.get("score") {
                Some(Value::Double(s)) => *s,
                other => panic!("a score: {other:?}"),
            };
            (id_of(row), score)
        })
        .collect()
}

/// The reply of an aggregation of `TABLE` with `stages`.
#[cfg(target_os = "linux")]
fn aggregate(c: &mut Client, stages: Vec<Document>) -> Document {
    let pipeline = stages.into_iter().map(Value::Document).collect();
    c.run(
        DB,
        Document::new()
            .with("aggregate", TABLE)
            .with("pipeline", Value::Array(pipeline))
            .with("cursor", Document::new()),
    )
}

/// The `$project` that keeps `_id` and the score of the stage's metadata `meta` as `score`.
#[cfg(target_os = "linux")]
fn keep_score(meta: &str) -> Document {
    let score = Document::new().with("$meta", meta);
    Document::new().with("$project", Document::new().with("_id", 1).with("score", score))
}

/// The error message of `reply`.
#[cfg(target_os = "linux")]
fn errmsg(reply: &Document) -> String {
    assert!(!ok(reply), "an error: {reply:?}");
    match reply.get("errmsg") {
        Some(Value::String(m)) => m.clone(),
        _ => format!("{reply:?}"),
    }
}

/// Whether two lists of rows have the same `_id` in the same order and scores within float rounding.
#[cfg(target_os = "linux")]
fn same_rows(a: &[(i64, f64)], b: &[(i64, f64)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|((x, s), (y, t))| x == y && (s - t).abs() <= 1e-6 * s.abs().max(1.0))
}

/// 026 FR-054, FR-055: `vector_search()`, `text_search()` and `hybrid_search()` give the rows of `$vectorSearch`, of
/// `$search` and of their fusion, with the same scores, and their errors; their rows join the table by `_id`.
#[cfg(target_os = "linux")]
fn the_search_functions_give_the_rows_of_their_stages() {
    let node = loaded();
    let mut c = Client::new(&node);
    let mappings = Document::new().with("mappings", Document::new().with("dynamic", true));
    let text_index = Document::new().with("name", "ti").with("definition", mappings);
    let r = c.run(
        DB,
        Document::new()
            .with("createSearchIndexes", TABLE)
            .with("indexes", Value::Array(vec![Value::Document(text_index)])),
    );
    assert!(ok(&r), "{r:?}");
    until("two queryable search indexes", || {
        let r = c.run(DB, Document::new().with("listSearchIndexes", TABLE));
        let all = batch(&r, "firstBatch");
        let ready = all.len() == 2
            && all.iter().all(|i| {
                matches!(i, Value::Document(d) if d.get("queryable") == Some(&Value::Boolean(true)))
            });
        ready.then_some(())
    });
    let q = vector(5_555_555);
    let stage = |filter: Option<Document>, exact: bool| {
        let mut spec = Document::new()
            .with("index", INDEX)
            .with("path", "emb")
            .with("queryVector", array(&q))
            .with("limit", i32::try_from(K).expect("k"));
        spec = match exact {
            true => spec.with("exact", true),
            false => spec.with("numCandidates", i32::try_from(CANDIDATES).expect("candidates")),
        };
        if let Some(filter) = filter {
            spec = spec.with("filter", filter);
        }
        vec![Document::new().with("$vectorSearch", spec), keep_score("vectorSearchScore")]
    };
    // A vector, with the candidates of the stage.
    let sql =
        format!("SELECT _id, score FROM vector_search('{TABLE}', '{INDEX}', {}, {K})", literal(&q));
    let found = scored(&run(&mut c, &sql, 4));
    let by_stage = scored(&aggregate(&mut c, stage(None, false)));
    assert_eq!(found.len(), K);
    assert!(same_rows(&found, &by_stage), "{found:?} {by_stage:?}");
    // `filter` as JSON text, and `exact`.
    let sql = format!(
        "SELECT _id, score FROM vector_search('{TABLE}', '{INDEX}', {}, {K}, '{{\"cat\": 2}}', {CANDIDATES})",
        literal(&q)
    );
    let found = scored(&run(&mut c, &sql, 4));
    let by_stage = scored(&aggregate(&mut c, stage(Some(Document::new().with("cat", 2)), false)));
    assert!(found.iter().all(|(id, _)| id % i64::from(CATEGORIES) == 2), "{found:?}");
    assert!(same_rows(&found, &by_stage), "{found:?} {by_stage:?}");
    let sql = format!(
        "SELECT _id, score FROM vector_search('{TABLE}', '{INDEX}', {}, {K}, NULL, NULL, true)",
        literal(&q)
    );
    let found = scored(&run(&mut c, &sql, 4));
    assert!(same_rows(&found, &scored(&aggregate(&mut c, stage(None, true)))), "{found:?}");
    // A filter that is no JSON document.
    let sql =
        format!("SELECT * FROM vector_search('{TABLE}', '{INDEX}', {}, {K}, '{{cat')", literal(&q));
    assert!(errmsg(&run(&mut c, &sql, 4)).contains("filter"));
    // An index that does not exist finds nothing, as the stage; one of the other type fails as the stage fails.
    let sql = format!("SELECT * FROM vector_search('{TABLE}', 'nope', {}, {K})", literal(&q));
    assert!(ids(&run(&mut c, &sql, 4)).is_empty());
    let sql = format!("SELECT * FROM vector_search('{TABLE}', 'ti', {}, {K})", literal(&q));
    let refused = errmsg(&run(&mut c, &sql, 4));
    assert!(refused.contains("must be indexed as \"vector\""), "{refused}");
    // The rows join the table by `_id`.
    let sql = format!(
        "SELECT v.cat AS cat, s._id AS id FROM vector_search('{TABLE}', '{INDEX}', {}, {K}) AS s \
         JOIN {TABLE} AS v ON v._id = s._id",
        literal(&q)
    );
    let joined = run(&mut c, &sql, 4);
    assert!(ok(&joined), "{joined:?}");
    let rows = batch(&joined, "firstBatch");
    assert_eq!(rows.len(), K, "{joined:?}");
    for row in &rows {
        let Value::Document(d) = row else { panic!("a row") };
        let cat = match d.get("cat") {
            Some(Value::Int32(n)) => i64::from(*n),
            Some(Value::Int64(n)) => *n,
            other => panic!("a cat: {other:?}"),
        };
        let id = match d.get("id") {
            Some(Value::Int32(n)) => i64::from(*n),
            Some(Value::Int64(n)) => *n,
            other => panic!("an id: {other:?}"),
        };
        assert_eq!(cat, id % i64::from(CATEGORIES), "{row:?}");
    }
    // `text_search()` gives the first k of `$search` with their scores.
    let text =
        Document::new().with("query", "azul").with("path", Document::new().with("wildcard", "*"));
    let search = Document::new().with("index", "ti").with("text", text);
    let by_stage = scored(&aggregate(
        &mut c,
        vec![
            Document::new().with("$search", search),
            Document::new().with("$limit", 5),
            keep_score("searchScore"),
        ],
    ));
    let found = scored(&run(
        &mut c,
        &format!("SELECT _id, score FROM text_search('{TABLE}', 'ti', 'azul', 5)"),
        4,
    ));
    assert_eq!(found.len(), 5);
    assert!(found.iter().all(|(id, _)| id % i64::from(CATEGORIES) == 2), "{found:?}");
    assert!(same_rows(&found, &by_stage), "{found:?} {by_stage:?}");
    // `hybrid_search()` embeds its text for the vector index as `$vectorSearch` does with a text query: over a field
    // that is no `autoEmbed` field it fails as the stage fails.
    let text_query = Document::new()
        .with("index", INDEX)
        .with("path", "emb")
        .with("query", Document::new().with("text", "azul"))
        .with("numCandidates", 100)
        .with("limit", 5);
    let stage_error =
        errmsg(&aggregate(&mut c, vec![Document::new().with("$vectorSearch", text_query)]));
    let sql = format!("SELECT * FROM hybrid_search('{TABLE}', '{INDEX}', 'ti', 'azul', 5)");
    let hybrid_error = errmsg(&run(&mut c, &sql, 4));
    let not_defined = "is not defined in Automated Embedding index";
    assert!(stage_error.contains(not_defined), "{stage_error}");
    assert!(hybrid_error.contains(not_defined), "{hybrid_error}");
    node.stop();
}

/// The reply of `sql` with `parameters` in the session `session`.
#[cfg(target_os = "linux")]
fn run_with(c: &mut Client, sql: &str, parameters: Vec<Value>, session: u8) -> Document {
    let cmd = Document::new()
        .with("sql", sql)
        .with("parameters", Value::Array(parameters))
        .with("batchSize", 100_000)
        .with("maxTimeMS", 60_000)
        .with("lsid", lsid(session));
    c.run(DB, cmd)
}

/// `v` as a BSON vector of float32.
#[cfg(target_os = "linux")]
fn bson_vector(v: &[f64]) -> Value {
    let mut bytes = vec![0x27, 0];
    for x in v {
        bytes.extend_from_slice(&(*x as f32).to_le_bytes());
    }
    Value::Binary { subtype: 9, bytes }
}

/// 026 FR-050, FR-059 (T160): a vector column goes out of the `sql` command as a BSON vector of float32 (the HTTP
/// port's JSON is this command's answer, and its Arrow stream and Flight SQL carry the statement's own
/// `FixedSizeList<Float32>`); a vector comes in as a parameter in the form of each protocol (a BSON vector, an array
/// of numbers, the BI protocol's text) and the order by its distance still searches the index; the introspection
/// shows the field the index gives its dimensions as `VECTOR(n)`.
#[cfg(target_os = "linux")]
fn a_vector_goes_out_as_a_bson_vector_and_comes_in_as_each_protocol_sends_it() {
    let node = loaded();
    let mut c = Client::new(&node);
    let r = run(&mut c, &format!("SELECT emb FROM {TABLE} WHERE _id = 3"), 5);
    assert!(ok(&r), "{r:?}");
    let rows = batch(&r, "firstBatch");
    let Some(Value::Document(row)) = rows.first() else { panic!("a row: {r:?}") };
    assert_eq!(row.get("emb"), Some(&bson_vector(&vector(3))), "{r:?}");
    let q = vector(4_444_444);
    let expected = nearest_sql(&mut c, &q, "", 5);
    let sql = format!("SELECT _id FROM {TABLE} ORDER BY vec_l2_distance(emb, $1) LIMIT {K}");
    let text: Vec<String> = q.iter().map(|x| format!("{x}")).collect();
    let forms = [bson_vector(&q), array(&q), Value::from(format!("[{}]", text.join(",")))];
    for form in forms {
        let before = vector_searches();
        let found = ids(&run_with(&mut c, &sql, vec![form.clone()], 5));
        assert!(vector_searches() > before, "{form:?}: the statement read its ranges whole");
        assert_eq!(found, expected, "{form:?}");
    }
    let sql = format!(
        "SELECT data_type FROM information_schema.columns WHERE table_name = '{TABLE}' AND \
         column_name = 'emb'"
    );
    let r = run(&mut c, &sql, 5);
    assert!(ok(&r), "{r:?}");
    let types: Vec<String> = batch(&r, "firstBatch")
        .iter()
        .map(|row| match row {
            Value::Document(d) => text_of(d.get("data_type").unwrap_or(&Value::Null)),
            other => text_of(other),
        })
        .collect();
    assert_eq!(types, vec![format!("VECTOR({DIMS})")], "{r:?}");
    node.stop();
}

/// The code of a reply that failed.
#[cfg(target_os = "linux")]
fn code(r: &Document) -> Option<i32> {
    match r.get("code") {
        Some(Value::Int32(c)) => Some(*c),
        _ => None,
    }
}

/// `Unauthorized`.
#[cfg(target_os = "linux")]
const UNAUTHORIZED: i32 = 13;

/// 026 FR-061, FR-107 (T161): the vector functions and the search functions take the privileges of the `sql` command,
/// the ones `POST /v1/sql` and the MCP `sql` tool run with: a user with `find` on the collection reads its vectors,
/// orders by their distance and searches its index; one without it gets `Unauthorized` for each, also with only
/// `find` on another collection or only writes on this one.
#[cfg(target_os = "linux")]
fn reading_or_searching_a_vector_by_sql_needs_find_on_its_collection() {
    use secured::{PASSWORD, ROOT_PASSWORD, login};

    let node = secured::secured(Vec::new());
    let mut root = Client::new(&node);
    assert!(ok(&login(&mut root, "root", ROOT_PASSWORD)));
    until("the SQL gates of the node", || ok(&run(&mut root, "SELECT 1", 6)).then_some(()));
    let rows: Vec<Value> = (0..3).map(|i| row(i, &vector(i as u64))).collect();
    let r = root.run(DB, Document::new().with("insert", TABLE).with("documents", rows));
    assert!(ok(&r), "{r:?}");
    let r = root.run(
        DB,
        Document::new().with("insert", "other").with("documents", vec![row(9, &vector(9))]),
    );
    assert!(ok(&r), "{r:?}");
    let emb = Document::new()
        .with("type", "vector")
        .with("path", "emb")
        .with("numDimensions", i32::try_from(DIMS).expect("dims"))
        .with("similarity", "euclidean");
    let index = Document::new().with("name", INDEX).with("type", "vectorSearch").with(
        "definition",
        Document::new().with("fields", Value::Array(vec![Value::Document(emb)])),
    );
    let r = root.run(
        DB,
        Document::new()
            .with("createSearchIndexes", TABLE)
            .with("indexes", Value::Array(vec![Value::Document(index)])),
    );
    assert!(ok(&r), "{r:?}");
    until("a queryable vector index", || {
        let r = root.run(DB, Document::new().with("listSearchIndexes", TABLE));
        let ready = batch(&r, "firstBatch").iter().any(|i| {
            matches!(i, Value::Document(d) if d.get("queryable") == Some(&Value::Boolean(true)))
        });
        ready.then_some(())
    });
    let role = |name: &str, collection: &str, actions: &[&str]| {
        let resource = Document::new().with("db", DB).with("collection", collection);
        let actions = Value::Array(actions.iter().map(|a| Value::from(*a)).collect());
        let privilege = Document::new().with("resource", resource).with("actions", actions);
        Document::new()
            .with("createRole", name)
            .with("privileges", Value::Array(vec![Value::Document(privilege)]))
            .with("roles", Value::Array(Vec::new()))
    };
    for (name, collection, actions) in [
        ("readsVectors", TABLE, &["find"][..]),
        ("readsOther", "other", &["find"][..]),
        ("writesVectors", TABLE, &["insert", "update", "remove"][..]),
    ] {
        let r = root.run("admin", role(name, collection, actions));
        assert!(ok(&r), "{name}: {r:?}");
        let user = Document::new()
            .with("createUser", format!("u-{name}"))
            .with("pwd", PASSWORD)
            .with(
                "roles",
                Value::Array(vec![Value::Document(
                    Document::new().with("role", name).with("db", "admin"),
                )]),
            )
            .with("mechanisms", Value::Array(vec![Value::from("SCRAM-SHA-256")]));
        let r = root.run("admin", user);
        assert!(ok(&r), "{name}: {r:?}");
    }
    let q = vector(3_333_333);
    let statements = [
        (format!("SELECT emb FROM {TABLE}"), Vec::new()),
        (format!("SELECT vec_l2_distance(emb, $1) AS d FROM {TABLE}"), vec![bson_vector(&q)]),
        (
            format!("SELECT _id FROM {TABLE} ORDER BY vec_cosine_distance(emb, $1) LIMIT 2"),
            vec![array(&q)],
        ),
        (
            format!("SELECT _id FROM vector_search('{TABLE}', '{INDEX}', {}, 2)", literal(&q)),
            Vec::new(),
        ),
    ];
    for (name, reads) in [("readsVectors", true), ("readsOther", false), ("writesVectors", false)] {
        let mut c = Client::new(&node);
        let r = login(&mut c, &format!("u-{name}"), PASSWORD);
        assert!(ok(&r), "{name}: {r:?}");
        for (sql, parameters) in &statements {
            let r = run_with(&mut c, sql, parameters.clone(), 6);
            if reads {
                assert!(ok(&r), "{name}: {sql}: {r:?}");
                assert!(!batch(&r, "firstBatch").is_empty(), "{name}: {sql}: {r:?}");
            } else {
                assert_eq!(code(&r), Some(UNAUTHORIZED), "{name}: {sql}: {r:?}");
            }
        }
    }
    node.stop();
}

/// The statements of the `sql` blocks of the section `## Vectors` of `docs/native-sql.md`, in order: each ends with a
/// `;` at the end of its line.
#[cfg(target_os = "linux")]
fn page_examples() -> Vec<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/native-sql.md");
    let page = std::fs::read_to_string(path).expect("the page");
    let start = page.find("\n## Vectors\n").expect("the section");
    let section = &page[start + 1..];
    let section = &section[..section[3..].find("\n## ").map_or(section.len(), |end| end + 3)];
    let mut statements = Vec::new();
    let mut in_block = false;
    let mut statement = String::new();
    for line in section.lines() {
        match (in_block, line.trim()) {
            (false, "```sql") => in_block = true,
            (true, "```") => in_block = false,
            (true, text) => {
                statement.push_str(text);
                statement.push('\n');
                if text.ends_with(';') {
                    statements.push(statement.trim().trim_end_matches(';').to_owned());
                    statement.clear();
                }
            }
            _ => {}
        }
    }
    assert!(statement.is_empty(), "a statement without its `;`: {statement}");
    statements
}

/// 026 FR-053 (T164): every example of the section on vectors of `docs/native-sql.md` runs on a node, over the
/// collection the section describes; an order by a distance it says searches the index does.
#[cfg(target_os = "linux")]
fn the_examples_of_the_native_sql_page_run_on_a_node() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let rows: Vec<Value> = (1..=6)
        .map(|i: i32| {
            let v = [f64::from(i) / 10.0, f64::from(i) / 5.0, 0.3];
            Value::Document(
                Document::new().with("_id", i).with("emb", array(&v)).with("cat", i % 2),
            )
        })
        .collect();
    let r = c.run(DB, Document::new().with("insert", "docs").with("documents", rows));
    assert!(ok(&r), "{r:?}");
    let field = |kind: &str, path: &str| Document::new().with("type", kind).with("path", path);
    let emb = field("vector", "emb").with("numDimensions", 3).with("similarity", "euclidean");
    let fields = vec![Value::Document(emb), Value::Document(field("filter", "cat"))];
    let index = Document::new()
        .with("name", "by_emb")
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", Value::Array(fields)));
    let r = c.run(
        DB,
        Document::new()
            .with("createSearchIndexes", "docs")
            .with("indexes", Value::Array(vec![Value::Document(index)])),
    );
    assert!(ok(&r), "{r:?}");
    until("a queryable vector index", || {
        let r = c.run(DB, Document::new().with("listSearchIndexes", "docs"));
        let ready = batch(&r, "firstBatch").iter().any(|i| {
            matches!(i, Value::Document(d) if d.get("queryable") == Some(&Value::Boolean(true)))
        });
        ready.then_some(())
    });
    let examples = page_examples();
    assert!(examples.len() >= 10, "{examples:?}");
    // An order by a distance searches the index while `vector_index_scan` is on, and is exact while it is off.
    let mut scan_on = true;
    for sql in &examples {
        let before = vector_searches();
        let r = run(&mut c, sql, 7);
        assert!(ok(&r), "{sql}: {r:?}");
        if let Some(value) = sql.strip_prefix("SET vector_index_scan = ") {
            scan_on = value == "on";
        }
        if !sql.contains("ORDER BY") || sql.starts_with("EXPLAIN") {
            continue;
        }
        let searched = vector_searches() > before;
        if searched != scan_on {
            let explained = run(&mut c, &format!("EXPLAIN {sql}"), 7);
            panic!(
                "{sql}: searched the index {searched}, vector_index_scan on {scan_on}; {explained:?}"
            );
        }
    }
    node.stop();
}

/// The collection of [`the_plan_does_not_change_the_rows_when_fewer_than_k_have_a_distance`].
#[cfg(target_os = "linux")]
const SPARSE: &str = "sparse";
/// Its documents with a vector, `_id` 0 to 5, and without one, `_id` 100 to 105.
#[cfg(target_os = "linux")]
const SPARSE_ROWS: i32 = 6;

/// 026 FR-053: with fewer than k rows with a distance, the search of the index completes its k with rows without one,
/// after them, as the exact order does (`NULLS LAST`); the prefilter holds for those rows too.
#[cfg(target_os = "linux")]
fn the_plan_does_not_change_the_rows_when_fewer_than_k_have_a_distance() {
    let node =
        Node::start(NodeConfig { cores: Some(4), ..config(Vec::new()) }, DiskPlace::Memory, None)
            .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    let with: Vec<Value> = (0..SPARSE_ROWS)
        .map(|i| {
            let v = [f64::from(i), 0.0];
            Value::Document(
                Document::new().with("_id", i).with("emb", array(&v)).with("cat", i % 2),
            )
        })
        .collect();
    let without: Vec<Value> = (100..100 + SPARSE_ROWS)
        .map(|i| Value::Document(Document::new().with("_id", i).with("cat", i % 2)))
        .collect();
    let documents: Vec<Value> = with.into_iter().chain(without).collect();
    let r = c.run(DB, Document::new().with("insert", SPARSE).with("documents", documents));
    assert!(ok(&r), "{r:?}");
    let field = |kind: &str, path: &str| Document::new().with("type", kind).with("path", path);
    let emb = field("vector", "emb").with("numDimensions", 2).with("similarity", "euclidean");
    let fields = vec![Value::Document(emb), Value::Document(field("filter", "cat"))];
    let index = Document::new()
        .with("name", INDEX)
        .with("type", "vectorSearch")
        .with("definition", Document::new().with("fields", Value::Array(fields)));
    let r = c.run(
        DB,
        Document::new()
            .with("createSearchIndexes", SPARSE)
            .with("indexes", Value::Array(vec![Value::Document(index)])),
    );
    assert!(ok(&r), "{r:?}");
    until("a queryable vector index", || {
        let r = c.run(DB, Document::new().with("listSearchIndexes", SPARSE));
        let ready = batch(&r, "firstBatch").iter().any(|i| {
            matches!(i, Value::Document(d) if d.get("queryable") == Some(&Value::Boolean(true)))
        });
        ready.then_some(())
    });
    let r = run(&mut c, "SET vector_index_scan = off", 2);
    assert!(ok(&r), "{r:?}");
    let statement = |filter: &str, k: i32| {
        format!(
            "SELECT _id FROM {SPARSE} {filter} ORDER BY vec_l2_distance(emb, \
             CAST('[0, 0]' AS VECTOR(2))) LIMIT {k}"
        )
    };
    // (the WHERE, the limit, the rows with a distance in order, how many rows without one follow, which they may be)
    let cases: [(&str, i32, Vec<i64>, usize, Vec<i64>); 4] = [
        ("", 12, vec![0, 1, 2, 3, 4, 5], 6, (100..106).collect()),
        ("", 8, vec![0, 1, 2, 3, 4, 5], 2, (100..106).collect()),
        ("WHERE cat = 1", 10, vec![1, 3, 5], 3, vec![101, 103, 105]),
        ("WHERE cat = 0", 4, vec![0, 2, 4], 1, vec![100, 102, 104]),
    ];
    for (filter, k, nearest, nulls, allowed) in cases {
        let sql = statement(filter, k);
        let before = vector_searches();
        let found = ids(&run(&mut c, &sql, 1));
        assert!(vector_searches() > before, "{sql}: the statement read its ranges whole");
        let exact = ids(&run(&mut c, &sql, 2));
        for (path, got) in [("index", &found), ("exact", &exact)] {
            assert_eq!(got.len(), nearest.len() + nulls, "{sql} by the {path}: {got:?}");
            assert_eq!(got[..nearest.len()], nearest[..], "{sql} by the {path}: {got:?}");
            let tail = &got[nearest.len()..];
            assert!(tail.iter().all(|id| allowed.contains(id)), "{sql} by the {path}: {got:?}");
        }
        if nulls == allowed.len() {
            let (mut a, mut b) = (found.clone(), exact.clone());
            a.sort_unstable();
            b.sort_unstable();
            assert_eq!(a, b, "{sql}: the index {found:?}, the exact order {exact:?}");
        }
    }
    node.stop();
}

/// The components of a BSON vector of float32.
#[cfg(target_os = "linux")]
fn components(v: &Value) -> Vec<f32> {
    let Value::Binary { subtype: 9, bytes } = v else { panic!("not a vector: {v:?}") };
    assert_eq!(bytes[..2], [0x27, 0], "{v:?}");
    bytes[2..].as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

/// The reply of `sql` over database `db` of the test model's collection.
#[cfg(target_os = "linux")]
fn run_db(c: &mut Client, sql: &str) -> Document {
    let cmd = Document::new().with("sql", sql).with("batchSize", 1000).with("maxTimeMS", 60_000);
    c.run("db", cmd)
}

/// 026 FR-056 (T190, `contracts/provider.md`, `contracts/sql-vector.md`): `embed()` with a model of the tenant's
/// provider sends the texts to the provider when the statement runs, with the provider's query key (the fake provider
/// checks the key of each request), and gives its vectors; over a column it embeds at most 1,000 rows a statement:
/// it holds the rows until it has them all, and a statement over more is refused at the 1,001st, before any of its
/// texts leaves. The provider is a local fake over TLS.
#[cfg(target_os = "linux")]
fn embed_with_a_providers_model_asks_the_provider_with_the_query_key() {
    let _log = fake_provider::NodeLog;
    let (node, mut c, asked) = fake_provider::setup();
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let m = fake_provider::MODEL;
    let first = |r: &Document| -> Document {
        assert!(ok(r), "{r:?}");
        match batch(r, "firstBatch").first() {
            Some(Value::Document(d)) => d.clone(),
            other => panic!("{other:?} in {r:?}"),
        }
    };
    let queries = |asked: &fake_provider::Asked| -> Vec<Vec<String>> {
        let all = asked.lock().unwrap();
        all.iter().filter(|(mode, _)| mode == "query").map(|(_, t)| t.clone()).collect()
    };
    // A constant: the provider's vector counts the words, «cat» first, «dog» second.
    let r = run_db(&mut c, &format!("SELECT embed('{m}', 'cat cat dog') AS v"));
    let v = components(first(&r).get("v").expect("v"));
    assert_eq!(v.len(), fake_provider::DIMS);
    assert_eq!(v[..3], [2.0, 1.0, 0.0]);
    assert_eq!(queries(&asked), [vec!["cat cat dog".to_owned()]]);
    // Over a column: the texts of the rows go to the provider.
    let docs: Vec<Document> = [(1, "cat"), (2, "dog dog"), (3, "car")]
        .iter()
        .map(|(id, t)| Document::new().with("_id", *id).with("t", *t))
        .collect();
    let r = c
        .run("db", Document::new().with("insert", "c").with("documents", fake_provider::arr(docs)));
    assert!(ok(&r), "{r:?}");
    let r = run_db(&mut c, &format!("SELECT _id, embed('{m}', t) AS v FROM c ORDER BY _id"));
    assert_eq!(batch(&r, "firstBatch").len(), 3, "{r:?}");
    let sent: usize = queries(&asked).iter().map(Vec::len).sum();
    assert_eq!(sent, 4, "{:?}", queries(&asked));
    // Exactly 1,000 rows over a column: embedded, in batches. Texts of 2 KB, so that a step of the projection
    // evaluates part of the rows and the texts would go to the provider over several steps.
    let long = vec!["cat"; 500].join(" ");
    let many: Vec<Document> =
        (10..1007).map(|id| Document::new().with("_id", id).with("t", long.as_str())).collect();
    let r = c
        .run("db", Document::new().with("insert", "c").with("documents", fake_provider::arr(many)));
    assert!(ok(&r), "{r:?}");
    let r = run_db(&mut c, &format!("SELECT embed('{m}', t) AS v FROM c"));
    assert!(ok(&r), "{r:?}");
    assert_eq!(batch(&r, "firstBatch").len(), 1000, "1,000 rows");
    let after: usize = queries(&asked).iter().map(Vec::len).sum();
    assert_eq!(after - sent, 1000, "the 1,000 texts went to the provider");
    // The 1,001st row: the statement is refused before any text leaves (no request at all).
    let r = c.run(
        "db",
        Document::new().with("insert", "c").with(
            "documents",
            fake_provider::arr(vec![Document::new().with("_id", 5000).with("t", long.as_str())]),
        ),
    );
    assert!(ok(&r), "{r:?}");
    let requests = asked.lock().unwrap().len();
    let r = run_db(&mut c, &format!("SELECT embed('{m}', t) AS v FROM c"));
    assert!(!ok(&r), "{r:?}");
    let said = format!("{r:?}");
    assert!(said.contains("at most 1000 rows"), "{said}");
    assert_eq!(asked.lock().unwrap().len(), requests, "the refused statement sent no request");
    let printed = format!("{:?}", asked.lock().unwrap());
    assert!(!printed.contains(&fake_provider::test_key(2)), "no key in what the provider kept");
    node.stop();
}

/// 026 FR-056 (T157): `embed(model, text [, mode])` with a static model loaded on the node gives the model's vector
/// as a BSON vector: of a constant (computed when the statement is planned), and of a column, by which a statement
/// orders the rows; the vector functions take it. A model the catalog does not have, a mode the function does not
/// take and a text without a vector fail the statement with their errors.
#[cfg(target_os = "linux")]
fn embed_gives_the_vector_of_a_static_model_of_the_node() {
    let node = Node::start(
        NodeConfig {
            cores: Some(4),
            inference: teseladb_server::node_versions::inference(&[], embed::MEMORY),
            ..config(Vec::new())
        },
        DiskPlace::Memory,
        None,
    )
    .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    embed::load(&mut c, &embed::static_file());
    let first = |r: &Document| -> Document {
        assert!(ok(r), "{r:?}");
        match batch(r, "firstBatch").first() {
            Some(Value::Document(d)) => d.clone(),
            other => panic!("{other:?} in {r:?}"),
        }
    };
    let near = |got: &[f32], want: &[f32]| {
        got.len() == want.len() && got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-5)
    };
    // «gato» is [0.6, 0.8, 0, 0], in either mode: the model has no prefixes.
    let m = embed::MODEL;
    for mode in ["", ", 'query'", ", 'document'"] {
        let r = run_db(&mut c, &format!("SELECT embed('{m}', 'gato'{mode}) AS v"));
        let v = components(first(&r).get("v").expect("v"));
        assert!(near(&v, &[0.6, 0.8, 0.0, 0.0]), "{mode}: {v:?}");
    }
    let r = run_db(&mut c, &format!("SELECT vec_dims(embed('{m}', 'perro')) AS d"));
    // An Int32 column goes out as a BSON long, as every whole number of the `sql` command's answer.
    assert_eq!(first(&r).get("d"), Some(&Value::Int64(4)), "{r:?}");
    // Over a column: the four texts with a vector, nearest to «gato» first.
    embed::insert(&mut c, embed::texts());
    let sql = format!(
        "SELECT _id FROM c WHERE _id <= 4 ORDER BY \
         vec_cosine_distance(embed('{m}', t, 'document'), embed('{m}', 'gato')), _id"
    );
    let r = run_db(&mut c, &sql);
    assert_eq!(ids(&r), [3, 1, 2, 4]);
    let r = run_db(
        &mut c,
        &format!("SELECT _id, embed('{m}', t) AS v FROM c WHERE _id <= 4 ORDER BY _id"),
    );
    assert_eq!(batch(&r, "firstBatch").len(), 4, "{r:?}");
    for (sql, want) in [
        (
            "SELECT embed('acme/none', 'gato')".to_owned(),
            Some(teseladb_wire::error::EMBEDDING_MODEL_NOT_FOUND.code),
        ),
        // «xyz» has no token the model knows.
        (
            format!("SELECT embed('{m}', t) FROM c WHERE _id = 5"),
            Some(teseladb_wire::error::BAD_VALUE.code),
        ),
        (format!("SELECT embed('{m}', 'gato', 'passage')"), None),
    ] {
        let r = run_db(&mut c, &sql);
        assert!(!ok(&r), "{sql}: {r:?}");
        if let Some(want) = want {
            assert_eq!(code(&r), Some(want), "{sql}: {r:?}");
        }
        assert!(errmsg(&r).len() > 3, "{sql}: {r:?}");
    }
    let r = run_db(&mut c, &format!("SELECT embed('{m}', 'gato', 'passage')"));
    assert!(errmsg(&r).contains("the mode is 'query' or 'document'"), "{r:?}");
    node.stop();
}

/// The clients that send statements at once in [`sessions_with_embed_and_without_run_at_once_on_a_node`].
#[cfg(target_os = "linux")]
const AT_ONCE: usize = 6;

/// How long they send them.
#[cfg(target_os = "linux")]
const AT_ONCE_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// The documents of the table the statements without `embed()` read.
#[cfg(target_os = "linux")]
const AT_ONCE_ROWS: u64 = 200;

/// Probador F001: statements of several sessions run at once on a node, half of them with `embed()` (whose model the
/// statement reads from Group 0 while it is planned, giving the core back) and half reading a table by `_id`, each
/// command with a session of its own. The node aborted in seconds with «RefCell already borrowed»: a statement held
/// the sessions of its shard while it waited, and the next statement of the shard read them. For 30 s every
/// statement answers and the node keeps running.
#[cfg(target_os = "linux")]
fn sessions_with_embed_and_without_run_at_once_on_a_node() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;
    let node = Node::start(
        NodeConfig {
            cores: Some(4),
            inference: teseladb_server::node_versions::inference(&[], embed::MEMORY),
            ..config(Vec::new())
        },
        DiskPlace::Memory,
        None,
    )
    .expect("a node");
    assert!(node.wait_ready(READY));
    assert!(node.wait_sql_ready(READY), "the SQL gates of the node never opened");
    let mut c = Client::new(&node);
    embed::load(&mut c, &embed::static_file());
    let docs: Vec<Document> = (0..AT_ONCE_ROWS)
        .map(|i| Document::new().with("_id", format!("d{i}")).with("t", format!("gato {i}")))
        .collect();
    embed::insert(&mut c, docs);
    let sessions = AtomicU64::new(0);
    let answered = AtomicU64::new(0);
    let end = Instant::now() + AT_ONCE_FOR;
    let m = embed::MODEL;
    let port = node.client_addrs()[0];
    std::thread::scope(|s| {
        for k in 0..AT_ONCE {
            let (sessions, answered) = (&sessions, &answered);
            s.spawn(move || {
                let mut c = Client::new(&port);
                let mut i = k as u64;
                while Instant::now() < end {
                    i += 1;
                    let sql = match i % 2 {
                        0 => format!("SELECT embed('{m}', 'gato {i} perro') AS e"),
                        _ => format!("SELECT _id FROM c WHERE _id = 'd{}'", i % AT_ONCE_ROWS),
                    };
                    let n = sessions.fetch_add(1, Ordering::Relaxed);
                    let id = Value::Binary { subtype: 4, bytes: n.to_le_bytes().repeat(2) };
                    let cmd = Document::new()
                        .with("sql", sql.as_str())
                        .with("maxTimeMS", 60_000)
                        .with("lsid", Document::new().with("id", id));
                    let r = c.run("db", cmd);
                    assert!(ok(&r), "{sql}: {r:?}");
                    assert_eq!(batch(&r, "firstBatch").len(), 1, "{sql}: {r:?}");
                    answered.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    assert!(answered.load(Ordering::Relaxed) > AT_ONCE as u64, "the clients sent statements");
    let r = run_db(&mut c, "SELECT 1 AS one");
    assert!(ok(&r), "the node still answers: {r:?}");
    node.stop();
}

/// The tests run on Linux only (D-177): elsewhere the program does nothing.
#[cfg(not(target_os = "linux"))]
fn main() {}
