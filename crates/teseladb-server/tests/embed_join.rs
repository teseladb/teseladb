//! 026 T082 (FR-014, FR-017): a node that lacks a built-in model of the catalog or an executor its models use does
//! not join the cluster, and it stops at once saying what it lacks; a node that has them joins. Each node is a process
//! of its own. The tokenizer, chunker and memory gaps come from the same check (`Group0Sm::join_gaps`), which the
//! tests of `teseladb-meta` (`embed_join.rs`) go through one by one.

#[cfg(target_os = "linux")]
#[path = "common/procs.rs"]
mod procs;

#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use teseladb_meta::embedding_models::{
    ListedModel, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState, NodeInference,
};
#[cfg(target_os = "linux")]
use teseladb_meta::group0::JOIN_REFUSED;
#[cfg(target_os = "linux")]
use teseladb_server::node::NodeConfig;
#[cfg(target_os = "linux")]
use teseladb_server::node_versions::inference;

#[cfg(target_os = "linux")]
fn main() {
    procs::main(
        &[(
            "a_node_without_a_builtin_model_or_an_executor_does_not_join",
            a_node_without_a_builtin_model_or_an_executor_does_not_join,
        )],
        &[
            ("founder", |a| NodeConfig { builtin_models: vec![builtin()], ..config(a, carries()) }),
            ("carrier", |a| config(a, carries())),
            ("bare", |a| {
                config(
                    a,
                    inference(&[], teseladb_server::cli::EmbedOpts::default().model_memory_bytes),
                )
            }),
            ("no_static", |a| {
                let mut i = carries();
                i.executors.remove(teseladb_embed::executor::STATIC_NAME);
                config(a, i)
            }),
        ],
    );
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
const MODEL: &str = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
#[cfg(target_os = "linux")]
const SHA: [u8; 32] = [0x5C; 32];

#[cfg(target_os = "linux")]
fn config(a: &teseladb_server::procs::NodeArgs, inference: NodeInference) -> NodeConfig {
    NodeConfig {
        cores: Some(1),
        join: a.join.clone(),
        join_deadline: Duration::from_secs(30),
        inference,
        ..NodeConfig::default()
    }
}

/// What a node announces when its binary carries the built-in model.
#[cfg(target_os = "linux")]
fn carries() -> NodeInference {
    let row = ListedModel { name: MODEL.to_owned(), version: 1, sha256: SHA, builtin: true };
    inference(&[row], teseladb_server::cli::EmbedOpts::default().model_memory_bytes)
}

#[cfg(target_os = "linux")]
fn builtin() -> ModelEntry {
    ModelEntry {
        name: MODEL.to_owned(),
        version: 1,
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        executor: teseladb_embed::executor::STATIC_NAME.to_owned(),
        architecture: Vec::new(),
        sha256: SHA,
        dimensions: 256,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "MIT".to_owned(),
        origin: "origin@1".to_owned(),
        source: ModelSource::Builtin,
        state: ModelState::Ready,
        pinned_by: std::collections::BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

/// Starts a node of `recipe` that has to be refused, and gives back what it said, checking it stopped long before
/// its join deadline.
#[cfg(target_os = "linux")]
fn refused(recipe: &str, seed: &str) -> String {
    let began = Instant::now();
    let e = match teseladb_server::procs::spawn_self(recipe, &[seed.to_owned()], None, &[]) {
        Ok(n) => {
            n.stop();
            panic!("node `{recipe}` joined");
        }
        Err(e) => e,
    };
    assert!(began.elapsed() < Duration::from_secs(20), "`{recipe}` asked again: {e}");
    e.to_string()
}

#[cfg(target_os = "linux")]
fn a_node_without_a_builtin_model_or_an_executor_does_not_join() {
    let founder = teseladb_server::procs::start_self("founder", &[], None, &[]);
    assert!(founder.wait_ready(Duration::from_secs(10)));
    let seed = founder.peer_addr().to_string();
    // The founder announces the built-in model and, as the only node, registers it.
    let end = Instant::now() + Duration::from_secs(20);
    while founder.view(Duration::from_secs(1)).is_none_or(|v| v.embedding_models != 1) {
        assert!(Instant::now() < end, "the built-in model never entered the catalog");
        thread::sleep(Duration::from_millis(20));
    }
    let lacks_model = refused("bare", &seed);
    assert!(lacks_model.contains(JOIN_REFUSED), "{lacks_model}");
    assert!(
        lacks_model.contains(&format!("the built-in model {MODEL} version 1")),
        "{lacks_model}"
    );
    let lacks_executor = refused("no_static", &seed);
    assert!(lacks_executor.contains("the executor static"), "{lacks_executor}");
    assert!(!lacks_executor.contains("the built-in model"), "{lacks_executor}");
    let carrier = teseladb_server::procs::start_self("carrier", &[seed], None, &[]);
    assert!(carrier.wait_ready(Duration::from_secs(10)));
    let v = founder.view(Duration::from_secs(1)).expect("a view");
    assert_eq!(v.nodes.len(), 2, "only the node that has the model joined: {v:?}");
    carrier.stop();
    founder.stop();
}
