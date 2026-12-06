//! The generator of the closed list of embedding models the binary carries (026 T060, T305; FR-002, FR-013, FR-014,
//! FR-080, FR-127).
//!
//! [`RECIPES`] are the rows of `contracts/model-catalog.md` with the options of their conversion; [`generate`]
//! converts each from the originals that `scripts/fetch-pinned.sh scripts/embed-weights.sha256` brought to
//! `.tools/embed/`, after checking that every file it reads has the SHA-256 the pinned list gives, and fills in the
//! SHA-256 of each model file. [`render`] writes the rows as `crates/teseladb-embed/src/builtin_list.rs`, and the
//! default model's file goes to `crates/teseladb-embed-default/data/default.tmodel`. With `--check` nothing is
//! written and any difference from the committed files fails.
//!
//! A model is found in the pinned list by the SHA-256 of its table or graph, so its origin is named only there
//! (D-218, D-170).
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;

use teseladb_embed::executor::STATIC_MAX_TOKENS;
use teseladb_embed::import::{Quantize, ScoreActivation, SparseActivation};
use teseladb_embed::listed::{
    ListedModel, ListedSource, convert, digest, folder_in_list, hex, sparse_originals_in_list,
};
use teseladb_embed::weights::descriptor::{Kind, Pooling};

/// The generated list, under the repository.
pub const LIST_RS: &str = "crates/teseladb-embed/src/builtin_list.rs";
/// The default model's file, under the repository.
pub const DEFAULT_TMODEL: &str = "crates/teseladb-embed-default/data/default.tmodel";
/// The pinned list of the originals, under the repository.
pub const WEIGHTS_LIST: &str = "scripts/embed-weights.sha256";
/// Where `scripts/fetch-pinned.sh` leaves the originals, under the repository.
pub const WEIGHTS_DIR: &str = ".tools/embed";
/// The pinned list of the sparse models' exported graphs (D-234), under the repository.
pub const EXPORTED_LIST: &str = "scripts/embed-exported.sha256";
/// Where `scripts/fetch-pinned.sh` leaves them, under the repository.
pub const EXPORTED_DIR: &str = ".tools/embed-exported";
/// The row the binary carries as its default model (`teseladb/default` stands for it).
pub const DEFAULT_MODEL: &str = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;

/// The table and tokenizer of a static model that keeps them in its first module's folder.
const STATIC_MODULE: ListedSource = ListedSource::Static {
    table: "0_StaticEmbedding/model.safetensors",
    tokenizer: "0_StaticEmbedding/tokenizer.json",
    config: None,
};

/// The graph and tokenizer of a level-2 model as its author publishes them.
const ONNX_GRAPH: ListedSource =
    ListedSource::Onnx { graph: "onnx/model.onnx", tokenizer: "tokenizer.json" };
/// The longest text of a cross encoder of the list, as its configuration gives it.
const CROSS_ENCODER_MAX_TOKENS: u32 = 512;
/// The longest text of the multilingual encoder: the level-2 limit (`contracts/model-catalog.md`, «Límites»).
const ENCODER_MULTILINGUAL_MAX_TOKENS: u32 = 8192;
/// The longest text of a sparse model of the list, as its configuration gives it.
const SPARSE_MAX_TOKENS: u32 = 512;
/// The longest text of an English encoder, as its configuration gives it.
const ENCODER_EN_MAX_TOKENS: u32 = 512;
/// The query prompt of the English encoders, from their configuration; a document has none.
const ENCODER_EN_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
/// The output of an English encoder's graph with the text's vector, after its pooling and dense layer.
const SENTENCE_EMBEDDING: &str = "sentence_embedding";

/// An English encoder of the list: its author's graph pools by the mean and applies the dense layer of `2_Dense`
/// (and the normalization, when its modules end with one), so the row reads the output with the text's vector and
/// pools nothing; with the query prompt of its configuration and the dynamic quantization (FR-127).
const fn encoder_en(name: &'static str, original: &str, normalize: bool) -> ListedModel {
    ListedModel {
        name,
        version: 1,
        license: "Apache-2.0",
        source: ONNX_GRAPH,
        kind: Kind::Embedding,
        pooling: Pooling::None,
        normalize,
        max_tokens: ENCODER_EN_MAX_TOKENS,
        query_prefix: ENCODER_EN_QUERY_PREFIX,
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: Some(SENTENCE_EMBEDDING),
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::Dynamic,
        original_sha256: digest(original),
        sha256: [0; 32],
    }
}

/// A cross encoder of the list: one score per pair from the graph's `logits`, as the model gives it (its
/// configuration names the identity as the activation), with the dynamic quantization (FR-127).
const fn cross_encoder(name: &'static str, original: &str) -> ListedModel {
    ListedModel {
        name,
        version: 1,
        license: "Apache-2.0",
        source: ONNX_GRAPH,
        kind: Kind::CrossEncoder,
        pooling: Pooling::None,
        normalize: false,
        max_tokens: CROSS_ENCODER_MAX_TOKENS,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::Dynamic,
        original_sha256: digest(original),
        sha256: [0; 32],
    }
}

/// The rows of the list with what their conversion takes; [`generate`] fills in each `sha256`.
///
/// The two static models are the recommended ones of `research.md` R2 until T038 and T040 measure them: the
/// multilingual one with Matryoshka cut to 256 dimensions, whose 27.1 MB in int8 set the 30 MB budget of FR-005, and
/// the English one with Matryoshka at its 1,024 dimensions. Their reference runs the plain tokenizer, without a cap.
///
/// The level-2 rows are the models whose author publishes in the graph everything up to the token vectors, the text's
/// vector or the score, so the native steps of `contracts/encoder.md` finish them: the two English encoders, read from
/// the text's vector of their graph, the multilingual encoder, pooled by its first token and normalized, and the two
/// cross encoders. All are quantized with the importer's dynamic quantization (FR-127) until the measures of
/// `research.md` R4 say otherwise.
pub const RECIPES: [ListedModel; 9] = [
    ListedModel {
        name: teseladb_names::MODEL_STATIC_MULTILINGUAL_1,
        version: 1,
        license: "Apache-2.0",
        source: STATIC_MODULE,
        kind: Kind::Embedding,
        pooling: Pooling::Mean,
        normalize: false,
        max_tokens: STATIC_MAX_TOKENS,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[32, 64, 128, 256],
        dimensions: Some(256),
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::None,
        original_sha256: digest("8245ab78ee71dded845a82d2270fcb9e785b29dad0e1619f69d5390c47d9ba00"),
        sha256: [0; 32],
    },
    ListedModel {
        name: teseladb_names::MODEL_STATIC_EN_1,
        version: 1,
        license: "Apache-2.0",
        source: STATIC_MODULE,
        kind: Kind::Embedding,
        pooling: Pooling::Mean,
        normalize: false,
        max_tokens: STATIC_MAX_TOKENS,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[32, 64, 128, 256, 512, 1024],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::None,
        original_sha256: digest("164fc63ee9f9267be7378fcbd7df99d09788a2f45244c92aa99ae5a574925716"),
        sha256: [0; 32],
    },
    encoder_en(
        teseladb_names::MODEL_ENCODER_EN_1,
        "9546f40fdbf194103951b7dd3bbf82a14489cab8cc55e9540c13f1dce957573f",
        true,
    ),
    encoder_en(
        teseladb_names::MODEL_ENCODER_EN_2,
        "a3baf4329593c418e720da8634d67ec4eb75a929e9cb197ab3463941a2bd4a39",
        false,
    ),
    ListedModel {
        name: teseladb_names::MODEL_ENCODER_MULTILINGUAL_1,
        version: 1,
        license: "Apache-2.0",
        source: ONNX_GRAPH,
        kind: Kind::Embedding,
        pooling: Pooling::First,
        normalize: true,
        max_tokens: ENCODER_MULTILINGUAL_MAX_TOKENS,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::Dynamic,
        original_sha256: digest("68e592b160673d30250824c1116bc6ab33f70efb22b97c9e1d7ce1e69c1c9d70"),
        sha256: [0; 32],
    },
    cross_encoder(
        teseladb_names::MODEL_CROSS_ENCODER_EN_1,
        "5d3e70fd0c9ff14b9b5169a51e957b7a9c74897afd0a35ce4bd318150c1d4d4a",
    ),
    cross_encoder(
        teseladb_names::MODEL_CROSS_ENCODER_MULTILINGUAL_1,
        "3e9a03ed1e966f7c5288dd4230e3d6a9bf5e3a170a06f1f4241c5bca12c6487c",
    ),
    sparse(
        teseladb_names::MODEL_SPARSE_EN_1,
        "21ea1b0cda6b4f35b9597110373023910dd40fdd36d0fbf585513e90b383532c",
        "711ec64837a7962d2ae106996079782b7ee87860089a0b2348bf7cb840f252d3",
        SparseActivation::Log1pRelu,
    ),
    sparse(
        teseladb_names::MODEL_SPARSE_MULTILINGUAL_1,
        "4bf342e40fbc1c1444adfa994fdeb2dc94c6034d0016eb5fb3fab457f32527df",
        "336ae862c6ee224095e2155085bbe79f076af77caa4b403a11e8cd0ec9f0ceb5",
        SparseActivation::Relu,
    ),
];

/// A sparse model of the list (D-234): the graph of its document side exported by the pinned exporter
/// (`scripts/embed-exported.sha256`), the query weight table of its module `query_0_SparseStaticEmbedding`, the
/// activation its module `document_1_SpladePooling` names, 512 tokens as its configuration gives, and the dynamic
/// quantization (FR-127).
const fn sparse(
    name: &'static str,
    graph: &str,
    query_table: &str,
    activation: SparseActivation,
) -> ListedModel {
    ListedModel {
        name,
        version: 1,
        license: "Apache-2.0",
        source: ListedSource::Sparse {
            graph: "onnx/model.onnx",
            tokenizer: "tokenizer.json",
            query_weights: "query_0_SparseStaticEmbedding/model.safetensors",
            query_weights_sha256: digest(query_table),
            activation,
        },
        kind: Kind::Sparse,
        pooling: Pooling::None,
        normalize: false,
        max_tokens: SPARSE_MAX_TOKENS,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::Dynamic,
        original_sha256: digest(graph),
        sha256: [0; 32],
    }
}

/// What [`generate`] makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    /// The rows with their SHA-256.
    pub rows: Vec<ListedModel>,
    /// The default model's file.
    pub default_model: Vec<u8>,
}

/// The SHA-256 of each file of the pinned list, by its path.
///
/// # Errors
///
/// A line that is not a SHA-256 and a path.
pub fn pinned_digests(list: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for line in list.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let (sha, path) = line
            .split_once("  ")
            .filter(|(sha, _)| sha.len() == 64)
            .ok_or_else(|| format!("{WEIGHTS_LIST}: not a pinned line: {line}"))?;
        out.insert(path.trim().to_owned(), sha.to_owned());
    }
    Ok(out)
}

/// Converts each recipe from the originals under `root`, checking every file it reads against the pinned list.
///
/// # Errors
///
/// A model whose original is not in the list, a file that is not read or whose SHA-256 is not the list's, and the
/// importer's refusal.
pub fn generate(root: &Path, recipes: &[ListedModel]) -> Result<Generated, String> {
    let list = std::fs::read_to_string(root.join(WEIGHTS_LIST))
        .map_err(|e| format!("{WEIGHTS_LIST}: {e}"))?;
    let pinned = pinned_digests(&list)?;
    let exported_list = std::fs::read_to_string(root.join(EXPORTED_LIST))
        .map_err(|e| format!("{EXPORTED_LIST}: {e}"))?;
    let exported = pinned_digests(&exported_list)?;
    let mut rows = Vec::with_capacity(recipes.len());
    let mut default_model = None;
    for recipe in recipes {
        let missing = |list: &str| {
            format!(
                "{}: its original {} is not in {list}",
                recipe.name,
                hex(&recipe.original_sha256)
            )
        };
        let (folder, graph) = match recipe.source {
            ListedSource::Sparse { graph, .. } => {
                let at =
                    folder_in_list(&exported_list, recipe).ok_or_else(|| missing(EXPORTED_LIST))?;
                let folder =
                    sparse_originals_in_list(&list, recipe).ok_or_else(|| missing(WEIGHTS_LIST))?;
                (folder, Some((graph, format!("{at}/{graph}"))))
            }
            ListedSource::Static { .. } | ListedSource::Onnx { .. } => {
                (folder_in_list(&list, recipe).ok_or_else(|| missing(WEIGHTS_LIST))?, None)
            }
        };
        let mut read = |path: &str| match &graph {
            Some((name, at)) if path == *name => {
                read_listed(root, EXPORTED_DIR, EXPORTED_LIST, &exported, at)
            }
            _ => read_pinned(root, &pinned, &format!("{folder}/{path}")),
        };
        let imported = convert(recipe, &mut read)?;
        rows.push(ListedModel { sha256: imported.sha256, ..*recipe });
        if recipe.name == DEFAULT_MODEL {
            default_model = Some(imported.file);
        }
    }
    let default_model =
        default_model.ok_or_else(|| format!("the recipes have no row {DEFAULT_MODEL}"))?;
    Ok(Generated { rows, default_model })
}

/// The bytes of the pinned file `path` (relative to the list's destination), checked against its SHA-256 in the list.
///
/// # Errors
///
/// A path that is not in the list, a file that is not read and a SHA-256 that is not the list's.
pub fn read_pinned(
    root: &Path,
    pinned: &BTreeMap<String, String>,
    path: &str,
) -> Result<Vec<u8>, String> {
    read_listed(root, WEIGHTS_DIR, WEIGHTS_LIST, pinned, path)
}

/// The bytes of the file `path` under `dir`, checked against its SHA-256 in `pinned`, the digests of `list`.
fn read_listed(
    root: &Path,
    dir: &str,
    list: &str,
    pinned: &BTreeMap<String, String>,
    path: &str,
) -> Result<Vec<u8>, String> {
    let expected = pinned.get(path).ok_or_else(|| format!("{path} is not in {list}"))?;
    let full = root.join(dir).join(path);
    let bytes = std::fs::read(&full).map_err(|e| {
        format!("{}: {e}; fetch it with scripts/fetch-pinned.sh {list}", full.display())
    })?;
    let got = hex(&teseladb_hash::sha256(&bytes));
    if &got != expected {
        return Err(format!("{path} has SHA-256 {got}, and {list} pins {expected}"));
    }
    Ok(bytes)
}

fn text(value: &str) -> String {
    format!("{value:?}")
}

fn source(s: &ListedSource) -> String {
    match s {
        ListedSource::Static { table, tokenizer, config } => format!(
            "ListedSource::Static {{ table: {}, tokenizer: {}, config: {} }}",
            text(table),
            text(tokenizer),
            config.map_or("None".to_owned(), |c| format!("Some({})", text(c)))
        ),
        ListedSource::Onnx { graph, tokenizer } => format!(
            "ListedSource::Onnx {{ graph: {}, tokenizer: {} }}",
            text(graph),
            text(tokenizer)
        ),
        ListedSource::Sparse {
            graph,
            tokenizer,
            query_weights,
            query_weights_sha256,
            activation,
        } => {
            format!(
                "ListedSource::Sparse {{ graph: {}, tokenizer: {}, query_weights: {}, query_weights_sha256: \
                 digest(\"{}\"), activation: SparseActivation::{activation:?} }}",
                text(graph),
                text(tokenizer),
                text(query_weights),
                hex(query_weights_sha256)
            )
        }
    }
}

fn row(r: &ListedModel) -> String {
    let dims: Vec<String> = r.matryoshka_dimensions.iter().map(u32::to_string).collect();
    let fields = [
        format!("name: {}", text(r.name)),
        format!("version: {}", r.version),
        format!("license: {}", text(r.license)),
        format!("source: {}", source(&r.source)),
        format!("kind: Kind::{:?}", r.kind),
        format!("pooling: Pooling::{:?}", r.pooling),
        format!("normalize: {}", r.normalize),
        format!("max_tokens: {}", r.max_tokens),
        format!("query_prefix: {}", text(r.query_prefix)),
        format!("document_prefix: {}", text(r.document_prefix)),
        format!("matryoshka_dimensions: &[{}]", dims.join(", ")),
        format!("dimensions: {}", r.dimensions.map_or("None".to_owned(), |d| format!("Some({d})"))),
        format!("output: {}", r.output.map_or("None".to_owned(), |o| format!("Some({})", text(o)))),
        format!("score_activation: ScoreActivation::{:?}", r.score_activation),
        format!("quantize: Quantize::{:?}", r.quantize),
        format!("original_sha256: digest(\"{}\")", hex(&r.original_sha256)),
        format!("sha256: digest(\"{}\")", hex(&r.sha256)),
    ];
    let body: String = fields.iter().map(|f| format!("        {f},\n")).collect();
    format!("    ListedModel {{\n{body}    }},\n")
}

/// The text of `builtin_list.rs` with `rows`.
#[must_use]
pub fn render(rows: &[ListedModel]) -> String {
    let body: String = rows.iter().map(row).collect();
    format!(
        "//! The closed list the binary carries (026 FR-002, FR-013, FR-014). Written by `tools/teseladb-embedgen` from \
         the\n//! pinned originals; do not edit.\n\nuse crate::import::{{Quantize, ScoreActivation, SparseActivation}};\nuse \
         crate::listed::{{ListedModel, ListedSource, digest}};\nuse crate::weights::descriptor::{{Kind, \
         Pooling}};\n\n/// The rows of the list, in the order of `contracts/model-catalog.md`.\npub const CLOSED_LIST: \
         &[ListedModel] = &[\n{body}];\n"
    )
}

/// `teseladb-embedgen [--check]` under the repository `root`.
///
/// # Errors
///
/// An option it does not take, a failed generation and, with `--check`, a committed file that differs.
pub fn run(args: &[String], root: &Path) -> Result<String, String> {
    let check = match args {
        [] => false,
        [flag] if flag == "--check" => true,
        _ => return Err("usage: teseladb-embedgen [--check]".to_owned()),
    };
    let generated = generate(root, &RECIPES)?;
    let outputs = [
        (LIST_RS, render(&generated.rows).into_bytes()),
        (DEFAULT_TMODEL, generated.default_model),
    ];
    let mut differing = Vec::new();
    for (path, bytes) in &outputs {
        let full = root.join(path);
        let same = std::fs::read(&full).is_ok_and(|committed| committed == *bytes);
        if same {
            continue;
        }
        if check {
            differing.push(*path);
        } else {
            if let Some(dir) = full.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            std::fs::write(&full, bytes).map_err(|e| format!("{path}: {e}"))?;
        }
    }
    if !differing.is_empty() {
        return Err(format!(
            "{} differ from what the pinned originals give; run teseladb-embedgen",
            differing.join(" and ")
        ));
    }
    let names: Vec<String> =
        generated.rows.iter().map(|r| format!("{} {}", r.name, hex(&r.sha256))).collect();
    Ok(format!("{} rows: {}", generated.rows.len(), names.join(", ")))
}
