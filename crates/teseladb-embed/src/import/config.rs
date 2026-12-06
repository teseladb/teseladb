//! The import of a static model from its weights in safetensors, its `config.json` and its tokenizer
//! (`contracts/onnx-import.md`, «Entradas», `--from-safetensors`; 026 FR-089).
//!
//! The table is the first of [`TABLE_NAMES`](crate::convert::static_table::TABLE_NAMES) in `model.safetensors`, and its columns are the dimensions. A
//! `config.json` that gives `hidden_dim` is the configuration of the static models whose reference library caps the
//! text (`Cap::Capped`, `tokenizer/max_length.rs`); its `hidden_dim` has to be the table's columns and its
//! `normalize`, when it has one, says whether the output is normalized. Without a `config.json`, as the static
//! models whose reference runs the plain tokenizer publish them, the table gives the dimensions and the options give
//! the normalization. The tokenizer is read from `tokenizer.json` ([`TokenizerConfig`]) and has to have one piece per
//! row of the table.
//!
//! A static model gives embeddings pooled by the mean, so another kind or pooling is refused, and so are the limits of
//! `contracts/model-catalog.md` that the importer of graphs also checks: the dimensions, the vocabulary and the
//! maximum length. The table keeps the first columns the options give (all without them) and becomes int8 with the
//! default scale of those columns ([`quantize`]); every token weighs the same. The
//! file written is read back as the node reads a static model before it is handed out, and the memory it declares is
//! its length.

use teseladb_json::Value;

use super::pipeline::origin_of;
use super::{ImportError, ImportOptions, Imported, Quantize, Step, TokenizerConfig};
use crate::convert::static_table::{FloatTable, find_table, quantize, token_weights};
use crate::convert::tokenizer::{Cap, ConvertedTokenizer, TokenizerJsonError};
use crate::executor::{
    PARAM_SCALE, STATIC_MAX_TOKENS, STATIC_MAX_VOCABULARY, STATIC_NAME, TENSOR_EMBEDDINGS,
    TENSOR_TOKEN_WEIGHTS,
};
use crate::static_model::file::StaticModelFile;
use crate::tokenizer::IMPLEMENTED;
use crate::weights::descriptor::{
    Descriptor, Kind, Level, ParamValue, Parameter, Pooling, dimension_limit,
};
use crate::weights::format::{DIGEST_LEN, DType};
use crate::weights::model_writer::{TensorData, write_model};
use crate::weights::safetensors::SafeTensors;

/// The field of `config.json` with the dimensions of the table.
pub const CONFIG_DIMENSIONS: &str = "hidden_dim";
/// The field of `config.json` that says whether the output is normalized.
pub const CONFIG_NORMALIZE: &str = "normalize";

/// What the `config.json` of a static model gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticConfig {
    /// The dimensions of the table.
    pub dimensions: u32,
    /// Whether the output is normalized, when the file says.
    pub normalize: Option<bool>,
    /// How the reference runs the tokenizer.
    pub cap: Cap,
}

/// The files of a static model, read by whoever calls the importer.
#[derive(Debug, Clone, Copy)]
pub struct StaticSources<'a> {
    /// `model.safetensors`.
    pub weights: &'a [u8],
    /// `config.json`, when the model has one.
    pub config: Option<&'a [u8]>,
    /// `tokenizer.json`.
    pub tokenizer: &'a [u8],
}

/// Reads the `config.json` of a static model.
///
/// # Errors
///
/// [`ImportError::Config`] for a file that is not JSON or with the field that is missing or of another type.
pub fn read_config(json: &[u8]) -> Result<StaticConfig, ImportError> {
    let root = teseladb_json::parse(json).map_err(|e| ImportError::Config(e.to_string()))?;
    let dimensions = root
        .get(CONFIG_DIMENSIONS)
        .and_then(Value::as_u64)
        .and_then(|d| u32::try_from(d).ok())
        .ok_or_else(|| {
            ImportError::Config(format!("{CONFIG_DIMENSIONS} is missing or not a whole number"))
        })?;
    let normalize = match root.get(CONFIG_NORMALIZE) {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| {
            ImportError::Config(format!("{CONFIG_NORMALIZE} is not true or false"))
        })?),
    };
    Ok(StaticConfig { dimensions, normalize, cap: Cap::Capped })
}

/// Imports a static model.
///
/// # Errors
///
/// [`ImportError`] for the first part that refuses the model, with what it names.
pub fn import_static(
    sources: &StaticSources<'_>,
    options: &ImportOptions,
) -> Result<Imported, ImportError> {
    check_options(options)?;
    let config = sources.config.map(read_config).transpose()?;
    let cap = config.map_or(Cap::None, |c| c.cap);
    let tokenizer =
        TokenizerConfig::from_json(sources.tokenizer, cap).map_err(ImportError::Tokenizer)?;
    let converted = static_part(&tokenizer)?;
    let weights = SafeTensors::parse(sources.weights).map_err(ImportError::Weights)?;
    let tensor = find_table(&weights, None).map_err(ImportError::Table)?;
    let shape = tensor.shape().dims();
    let rows = shape.first().copied().unwrap_or(0);
    if rows > STATIC_MAX_VOCABULARY {
        return Err(ImportError::Limit {
            what: "the vocabulary",
            value: rows,
            limit: STATIC_MAX_VOCABULARY,
        });
    }
    let table = FloatTable::from_safetensor(tensor).map_err(ImportError::Table)?;
    let columns = table.columns() as u64;
    let limit = dimension_limit(Kind::Embedding);
    if columns > u64::from(limit) {
        return Err(ImportError::Limit {
            what: "the dimensions",
            value: columns,
            limit: limit.into(),
        });
    }
    if let Some(c) = config
        && u64::from(c.dimensions) != columns
    {
        return Err(ImportError::NotStatic(format!(
            "config.json gives {CONFIG_DIMENSIONS} {} and the table {} has {columns} columns",
            c.dimensions,
            tensor.name()
        )));
    }
    if table.rows() != converted.pieces() {
        return Err(ImportError::NotStatic(format!(
            "the table {} has {} rows and the tokenizer {} pieces",
            tensor.name(),
            table.rows(),
            converted.pieces()
        )));
    }
    let dimensions = options.dimensions.map_or(table.columns(), |d| d as usize);
    let quantized = quantize(&table, dimensions, None).map_err(ImportError::Table)?;
    let weights = token_weights(None, table.rows()).map_err(ImportError::Table)?;
    let normalize = config.and_then(|c| c.normalize).unwrap_or(options.normalize);
    let file = write_static(
        options,
        &tokenizer,
        &StaticTensors {
            rows: quantized.rows(),
            scale: quantized.scale(),
            dimensions,
            weights: &weights,
            normalize,
            origin: &origin_of(sources.weights),
        },
    )?;
    StaticModelFile::read(&file).map_err(ImportError::StaticFile)?;
    let mut warnings = Vec::new();
    if options.quantize == Quantize::Dynamic {
        warnings
            .push("the table of a static model is int8 already; --quantize does not apply".into());
    }
    let mut sha256 = [0u8; DIGEST_LEN];
    sha256.copy_from_slice(&file[file.len() - DIGEST_LEN..]);
    Ok(Imported {
        memory_bytes: file.len() as u64,
        file,
        sha256,
        warnings,
        steps: vec![Step::Read, Step::Descriptor, Step::Write],
    })
}

/// A static model gives embeddings pooled by the mean, up to its longest maximum length.
fn check_options(options: &ImportOptions) -> Result<(), ImportError> {
    if options.kind != Kind::Embedding {
        return Err(ImportError::NotStatic(format!(
            "a static model gives embeddings, not {:?}",
            options.kind
        )));
    }
    if options.pooling != Pooling::Mean {
        return Err(ImportError::NotStatic(format!(
            "a static model pools by the mean, not by {:?}",
            options.pooling
        )));
    }
    if options.max_tokens == 0 || options.max_tokens > STATIC_MAX_TOKENS {
        return Err(ImportError::Limit {
            what: "the maximum length in tokens",
            value: u64::from(options.max_tokens),
            limit: u64::from(STATIC_MAX_TOKENS),
        });
    }
    Ok(())
}

/// The table of a static model as it goes to the file.
struct StaticTensors<'a> {
    rows: &'a [i8],
    scale: f32,
    dimensions: usize,
    weights: &'a [u8],
    normalize: bool,
    origin: &'a str,
}

/// The WordPiece or Unigram tokenizer of a static model: a BPE one, which only graph models run, is refused.
fn static_part(tokenizer: &TokenizerConfig) -> Result<&ConvertedTokenizer, ImportError> {
    tokenizer.converted().ok_or_else(|| {
        ImportError::Tokenizer(TokenizerJsonError::Unsupported(
            "the model BPE in a static model".to_owned(),
        ))
    })
}

/// Writes the model file: the table, the token weights and the tokenizer's tensors, in that order.
fn write_static(
    options: &ImportOptions,
    tokenizer: &TokenizerConfig,
    t: &StaticTensors<'_>,
) -> Result<Vec<u8>, ImportError> {
    let converted = static_part(tokenizer)?;
    let settings = converted.settings();
    let mut architecture = vec![Parameter { key: PARAM_SCALE, value: ParamValue::Float(t.scale) }];
    architecture.extend(settings.parameters());
    let kind = settings.kind();
    let descriptor = Descriptor {
        name: &options.name,
        version: options.version,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: STATIC_NAME,
        architecture,
        dimensions: u32::try_from(t.dimensions).unwrap_or(u32::MAX),
        matryoshka_dimensions: options.matryoshka_dimensions.clone(),
        tokenizer: kind,
        tokenizer_version: IMPLEMENTED.iter().find(|(k, _)| *k == kind).map_or(0, |(_, v)| *v),
        max_tokens: options.max_tokens,
        pooling: Pooling::Mean,
        normalize: t.normalize,
        query_prefix: &options.query_prefix,
        document_prefix: &options.document_prefix,
        license: &options.license,
        origin: t.origin,
    };
    let rows: Vec<u8> = t.rows.iter().map(|v| v.to_le_bytes()[0]).collect();
    let table_shape = [t.weights.len() as u64, t.dimensions as u64];
    let weights_shape = [t.weights.len() as u64];
    let mut tensors = vec![
        TensorData { name: TENSOR_EMBEDDINGS, dtype: DType::I8, shape: &table_shape, bytes: &rows },
        TensorData {
            name: TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &weights_shape,
            bytes: t.weights,
        },
    ];
    tensors.extend(converted.tensors());
    write_model(&descriptor, &[], &tensors).map_err(ImportError::Write)
}
