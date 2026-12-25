//! 026 T325 and T327 (FR-086, FR-087, FR-088) on a node: a cross encoder imported with its tokenizer inside its model file
//! (`contracts/model-catalog.md`) scores the rows of `tesela_rerank` with the tokenizer the node reads from that file, and
//! a model the catalog does not have or that is no cross encoder is refused.
//!
//! The ids each pair should get are written by hand from the vocabulary of the test tokenizer, so that the node's
//! reading of the file is checked against the tokenizer the import read, not against itself.

#[cfg(target_os = "linux")]
#[path = "common/admin.rs"]
mod admin;
#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
/// The static model of the level-1 tests: a `READY` model of the catalog that is not a cross encoder.
#[cfg(target_os = "linux")]
#[path = "common/embed.rs"]
mod embed;
#[cfg(target_os = "linux")]
#[path = "common/graph_model.rs"]
mod graph_model;
/// The writer of the graph format of the importer's tests.
#[cfg(target_os = "linux")]
#[path = "../../teseladb-embed/src/import/tests/onnx.rs"]
#[allow(dead_code)]
mod onnx;
#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;
#[cfg(target_os = "linux")]
#[path = "common/rel_client.rs"]
mod rel_client;

#[cfg(target_os = "linux")]
use teseladb_server::inference_pool::PoolOpts;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;
#[cfg(target_os = "linux")]
use teseladb_server::procs::{NodeArgs, start_self};

#[cfg(target_os = "linux")]
use admin::Admin;
#[cfg(target_os = "linux")]
use graph_model::{CLS, SEP};
#[cfg(target_os = "linux")]
use rel_client::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_cross_encoder_scores_each_row_with_the_tokenizer_of_its_file",
            a_cross_encoder_scores_each_row_with_the_tokenizer_of_its_file,
        )],
        &[("two", |a| config(a, 2))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the node.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The cross encoder of the tests.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/cross";
/// The query of the tests: `hola mundo`.
#[cfg(target_os = "linux")]
const QUERY: &str = "Hola mundo";
/// The ids of the query.
#[cfg(target_os = "linux")]
const QUERY_IDS: [u32; 2] = [4, 5];
/// The texts of the documents, by `_id`, with the ids the tokenizer gives each.
#[cfg(target_os = "linux")]
const TEXTS: [(i32, &str, &[u32]); 4] = [
    (1, "Gatos negro", &[7, 6, 8]),
    (2, "perro", &[9]),
    (3, "come raton", &[10, 11]),
    (4, "ratones", &[11, 12]),
];

/// A node with one core and `threads` inference threads.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, threads: u32) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = threads;
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: threads as usize, ..PoolOpts::default() },
        ..common::config(a.join.clone())
    }
}

/// The score of the text of `ids` against the query, as the pair `[CLS] query [SEP] text [SEP]`.
#[cfg(target_os = "linux")]
fn expected(ids: &[u32]) -> f64 {
    let mut pair = vec![CLS];
    pair.extend(QUERY_IDS);
    pair.push(SEP);
    pair.extend(ids);
    pair.push(SEP);
    graph_model::cross_score(&pair)
}

#[cfg(target_os = "linux")]
fn close(got: f64, want: f64) -> bool {
    (got - want).abs() <= 1e-4 * want.abs().max(1.0)
}

#[cfg(target_os = "linux")]
fn a_cross_encoder_scores_each_row_with_the_tokenizer_of_its_file() {
    let node = start_self("two", &[], None, &[]);
    assert!(node.wait_ready(common::READY));
    let admin = Admin::of(node.admin_addr());
    admin.load(MODEL, &graph_model::cross_file(MODEL));
    // A model that is `READY` and no cross encoder.
    admin.load(embed::MODEL, &embed::static_file());
    let mut c = Client::new(node.rel_addrs()[0]);
    c.values("create extension tesela_search");
    c.values("create table c (id int primary key, t text)");
    for (id, text, _) in TEXTS {
        c.values(&format!("insert into c values ({id}, '{text}')"));
    }
    let score = format!("tesela_rerank('{MODEL}', '{QUERY}', t)");
    let scores = c.values(&format!("select {score} from c order by id"));
    assert_eq!(scores.len(), TEXTS.len());
    for (got, (id, _, ids)) in scores.iter().zip(TEXTS) {
        assert!(close(got.parse().unwrap(), expected(ids)), "{id}: {got} and {}", expected(ids));
    }
    let mut best = TEXTS.map(|(id, _, ids)| (id.to_string(), expected(ids)));
    best.sort_by(|a, b| b.1.total_cmp(&a.1));
    let ordered = c.values(&format!("select id from c order by {score} desc, id"));
    assert_eq!(ordered, best.map(|(id, _)| id));
    let constant = c.values(&format!("select tesela_rerank('{MODEL}', '{QUERY}', 'perro')"));
    assert!(close(constant[0].parse().unwrap(), expected(&[9])), "{constant:?}");
    for (model, state) in [("acme/none", "42704"), (embed::MODEL, "42809")] {
        let text = format!("select tesela_rerank('{model}', 'hola', t) from c");
        assert_eq!(c.failure(&text), state, "{model}");
    }
    node.stop();
}
