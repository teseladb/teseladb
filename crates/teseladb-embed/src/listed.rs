//! The closed list of models the binary carries (026 FR-002, FR-013, FR-014, FR-080, FR-127;
//! `contracts/model-catalog.md`, «Lista cerrada»): each row with its name, version and licence, the options its
//! conversion takes and the SHA-256 of the model file that conversion gives. The rows are in
//! [`builtin_list`](crate::builtin_list), which `tools/teseladb-embedgen` writes from the pinned originals; nothing
//! else in the binary keeps a list of its own.
//!
//! [`convert`] makes the model file of a row from its originals: a static model from its table in safetensors, with
//! the first dimensions the row keeps, and a level-2 model from its graph in the ONNX format, with the options the
//! row fixes. The files are handed by whoever calls (the admin command reads them from the folder of `--from`, the
//! generator from `.tools/embed/`), each by its path inside the folder of the model at the pinned revision.
//! [`convert_checked`] also refuses a result whose SHA-256 is not the row's: other originals than the pinned ones.

use std::cell::RefCell;
use std::collections::BTreeMap;

use teseladb_infer::onnx::{self, ExternalFiles, ExternalRefusal, Limits};

use crate::convert::tokenizer::Cap;
use crate::import::{
    ImportOptions, Imported, Quantize, ScoreActivation, SparseActivation, StaticSources,
    TokenizerConfig, import_onnx, import_static, read_query_weights,
};
use crate::weights::descriptor::{Kind, Pooling};
use crate::weights::format::DIGEST_LEN;

/// Where the originals of a row are, inside the folder of its model at the pinned revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListedSource {
    /// A static model: its table in safetensors, its `tokenizer.json` and its `config.json` when it has one.
    Static {
        /// The table.
        table: &'static str,
        /// The tokenizer.
        tokenizer: &'static str,
        /// The configuration.
        config: Option<&'static str>,
    },
    /// A level-2 model: its graph in the ONNX format, whose files of external data are in the graph's folder, and
    /// its `tokenizer.json`.
    Onnx {
        /// The graph.
        graph: &'static str,
        /// The tokenizer.
        tokenizer: &'static str,
    },
    /// A sparse model of level 2 (D-234): the graph of its document side exported by the pinned exporter (whose
    /// SHA-256 is the row's [`ListedModel::original_sha256`], pinned in `scripts/embed-exported.sha256`), its
    /// `tokenizer.json`, its query weight table and the activation of its pooling module. In the folder of `--from`
    /// the exported graph goes at `graph`, beside the author's files.
    Sparse {
        /// The exported graph.
        graph: &'static str,
        /// The tokenizer.
        tokenizer: &'static str,
        /// The `model.safetensors` of the query module.
        query_weights: &'static str,
        /// SHA-256 of the query weight table, as `scripts/embed-weights.sha256` pins it.
        query_weights_sha256: [u8; DIGEST_LEN],
        /// The activation of the document side's pooling module.
        activation: SparseActivation,
    },
}

/// A row of the closed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedModel {
    /// Name, with the prefix `teseladb/`.
    pub name: &'static str,
    /// Version.
    pub version: u32,
    /// Licence read on the model's card.
    pub license: &'static str,
    /// Its originals.
    pub source: ListedSource,
    /// What it produces.
    pub kind: Kind,
    /// How the vectors of the tokens become the vector of the text.
    pub pooling: Pooling,
    /// Whether the output is normalized, when the originals have no `config.json` that says.
    pub normalize: bool,
    /// Maximum length in tokens.
    pub max_tokens: u32,
    /// Prefix of a query.
    pub query_prefix: &'static str,
    /// Prefix of a document.
    pub document_prefix: &'static str,
    /// Matryoshka dimensions.
    pub matryoshka_dimensions: &'static [u32],
    /// The first columns a static model's table keeps; `None` keeps them all.
    pub dimensions: Option<u32>,
    /// The output of the graph that is read; `None` takes the exporters' one.
    pub output: Option<&'static str>,
    /// The activation of a cross encoder's score.
    pub score_activation: ScoreActivation,
    /// Whether the importer quantizes the graph.
    pub quantize: Quantize,
    /// SHA-256 of the original's table or graph, as `scripts/embed-weights.sha256` pins it.
    pub original_sha256: [u8; DIGEST_LEN],
    /// SHA-256 of the model file.
    pub sha256: [u8; DIGEST_LEN],
}

impl ListedModel {
    /// The options of its conversion.
    #[must_use]
    pub fn options(&self) -> ImportOptions {
        ImportOptions {
            version: self.version,
            pooling: self.pooling,
            normalize: self.normalize,
            max_tokens: self.max_tokens,
            query_prefix: self.query_prefix.to_owned(),
            document_prefix: self.document_prefix.to_owned(),
            matryoshka_dimensions: self.matryoshka_dimensions.to_vec(),
            dimensions: self.dimensions,
            output: self.output.map(str::to_owned),
            score_activation: self.score_activation,
            quantize: self.quantize,
            ..ImportOptions::new(self.name, self.license, self.kind)
        }
    }
}

impl ListedSource {
    /// The path of the table or of the graph inside the model's folder.
    #[must_use]
    pub fn main(&self) -> &'static str {
        match *self {
            ListedSource::Static { table, .. } => table,
            ListedSource::Onnx { graph, .. } | ListedSource::Sparse { graph, .. } => graph,
        }
    }
}

/// The folder of a sparse row's author files in the pinned list `list` (the text of `scripts/embed-weights.sha256`):
/// the path of the line with the SHA-256 of its query weight table without the table's path. `None` for a row that
/// is not sparse or whose table is not in the list.
#[must_use]
pub fn sparse_originals_in_list(list: &str, row: &ListedModel) -> Option<String> {
    let ListedSource::Sparse { query_weights, query_weights_sha256, .. } = row.source else {
        return None;
    };
    let digest = hex(&query_weights_sha256);
    list.lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(sha, _)| *sha == digest)
        .and_then(|(_, path)| path.trim().strip_suffix(query_weights))
        .map(|folder| folder.trim_end_matches('/').to_owned())
}

/// The folder of `row`'s originals in the pinned list `list` (the text of `scripts/embed-weights.sha256`): the path of
/// the line with the row's [`ListedModel::original_sha256`] without the row's [`ListedSource::main`], relative to the
/// list's destination. The model is found by its digest, so its origin is named only in the list (D-218).
#[must_use]
pub fn folder_in_list(list: &str, row: &ListedModel) -> Option<String> {
    let digest = hex(&row.original_sha256);
    list.lines()
        .filter_map(|line| line.split_once("  "))
        .find(|(sha, _)| *sha == digest)
        .and_then(|(_, path)| path.trim().strip_suffix(row.source.main()))
        .map(|folder| folder.trim_end_matches('/').to_owned())
}

/// Reads a file of the model's folder by its path inside it: the bytes, or why it is not read.
pub type ReadFile<'r> = dyn FnMut(&str) -> Result<Vec<u8>, String> + 'r;

/// The row named `name` in `rows`; the alias of the default model names the row it stands for.
#[must_use]
pub fn find<'l>(name: &str, rows: &'l [ListedModel]) -> Option<&'l ListedModel> {
    let name = if name == teseladb_names::MODEL_DEFAULT {
        teseladb_names::MODEL_STATIC_MULTILINGUAL_1
    } else {
        name
    };
    rows.iter().find(|r| r.name == name)
}

/// The model file of `row` from its originals, which `read` hands.
///
/// # Errors
///
/// A file that is not read, or the importer's refusal with what it names.
pub fn convert(row: &ListedModel, read: &mut ReadFile<'_>) -> Result<Imported, String> {
    let options = row.options();
    let refused =
        |e: &dyn std::fmt::Display| format!("the conversion of {} is refused: {e}", row.name);
    let pinned = |path: &str, bytes: &[u8]| {
        let digest = teseladb_hash::sha256(bytes);
        if digest == row.original_sha256 {
            Ok(())
        } else {
            Err(format!(
                "{path} has SHA-256 {}, and the closed list pins {} for {}: it is not the pinned original",
                hex(&digest),
                hex(&row.original_sha256),
                row.name
            ))
        }
    };
    match row.source {
        ListedSource::Static { table, tokenizer, config } => {
            let weights = read(table)?;
            pinned(table, &weights)?;
            let tokenizer = read(tokenizer)?;
            let config = config.map(&mut *read).transpose()?;
            let sources = StaticSources {
                weights: &weights,
                config: config.as_deref(),
                tokenizer: &tokenizer,
            };
            import_static(&sources, &options).map_err(|e| refused(&e))
        }
        ListedSource::Onnx { graph, tokenizer } => {
            let bytes = read(graph)?;
            pinned(graph, &bytes)?;
            let tokenizer = graph_tokenizer(read, tokenizer)?;
            import_graph(&bytes, graph, &tokenizer, &options, read).map_err(|e| refused(&e))
        }
        ListedSource::Sparse {
            graph,
            tokenizer,
            query_weights,
            query_weights_sha256,
            activation,
        } => {
            let bytes = read(graph)?;
            pinned(graph, &bytes)?;
            let tokenizer = graph_tokenizer(read, tokenizer)?;
            let table = read(query_weights)?;
            let digest = teseladb_hash::sha256(&table);
            if digest != query_weights_sha256 {
                return Err(format!(
                    "{query_weights} has SHA-256 {}, and the closed list pins {} for {}: it is not the pinned \
                     original",
                    hex(&digest),
                    hex(&query_weights_sha256),
                    row.name
                ));
            }
            let table = read_query_weights(&table).map_err(|e| refused(&e))?;
            let options = ImportOptions {
                query_weights: Some(table),
                sparse_activation: Some(activation),
                ..options
            };
            import_graph(&bytes, graph, &tokenizer, &options, read).map_err(|e| refused(&e))
        }
    }
}

/// The tokenizer of a graph model from its `tokenizer.json` at `path`.
fn graph_tokenizer(read: &mut ReadFile<'_>, path: &str) -> Result<TokenizerConfig, String> {
    let json = read(path)?;
    TokenizerConfig::from_json(&json, Cap::Graph).map_err(|e| format!("{path}: {e}"))
}

/// Imports the graph `bytes` read from `graph`, whose files of external data are read beside it.
fn import_graph(
    bytes: &[u8],
    graph: &str,
    tokenizer: &TokenizerConfig,
    options: &ImportOptions,
    read: &mut ReadFile<'_>,
) -> Result<Imported, String> {
    let folder = graph.rsplit_once('/').map_or("", |(dir, _)| dir);
    let files = external_files(bytes, &mut |name: &str| {
        read(&if folder.is_empty() { name.to_owned() } else { format!("{folder}/{name}") })
    })?;
    let view = ExternalMap::new(&files);
    let registry = teseladb_infer_ops::cpu_kernels()
        .map_err(|e| format!("the kernels of the binary: {e:?}"))?;
    import_onnx(bytes, &view, tokenizer, options, &registry).map_err(|e| e.to_string())
}

/// [`convert`], with the SHA-256 of the result checked against the row's.
///
/// # Errors
///
/// Those of [`convert`], and a result of another SHA-256: the originals are not the pinned ones.
pub fn convert_checked(row: &ListedModel, read: &mut ReadFile<'_>) -> Result<Imported, String> {
    let imported = convert(row, read)?;
    if imported.sha256 != row.sha256 {
        return Err(format!(
            "the originals give a model file of SHA-256 {}, and the closed list gives {} {}: they are not the \
             pinned originals",
            hex(&imported.sha256),
            row.name,
            hex(&row.sha256)
        ));
    }
    Ok(imported)
}

/// The SHA-256 written as 64 hexadecimal digits, read at compile time: the form [`builtin_list`](crate::builtin_list)
/// keeps its digests in. Another length or digit stops the build.
#[must_use]
pub const fn digest(text: &str) -> [u8; DIGEST_LEN] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("a SHA-256 is written in lowercase hexadecimal"),
        }
    }
    let bytes = text.as_bytes();
    assert!(bytes.len() == 2 * DIGEST_LEN, "a SHA-256 is 64 hexadecimal digits");
    let mut out = [0u8; DIGEST_LEN];
    let mut i = 0;
    while i < DIGEST_LEN {
        out[i] = (nibble(bytes[2 * i]) << 4) | nibble(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

/// Lowercase hexadecimal.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The files of external data of a model, by the names the model gives them.
pub struct ExternalMap<'m> {
    files: &'m BTreeMap<String, Vec<u8>>,
    /// The first name asked that is not among them.
    asked: RefCell<Option<String>>,
}

impl<'m> ExternalMap<'m> {
    /// The view of `files`.
    #[must_use]
    pub fn new(files: &'m BTreeMap<String, Vec<u8>>) -> ExternalMap<'m> {
        ExternalMap { files, asked: RefCell::new(None) }
    }
}

impl<'m> ExternalFiles<'m> for ExternalMap<'m> {
    fn file(&self, name: &str) -> Result<&'m [u8], ExternalRefusal> {
        if let Some(bytes) = self.files.get(name) {
            return Ok(bytes);
        }
        self.asked.borrow_mut().get_or_insert_with(|| name.to_owned());
        Err(ExternalRefusal::Missing)
    }
}

/// The files of external data the model `bytes` names, each read once by `read`: the reader is run until it asks for
/// no file that is not read yet, one more file each time. The reader checks each name (no path separator, no `..`)
/// before it asks.
///
/// # Errors
///
/// A file that `read` does not give, with its name.
pub fn external_files(
    bytes: &[u8],
    read: &mut ReadFile<'_>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut files = BTreeMap::new();
    loop {
        let asked = {
            let view = ExternalMap::new(&files);
            let result = onnx::read_model(bytes, &Limits::default(), &view);
            match (result, view.asked.into_inner()) {
                (Err(_), Some(name)) => name,
                _ => return Ok(files),
            }
        };
        let data = read(&asked)
            .map_err(|e| format!("the file of external data {asked} is refused: {e}"))?;
        files.insert(asked, data);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
