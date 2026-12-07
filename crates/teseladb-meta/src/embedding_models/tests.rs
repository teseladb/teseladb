//! The model catalog's entries, states and transitions (026 T078; FR-008, FR-011, FR-012, FR-014, FR-015, FR-017).

use std::collections::{BTreeMap, BTreeSet};

use teseladb_names::{MODEL_DEFAULT, MODEL_PREFIX, MODEL_STATIC_EN_1, MODEL_STATIC_MULTILINGUAL_1};
use teseladb_types::{Decoder, Encoder, NodeId};

use super::*;

const SHA_A: [u8; 32] = [0xA1; 32];
const SHA_B: [u8; 32] = [0xB2; 32];
const STATIC: &str = "static";
const GRAPH: &str = "graph";
const MIB: u64 = 1 << 20;
const INDEX_1: IndexId = [1; 12];
const INDEX_2: IndexId = [2; 12];
const TOKENIZER_CODE: u8 = 0;
const TOKENIZER_VERSION: u32 = 1;
const CHUNKER_VERSION: u32 = 1;
const CUSTOM: &str = "acme/model";

fn live() -> Vec<NodeId> {
    vec![NodeId(1), NodeId(2)]
}

fn entry(name: &str, source: ModelSource, executor: &str) -> ModelEntry {
    let level = if executor == GRAPH { ModelLevel::Encoder } else { ModelLevel::Static };
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level,
        kind: ModelKind::Embedding,
        executor: executor.to_owned(),
        architecture: vec![("scale".to_owned(), ArchValue::Float(1.0f32.to_bits()))],
        sha256: SHA_A,
        dimensions: 256,
        matryoshka_dimensions: vec![64, 128],
        tokenizer: TOKENIZER_CODE,
        tokenizer_version: TOKENIZER_VERSION,
        max_tokens: 512,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: "Apache-2.0".to_owned(),
        origin: "origin@rev".to_owned(),
        source,
        state: ModelState::Registering,
        pinned_by: BTreeMap::new(),
        memory_bytes: if source == ModelSource::Builtin { 0 } else { MIB },
        operator_set: u32::from(executor == GRAPH),
    }
}

fn key(name: &str) -> ModelKey {
    ModelKey { name: name.to_owned(), version: 1 }
}

/// A node of this version: the default model built in, the static English one loadable, both executors.
fn node() -> NodeInference {
    NodeInference {
        listed: vec![
            ListedModel {
                name: MODEL_STATIC_MULTILINGUAL_1.to_owned(),
                version: 1,
                sha256: SHA_A,
                builtin: true,
            },
            ListedModel {
                name: MODEL_STATIC_EN_1.to_owned(),
                version: 1,
                sha256: SHA_A,
                builtin: false,
            },
        ],
        executors: BTreeMap::from([(STATIC.to_owned(), 0), (GRAPH.to_owned(), 1)]),
        tokenizers: BTreeSet::from([(TOKENIZER_CODE, TOKENIZER_VERSION)]),
        chunkers: BTreeSet::from([CHUNKER_VERSION]),
        copies: BTreeSet::new(),
        model_memory_free: 512 * MIB,
        cpu: Default::default(),
        inference_threads: 2,
    }
}

/// A node of the version before: no built-in model and no executor of graphs.
fn old_node() -> NodeInference {
    NodeInference {
        listed: Vec::new(),
        executors: BTreeMap::from([(STATIC.to_owned(), 0)]),
        ..node()
    }
}

fn with_copy(mut n: NodeInference, k: &ModelKey, sha: [u8; 32]) -> NodeInference {
    n.copies.insert(ModelCopy { name: k.name.clone(), version: k.version, sha256: sha });
    n
}

fn cluster() -> EmbeddingModels {
    let mut m = EmbeddingModels::default();
    m.announce(NodeId(1), node());
    m.announce(NodeId(2), node());
    m
}

fn pin() -> IndexPin {
    IndexPin { chunker_version: CHUNKER_VERSION }
}

/// A loaded model, registered and READY on both nodes.
fn ready_custom() -> EmbeddingModels {
    let mut m = cluster();
    m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()).unwrap();
    for n in live() {
        m.announce(n, with_copy(node(), &key(CUSTOM), SHA_A));
    }
    m.set_state(&key(CUSTOM), StateChange::Ready, &live()).unwrap();
    m
}

#[test]
fn a_built_in_model_enters_when_every_node_announces_it_and_not_before() {
    let mut m = EmbeddingModels::default();
    m.announce(NodeId(1), node());
    m.announce(NodeId(2), old_node());
    let builtin = entry(MODEL_STATIC_MULTILINGUAL_1, ModelSource::Builtin, STATIC);
    assert_eq!(m.register(&builtin, &live()), Err(ModelError::NotAnnounced));
    assert!(m.get(&key(MODEL_STATIC_MULTILINGUAL_1)).is_none());
    m.announce(NodeId(2), node());
    assert_eq!(m.register(&builtin, &live()), Ok(()));
    let e = m.get(&key(MODEL_STATIC_MULTILINGUAL_1)).unwrap();
    // Every node has it in its binary: it is READY at once.
    assert_eq!(e.state, ModelState::Ready);
    assert!(m.missing_on(&key(MODEL_STATIC_MULTILINGUAL_1), &live()).is_empty());
}

#[test]
fn a_node_that_never_announced_holds_a_built_in_model_back() {
    let mut m = EmbeddingModels::default();
    m.announce(NodeId(1), node());
    let builtin = entry(MODEL_STATIC_MULTILINGUAL_1, ModelSource::Builtin, STATIC);
    assert_eq!(m.register(&builtin, &live()), Err(ModelError::NotAnnounced));
}

#[test]
fn a_built_in_model_with_another_sha256_on_some_node_is_refused() {
    let mut m = cluster();
    let mut other = node();
    other.listed[0].sha256 = SHA_B;
    m.announce(NodeId(2), other);
    let builtin = entry(MODEL_STATIC_MULTILINGUAL_1, ModelSource::Builtin, STATIC);
    assert_eq!(m.register(&builtin, &live()), Err(ModelError::ShaMismatch));
}

#[test]
fn a_model_loaded_by_chunks_enters_registering_and_is_ready_with_every_copy() {
    let mut m = cluster();
    let loaded = entry(MODEL_STATIC_EN_1, ModelSource::Loaded, STATIC);
    assert_eq!(m.register(&loaded, &live()), Ok(()));
    let k = key(MODEL_STATIC_EN_1);
    assert_eq!(m.get(&k).unwrap().state, ModelState::Registering);
    assert_eq!(m.missing_on(&k, &live()), live());
    // A model the catalog does not hold is missing on no node: there is nothing to have.
    assert!(m.missing_on(&key("acme/none"), &live()).is_empty());
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::CopyMissing));
    m.announce(NodeId(1), with_copy(node(), &k, SHA_A));
    assert_eq!(m.missing_on(&k, &live()), vec![NodeId(2)]);
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::CopyMissing));
    // A copy with another SHA-256 is not the model's.
    m.announce(NodeId(2), with_copy(node(), &k, SHA_B));
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::CopyMissing));
    m.announce(NodeId(2), with_copy(node(), &k, SHA_A));
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Ok(()));
    assert_eq!(m.get(&k).unwrap().state, ModelState::Ready);
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::BadTransition));
}

#[test]
fn a_listed_model_with_a_sha256_other_than_the_list_is_refused() {
    let mut m = cluster();
    let loaded =
        ModelEntry { sha256: SHA_B, ..entry(MODEL_STATIC_EN_1, ModelSource::Loaded, STATIC) };
    assert_eq!(m.register(&loaded, &live()), Err(ModelError::ShaMismatch));
    let newer = ModelEntry { version: 2, ..entry(MODEL_STATIC_EN_1, ModelSource::Loaded, STATIC) };
    assert_eq!(m.register(&newer, &live()), Err(ModelError::ShaMismatch));
}

#[test]
fn the_prefix_is_only_for_the_names_of_the_list() {
    let mut m = cluster();
    let unlisted = format!("{MODEL_PREFIX}mine-1");
    for source in [ModelSource::Loaded, ModelSource::Custom] {
        assert_eq!(
            m.register(&entry(&unlisted, source, STATIC), &live()),
            Err(ModelError::ReservedName)
        );
    }
    // The default model's alias is never an entry of its own.
    let alias = entry(MODEL_DEFAULT, ModelSource::Loaded, STATIC);
    assert_eq!(m.register(&alias, &live()), Err(ModelError::ReservedName));
    // A listed name is not a custom model.
    assert_eq!(
        m.register(&entry(MODEL_STATIC_EN_1, ModelSource::Custom, STATIC), &live()),
        Err(ModelError::ReservedName)
    );
}

#[test]
fn a_custom_model_is_named_organization_slash_name() {
    let mut m = cluster();
    for bad in ["acme", "/model", "acme/", "acme/model/x", ""] {
        assert_eq!(
            m.register(&entry(bad, ModelSource::Custom, STATIC), &live()),
            Err(ModelError::InvalidName),
            "{bad}"
        );
    }
    // A name outside the prefix is not a loaded model of the list.
    assert_eq!(
        m.register(&entry(CUSTOM, ModelSource::Loaded, STATIC), &live()),
        Err(ModelError::InvalidName)
    );
    assert_eq!(m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()), Ok(()));
}

/// 026 T303 (FR-091): a custom model enters with the licence whoever loads it declares, one of the list's or not, and
/// not without one.
#[test]
fn a_custom_model_enters_with_its_declared_licence() {
    let mut m = cluster();
    let own = ModelEntry {
        license: "LicenseRef-Acme".to_owned(),
        ..entry(CUSTOM, ModelSource::Custom, GRAPH)
    };
    assert_eq!(m.register(&own, &live()), Ok(()));
    let key = own.key();
    assert_eq!(
        m.get(&key).map(|e| (e.license.as_str(), e.source)),
        Some(("LicenseRef-Acme", ModelSource::Custom))
    );
    let bare =
        ModelEntry { license: String::new(), ..entry("acme/bare", ModelSource::Custom, STATIC) };
    assert_eq!(m.register(&bare, &live()), Err(ModelError::InvalidEntry));
}

#[test]
fn a_level_three_model_does_not_enter_by_registration() {
    let mut m = cluster();
    let provider =
        ModelEntry { level: ModelLevel::Provider, ..entry(CUSTOM, ModelSource::Custom, STATIC) };
    assert_eq!(m.register(&provider, &live()), Err(ModelError::InvalidEntry));
}

#[test]
fn a_repeated_name_is_refused_and_the_same_entry_again_changes_nothing() {
    let mut m = cluster();
    let custom = entry(CUSTOM, ModelSource::Custom, STATIC);
    assert_eq!(m.register(&custom, &live()), Ok(()));
    assert_eq!(m.register(&custom, &live()), Ok(()));
    assert_eq!(m.models.len(), 1);
    let other = ModelEntry { sha256: SHA_B, ..custom.clone() };
    assert_eq!(m.register(&other, &live()), Err(ModelError::NameTaken));
}

#[test]
fn a_name_is_unique_among_cluster_models_and_the_providers_of_a_tenant() {
    let mut m = cluster();
    let provider_name = "provider-model-1";
    assert_eq!(m.set_provider_models(3, BTreeSet::from([provider_name.to_owned()])), Ok(()));
    let clash = format!("{provider_name}/x");
    assert_eq!(m.register(&entry(&clash, ModelSource::Custom, STATIC), &live()), Ok(()));
    // A cluster model with the name of a provider's, and a provider's with the name of a cluster model.
    m.provider_models.insert(4, BTreeSet::from([CUSTOM.to_owned()]));
    assert_eq!(
        m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()),
        Err(ModelError::NameTaken)
    );
    m.provider_models.remove(&4);
    assert_eq!(
        m.set_provider_models(5, BTreeSet::from([clash.clone()])),
        Err(ModelError::NameTaken)
    );
    assert_eq!(
        m.set_provider_models(5, BTreeSet::from([format!("{MODEL_PREFIX}x")])),
        Err(ModelError::ReservedName)
    );
    // A tenant's models go away with an empty set.
    assert_eq!(m.set_provider_models(3, BTreeSet::new()), Ok(()));
    assert!(!m.provider_models.contains_key(&3));
}

#[test]
fn an_executor_some_node_does_not_announce_is_refused() {
    let mut m = EmbeddingModels::default();
    m.announce(NodeId(1), node());
    m.announce(NodeId(2), old_node());
    let encoder = entry(CUSTOM, ModelSource::Custom, GRAPH);
    assert_eq!(m.register(&encoder, &live()), Err(ModelError::ExecutorMissing));
    m.announce(NodeId(2), node());
    // An operator set newer than a node's.
    let newer = ModelEntry { operator_set: 2, ..encoder.clone() };
    assert_eq!(m.register(&newer, &live()), Err(ModelError::ExecutorMissing));
    assert_eq!(m.register(&encoder, &live()), Ok(()));
    // A node that loses the executor holds READY back.
    for n in live() {
        m.announce(n, with_copy(node(), &key(CUSTOM), SHA_A));
    }
    m.announce(NodeId(2), with_copy(old_node(), &key(CUSTOM), SHA_A));
    assert_eq!(
        m.set_state(&key(CUSTOM), StateChange::Ready, &live()),
        Err(ModelError::ExecutorMissing)
    );
}

#[test]
fn a_model_that_does_not_fit_some_node_is_refused() {
    let mut m = cluster();
    let mut small = node();
    small.model_memory_free = MIB - 1;
    m.announce(NodeId(2), small);
    assert_eq!(
        m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()),
        Err(ModelError::NoMemory)
    );
}

#[test]
fn a_loaded_model_counts_the_nodes_that_announced_and_needs_one() {
    // Node 2 has just joined and announced nothing yet: the loaded model checks node 1 alone.
    let mut m = EmbeddingModels::default();
    m.announce(NodeId(1), node());
    let mut listed = m.clone();
    let loaded = entry(MODEL_STATIC_EN_1, ModelSource::Loaded, STATIC);
    assert_eq!(listed.register(&loaded, &live()), Ok(()));
    assert_eq!(m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()), Ok(()));
    // It is READY only with the copy of every live node, the late one too.
    let k = key(CUSTOM);
    m.announce(NodeId(1), with_copy(node(), &k, SHA_A));
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::ExecutorMissing));
    m.announce(NodeId(2), node());
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::CopyMissing));
    m.announce(NodeId(2), with_copy(node(), &k, SHA_A));
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Ok(()));
    // With no node announced, nothing fits.
    let mut none = EmbeddingModels::default();
    assert_eq!(
        none.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()),
        Err(ModelError::ExecutorMissing)
    );
}

#[test]
fn the_cluster_holds_at_most_sixty_four_loaded_models() {
    let mut m = cluster();
    let mut big = node();
    big.model_memory_free = u64::MAX;
    m.announce(NodeId(1), big.clone());
    m.announce(NodeId(2), big);
    for i in 0..MAX_LOADED_MODELS {
        let name = format!("acme/model-{i}");
        assert_eq!(m.register(&entry(&name, ModelSource::Custom, STATIC), &live()), Ok(()));
    }
    let last = entry("acme/one-too-many", ModelSource::Custom, STATIC);
    assert_eq!(m.register(&last, &live()), Err(ModelError::TooManyModels));
}

#[test]
fn a_model_an_index_uses_is_not_retired() {
    let mut m = ready_custom();
    let k = key(CUSTOM);
    assert_eq!(m.pin(&k, INDEX_1, pin()), Ok(()));
    assert_eq!(m.pin(&k, INDEX_2, pin()), Ok(()));
    assert_eq!(m.get(&k).unwrap().pinned_by.len(), 2);
    assert_eq!(m.set_state(&k, StateChange::Retiring, &live()), Err(ModelError::InUse));
    m.unpin(INDEX_1);
    assert_eq!(m.set_state(&k, StateChange::Retiring, &live()), Err(ModelError::InUse));
    m.unpin(INDEX_2);
    assert_eq!(m.set_state(&k, StateChange::Retiring, &live()), Ok(()));
    assert_eq!(m.get(&k).unwrap().state, ModelState::Retiring);
    // A retiring model takes no new index.
    assert_eq!(m.pin(&k, INDEX_1, pin()), Err(ModelError::NotReady));
}

#[test]
fn a_retiring_model_leaves_when_no_node_has_it_projected() {
    let mut m = ready_custom();
    let k = key(CUSTOM);
    m.set_state(&k, StateChange::Retiring, &live()).unwrap();
    assert_eq!(m.set_state(&k, StateChange::Gone, &live()), Err(ModelError::StillProjected));
    m.announce(NodeId(1), node());
    assert_eq!(m.set_state(&k, StateChange::Gone, &live()), Err(ModelError::StillProjected));
    m.announce(NodeId(2), node());
    assert_eq!(m.set_state(&k, StateChange::Gone, &live()), Ok(()));
    assert!(m.get(&k).is_none());
    assert_eq!(m.set_state(&k, StateChange::Gone, &live()), Err(ModelError::NotFound));
}

#[test]
fn only_a_retiring_model_leaves() {
    let mut m = ready_custom();
    m.announce(NodeId(1), node());
    m.announce(NodeId(2), node());
    assert_eq!(
        m.set_state(&key(CUSTOM), StateChange::Gone, &live()),
        Err(ModelError::BadTransition)
    );
}

#[test]
fn a_registering_model_is_retired_too() {
    let mut m = cluster();
    m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()).unwrap();
    assert_eq!(m.set_state(&key(CUSTOM), StateChange::Retiring, &live()), Ok(()));
    assert_eq!(
        m.set_state(&key(CUSTOM), StateChange::Ready, &live()),
        Err(ModelError::BadTransition)
    );
}

#[test]
fn a_built_in_model_is_never_retired() {
    let mut m = cluster();
    m.register(&entry(MODEL_STATIC_MULTILINGUAL_1, ModelSource::Builtin, STATIC), &live()).unwrap();
    let k = key(MODEL_STATIC_MULTILINGUAL_1);
    assert_eq!(m.set_state(&k, StateChange::Retiring, &live()), Err(ModelError::BuiltinStays));
    assert_eq!(m.set_state(&k, StateChange::Gone, &live()), Err(ModelError::BuiltinStays));
    // It is ready from its entry on: being made ready again is no transition.
    assert_eq!(m.set_state(&k, StateChange::Ready, &live()), Err(ModelError::BadTransition));
}

#[test]
fn an_index_pins_only_a_ready_model() {
    let mut m = cluster();
    m.register(&entry(CUSTOM, ModelSource::Custom, STATIC), &live()).unwrap();
    assert_eq!(m.pin(&key(CUSTOM), INDEX_1, pin()), Err(ModelError::NotReady));
    assert_eq!(m.pin(&key("acme/none"), INDEX_1, pin()), Err(ModelError::NotFound));
}

#[test]
fn a_joining_node_without_what_the_catalog_and_its_indexes_use_is_told_what_it_lacks() {
    let mut m = cluster();
    m.register(&entry(MODEL_STATIC_MULTILINGUAL_1, ModelSource::Builtin, STATIC), &live()).unwrap();
    let encoder = entry(CUSTOM, ModelSource::Custom, GRAPH);
    m.register(&encoder, &live()).unwrap();
    for n in live() {
        m.announce(n, with_copy(node(), &key(CUSTOM), SHA_A));
    }
    m.set_state(&key(CUSTOM), StateChange::Ready, &live()).unwrap();
    m.pin(&key(CUSTOM), INDEX_1, IndexPin { chunker_version: 2 }).unwrap();
    // A node like the others but for the chunker version the index pins.
    assert_eq!(m.join_gaps(&node()), vec![JoinGap::Chunker(2)]);
    let mut joining = node();
    joining.chunkers.insert(2);
    assert!(m.join_gaps(&joining).is_empty());
    // The node of the version before: no built-in model, no executor of graphs.
    let mut old = old_node();
    old.chunkers.insert(2);
    assert_eq!(
        m.join_gaps(&old),
        vec![
            JoinGap::Model(key(MODEL_STATIC_MULTILINGUAL_1)),
            JoinGap::Executor { name: GRAPH.to_owned(), operator_set: 1 },
        ]
    );
    // A tokenizer version the index's model uses.
    let mut no_tokenizer = joining.clone();
    no_tokenizer.tokenizers.clear();
    assert_eq!(
        m.join_gaps(&no_tokenizer),
        vec![JoinGap::Tokenizer { tokenizer: TOKENIZER_CODE, version: TOKENIZER_VERSION }]
    );
    // The memory of the loaded models it has no copy of.
    let mut short = joining.clone();
    short.model_memory_free = MIB - 1;
    assert_eq!(m.join_gaps(&short), vec![JoinGap::Memory { needed: MIB, free: MIB - 1 }]);
    let had = with_copy(short, &key(CUSTOM), SHA_A);
    assert!(m.join_gaps(&had).is_empty());
}

#[test]
fn the_catalog_reads_back_what_it_wrote() {
    let mut m = ready_custom();
    m.register(&entry(MODEL_STATIC_MULTILINGUAL_1, ModelSource::Builtin, STATIC), &live()).unwrap();
    m.pin(&key(CUSTOM), INDEX_1, pin()).unwrap();
    m.set_provider_models(7, BTreeSet::from(["p-1".to_owned()])).unwrap();
    let mut e = Encoder::new();
    m.encode(&mut e);
    let bytes = e.finish();
    let mut d = Decoder::new(&bytes);
    assert_eq!(EmbeddingModels::decode(&mut d), Ok(m));
    assert_eq!(d.remaining(), 0);
}

#[test]
fn a_truncated_catalog_is_refused() {
    let m = ready_custom();
    let mut e = Encoder::new();
    m.encode(&mut e);
    let bytes = e.finish();
    for cut in [1, bytes.len() / 2, bytes.len() - 1] {
        assert!(EmbeddingModels::decode(&mut Decoder::new(&bytes[..cut])).is_err(), "{cut}");
    }
}

/// 026 T320 (FR-083): a node embeds for other leaders with a `READY` model it has and threads to run it.
#[test]
fn a_node_serves_a_model_it_has_ready_with_inference_threads() {
    let mut m = ready_custom();
    assert!(m.serves(NodeId(1), &SHA_A));
    assert!(!m.serves(NodeId(1), &SHA_B), "a model it does not have");
    assert!(!m.serves(NodeId(3), &SHA_A), "a node that announced nothing");
    m.announce(
        NodeId(2),
        NodeInference { inference_threads: 0, ..with_copy(node(), &key(CUSTOM), SHA_A) },
    );
    assert!(!m.serves(NodeId(2), &SHA_A), "a node without inference threads");
    m.announce(NodeId(2), node());
    assert!(!m.serves(NodeId(2), &SHA_A), "a node without the copy");
    let tag =
        |k: &str, v: &str| vec![("dc".to_owned(), "a".to_owned()), (k.to_owned(), v.to_owned())];
    assert!(tagged_for_inference(&tag(INFERENCE_TAG.0, INFERENCE_TAG.1)));
    assert!(!tagged_for_inference(&tag(INFERENCE_TAG.0, "analytics")));
    assert!(!tagged_for_inference(&[]));
}
