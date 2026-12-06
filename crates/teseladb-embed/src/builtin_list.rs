//! The closed list the binary carries (026 FR-002, FR-013, FR-014). Written by `tools/teseladb-embedgen` from the
//! pinned originals; do not edit.

use crate::import::{Quantize, ScoreActivation};
use crate::listed::{ListedModel, ListedSource, digest};
use crate::weights::descriptor::{Kind, Pooling};

/// The rows of the list, in the order of `contracts/model-catalog.md`.
pub const CLOSED_LIST: &[ListedModel] = &[
    ListedModel {
        name: "teseladb/static-multilingual-1",
        version: 1,
        license: "Apache-2.0",
        source: ListedSource::Static { table: "0_StaticEmbedding/model.safetensors", tokenizer: "0_StaticEmbedding/tokenizer.json", config: None },
        kind: Kind::Embedding,
        pooling: Pooling::Mean,
        normalize: false,
        max_tokens: 16384,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[32, 64, 128, 256],
        dimensions: Some(256),
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::None,
        original_sha256: digest("8245ab78ee71dded845a82d2270fcb9e785b29dad0e1619f69d5390c47d9ba00"),
        sha256: digest("f2173c43352acafc7c311f1d6fe84e92f0b16b72ba373831d58f9adb3a6d023e"),
    },
    ListedModel {
        name: "teseladb/static-en-1",
        version: 1,
        license: "Apache-2.0",
        source: ListedSource::Static { table: "0_StaticEmbedding/model.safetensors", tokenizer: "0_StaticEmbedding/tokenizer.json", config: None },
        kind: Kind::Embedding,
        pooling: Pooling::Mean,
        normalize: false,
        max_tokens: 16384,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[32, 64, 128, 256, 512, 1024],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::None,
        original_sha256: digest("164fc63ee9f9267be7378fcbd7df99d09788a2f45244c92aa99ae5a574925716"),
        sha256: digest("f13a4d4678cebe30026173456f5e9b8cb0b80bd643ba075eb8393bb36b462373"),
    },
];
