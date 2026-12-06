//! The model file's reader and the reader of safetensors against damaged files (026 FR-012, FR-089, FR-113).
//!
//! The model files are those of the readers' tests (a static model, a Unigram one, a graph one) and the graph models
//! the importer writes with the pinned models' tokenizers; the safetensors files are the pinned originals small
//! enough to read again for every input. A damaged model file is resealed (its length and SHA-256 written again)
//! three times in four, so that the reader gets past its checksum. A file read gives tensors and a graph section
//! inside its bytes, and a model file's tokenizer, built from it, reads a text; a file refused is refused with an
//! error. Every reading holds memory bounded by the file.

use std::sync::OnceLock;

use teseladb_infer::onnx::NoExternalFiles;
use teseladb_sqltest::rand::StdRng;

use super::{bounded, mutated, pinned, run, texts};
use crate::convert::tokenizer::Cap;
use crate::executor::{
    Executor, TENSOR_ADDED_TOKENS, TENSOR_BPE_MERGES, TENSOR_CHARSMAP, TENSOR_UNIGRAM_SCORES,
    TENSOR_VOCABULARY,
};
use crate::import::tests::onnx::{Graph, ints, node};
use crate::import::tests::{embedding_graph, model_of, options, registry};
use crate::import::{TokenizerConfig, import_onnx};
use crate::static_model::file::StaticModelFile;
use crate::tokenizer::bpe::Merges;
use crate::tokenizer::graph::{GraphScratch, GraphTokenizer, TokenizerTensors};
use crate::tokenizer::graph_settings::GraphTokenizerSettings;
use crate::tokenizer::stream::Scratch;
use crate::tokenizer::vocab::Vocab;
use crate::weights::descriptor::Kind;
use crate::weights::format::HEADER_LEN;
use crate::weights::model_file::ModelFile;
use crate::weights::safetensors::SafeTensors;
use crate::weights::tests::Raw;

const CASES: u64 = 300;
/// The `tokenizer.json` files whose graph models seed the target.
const SEED_JSON_BYTES: usize = 3 << 20;
/// The safetensors files read again for every input.
const SAFETENSORS_BYTES: usize = 2 << 20;
/// The length of a graph model's tokenizer when its descriptor gives none.
const DEFAULT_TOKENS: u32 = 128;
const PER_BYTE: usize = 16;
const SLACK: usize = 4 << 20;
/// The last row of the test embedding graph's table.
const LAST_ROW: i64 = 99;
/// The SHA-256 at the end of a model file.
const DIGEST: usize = 32;

/// The seed model files, built once per test process.
pub(super) fn model_files() -> &'static [Vec<u8>] {
    static FILES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    FILES.get_or_init(|| {
        let mut files: Vec<Vec<u8>> =
            [Raw::static_model(), Raw::unigram_model(), Raw::graph_model()]
                .iter()
                .map(Raw::build)
                .collect();
        let graph = model_of(&any_vocabulary(embedding_graph()));
        for json in pinned("/tokenizer.json", SEED_JSON_BYTES) {
            let Ok(config) = TokenizerConfig::from_json(&json, Cap::Graph) else {
                continue;
            };
            let imported = import_onnx(
                &graph,
                &NoExternalFiles,
                &config,
                &options(Kind::Embedding),
                &registry(),
            )
            .expect("a pinned tokenizer's graph model is imported");
            files.push(imported.file);
        }
        assert!(files.len() > 3, "no pinned tokenizer gave a graph model");
        files
    })
}

/// The test embedding graph with its token ids held under its table's rows, so that a tokenizer of any vocabulary
/// passes the importer's self-test.
pub(super) fn any_vocabulary(mut graph: Graph) -> Graph {
    graph.nodes[0] = node("Gather", "", "gather", &["table", "ids"], &["rows"], &[]);
    graph.nodes.insert(0, node("Min", "", "clip", &["input_ids", "last_row"], &["ids"], &[]));
    graph.initializers.push(ints("last_row", &[1], &[LAST_ROW]));
    graph
}

/// Writes again the declared length and the SHA-256 of a damaged model file.
pub(super) fn reseal(file: &mut [u8]) {
    if file.len() < HEADER_LEN + DIGEST {
        return;
    }
    let total = file.len() as u64;
    file[32..40].copy_from_slice(&total.to_le_bytes());
    let body = file.len() - DIGEST;
    let digest = teseladb_hash::sha256(&file[..body]);
    file[body..].copy_from_slice(&digest);
}

/// Checks that `part` lies inside `file`.
fn inside(file: &[u8], part: &[u8], what: &str) {
    let range = file.as_ptr_range();
    let part_range = part.as_ptr_range();
    assert!(
        part.is_empty() || (range.start <= part_range.start && part_range.end <= range.end),
        "{what} outside the file"
    );
}

/// The tokenizer of a graph model file, built from its descriptor and tensors, reading a text.
fn graph_tokenizer(rng: &mut StdRng, model: &ModelFile<'_>) {
    let Ok(settings) = GraphTokenizerSettings::from_descriptor(model.descriptor()) else {
        return;
    };
    let tensor = |name: &str| model.tensor(name).map(|t| t.bytes());
    let vocabulary = tensor(TENSOR_VOCABULARY).unwrap_or_default();
    let pieces = Vocab::from_bytes(vocabulary).map_or(0, |v| v.len());
    let merges = tensor(TENSOR_BPE_MERGES).and_then(|m| Merges::from_bytes(m, pieces).ok());
    let tensors = TokenizerTensors {
        vocabulary,
        added_tokens: tensor(TENSOR_ADDED_TOKENS).unwrap_or_default(),
        unigram_scores: tensor(TENSOR_UNIGRAM_SCORES),
        charsmap: tensor(TENSOR_CHARSMAP),
        merges: merges.as_ref(),
    };
    let max_tokens = match settings.post.max_tokens {
        0 => DEFAULT_TOKENS,
        n => n,
    };
    let Ok(t) = GraphTokenizer::new(&settings, max_tokens, tensors) else {
        return;
    };
    let mut ids = Vec::new();
    t.encode(&texts::random(rng, 512), &mut GraphScratch::new(), &mut ids);
    assert!(ids.len() <= max_tokens.max(2) as usize, "{} ids for {max_tokens}", ids.len());
}

/// The static model of a file, read with its tokenizer, reading a text.
fn static_model(rng: &mut StdRng, file: &[u8]) {
    let Ok(model) = StaticModelFile::read(file) else {
        return;
    };
    let _ = model.table(file);
    if let Ok(t) = model.tokenizer(file) {
        t.encode(&texts::random(rng, 512), &mut Scratch::new(), &mut Vec::new());
    }
}

#[test]
fn damaged_model_files_are_read_inside_their_bytes_or_refused() {
    let seeds = model_files();
    run(0x4d46_0001, CASES, |rng| {
        let mut file = mutated(rng, seeds, 4);
        if rng.random_range(0..4u8) != 0 {
            reseal(&mut file);
        }
        bounded(file.len(), PER_BYTE, SLACK, "a damaged model file", || {
            let Ok(model) = ModelFile::parse(&file) else {
                return;
            };
            inside(&file, model.graph(), "the graph section");
            for t in model.tensors() {
                inside(&file, t.bytes(), t.name());
            }
            match model.executor() {
                Executor::Graph => graph_tokenizer(rng, &model),
                Executor::Static => static_model(rng, &file),
            }
        });
    });
}

#[test]
fn damaged_safetensors_files_are_read_inside_their_bytes_or_refused() {
    let mut seeds = pinned(".safetensors", SAFETENSORS_BYTES);
    seeds.push(small_safetensors());
    run(0x5354_0001, CASES, |rng| {
        let file = mutated(rng, &seeds, 4);
        bounded(file.len(), PER_BYTE, SLACK, "a damaged safetensors file", || {
            let Ok(read) = SafeTensors::parse(&file) else {
                return;
            };
            for t in read.tensors() {
                inside(&file, t.bytes(), t.name());
                let numel: u64 = t.shape().dims().iter().product();
                assert!(
                    numel == 0 || t.bytes().len() as u64 >= numel / 8,
                    "{}: {} bytes for {numel} elements",
                    t.name(),
                    t.bytes().len()
                );
            }
        });
    });
}

/// A safetensors file of two small tensors and metadata, with each element type.
fn small_safetensors() -> Vec<u8> {
    let header = r#"{"__metadata__":{"format":"pt"},"b":{"dtype":"F32","shape":[2],"data_offsets":[4,12]},"a":{"dtype":"I8","shape":[2,2],"data_offsets":[0,4]},"c":{"dtype":"F16","shape":[1,2],"data_offsets":[12,16]},"d":{"dtype":"BF16","shape":[0],"data_offsets":[16,16]}}"#;
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&[1, 2, 3, 0xFF]);
    out.extend_from_slice(&1.5f32.to_le_bytes());
    out.extend_from_slice(&(-2.0f32).to_le_bytes());
    out.extend_from_slice(&[0, 0x3c, 0, 0xbc]);
    out
}
