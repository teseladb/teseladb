//! 026 FR-057: the models `chunks()` counts with on a node.

use std::collections::BTreeMap;

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_sql::table_chunks::PassageModels;
use teseladb_wire::error::{BAD_VALUE, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY};

use super::NodePassages;
use crate::embed_models::LoadedStatic;
use crate::search_builder::tests::{MAX_TOKENS, NAME, static_file};

fn entry(name: &str, level: ModelLevel, state: ModelState, sha256: [u8; 32]) -> ModelEntry {
    ModelEntry {
        name: name.to_owned(),
        version: 1,
        level,
        kind: ModelKind::Embedding,
        executor: String::new(),
        architecture: Vec::new(),
        sha256,
        dimensions: 4,
        matryoshka_dimensions: Vec::new(),
        tokenizer: 0,
        tokenizer_version: 1,
        max_tokens: MAX_TOKENS,
        pooling: 1,
        normalize: true,
        query_prefix: String::new(),
        document_prefix: String::new(),
        license: String::new(),
        origin: String::new(),
        source: ModelSource::Loaded,
        state,
        pinned_by: BTreeMap::new(),
        memory_bytes: 0,
        operator_set: 0,
    }
}

/// A catalog with `entries`, and the passages of a statement over it that count how often it is read.
fn passages(entries: Vec<ModelEntry>) -> (NodePassages, std::rc::Rc<std::cell::Cell<u32>>) {
    let mut models = EmbeddingModels::default();
    for e in entries {
        models.models.insert(e.key(), e);
    }
    let reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let counted = std::rc::Rc::clone(&reads);
    let p = NodePassages::new(Box::new(move || {
        counted.set(counted.get() + 1);
        Ok(models.clone())
    }));
    (p, reads)
}

/// The code of the error the passages of `p` give for `name`.
fn refused(p: &mut NodePassages, name: Option<&str>) -> (i32, String) {
    let Err(e) = p.model(name) else { panic!("{name:?} counts") };
    let teseladb_sqlplan::common::SqlError::External(e) = e else { panic!("{e}") };
    let coded = e.downcast_ref::<teseladb_sqlexec::error::CodedError>().expect("coded");
    (coded.code, coded.message.clone())
}

/// A `READY` static model this node holds counts with its own tokenizer, capped at its longest input; a name the
/// catalog does not have, one not `READY`, one whose copy is not here, an encoder and a provider's model are refused
/// with their errors.
#[test]
fn a_named_model_counts_with_its_tokenizer() {
    let file = static_file("passages", "");
    let _held = LoadedStatic::from_file(file.clone()).unwrap();
    let sha: [u8; 32] = file[file.len() - 32..].try_into().unwrap();
    let (mut p, reads) = passages(vec![
        entry(NAME, ModelLevel::Static, ModelState::Ready, sha),
        entry("acme/pending", ModelLevel::Static, ModelState::Registering, [1; 32]),
        entry("acme/far", ModelLevel::Static, ModelState::Ready, [2; 32]),
        entry("acme/encoder", ModelLevel::Encoder, ModelState::Ready, [3; 32]),
        entry("acme/provided", ModelLevel::Provider, ModelState::Ready, [4; 32]),
    ]);
    let m = p.model(Some(NAME)).expect("held");
    assert_eq!(m.max_tokens(), Some(MAX_TOKENS as usize));
    assert_eq!(m.count("Gato negro xyz"), 3, "the unknown word is a token");
    let long = "gato ".repeat(MAX_TOKENS as usize + 3);
    assert_eq!(m.count(&long), MAX_TOKENS as usize + 1, "more than the cap");
    let cases = [
        ("acme/none", EMBEDDING_MODEL_NOT_FOUND.code),
        ("acme/pending", EMBEDDING_MODEL_NOT_READY.code),
        ("acme/far", EMBEDDING_MODEL_NOT_READY.code),
        ("acme/encoder", EMBEDDING_MODEL_NOT_READY.code),
        ("acme/provided", BAD_VALUE.code),
    ];
    for (name, code) in cases {
        let (c, msg) = refused(&mut p, Some(name));
        assert_eq!(c, code, "{name}: {msg}");
        assert!(msg.contains(name), "{msg}");
    }
    assert_eq!(reads.get(), 1, "the catalog is read once per statement");
}

/// Without a named model the default one counts; the binary carries no table for it yet (026 T061), so the call
/// answers `EmbeddingModelNotReady`, with or without the built-in row in the catalog.
#[test]
fn the_default_model_is_not_ready_until_the_binary_carries_it() {
    let mut builtin = entry(
        teseladb_names::MODEL_STATIC_MULTILINGUAL_1,
        ModelLevel::Static,
        ModelState::Ready,
        [9; 32],
    );
    builtin.source = ModelSource::Builtin;
    for entries in [vec![builtin], Vec::new()] {
        let (mut p, _) = passages(entries);
        let (c, msg) = refused(&mut p, None);
        assert_eq!(c, EMBEDDING_MODEL_NOT_READY.code, "{msg}");
        assert!(msg.contains("built-in"), "{msg}");
    }
}
