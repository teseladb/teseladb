//! The writer of the model file (026 FR-011, FR-016).
//!
//! It lays the file out in a fixed order, so that the same descriptor, graph section and tensors give the same bytes
//! and the same SHA-256: the header, the descriptor with its fields in the order of [`super::descriptor`], the graph
//! section, the table with the tensors in the order they are given, each tensor at the next multiple of 64 with zeros
//! before it, and the SHA-256 of all of it. Before returning, it reads the file back with [`ModelFile::parse`]: it
//! never hands out a file the node would reject. The conversion and the importer use it; the node does not write
//! model files.

use std::fmt;

use super::descriptor::{
    Descriptor, MAX_MATRYOSHKA, MAX_PARAMETERS, MAX_TEXT_LEN, ParamValue, TAG_FLOAT, TAG_TEXT,
    TAG_UINT,
};
use super::format::{
    DIGEST_LEN, DType, FORMAT_VERSION, HEADER_LEN, MAGIC, MAX_FILE_LEN, MAX_RANK, MAX_TENSORS,
    TENSOR_ALIGN,
};
use super::model_file::{ModelFile, ModelFileError};

/// A tensor to write: its entry and its bytes, little-endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TensorData<'a> {
    /// Its name.
    pub name: &'a str,
    /// Type of its elements.
    pub dtype: DType,
    /// Its shape.
    pub shape: &'a [u64],
    /// Its bytes.
    pub bytes: &'a [u8],
}

/// Why a model file is not written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteError {
    /// The file would pass 4 GiB.
    TooLarge,
    /// The file would be rejected by the reader, for this reason.
    Invalid(ModelFileError),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::TooLarge => f.write_str("the model file would be over 4 GiB"),
            WriteError::Invalid(e) => write!(f, "the model file would be rejected: {e}"),
        }
    }
}

impl std::error::Error for WriteError {}

impl From<ModelFileError> for WriteError {
    fn from(e: ModelFileError) -> WriteError {
        WriteError::Invalid(e)
    }
}

/// Writes a model file from its descriptor, its graph section (empty for an executor without one) and its tensors.
///
/// # Errors
///
/// [`WriteError::TooLarge`] past the size of the format, and [`WriteError::Invalid`] with the reason the reader
/// would reject the file for.
pub fn write_model(
    descriptor: &Descriptor<'_>,
    graph: &[u8],
    tensors: &[TensorData<'_>],
) -> Result<Vec<u8>, WriteError> {
    let mut encoded = Vec::new();
    encode_descriptor(descriptor, &mut encoded)?;
    let count = u32::try_from(tensors.len()).unwrap_or(u32::MAX);
    if count > MAX_TENSORS {
        return Err(ModelFileError::TooManyTensors { count }.into());
    }
    let mut table_len = 0usize;
    for t in tensors {
        if t.shape.len() > MAX_RANK {
            return Err(ModelFileError::RankTooLarge(t.shape.len()).into());
        }
        if u16::try_from(t.name.len()).is_err() {
            return Err(ModelFileError::InvalidTensorName.into());
        }
        table_len += 2 + t.name.len() + 1 + 1 + 8 * t.shape.len() + 8 + 8;
    }
    let table_start = HEADER_LEN + encoded.len() + graph.len();
    let mut cursor = align(table_start + table_len)?;
    let mut offsets = Vec::with_capacity(tensors.len());
    for t in tensors {
        offsets.push(cursor);
        cursor = align(cursor.checked_add(t.bytes.len()).ok_or(WriteError::TooLarge)?)?;
    }
    let body_len = offsets
        .last()
        .zip(tensors.last())
        .map_or(table_start + table_len, |(at, t)| at + t.bytes.len());
    let total = body_len.checked_add(DIGEST_LEN).ok_or(WriteError::TooLarge)?;
    if u64::try_from(total).map_err(|_| WriteError::TooLarge)? > MAX_FILE_LEN {
        return Err(WriteError::TooLarge);
    }

    // The header, field after field in the order of `super::format`.
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&(encoded.len() as u64).to_le_bytes());
    out.extend_from_slice(&(graph.len() as u64).to_le_bytes());
    out.extend_from_slice(&(total as u64).to_le_bytes());
    debug_assert_eq!(out.len(), HEADER_LEN);
    out.extend_from_slice(&encoded);
    out.extend_from_slice(graph);
    for (t, at) in tensors.iter().zip(&offsets) {
        out.extend_from_slice(
            &u16::try_from(t.name.len())
                .map_err(|_| ModelFileError::InvalidTensorName)?
                .to_le_bytes(),
        );
        out.extend_from_slice(t.name.as_bytes());
        out.push(t.dtype.code());
        out.push(
            u8::try_from(t.shape.len()).map_err(|_| ModelFileError::RankTooLarge(t.shape.len()))?,
        );
        for d in t.shape {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&(*at as u64).to_le_bytes());
        out.extend_from_slice(&(t.bytes.len() as u64).to_le_bytes());
    }
    for (t, at) in tensors.iter().zip(&offsets) {
        out.resize(*at, 0);
        out.extend_from_slice(t.bytes);
    }
    let digest = teseladb_hash::sha256(&out);
    out.extend_from_slice(&digest);
    ModelFile::parse(&out)?;
    Ok(out)
}

fn align(n: usize) -> Result<usize, WriteError> {
    let step = TENSOR_ALIGN as usize;
    n.div_ceil(step).checked_mul(step).ok_or(WriteError::TooLarge)
}

/// Writes the descriptor in the order of the format.
fn encode_descriptor(d: &Descriptor<'_>, out: &mut Vec<u8>) -> Result<(), ModelFileError> {
    put_text(out, d.name)?;
    out.extend_from_slice(&d.version.to_le_bytes());
    out.push(d.level.code());
    out.push(d.kind.code());
    put_text(out, d.executor)?;
    let params = u16::try_from(d.architecture.len())
        .ok()
        .filter(|&n| usize::from(n) <= MAX_PARAMETERS)
        .ok_or(ModelFileError::TooManyParameters(d.architecture.len()))?;
    out.extend_from_slice(&params.to_le_bytes());
    for p in &d.architecture {
        put_text(out, p.key)?;
        match p.value {
            ParamValue::UInt(v) => {
                out.push(TAG_UINT);
                out.extend_from_slice(&v.to_le_bytes());
            }
            ParamValue::Text(s) => {
                out.push(TAG_TEXT);
                put_text(out, s)?;
            }
            ParamValue::Float(f) => {
                out.push(TAG_FLOAT);
                out.extend_from_slice(&f.to_bits().to_le_bytes());
            }
        }
    }
    out.extend_from_slice(&d.dimensions.to_le_bytes());
    let matryoshka = u16::try_from(d.matryoshka_dimensions.len())
        .ok()
        .filter(|&n| usize::from(n) <= MAX_MATRYOSHKA)
        .ok_or(ModelFileError::InvalidMatryoshka)?;
    out.extend_from_slice(&matryoshka.to_le_bytes());
    for m in &d.matryoshka_dimensions {
        out.extend_from_slice(&m.to_le_bytes());
    }
    out.push(d.tokenizer.code());
    out.extend_from_slice(&d.tokenizer_version.to_le_bytes());
    out.extend_from_slice(&d.max_tokens.to_le_bytes());
    out.push(d.pooling.code());
    out.push(u8::from(d.normalize));
    put_text(out, d.query_prefix)?;
    put_text(out, d.document_prefix)?;
    put_text(out, d.license)?;
    put_text(out, d.origin)
}

fn put_text(out: &mut Vec<u8>, s: &str) -> Result<(), ModelFileError> {
    if s.len() > MAX_TEXT_LEN {
        return Err(ModelFileError::TextTooLong);
    }
    let len = u32::try_from(s.len()).map_err(|_| ModelFileError::TextTooLong)?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::{TensorData, WriteError, write_model};
    use crate::executor;
    use crate::weights::descriptor::{
        Descriptor, Kind, Level, ParamValue, Parameter, Pooling, TokenizerKind,
    };
    use crate::weights::format::{DType, HEADER_LEN};
    use crate::weights::model_file::{ModelFile, ModelFileError};
    use crate::weights::tests::Raw;

    fn static_descriptor() -> Descriptor<'static> {
        Descriptor {
            name: "teseladb/static-test-1",
            version: 3,
            level: Level::Static,
            kind: Kind::Embedding,
            executor: executor::STATIC_NAME,
            architecture: vec![
                Parameter { key: executor::PARAM_SCALE, value: ParamValue::Float(0.5) },
                uint(executor::PARAM_TOKENIZER_UNKNOWN_ID, 1),
                uint(executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, 0),
                uint(executor::PARAM_TOKENIZER_DROP_UNKNOWN, 0),
                uint(executor::PARAM_TOKENIZER_LOWERCASE, 1),
                uint(executor::PARAM_TOKENIZER_STRIP_ACCENTS, 1),
                uint(executor::PARAM_TOKENIZER_CLEAN_TEXT, 1),
                uint(executor::PARAM_TOKENIZER_CHINESE_CHARS, 1),
                Parameter {
                    key: executor::PARAM_TOKENIZER_CONTINUATION_PREFIX,
                    value: ParamValue::Text("##"),
                },
                uint(executor::PARAM_TOKENIZER_MAX_WORD_CHARS, 100),
            ],
            dimensions: 4,
            matryoshka_dimensions: vec![2, 4],
            tokenizer: TokenizerKind::WordPiece,
            tokenizer_version: 1,
            max_tokens: 512,
            pooling: Pooling::Mean,
            normalize: true,
            query_prefix: "query: ",
            document_prefix: "",
            license: "Apache-2.0",
            origin: "test origin at revision 0",
        }
    }

    fn uint(key: &'static str, value: u64) -> Parameter<'static> {
        Parameter { key, value: ParamValue::UInt(value) }
    }

    fn unigram_descriptor() -> Descriptor<'static> {
        Descriptor {
            architecture: vec![
                Parameter { key: executor::PARAM_SCALE, value: ParamValue::Float(0.5) },
                uint(executor::PARAM_TOKENIZER_UNKNOWN_ID, 1),
                uint(executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, 7),
                uint(executor::PARAM_TOKENIZER_DROP_UNKNOWN, 1),
                Parameter {
                    key: executor::PARAM_TOKENIZER_SPACED_ASCII,
                    value: ParamValue::Text("!,.?"),
                },
                uint(executor::PARAM_TOKENIZER_COLLAPSE_WHITESPACE, 1),
            ],
            tokenizer: TokenizerKind::Unigram,
            ..static_descriptor()
        }
    }

    fn graph_descriptor() -> Descriptor<'static> {
        let uint = |key, v| Parameter { key, value: ParamValue::UInt(v) };
        let text = |key, v| Parameter { key, value: ParamValue::Text(v) };
        // The static model's WordPiece settings, then the special tokens, truncation and padding.
        let tokenizer = static_descriptor()
            .architecture
            .into_iter()
            .filter(|p| p.key != executor::PARAM_SCALE)
            .chain([
                uint(executor::PARAM_TOKENIZER_CLS_ID, 2),
                uint(executor::PARAM_TOKENIZER_SEP_ID, 3),
                uint(executor::PARAM_TOKENIZER_PAD_ID, 0),
                text(executor::PARAM_TOKENIZER_PAIR_TEMPLATE, "CLS A SEP B:1 SEP:1"),
                uint(executor::PARAM_TOKENIZER_MAX_TOKENS, 0),
                text(executor::PARAM_TOKENIZER_PADDING_SIDE, executor::PADDING_RIGHT),
            ]);
        let mut d = graph_base();
        d.architecture.extend(tokenizer);
        d
    }

    fn graph_base() -> Descriptor<'static> {
        Descriptor {
            name: "teseladb/encoder-test-1",
            level: Level::Encoder,
            executor: executor::GRAPH_NAME,
            architecture: vec![
                Parameter { key: executor::PARAM_INPUT_IDS, value: ParamValue::Text("input_ids") },
                Parameter {
                    key: executor::PARAM_ATTENTION_MASK,
                    value: ParamValue::Text("attention_mask"),
                },
                Parameter {
                    key: executor::PARAM_OUTPUT,
                    value: ParamValue::Text("last_hidden_state"),
                },
                Parameter { key: executor::PARAM_PADDING_TOKEN, value: ParamValue::UInt(0) },
                Parameter {
                    key: executor::PARAM_OPERATOR_SET,
                    value: ParamValue::UInt(u64::from(executor::GRAPH_OPERATOR_SET)),
                },
                Parameter { key: executor::PARAM_MEMORY_BYTES, value: ParamValue::UInt(4096) },
            ],
            dimensions: 2,
            matryoshka_dimensions: vec![],
            max_tokens: 256,
            ..static_descriptor()
        }
    }

    /// The tensors of a raw file of the tests of the reader, as the writer takes them.
    fn tensors_of(raw: &Raw) -> Vec<TensorData<'_>> {
        raw.tensors
            .iter()
            .map(|t| TensorData {
                name: &t.name,
                dtype: DType::from_code(t.dtype).unwrap(),
                shape: &t.dims,
                bytes: &t.data,
            })
            .collect()
    }

    #[test]
    fn writes_the_bytes_the_contract_gives() {
        // The builder of the reader's tests encodes the format on its own: the writer has to give the same bytes.
        for (raw, descriptor) in [
            (Raw::static_model(), static_descriptor()),
            (Raw::unigram_model(), unigram_descriptor()),
            (Raw::graph_model(), graph_descriptor()),
        ] {
            let file = write_model(&descriptor, &raw.graph, &tensors_of(&raw)).unwrap();
            assert_eq!(file, raw.build());
        }
    }

    #[test]
    fn a_static_model_with_its_tokenizer_goes_through_the_reader_unchanged() {
        for (raw, descriptor) in [
            (Raw::static_model(), static_descriptor()),
            (Raw::unigram_model(), unigram_descriptor()),
        ] {
            let tensors = tensors_of(&raw);
            let file = write_model(&descriptor, &[], &tensors).unwrap();
            let model = ModelFile::parse(&file).unwrap();
            assert_eq!(model.descriptor(), &descriptor);
            let again: Vec<TensorData<'_>> = model
                .tensors()
                .iter()
                .map(|t| TensorData {
                    name: t.name(),
                    dtype: t.dtype(),
                    shape: t.shape().dims(),
                    bytes: t.bytes(),
                })
                .collect();
            assert_eq!(again, tensors);
            assert_eq!(write_model(model.descriptor(), model.graph(), &again).unwrap(), file);
        }
    }

    #[test]
    fn the_same_input_gives_the_same_bytes_and_the_same_digest() {
        let raw = Raw::graph_model();
        let first = write_model(&graph_descriptor(), &raw.graph, &tensors_of(&raw)).unwrap();
        let second =
            write_model(&graph_descriptor().clone(), &raw.graph.clone(), &tensors_of(&raw.clone()))
                .unwrap();
        assert_eq!(first, second);
        assert_eq!(
            ModelFile::parse(&first).unwrap().digest(),
            ModelFile::parse(&second).unwrap().digest()
        );
        assert_eq!(
            &teseladb_hash::sha256(&first[..first.len() - 32]),
            ModelFile::parse(&first).unwrap().digest()
        );
    }

    #[test]
    fn what_the_writer_writes_the_reader_reads_back() {
        let raw = Raw::static_model();
        let tensors = tensors_of(&raw);
        let file = write_model(&static_descriptor(), &[], &tensors).unwrap();
        let model = ModelFile::parse(&file).unwrap();
        assert_eq!(model.descriptor(), &static_descriptor());
        assert_eq!(model.tensors().len(), tensors.len());
        for (read, written) in model.tensors().iter().zip(&tensors) {
            assert_eq!(read.name(), written.name);
            assert_eq!(read.dtype(), written.dtype);
            assert_eq!(read.shape().dims(), written.shape);
            assert_eq!(read.bytes(), written.bytes);
            assert_eq!(read.offset() % 64, 0);
        }
        let raw = Raw::graph_model();
        let file = write_model(&graph_descriptor(), &raw.graph, &tensors_of(&raw)).unwrap();
        let model = ModelFile::parse(&file).unwrap();
        assert_eq!(model.descriptor(), &graph_descriptor());
        assert_eq!(model.graph(), raw.graph.as_slice());
        assert_eq!(u64::from_le_bytes(file[32..40].try_into().unwrap()), file.len() as u64);
        assert!(file.len() > HEADER_LEN);
    }

    #[test]
    fn a_change_of_input_changes_the_digest() {
        let raw = Raw::static_model();
        let base = write_model(&static_descriptor(), &[], &tensors_of(&raw)).unwrap();
        let mut other = static_descriptor();
        other.version = 4;
        let changed = write_model(&other, &[], &tensors_of(&raw)).unwrap();
        assert_ne!(base[base.len() - 32..], changed[changed.len() - 32..]);
    }

    #[test]
    fn refuses_to_write_what_the_reader_would_reject() {
        let raw = Raw::static_model();
        let tensors = tensors_of(&raw);
        assert!(matches!(
            write_model(&static_descriptor(), &[], &tensors[..2]),
            Err(WriteError::Invalid(ModelFileError::MissingTensor(n))) if n == executor::TENSOR_VOCABULARY
        ));
        let mut wrong = tensors.clone();
        wrong[2].bytes = b"abc";
        assert!(matches!(
            write_model(&static_descriptor(), &[], &wrong),
            Err(WriteError::Invalid(ModelFileError::TensorLengthMismatch(_)))
        ));
        let mut wide = tensors.clone();
        wide[2].shape = &[1; 9];
        assert!(matches!(
            write_model(&static_descriptor(), &[], &wide),
            Err(WriteError::Invalid(ModelFileError::RankTooLarge(9)))
        ));
        // A name whose length does not fit its 16-bit field.
        let name = "n".repeat(usize::from(u16::MAX) + 1);
        let mut named = tensors.clone();
        named[2].name = &name;
        assert!(matches!(
            write_model(&static_descriptor(), &[], &named),
            Err(WriteError::Invalid(ModelFileError::InvalidTensorName))
        ));
        assert!(matches!(
            write_model(&static_descriptor(), b"graph", &tensors),
            Err(WriteError::Invalid(ModelFileError::GraphSectionUnexpected))
        ));
        let text = "x".repeat(crate::weights::descriptor::MAX_TEXT_LEN + 1);
        let long = Descriptor { origin: &text, ..static_descriptor() };
        assert!(matches!(
            write_model(&long, &[], &tensors),
            Err(WriteError::Invalid(ModelFileError::TextTooLong))
        ));
    }
}
