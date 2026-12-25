//! 026 T319 (FR-083, FR-085): embedding on another node. A node tagged `workload=inference` embeds the texts of the sessions
//! of other nodes, those of the rows they write and those they look for. Without any node to embed it, a row is refused.

#[cfg(target_os = "linux")]
#[path = "common/admin.rs"]
mod admin;
#[cfg(target_os = "linux")]
#[path = "common/mod.rs"]
mod common;
/// The cases of the frames `InferRequest` and `InferResponse` and of the choice of a node, without processes.
#[cfg(target_os = "linux")]
#[path = "embed_remote/frames.rs"]
mod frames;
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
use teseladb_server::procs::{NodeArgs, NodeProc, start_self};

#[cfg(target_os = "linux")]
use admin::Admin;
#[cfg(target_os = "linux")]
use rel_client::Client;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[
            (
                "a_session_has_its_texts_embedded_on_an_inference_node",
                a_session_has_its_texts_embedded_on_an_inference_node,
            ),
            (
                "without_a_node_to_embed_its_text_a_row_is_refused_until_one_joins",
                without_a_node_to_embed_its_text_a_row_is_refused_until_one_joins,
            ),
            (
                "no_infer_frame_passes_four_mib_with_its_header",
                frames::no_infer_frame_passes_four_mib_with_its_header,
            ),
            (
                "a_batch_whose_vectors_do_not_fit_one_answer_goes_in_several_requests",
                frames::a_batch_whose_vectors_do_not_fit_one_answer_goes_in_several_requests,
            ),
            (
                "a_text_that_does_not_fit_alone_is_embedded_on_the_leaders_threads",
                frames::a_text_that_does_not_fit_alone_is_embedded_on_the_leaders_threads,
            ),
            (
                "an_oversized_infer_frame_received_closes_the_connection",
                frames::an_oversized_infer_frame_received_closes_the_connection,
            ),
            (
                "a_node_without_the_model_refuses_the_request",
                frames::a_node_without_the_model_refuses_the_request,
            ),
            (
                "a_slow_node_gives_way_to_another_node_or_to_the_leaders_threads",
                frames::a_slow_node_gives_way_to_another_node_or_to_the_leaders_threads,
            ),
        ],
        &[("lead", |a| config(a, 0, false)), ("infer", |a| config(a, 2, true))],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

/// The memory of models of the nodes.
#[cfg(target_os = "linux")]
const MEMORY: u64 = 64 * 1024 * 1024;
/// The model of the cases.
#[cfg(target_os = "linux")]
const MODEL: &str = "acme/graph";

/// A node with one core, `threads` inference threads and, when `inference`, the tag `workload=inference`.
#[cfg(target_os = "linux")]
fn config(a: &NodeArgs, threads: u32, inference_tag: bool) -> NodeConfig {
    let mut i = inference(&[], MEMORY);
    i.inference_threads = threads;
    let tags = match inference_tag {
        true => vec![("workload".to_owned(), "inference".to_owned())],
        false => Vec::new(),
    };
    NodeConfig {
        cores: Some(1),
        data_dir: a.dir.clone(),
        inference: i,
        inference_pool: PoolOpts { threads: threads as usize, ..PoolOpts::default() },
        tags,
        ..common::config(a.join.clone())
    }
}

/// A session of `node` with a table `c` whose texts get their vectors from [`MODEL`].
#[cfg(target_os = "linux")]
fn session(node: &NodeProc) -> Client {
    Admin::of(node.admin_addr()).load(MODEL, &graph_model::graph_file(MODEL));
    let mut c = Client::new(node.rel_addrs()[0]);
    c.values("create extension tesela_search");
    c.values("create table c (id int primary key, t text)");
    c.values(&format!("create index on c using tesela_search (t) with (model = '{MODEL}')"));
    c
}

/// The two rows of `c` whose text is the nearest to «gato negro».
#[cfg(target_os = "linux")]
const NEAREST: &str = "select id from c where t @@@ tesela_semantic('gato negro', 2) \
                       order by tesela_score(c) desc";

#[cfg(target_os = "linux")]
fn a_session_has_its_texts_embedded_on_an_inference_node() {
    // The node of the session runs no inference threads; the other one is tagged `workload=inference`.
    let lead = start_self("lead", &[], None, &[]);
    assert!(lead.wait_ready(common::READY));
    let infer = start_self("infer", &[lead.peer_addr().to_string()], None, &[]);
    assert!(infer.wait_ready(common::READY));
    let mut c = session(&lead);
    c.values("insert into c values (1, 'gato negro'), (2, 'perro')");
    assert_eq!(c.values(NEAREST).first().map(String::as_str), Some("1"));
    // A text the model fails with is an error of its statement, which keeps nothing.
    let broken = format!("insert into c values (3, 'raton'), (4, '{}')", graph_model::BROKEN_WORD);
    c.failure(&broken);
    assert_eq!(c.values("select count(*) from c"), ["2"]);
    infer.stop();
    lead.stop();
}

#[cfg(target_os = "linux")]
fn without_a_node_to_embed_its_text_a_row_is_refused_until_one_joins() {
    let lead = start_self("lead", &[], None, &[]);
    assert!(lead.wait_ready(common::READY));
    // A second voter without threads keeps the quorum of Group 0 while the inference node is away.
    let voter = start_self("lead", &[lead.peer_addr().to_string()], None, &[]);
    assert!(voter.wait_ready(common::READY));
    let first = start_self("infer", &[lead.peer_addr().to_string()], None, &[]);
    assert!(first.wait_ready(common::READY));
    let mut c = session(&lead);
    c.values("insert into c values (1, 'gato negro')");
    first.stop();
    let insert = "insert into c values (2, 'perro')";
    assert_eq!(c.failure(insert), "57P03");
    // What needs no model goes on.
    c.values("insert into c values (3, null)");
    assert_eq!(c.values("select id from c order by id"), ["1", "3"]);
    let second = start_self("infer", &[lead.peer_addr().to_string()], None, &[]);
    assert!(second.wait_ready(common::READY));
    let end = std::time::Instant::now() + admin::SETTLE;
    let mut told = Vec::new();
    loop {
        let answer = c.query(insert);
        if rel_client::state(&answer).is_none() {
            break;
        }
        let answer = format!("{answer:?}");
        if told.last() != Some(&answer) {
            told.push(answer);
        }
        assert!(std::time::Instant::now() < end, "the row is refused: {told:#?}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(c.values(NEAREST).first().map(String::as_str), Some("1"));
    second.stop();
    voter.stop();
    lead.stop();
}
