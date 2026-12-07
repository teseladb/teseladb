//! Cases of the model file of `contracts/model-catalog.md` and of safetensors (026 T054, FR-016).
//!
//! The files are built here byte by byte from the contract, without the writer, so that a defect shared by the writer
//! and the reader does not hide. Every rejection case starts from a valid file and breaks one thing, with the closing
//! SHA-256 recomputed unless the case is the SHA-256 itself.

use super::descriptor::{Kind, Level, ParamValue, Pooling, TokenizerKind};
use super::format::{DType, HEADER_LEN};
use super::model_file::{ModelFile, ModelFileError};
use super::safetensors::{SafeDType, SafeTensors, SafetensorsError};
use crate::executor::{self, Executor};
use crate::tokenizer::settings::TokenizerSettings;

// The builder of raw model files.

const MAGIC: &[u8; 8] = b"TSLMODEL";
const ALIGN: usize = 64;

fn put_text(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u32::try_from(s.len()).unwrap().to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

#[derive(Clone)]
enum P {
    U(u64),
    T(&'static str),
    F(f32),
}

const TAG_UINT: u8 = 0;
const TAG_TEXT: u8 = 1;
const TAG_FLOAT: u8 = 2;

#[derive(Clone)]
struct Desc {
    name: &'static str,
    version: u32,
    level: u8,
    kind: u8,
    executor: &'static str,
    params: Vec<(&'static str, P)>,
    dimensions: u32,
    matryoshka: Vec<u32>,
    tokenizer: u8,
    tokenizer_version: u32,
    max_tokens: u32,
    pooling: u8,
    normalize: u8,
    query_prefix: &'static str,
    document_prefix: &'static str,
    license: &'static str,
    origin: &'static str,
}

impl Desc {
    fn static_model() -> Desc {
        Desc {
            name: "teseladb/static-test-1",
            version: 3,
            level: Level::Static.code(),
            kind: Kind::Embedding.code(),
            executor: executor::STATIC_NAME,
            params: vec![
                (executor::PARAM_SCALE, P::F(0.5)),
                (executor::PARAM_TOKENIZER_UNKNOWN_ID, P::U(1)),
                (executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, P::U(0)),
                (executor::PARAM_TOKENIZER_DROP_UNKNOWN, P::U(0)),
                (executor::PARAM_TOKENIZER_LOWERCASE, P::U(1)),
                (executor::PARAM_TOKENIZER_STRIP_ACCENTS, P::U(1)),
                (executor::PARAM_TOKENIZER_CLEAN_TEXT, P::U(1)),
                (executor::PARAM_TOKENIZER_CHINESE_CHARS, P::U(1)),
                (executor::PARAM_TOKENIZER_CONTINUATION_PREFIX, P::T("##")),
                (executor::PARAM_TOKENIZER_MAX_WORD_CHARS, P::U(100)),
            ],
            dimensions: 4,
            matryoshka: vec![2, 4],
            tokenizer: TokenizerKind::WordPiece.code(),
            tokenizer_version: 1,
            max_tokens: 512,
            pooling: Pooling::Mean.code(),
            normalize: 1,
            query_prefix: "query: ",
            document_prefix: "",
            license: "Apache-2.0",
            origin: "test origin at revision 0",
        }
    }

    fn unigram_model() -> Desc {
        Desc {
            params: vec![
                (executor::PARAM_SCALE, P::F(0.5)),
                (executor::PARAM_TOKENIZER_UNKNOWN_ID, P::U(1)),
                (executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, P::U(7)),
                (executor::PARAM_TOKENIZER_DROP_UNKNOWN, P::U(1)),
                (executor::PARAM_TOKENIZER_SPACED_ASCII, P::T("!,.?")),
                (executor::PARAM_TOKENIZER_COLLAPSE_WHITESPACE, P::U(1)),
            ],
            tokenizer: TokenizerKind::Unigram.code(),
            ..Desc::static_model()
        }
    }

    fn graph_model() -> Desc {
        Desc {
            name: "teseladb/encoder-test-1",
            level: Level::Encoder.code(),
            executor: executor::GRAPH_NAME,
            params: vec![
                (executor::PARAM_INPUT_IDS, P::T("input_ids")),
                (executor::PARAM_ATTENTION_MASK, P::T("attention_mask")),
                (executor::PARAM_OUTPUT, P::T("last_hidden_state")),
                (executor::PARAM_PADDING_TOKEN, P::U(0)),
                (executor::PARAM_OPERATOR_SET, P::U(u64::from(executor::GRAPH_OPERATOR_SET))),
                (executor::PARAM_MEMORY_BYTES, P::U(4096)),
                (executor::PARAM_TOKENIZER_UNKNOWN_ID, P::U(1)),
                (executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, P::U(0)),
                (executor::PARAM_TOKENIZER_DROP_UNKNOWN, P::U(0)),
                (executor::PARAM_TOKENIZER_LOWERCASE, P::U(1)),
                (executor::PARAM_TOKENIZER_STRIP_ACCENTS, P::U(1)),
                (executor::PARAM_TOKENIZER_CLEAN_TEXT, P::U(1)),
                (executor::PARAM_TOKENIZER_CHINESE_CHARS, P::U(1)),
                (executor::PARAM_TOKENIZER_CONTINUATION_PREFIX, P::T("##")),
                (executor::PARAM_TOKENIZER_MAX_WORD_CHARS, P::U(100)),
                (executor::PARAM_TOKENIZER_CLS_ID, P::U(2)),
                (executor::PARAM_TOKENIZER_SEP_ID, P::U(3)),
                (executor::PARAM_TOKENIZER_PAD_ID, P::U(0)),
                (executor::PARAM_TOKENIZER_PAIR_TEMPLATE, P::T("CLS A SEP B:1 SEP:1")),
                (executor::PARAM_TOKENIZER_MAX_TOKENS, P::U(0)),
                (executor::PARAM_TOKENIZER_PADDING_SIDE, P::T(executor::PADDING_RIGHT)),
            ],
            dimensions: 2,
            matryoshka: vec![],
            max_tokens: 256,
            ..Desc::static_model()
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_text(&mut out, self.name);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.push(self.level);
        out.push(self.kind);
        put_text(&mut out, self.executor);
        out.extend_from_slice(&u16::try_from(self.params.len()).unwrap().to_le_bytes());
        for (key, value) in &self.params {
            put_text(&mut out, key);
            match value {
                P::U(v) => {
                    out.push(TAG_UINT);
                    out.extend_from_slice(&v.to_le_bytes());
                }
                P::T(s) => {
                    out.push(TAG_TEXT);
                    put_text(&mut out, s);
                }
                P::F(f) => {
                    out.push(TAG_FLOAT);
                    out.extend_from_slice(&f.to_bits().to_le_bytes());
                }
            }
        }
        out.extend_from_slice(&self.dimensions.to_le_bytes());
        out.extend_from_slice(&u16::try_from(self.matryoshka.len()).unwrap().to_le_bytes());
        for d in &self.matryoshka {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.push(self.tokenizer);
        out.extend_from_slice(&self.tokenizer_version.to_le_bytes());
        out.extend_from_slice(&self.max_tokens.to_le_bytes());
        out.push(self.pooling);
        out.push(self.normalize);
        put_text(&mut out, self.query_prefix);
        put_text(&mut out, self.document_prefix);
        put_text(&mut out, self.license);
        put_text(&mut out, self.origin);
        out
    }
}

#[derive(Clone)]
pub(super) struct RawTensor {
    pub(super) name: String,
    pub(super) dtype: u8,
    pub(super) dims: Vec<u64>,
    pub(super) data: Vec<u8>,
    /// Offset written in the table instead of the one where the data lands.
    offset: Option<u64>,
    /// Byte length written in the table instead of the data's.
    len: Option<u64>,
}

fn tensor(name: &str, dtype: DType, dims: &[u64], data: Vec<u8>) -> RawTensor {
    RawTensor {
        name: name.to_owned(),
        dtype: dtype.code(),
        dims: dims.to_vec(),
        data,
        offset: None,
        len: None,
    }
}

#[derive(Clone)]
pub(crate) struct Raw {
    magic: [u8; 8],
    version: u32,
    desc: Desc,
    /// Bytes appended to the encoded descriptor.
    desc_tail: Vec<u8>,
    pub(super) graph: Vec<u8>,
    pub(super) tensors: Vec<RawTensor>,
    tensor_count: Option<u32>,
    /// Bytes written after the last tensor, before the SHA-256.
    tail: Vec<u8>,
}

fn align(n: usize) -> usize {
    n.div_ceil(ALIGN) * ALIGN
}

impl Raw {
    pub(crate) fn static_model() -> Raw {
        Raw {
            magic: *MAGIC,
            version: 1,
            desc: Desc::static_model(),
            desc_tail: vec![],
            graph: vec![],
            tensors: vec![
                tensor(
                    executor::TENSOR_EMBEDDINGS,
                    DType::I8,
                    &[3, 4],
                    vec![1, 2, 3, 4, 0xFF, 0xFE, 0xFD, 0xFC, 0, 1, 0, 1],
                ),
                tensor(executor::TENSOR_TOKEN_WEIGHTS, DType::U8, &[3], vec![1, 1, 2]),
                tensor(executor::TENSOR_VOCABULARY, DType::U8, &[5], b"abcde".to_vec()),
                tensor(executor::TENSOR_ADDED_TOKENS, DType::U8, &[4], vec![0; 4]),
            ],
            tensor_count: None,
            tail: vec![],
        }
    }

    pub(crate) fn unigram_model() -> Raw {
        let scores: Vec<u8> = [-1.5f64, -2.0, -3.25].iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut raw = Raw::static_model();
        raw.desc = Desc::unigram_model();
        raw.tensors.push(tensor(executor::TENSOR_UNIGRAM_SCORES, DType::F64, &[3], scores));
        raw.tensors.push(tensor(
            executor::TENSOR_CHARSMAP,
            DType::U8,
            &[6],
            b"\x04\0\0\0ab".to_vec(),
        ));
        raw
    }

    pub(crate) fn graph_model() -> Raw {
        let weight: Vec<u8> =
            [1.0f32, -2.0, 0.5, 4.0].iter().flat_map(|f| f.to_le_bytes()).collect();
        Raw {
            desc: Desc::graph_model(),
            graph: b"an opaque graph section".to_vec(),
            tensors: vec![
                tensor(executor::TENSOR_VOCABULARY, DType::U8, &[4], b"wxyz".to_vec()),
                tensor("graph/0", DType::F32, &[2, 2], weight),
                tensor(executor::TENSOR_ADDED_TOKENS, DType::U8, &[4], vec![0; 4]),
            ],
            ..Raw::static_model()
        }
    }

    fn body(&self) -> Vec<u8> {
        let mut desc = self.desc.encode();
        desc.extend_from_slice(&self.desc_tail);
        let table_len: usize =
            self.tensors.iter().map(|t| 2 + t.name.len() + 1 + 1 + 8 * t.dims.len() + 8 + 8).sum();
        let table_start = HEADER_LEN + desc.len() + self.graph.len();
        let mut cursor = align(table_start + table_len);
        let mut placed = Vec::new();
        let mut table = Vec::new();
        for t in &self.tensors {
            placed.push(cursor);
            table.extend_from_slice(&u16::try_from(t.name.len()).unwrap().to_le_bytes());
            table.extend_from_slice(t.name.as_bytes());
            table.push(t.dtype);
            table.push(u8::try_from(t.dims.len()).unwrap());
            for d in &t.dims {
                table.extend_from_slice(&d.to_le_bytes());
            }
            table.extend_from_slice(&t.offset.unwrap_or(cursor as u64).to_le_bytes());
            table.extend_from_slice(&t.len.unwrap_or(t.data.len() as u64).to_le_bytes());
            cursor = align(cursor + t.data.len());
        }
        let mut out = vec![0u8; HEADER_LEN];
        out.extend_from_slice(&desc);
        out.extend_from_slice(&self.graph);
        out.extend_from_slice(&table);
        for (t, at) in self.tensors.iter().zip(&placed) {
            out.resize(*at, 0);
            out.extend_from_slice(&t.data);
        }
        out.extend_from_slice(&self.tail);
        let total = out.len() + 32;
        out[0..8].copy_from_slice(&self.magic);
        out[8..12].copy_from_slice(&self.version.to_le_bytes());
        let count = self.tensor_count.unwrap_or(u32::try_from(self.tensors.len()).unwrap());
        out[12..16].copy_from_slice(&count.to_le_bytes());
        out[16..24].copy_from_slice(&(desc.len() as u64).to_le_bytes());
        out[24..32].copy_from_slice(&(self.graph.len() as u64).to_le_bytes());
        out[32..40].copy_from_slice(&(total as u64).to_le_bytes());
        out
    }

    pub(crate) fn build(&self) -> Vec<u8> {
        seal(self.body())
    }
}

/// Appends the closing SHA-256 of the bytes.
fn seal(mut body: Vec<u8>) -> Vec<u8> {
    let digest = teseladb_hash::sha256(&body);
    body.extend_from_slice(&digest);
    body
}

/// Rewrites the declared total length and the closing SHA-256 of a mutated file.
fn reseal(file: &mut [u8]) {
    if file.len() < HEADER_LEN + 32 {
        return;
    }
    let total = file.len() as u64;
    file[32..40].copy_from_slice(&total.to_le_bytes());
    let body = file.len() - 32;
    let digest = teseladb_hash::sha256(&file[..body]);
    file[body..].copy_from_slice(&digest);
}

fn reject(file: &[u8]) -> ModelFileError {
    match ModelFile::parse(file) {
        Ok(_) => panic!("the file was accepted"),
        Err(e) => e,
    }
}

fn reject_raw(raw: &Raw) -> ModelFileError {
    reject(&raw.build())
}

fn param(raw: &Raw, key: &str) -> usize {
    raw.desc.params.iter().position(|(k, _)| *k == key).unwrap()
}

// Valid files.

#[test]
fn reads_a_static_model_file_without_copying_its_tensors() {
    let file = Raw::static_model().build();
    let model = ModelFile::parse(&file).unwrap();
    let d = model.descriptor();
    assert_eq!(d.name, "teseladb/static-test-1");
    assert_eq!(d.version, 3);
    assert_eq!(d.level, Level::Static);
    assert_eq!(d.kind, Kind::Embedding);
    assert_eq!(d.executor, executor::STATIC_NAME);
    assert_eq!(model.executor(), Executor::Static);
    assert_eq!(d.dimensions, 4);
    assert_eq!(d.matryoshka_dimensions, vec![2, 4]);
    assert_eq!(d.tokenizer, TokenizerKind::WordPiece);
    assert_eq!(d.tokenizer_version, 1);
    assert_eq!(d.max_tokens, 512);
    assert_eq!(d.pooling, Pooling::Mean);
    assert!(d.normalize);
    assert_eq!(d.query_prefix, "query: ");
    assert_eq!(d.document_prefix, "");
    assert_eq!(d.license, "Apache-2.0");
    assert_eq!(d.origin, "test origin at revision 0");
    assert_eq!(d.parameter(executor::PARAM_SCALE).and_then(|v| v.as_f32()), Some(0.5));
    assert!(model.graph().is_empty());
    assert_eq!(model.tensors().len(), 4);
    let range = file.as_ptr_range();
    for t in model.tensors() {
        assert!(range.contains(&t.bytes().as_ptr()), "{} is not a view of the file", t.name());
        assert_eq!(t.offset() % 64, 0);
    }
    let emb = model.tensor(executor::TENSOR_EMBEDDINGS).unwrap();
    assert_eq!(emb.dtype(), DType::I8);
    assert_eq!(emb.shape().dims(), &[3, 4]);
    assert_eq!(emb.bytes(), &[1, 2, 3, 4, 0xFF, 0xFE, 0xFD, 0xFC, 0, 1, 0, 1]);
    assert_eq!(model.tensor(executor::TENSOR_VOCABULARY).unwrap().bytes(), b"abcde");
    assert!(model.tensor("missing").is_none());
    assert_eq!(model.digest(), &file[file.len() - 32..]);
}

#[test]
fn reads_a_graph_model_file_and_lends_its_graph_section() {
    let file = Raw::graph_model().build();
    let model = ModelFile::parse(&file).unwrap();
    assert_eq!(model.executor(), Executor::Graph);
    assert_eq!(model.graph(), b"an opaque graph section");
    assert!(file.as_ptr_range().contains(&model.graph().as_ptr()));
    let w = model.tensor("graph/0").unwrap();
    assert_eq!(w.dtype(), DType::F32);
    assert_eq!(w.bytes().len(), 16);
    let d = model.descriptor();
    assert_eq!(
        d.parameter(executor::PARAM_OUTPUT).and_then(|v| v.as_text()),
        Some("last_hidden_state")
    );
    assert_eq!(d.parameter(executor::PARAM_MEMORY_BYTES).and_then(|v| v.as_uint()), Some(4096));
}

#[test]
fn a_graph_model_may_declare_token_type_ids_and_a_cross_encoder_its_activation() {
    let mut raw = Raw::graph_model();
    raw.desc.kind = Kind::CrossEncoder.code();
    raw.desc.params.push((executor::PARAM_TOKEN_TYPE_IDS, P::T("token_type_ids")));
    raw.desc.params.push((executor::PARAM_SCORE_ACTIVATION, P::T(executor::ACTIVATION_SIGMOID)));
    ModelFile::parse(&raw.build()).unwrap();
}

// Header.

#[test]
fn rejects_another_magic() {
    let mut raw = Raw::static_model();
    raw.magic = *b"TSLMODEX";
    assert!(matches!(reject_raw(&raw), ModelFileError::BadMagic));
}

#[test]
fn rejects_another_format_version() {
    let mut raw = Raw::static_model();
    raw.version = 2;
    assert!(matches!(reject_raw(&raw), ModelFileError::UnsupportedVersion(2)));
}

#[test]
fn rejects_a_file_cut_at_every_byte_of_the_header() {
    let file = Raw::static_model().build();
    for cut in 0..HEADER_LEN {
        assert!(
            matches!(reject(&file[..cut]), ModelFileError::Truncated { len } if len == cut),
            "cut at {cut}"
        );
    }
}

#[test]
fn rejects_a_file_cut_after_the_header() {
    let file = Raw::static_model().build();
    for cut in HEADER_LEN..file.len() {
        assert!(
            matches!(reject(&file[..cut]), ModelFileError::LengthMismatch { .. }),
            "cut at {cut}"
        );
    }
}

#[test]
fn rejects_a_total_length_that_is_not_the_files() {
    let mut file = Raw::static_model().build();
    file.push(0);
    assert!(
        matches!(reject(&file), ModelFileError::LengthMismatch { declared, actual } if declared + 1 == actual)
    );
}

#[test]
fn rejects_a_declared_length_too_short_for_the_header_and_the_digest() {
    let mut file = Raw::static_model().build();
    file.truncate(HEADER_LEN + 10);
    let total = file.len() as u64;
    file[32..40].copy_from_slice(&total.to_le_bytes());
    assert!(matches!(reject(&file), ModelFileError::Truncated { .. }));
}

#[test]
fn rejects_a_closing_digest_that_does_not_match() {
    let mut file = Raw::static_model().build();
    let at = file.len() - 40;
    file[at] ^= 1;
    assert!(matches!(reject(&file), ModelFileError::DigestMismatch));
    let mut file = Raw::static_model().build();
    let last = file.len() - 1;
    file[last] ^= 0x80;
    assert!(matches!(reject(&file), ModelFileError::DigestMismatch));
}

#[test]
fn rejects_sections_that_run_past_the_file() {
    let mut file = Raw::static_model().build();
    file[24..32].copy_from_slice(&10_000u64.to_le_bytes());
    reseal(&mut file);
    assert!(matches!(reject(&file), ModelFileError::SectionOutOfBounds));
}

#[test]
fn rejects_a_descriptor_or_a_graph_section_over_their_limits() {
    let mut file = Raw::static_model().build();
    file[16..24].copy_from_slice(&(u64::MAX - 1).to_le_bytes());
    reseal(&mut file);
    assert!(matches!(reject(&file), ModelFileError::DescriptorTooLong { .. }));
    let mut file = Raw::graph_model().build();
    file[24..32].copy_from_slice(&((64u64 << 20) + 1).to_le_bytes());
    reseal(&mut file);
    assert!(matches!(reject(&file), ModelFileError::GraphSectionTooLarge { .. }));
}

#[test]
fn rejects_more_tensors_than_the_limit_or_than_the_table_holds() {
    let mut raw = Raw::static_model();
    raw.tensor_count = Some(100_001);
    assert!(matches!(reject_raw(&raw), ModelFileError::TooManyTensors { count: 100_001 }));
    let mut raw = Raw::static_model();
    raw.tensor_count = Some(100_000);
    assert!(matches!(reject_raw(&raw), ModelFileError::TensorTableTruncated));
}

// Descriptor.

#[test]
fn rejects_a_descriptor_with_bytes_left_over() {
    let mut raw = Raw::static_model();
    raw.desc_tail = vec![0];
    assert!(matches!(reject_raw(&raw), ModelFileError::DescriptorTrailing));
}

#[test]
fn rejects_a_descriptor_cut_short() {
    // The descriptor loses its last byte and declares one byte less: its last text runs out.
    let raw = Raw::static_model();
    let desc_len = raw.desc.encode().len();
    let mut body = raw.body();
    body.remove(HEADER_LEN + desc_len - 1);
    body[16..24].copy_from_slice(&(desc_len as u64 - 1).to_le_bytes());
    let mut file = seal(body);
    reseal(&mut file);
    assert!(matches!(reject(&file), ModelFileError::DescriptorTruncated));
}

#[test]
fn rejects_unknown_codes_in_the_descriptor() {
    let mut raw = Raw::static_model();
    raw.desc.level = 3;
    assert!(matches!(reject_raw(&raw), ModelFileError::InvalidLevel(3)));
    let mut raw = Raw::static_model();
    raw.desc.kind = 9;
    assert!(matches!(reject_raw(&raw), ModelFileError::InvalidKind(9)));
    let mut raw = Raw::static_model();
    raw.desc.pooling = 9;
    assert!(matches!(reject_raw(&raw), ModelFileError::InvalidPooling(9)));
    let mut raw = Raw::static_model();
    raw.desc.tokenizer = 9;
    assert!(matches!(reject_raw(&raw), ModelFileError::InvalidTokenizer(9)));
    let mut raw = Raw::static_model();
    raw.desc.normalize = 2;
    assert!(matches!(reject_raw(&raw), ModelFileError::InvalidFlag(2)));
}

#[test]
fn rejects_text_that_is_not_utf8() {
    // The first byte of the name.
    let mut body = Raw::static_model().body();
    body[HEADER_LEN + 4] = 0xFF;
    assert!(matches!(reject(&seal(body)), ModelFileError::InvalidUtf8));
}

#[test]
fn rejects_dimensions_out_of_range_and_a_wrong_matryoshka_list() {
    let mut raw = Raw::static_model();
    raw.desc.dimensions = 0;
    assert!(matches!(reject_raw(&raw), ModelFileError::DimensionsOutOfRange(0)));
    let mut raw = Raw::static_model();
    raw.desc.dimensions = 4097;
    assert!(matches!(reject_raw(&raw), ModelFileError::DimensionsOutOfRange(4097)));
    for list in [vec![4, 2], vec![2, 2], vec![0], vec![8]] {
        let mut raw = Raw::static_model();
        raw.desc.matryoshka = list;
        assert!(matches!(reject_raw(&raw), ModelFileError::InvalidMatryoshka));
    }
}

/// A sparse model of `dimensions` terms with its query weight table and its activation.
fn sparse_model(dimensions: u32) -> Raw {
    let mut raw = Raw::graph_model();
    raw.desc.kind = Kind::Sparse.code();
    raw.desc.dimensions = dimensions;
    raw.desc.params.push((executor::PARAM_SPARSE_ACTIVATION, P::T(executor::SPARSE_LOG1P_RELU)));
    let table = vec![0; dimensions as usize * 4];
    raw.tensors.push(tensor(
        executor::TENSOR_QUERY_WEIGHTS,
        DType::F32,
        &[u64::from(dimensions)],
        table,
    ));
    raw
}

#[test]
fn a_sparse_model_needs_its_query_weight_table_and_its_activation_and_no_other_does() {
    assert!(ModelFile::parse(&sparse_model(8).build()).is_ok());
    let mut raw = sparse_model(8);
    raw.tensors.retain(|t| t.name != executor::TENSOR_QUERY_WEIGHTS);
    assert_eq!(reject_raw(&raw), ModelFileError::MissingTensor(executor::TENSOR_QUERY_WEIGHTS));
    let mut raw = sparse_model(8);
    raw.tensors.last_mut().unwrap().dims = vec![7];
    raw.tensors.last_mut().unwrap().data = vec![0; 28];
    assert_eq!(
        reject_raw(&raw),
        ModelFileError::TensorShapeMismatch(executor::TENSOR_QUERY_WEIGHTS)
    );
    let mut raw = sparse_model(8);
    raw.desc.params.retain(|(k, _)| *k != executor::PARAM_SPARSE_ACTIVATION);
    assert_eq!(
        reject_raw(&raw),
        ModelFileError::MissingParameter(executor::PARAM_SPARSE_ACTIVATION)
    );
    let mut raw = sparse_model(8);
    raw.desc.params.last_mut().unwrap().1 = P::T("gelu");
    assert_eq!(
        reject_raw(&raw),
        ModelFileError::InvalidParameter(executor::PARAM_SPARSE_ACTIVATION)
    );
    // An embedding model with the table or the activation of a sparse one.
    let mut raw = sparse_model(4);
    raw.desc.kind = Kind::Embedding.code();
    raw.desc.params.pop();
    assert_eq!(
        reject_raw(&raw),
        ModelFileError::UnexpectedTensor(executor::TENSOR_QUERY_WEIGHTS.to_owned())
    );
    let mut raw = sparse_model(4);
    raw.desc.kind = Kind::Embedding.code();
    raw.tensors.pop();
    assert_eq!(
        reject_raw(&raw),
        ModelFileError::UnexpectedParameter(executor::PARAM_SPARSE_ACTIVATION.to_owned())
    );
}

#[test]
fn a_sparse_model_has_the_vocabulary_limit_and_a_dense_one_the_dimension_limit() {
    // A sparse model gives one weight per term: its dimensions are its vocabulary.
    for dimensions in [30_522, 300_000] {
        let file = sparse_model(dimensions).build();
        assert_eq!(ModelFile::parse(&file).unwrap().descriptor().dimensions, dimensions);
    }
    let raw = sparse_model(300_001);
    assert!(matches!(reject_raw(&raw), ModelFileError::DimensionsOutOfRange(300_001)));
    for kind in [Kind::Embedding, Kind::CrossEncoder] {
        let mut raw = Raw::graph_model();
        raw.desc.kind = kind.code();
        raw.desc.dimensions = 4097;
        assert!(matches!(reject_raw(&raw), ModelFileError::DimensionsOutOfRange(4097)));
    }
}

#[test]
fn rejects_a_max_length_out_of_the_executors_range() {
    let mut raw = Raw::static_model();
    raw.desc.max_tokens = 0;
    assert!(matches!(reject_raw(&raw), ModelFileError::MaxTokensOutOfRange(0)));
    let mut raw = Raw::static_model();
    raw.desc.max_tokens = 16_385;
    assert!(matches!(reject_raw(&raw), ModelFileError::MaxTokensOutOfRange(16_385)));
    let mut raw = Raw::graph_model();
    raw.desc.max_tokens = 8_193;
    assert!(matches!(reject_raw(&raw), ModelFileError::MaxTokensOutOfRange(8_193)));
}

#[test]
fn rejects_a_repeated_parameter_or_an_unknown_tag() {
    let mut raw = Raw::static_model();
    raw.desc.params.push((executor::PARAM_SCALE, P::F(1.0)));
    assert!(
        matches!(reject_raw(&raw), ModelFileError::DuplicateParameter(k) if k == executor::PARAM_SCALE)
    );
    let raw = Raw::static_model();
    let mut file = raw.build();
    // The tag of the only parameter sits after name, version, level, kind, executor, count and key.
    let at = HEADER_LEN
        + 4
        + raw.desc.name.len()
        + 4
        + 1
        + 1
        + 4
        + raw.desc.executor.len()
        + 2
        + 4
        + executor::PARAM_SCALE.len();
    assert_eq!(file[at], TAG_FLOAT);
    file[at] = 7;
    reseal(&mut file);
    assert!(matches!(reject(&file), ModelFileError::InvalidParameterTag(7)));
}

// Executors.

#[test]
fn rejects_an_executor_the_node_does_not_have() {
    let mut raw = Raw::static_model();
    raw.desc.executor = "tree";
    assert!(matches!(reject_raw(&raw), ModelFileError::UnknownExecutor(name) if name == "tree"));
}

#[test]
fn rejects_an_executor_on_a_level_it_does_not_run() {
    let mut raw = Raw::static_model();
    raw.desc.level = Level::Encoder.code();
    assert!(matches!(reject_raw(&raw), ModelFileError::ExecutorLevelMismatch { .. }));
    let mut raw = Raw::graph_model();
    raw.desc.level = Level::Static.code();
    assert!(matches!(reject_raw(&raw), ModelFileError::ExecutorLevelMismatch { .. }));
}

#[test]
fn rejects_a_static_model_that_is_not_an_embedding() {
    let mut raw = Raw::static_model();
    raw.desc.kind = Kind::Sparse.code();
    assert!(matches!(reject_raw(&raw), ModelFileError::KindNotRun { .. }));
}

#[test]
fn rejects_a_graph_section_in_a_static_model_and_its_absence_in_a_graph_model() {
    let mut raw = Raw::static_model();
    raw.graph = b"x".to_vec();
    assert!(matches!(reject_raw(&raw), ModelFileError::GraphSectionUnexpected));
    let mut raw = Raw::graph_model();
    raw.graph = vec![];
    assert!(matches!(reject_raw(&raw), ModelFileError::GraphSectionMissing));
}

#[test]
fn rejects_missing_unexpected_and_invalid_parameters() {
    let mut raw = Raw::static_model();
    raw.desc.params.clear();
    assert!(
        matches!(reject_raw(&raw), ModelFileError::MissingParameter(k) if k == executor::PARAM_SCALE)
    );
    let mut raw = Raw::static_model();
    raw.desc.params.push(("other", P::U(1)));
    assert!(matches!(reject_raw(&raw), ModelFileError::UnexpectedParameter(k) if k == "other"));
    for bad in [P::F(0.0), P::F(-1.0), P::F(f32::NAN), P::F(f32::INFINITY), P::U(1)] {
        let mut raw = Raw::static_model();
        raw.desc.params[0].1 = bad;
        assert!(
            matches!(reject_raw(&raw), ModelFileError::InvalidParameter(k) if k == executor::PARAM_SCALE)
        );
    }
    for key in [
        executor::PARAM_INPUT_IDS,
        executor::PARAM_ATTENTION_MASK,
        executor::PARAM_OUTPUT,
        executor::PARAM_PADDING_TOKEN,
        executor::PARAM_OPERATOR_SET,
        executor::PARAM_MEMORY_BYTES,
    ] {
        let mut raw = Raw::graph_model();
        let at = param(&raw, key);
        raw.desc.params.remove(at);
        assert!(
            matches!(reject_raw(&raw), ModelFileError::MissingParameter(k) if k == key),
            "{key}"
        );
    }
    for (key, bad) in [
        (executor::PARAM_INPUT_IDS, P::T("")),
        (executor::PARAM_OUTPUT, P::U(3)),
        (executor::PARAM_PADDING_TOKEN, P::T("0")),
        (executor::PARAM_MEMORY_BYTES, P::U(0)),
        (executor::PARAM_OPERATOR_SET, P::U(0)),
    ] {
        let mut raw = Raw::graph_model();
        let at = param(&raw, key);
        raw.desc.params[at].1 = bad;
        assert!(
            matches!(reject_raw(&raw), ModelFileError::InvalidParameter(k) if k == key),
            "{key}"
        );
    }
}

#[test]
fn a_score_activation_goes_with_a_cross_encoder_only() {
    let mut raw = Raw::graph_model();
    raw.desc.kind = Kind::CrossEncoder.code();
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::MissingParameter(k) if k == executor::PARAM_SCORE_ACTIVATION
    ));
    let mut raw = Raw::graph_model();
    raw.desc.params.push((executor::PARAM_SCORE_ACTIVATION, P::T(executor::ACTIVATION_IDENTITY)));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::UnexpectedParameter(k) if k == executor::PARAM_SCORE_ACTIVATION
    ));
    let mut raw = Raw::graph_model();
    raw.desc.kind = Kind::CrossEncoder.code();
    raw.desc.params.push((executor::PARAM_SCORE_ACTIVATION, P::T("softmax")));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::InvalidParameter(k) if k == executor::PARAM_SCORE_ACTIVATION
    ));
}

#[test]
fn rejects_an_operator_set_later_than_the_nodes() {
    let mut raw = Raw::graph_model();
    let at = param(&raw, executor::PARAM_OPERATOR_SET);
    raw.desc.params[at].1 = P::U(u64::from(executor::GRAPH_OPERATOR_SET) + 1);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::OperatorSetTooNew { file, node, .. }
            if file == u64::from(executor::GRAPH_OPERATOR_SET) + 1 && node == executor::GRAPH_OPERATOR_SET
    ));
}

// Tensors.

#[test]
fn rejects_a_descriptor_that_does_not_match_its_tensors() {
    let mut raw = Raw::static_model();
    raw.desc.dimensions = 8;
    raw.desc.matryoshka = vec![];
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorShapeMismatch(n) if n == executor::TENSOR_EMBEDDINGS)
    );
    let mut raw = Raw::static_model();
    raw.tensors[1] = tensor(executor::TENSOR_TOKEN_WEIGHTS, DType::U8, &[2], vec![1, 1]);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::TensorShapeMismatch(n) if n == executor::TENSOR_TOKEN_WEIGHTS
    ));
    let mut raw = Raw::static_model();
    raw.tensors[0] = tensor(executor::TENSOR_EMBEDDINGS, DType::I8, &[12], vec![0; 12]);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorShapeMismatch(n) if n == executor::TENSOR_EMBEDDINGS)
    );
    let mut raw = Raw::static_model();
    raw.tensors[2] = tensor(executor::TENSOR_VOCABULARY, DType::U8, &[0], vec![]);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorShapeMismatch(n) if n == executor::TENSOR_VOCABULARY)
    );
}

#[test]
fn rejects_a_static_vocabulary_over_its_limit() {
    let mut raw = Raw::static_model();
    raw.desc.dimensions = 1;
    raw.desc.matryoshka = vec![];
    // The table declares the rows and their length; the file does not hold them, because the declared shape is
    // refused before the reader hashes or places a byte of the weights.
    let rows = 1_000_001u64;
    raw.tensors[0] = tensor(executor::TENSOR_EMBEDDINGS, DType::I8, &[rows, 1], vec![]);
    raw.tensors[0].len = Some(rows);
    raw.tensors[1] = tensor(executor::TENSOR_TOKEN_WEIGHTS, DType::U8, &[rows], vec![]);
    raw.tensors[1].len = Some(rows);
    assert!(matches!(reject_raw(&raw), ModelFileError::VocabularyTooLarge { rows: 1_000_001, .. }));
    // At the limit the shape passes, and the missing bytes are what the file is refused for.
    raw.tensors[0].dims = vec![1_000_000, 1];
    raw.tensors[0].len = Some(1_000_000);
    raw.tensors[1].dims = vec![1_000_000];
    raw.tensors[1].len = Some(1_000_000);
    assert!(matches!(reject_raw(&raw), ModelFileError::TensorOutOfBounds(_)));
}

#[test]
fn rejects_a_type_the_executor_does_not_take() {
    let mut raw = Raw::static_model();
    raw.tensors[0] = tensor(executor::TENSOR_EMBEDDINGS, DType::U8, &[3, 4], vec![0; 12]);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorTypeMismatch(n) if n == executor::TENSOR_EMBEDDINGS)
    );
    let mut raw = Raw::graph_model();
    raw.tensors[0] = tensor(executor::TENSOR_VOCABULARY, DType::I8, &[4], b"wxyz".to_vec());
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorTypeMismatch(n) if n == executor::TENSOR_VOCABULARY)
    );
}

#[test]
fn rejects_a_type_code_outside_the_format() {
    let mut raw = Raw::static_model();
    raw.tensors[2].dtype = 11;
    assert!(matches!(reject_raw(&raw), ModelFileError::UnsupportedType(11)));
}

#[test]
fn rejects_a_shape_of_more_than_eight_dimensions() {
    let mut raw = Raw::graph_model();
    raw.tensors[1] = tensor("graph/0", DType::F32, &[1; 9], vec![0; 4]);
    assert!(matches!(reject_raw(&raw), ModelFileError::RankTooLarge(9)));
}

#[test]
fn rejects_a_length_that_is_not_the_shape_times_the_type() {
    let mut raw = Raw::graph_model();
    raw.tensors[1].len = Some(15);
    assert!(matches!(reject_raw(&raw), ModelFileError::TensorLengthMismatch(n) if n == "graph/0"));
    let mut raw = Raw::graph_model();
    raw.tensors[1].dims = vec![u64::MAX, 2];
    assert!(matches!(reject_raw(&raw), ModelFileError::TensorLengthMismatch(n) if n == "graph/0"));
}

#[test]
fn rejects_a_tensor_that_leaves_the_file() {
    let mut raw = Raw::static_model();
    raw.tensors[2].offset = Some(64 * 1_000);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorOutOfBounds(n) if n == executor::TENSOR_VOCABULARY)
    );
    let mut raw = Raw::static_model();
    raw.tensors[2].offset = Some(u64::MAX - 63);
    assert!(matches!(reject_raw(&raw), ModelFileError::TensorOutOfBounds(_)));
    // Over the header and the table.
    let mut raw = Raw::static_model();
    raw.tensors[0].offset = Some(0);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorOutOfBounds(n) if n == executor::TENSOR_EMBEDDINGS)
    );
}

#[test]
fn rejects_a_tensor_over_the_closing_digest() {
    let mut raw = Raw::static_model();
    // The last tensor ends at the start of the digest; one byte more reaches into it.
    raw.tensors[3].len = Some(5);
    raw.tensors[3].dims = vec![5];
    assert!(
        matches!(reject_raw(&raw), ModelFileError::TensorOutOfBounds(n) if n == executor::TENSOR_ADDED_TOKENS)
    );
}

#[test]
fn rejects_two_tensors_that_overlap() {
    let file = Raw::static_model().build();
    let model = ModelFile::parse(&file).unwrap();
    let first = model.tensor(executor::TENSOR_EMBEDDINGS).unwrap().offset();
    let mut raw = Raw::static_model();
    raw.tensors[1].offset = Some(first);
    assert!(matches!(reject_raw(&raw), ModelFileError::TensorsOverlap { .. }));
}

#[test]
fn rejects_an_offset_not_aligned_to_64_bytes() {
    let file = Raw::static_model().build();
    let model = ModelFile::parse(&file).unwrap();
    let at = model.tensor(executor::TENSOR_VOCABULARY).unwrap().offset();
    let mut raw = Raw::static_model();
    raw.tensors[2].offset = Some(at + 1);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::UnalignedOffset(n) if n == executor::TENSOR_VOCABULARY)
    );
}

#[test]
fn rejects_padding_that_is_not_zero() {
    let mut raw = Raw::static_model();
    raw.tail = vec![0, 0, 7];
    assert!(matches!(reject_raw(&raw), ModelFileError::NonZeroPadding { .. }));
    let file = Raw::static_model().build();
    let model = ModelFile::parse(&file).unwrap();
    let gap =
        usize::try_from(model.tensor(executor::TENSOR_EMBEDDINGS).unwrap().offset()).unwrap() + 12;
    let mut file = file.clone();
    file[gap] = 1;
    reseal(&mut file);
    assert!(matches!(reject(&file), ModelFileError::NonZeroPadding { at } if at == gap as u64));
}

#[test]
fn rejects_a_missing_tensor() {
    let mut raw = Raw::static_model();
    raw.tensors.remove(2);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::MissingTensor(n) if n == executor::TENSOR_VOCABULARY)
    );
    let mut raw = Raw::graph_model();
    raw.tensors.remove(0);
    assert!(
        matches!(reject_raw(&raw), ModelFileError::MissingTensor(n) if n == executor::TENSOR_VOCABULARY)
    );
}

#[test]
fn rejects_a_tensor_its_executor_does_not_define() {
    let mut raw = Raw::static_model();
    raw.tensors.push(tensor("bias", DType::F32, &[1], vec![0; 4]));
    assert!(matches!(reject_raw(&raw), ModelFileError::UnexpectedTensor(n) if n == "bias"));
    let mut raw = Raw::static_model();
    raw.tensors.push(tensor("graph/0", DType::F32, &[1], vec![0; 4]));
    assert!(matches!(reject_raw(&raw), ModelFileError::UnexpectedTensor(n) if n == "graph/0"));
    let mut raw = Raw::graph_model();
    raw.tensors.push(tensor(executor::TENSOR_EMBEDDINGS, DType::I8, &[1], vec![0]));
    assert!(
        matches!(reject_raw(&raw), ModelFileError::UnexpectedTensor(n) if n == executor::TENSOR_EMBEDDINGS)
    );
}

// The tokenizer of a static model (`contracts/model-catalog.md`, «Tensores de cada ejecutor»).

fn without_tensor(mut raw: Raw, name: &str) -> Raw {
    raw.tensors.retain(|t| t.name != name);
    raw
}

fn without_param(mut raw: Raw, key: &str) -> Raw {
    raw.desc.params.retain(|(k, _)| *k != key);
    raw
}

fn with_param(mut raw: Raw, key: &str, value: P) -> Raw {
    let at = param(&raw, key);
    raw.desc.params[at].1 = value;
    raw
}

#[test]
fn reads_a_static_model_with_a_unigram_tokenizer() {
    let file = Raw::unigram_model().build();
    let model = ModelFile::parse(&file).unwrap();
    assert_eq!(model.descriptor().tokenizer, TokenizerKind::Unigram);
    let scores = model.tensor(executor::TENSOR_UNIGRAM_SCORES).unwrap();
    assert_eq!(scores.dtype(), DType::F64);
    assert_eq!(scores.bytes()[..8], (-1.5f64).to_le_bytes());
    assert_eq!(model.tensor(executor::TENSOR_CHARSMAP).unwrap().bytes(), b"\x04\0\0\0ab");
    assert_eq!(
        model.descriptor().parameter(executor::PARAM_TOKENIZER_SPACED_ASCII),
        Some(ParamValue::Text("!,.?"))
    );
}

#[test]
fn a_static_model_needs_the_tensors_of_its_tokenizer_and_no_other() {
    for (raw, name) in [
        (Raw::static_model(), executor::TENSOR_ADDED_TOKENS),
        (Raw::unigram_model(), executor::TENSOR_ADDED_TOKENS),
        (Raw::unigram_model(), executor::TENSOR_UNIGRAM_SCORES),
        (Raw::unigram_model(), executor::TENSOR_CHARSMAP),
    ] {
        let raw = without_tensor(raw, name);
        assert!(
            matches!(reject_raw(&raw), ModelFileError::MissingTensor(n) if n == name),
            "{name}"
        );
    }
    let unigram = Raw::unigram_model();
    for name in [executor::TENSOR_UNIGRAM_SCORES, executor::TENSOR_CHARSMAP] {
        let mut raw = Raw::static_model();
        raw.tensors.push(unigram.tensors.iter().find(|t| t.name == name).unwrap().clone());
        assert!(
            matches!(reject_raw(&raw), ModelFileError::UnexpectedTensor(n) if n == name),
            "{name}"
        );
    }
    // A graph model carries its tokenizer's tensors as a static one: a WordPiece one without its added tokens, or
    // with the merges of a BPE one, is refused.
    let mut raw = Raw::graph_model();
    raw.tensors.retain(|t| t.name != executor::TENSOR_ADDED_TOKENS);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::MissingTensor(n) if n == executor::TENSOR_ADDED_TOKENS
    ));
    let mut raw = Raw::graph_model();
    raw.tensors.push(tensor(executor::TENSOR_BPE_MERGES, DType::U8, &[4], vec![0; 4]));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::UnexpectedTensor(n) if n == executor::TENSOR_BPE_MERGES
    ));
}

#[test]
fn the_tokenizer_tensors_have_their_type_and_shape() {
    let at = |raw: &Raw, name: &str| raw.tensors.iter().position(|t| t.name == name).unwrap();
    let mut raw = Raw::unigram_model();
    let i = at(&raw, executor::TENSOR_UNIGRAM_SCORES);
    raw.tensors[i] = tensor(executor::TENSOR_UNIGRAM_SCORES, DType::F32, &[3], vec![0; 12]);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::TensorTypeMismatch(n) if n == executor::TENSOR_UNIGRAM_SCORES
    ));
    // One score per row of the table.
    let mut raw = Raw::unigram_model();
    let i = at(&raw, executor::TENSOR_UNIGRAM_SCORES);
    raw.tensors[i] = tensor(executor::TENSOR_UNIGRAM_SCORES, DType::F64, &[2], vec![0; 16]);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::TensorShapeMismatch(n) if n == executor::TENSOR_UNIGRAM_SCORES
    ));
    let mut raw = Raw::unigram_model();
    let i = at(&raw, executor::TENSOR_CHARSMAP);
    raw.tensors[i] = tensor(executor::TENSOR_CHARSMAP, DType::U8, &[2, 3], vec![0; 6]);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::TensorShapeMismatch(n) if n == executor::TENSOR_CHARSMAP
    ));
    let mut raw = Raw::static_model();
    raw.tensors[3] = tensor(executor::TENSOR_ADDED_TOKENS, DType::I8, &[4], vec![0; 4]);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::TensorTypeMismatch(n) if n == executor::TENSOR_ADDED_TOKENS
    ));
    // An empty charsmap and an empty list of added tokens are what a tokenizer without them carries.
    let mut raw = Raw::unigram_model();
    let i = at(&raw, executor::TENSOR_CHARSMAP);
    raw.tensors[i] = tensor(executor::TENSOR_CHARSMAP, DType::U8, &[0], vec![]);
    raw.tensors[3] = tensor(executor::TENSOR_ADDED_TOKENS, DType::U8, &[0], vec![]);
    ModelFile::parse(&raw.build()).unwrap();
}

#[test]
fn a_static_model_needs_the_settings_of_its_tokenizer_and_no_other() {
    let wordpiece = [
        executor::PARAM_TOKENIZER_UNKNOWN_ID,
        executor::PARAM_TOKENIZER_CHARS_PER_TOKEN,
        executor::PARAM_TOKENIZER_DROP_UNKNOWN,
        executor::PARAM_TOKENIZER_LOWERCASE,
        executor::PARAM_TOKENIZER_STRIP_ACCENTS,
        executor::PARAM_TOKENIZER_CLEAN_TEXT,
        executor::PARAM_TOKENIZER_CHINESE_CHARS,
        executor::PARAM_TOKENIZER_CONTINUATION_PREFIX,
        executor::PARAM_TOKENIZER_MAX_WORD_CHARS,
    ];
    for key in wordpiece {
        let raw = without_param(Raw::static_model(), key);
        assert!(
            matches!(reject_raw(&raw), ModelFileError::MissingParameter(k) if k == key),
            "{key}"
        );
    }
    let unigram = [
        executor::PARAM_TOKENIZER_UNKNOWN_ID,
        executor::PARAM_TOKENIZER_CHARS_PER_TOKEN,
        executor::PARAM_TOKENIZER_DROP_UNKNOWN,
        executor::PARAM_TOKENIZER_SPACED_ASCII,
        executor::PARAM_TOKENIZER_COLLAPSE_WHITESPACE,
    ];
    for key in unigram {
        let raw = without_param(Raw::unigram_model(), key);
        assert!(
            matches!(reject_raw(&raw), ModelFileError::MissingParameter(k) if k == key),
            "{key}"
        );
    }
    // A setting of the other tokenizer, or one no tokenizer has.
    let mut raw = Raw::unigram_model();
    raw.desc.params.push((executor::PARAM_TOKENIZER_LOWERCASE, P::U(1)));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::UnexpectedParameter(k) if k == executor::PARAM_TOKENIZER_LOWERCASE
    ));
    let mut raw = Raw::static_model();
    raw.desc.params.push((executor::PARAM_TOKENIZER_SPACED_ASCII, P::T("")));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::UnexpectedParameter(k) if k == executor::PARAM_TOKENIZER_SPACED_ASCII
    ));
    let mut raw = Raw::static_model();
    raw.desc.params.push(("tokenizer.other", P::U(1)));
    assert!(
        matches!(reject_raw(&raw), ModelFileError::UnexpectedParameter(k) if k == "tokenizer.other")
    );
    // A graph model reads those of its tokenizer too, and its special tokens: one missing or one of BPE is refused.
    let raw = without_param(Raw::graph_model(), executor::PARAM_TOKENIZER_UNKNOWN_ID);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::MissingParameter(k) if k == executor::PARAM_TOKENIZER_UNKNOWN_ID
    ));
    let raw = without_param(Raw::graph_model(), executor::PARAM_TOKENIZER_PAIR_TEMPLATE);
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::MissingParameter(k) if k == executor::PARAM_TOKENIZER_PAIR_TEMPLATE
    ));
    let mut raw = Raw::graph_model();
    raw.desc.params.push((executor::PARAM_TOKENIZER_BYTE_LEVEL, P::U(1)));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::UnexpectedParameter(k) if k == executor::PARAM_TOKENIZER_BYTE_LEVEL
    ));
}

#[test]
fn rejects_tokenizer_settings_of_a_wrong_type_or_value() {
    let cases = [
        (Raw::static_model(), executor::PARAM_TOKENIZER_UNKNOWN_ID, P::U(3)),
        (Raw::static_model(), executor::PARAM_TOKENIZER_UNKNOWN_ID, P::T("1")),
        (Raw::static_model(), executor::PARAM_TOKENIZER_LOWERCASE, P::U(2)),
        (Raw::static_model(), executor::PARAM_TOKENIZER_STRIP_ACCENTS, P::F(1.0)),
        (Raw::static_model(), executor::PARAM_TOKENIZER_CLEAN_TEXT, P::U(7)),
        (Raw::static_model(), executor::PARAM_TOKENIZER_CHINESE_CHARS, P::T("yes")),
        (Raw::static_model(), executor::PARAM_TOKENIZER_DROP_UNKNOWN, P::U(2)),
        (Raw::static_model(), executor::PARAM_TOKENIZER_CONTINUATION_PREFIX, P::T("")),
        (Raw::static_model(), executor::PARAM_TOKENIZER_MAX_WORD_CHARS, P::U(0)),
        (Raw::static_model(), executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, P::U(65)),
        (Raw::unigram_model(), executor::PARAM_TOKENIZER_UNKNOWN_ID, P::U(3)),
        (Raw::unigram_model(), executor::PARAM_TOKENIZER_SPACED_ASCII, P::T("é")),
        (Raw::unigram_model(), executor::PARAM_TOKENIZER_SPACED_ASCII, P::T("..")),
        (Raw::unigram_model(), executor::PARAM_TOKENIZER_COLLAPSE_WHITESPACE, P::U(2)),
        // A Unigram model needs the cut in characters that bounds its words.
        (Raw::unigram_model(), executor::PARAM_TOKENIZER_CHARS_PER_TOKEN, P::U(0)),
    ];
    for (raw, key, bad) in cases {
        let raw = with_param(raw, key, bad);
        assert!(
            matches!(reject_raw(&raw), ModelFileError::InvalidParameter(k) if k == key),
            "{key}"
        );
    }
}

#[test]
fn a_unigram_model_may_cut_each_word_on_its_own() {
    let mut raw = Raw::unigram_model();
    raw.desc.params.push((executor::PARAM_TOKENIZER_WORDS_APART, P::U(1)));
    let file = raw.build();
    let model = ModelFile::parse(&file).unwrap();
    assert!(matches!(
        TokenizerSettings::from_descriptor(model.descriptor()).unwrap(),
        TokenizerSettings::Unigram { words_apart: true, .. }
    ));
    let mut raw = Raw::unigram_model();
    raw.desc.params.push((executor::PARAM_TOKENIZER_WORDS_APART, P::U(2)));
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::InvalidParameter(k) if k == executor::PARAM_TOKENIZER_WORDS_APART
    ));
    let mut raw = Raw::static_model();
    raw.desc.params.push((executor::PARAM_TOKENIZER_WORDS_APART, P::U(1)));
    assert!(matches!(reject_raw(&raw), ModelFileError::UnexpectedParameter(_)));
}

#[test]
fn a_static_model_runs_a_wordpiece_or_unigram_tokenizer_only() {
    let mut raw = Raw::static_model();
    raw.desc.tokenizer = TokenizerKind::Bpe.code();
    assert!(matches!(
        reject_raw(&raw),
        ModelFileError::TokenizerNotRun { executor: e, tokenizer } if e == executor::STATIC_NAME
            && tokenizer == TokenizerKind::Bpe.code()
    ));
}

#[test]
fn rejects_a_repeated_or_empty_tensor_name() {
    let mut raw = Raw::graph_model();
    raw.tensors.push(tensor("graph/0", DType::F32, &[1], vec![0; 4]));
    assert!(matches!(reject_raw(&raw), ModelFileError::DuplicateTensor(n) if n == "graph/0"));
    let mut raw = Raw::graph_model();
    raw.tensors.push(tensor("", DType::F32, &[1], vec![0; 4]));
    assert!(matches!(reject_raw(&raw), ModelFileError::InvalidTensorName));
}

#[test]
fn a_tensor_of_every_type_of_the_format_is_read() {
    let types = [
        DType::Bool,
        DType::I8,
        DType::U8,
        DType::I16,
        DType::U16,
        DType::I32,
        DType::U32,
        DType::I64,
        DType::U64,
        DType::F32,
        DType::F64,
    ];
    let mut raw = Raw::graph_model();
    for (i, t) in types.iter().enumerate() {
        raw.tensors.push(tensor(&format!("graph/t{i}"), *t, &[3], vec![0; 3 * t.size()]));
    }
    // An empty tensor is a shape with a zero, as published graphs have.
    raw.tensors.push(tensor("graph/empty", DType::F32, &[0, 4], vec![]));
    let file = raw.build();
    let model = ModelFile::parse(&file).unwrap();
    for (i, t) in types.iter().enumerate() {
        assert_eq!(model.tensor(&format!("graph/t{i}")).unwrap().dtype(), *t);
    }
    assert!(model.tensor("graph/empty").unwrap().bytes().is_empty());
}

// The reader never panics on a damaged file.

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n.max(1) as u64)).unwrap()
    }
}

const FUZZ_CASES: u64 = if cfg!(miri) { 40 } else { 20_000 };

fn mutate(rng: &mut Rng, base: &[u8]) -> Vec<u8> {
    let mut file = base.to_vec();
    for _ in 0..=rng.below(4) {
        match rng.below(6) {
            0 => {
                let at = rng.below(file.len());
                if let Some(b) = file.get_mut(at) {
                    *b ^= 1 << rng.below(8);
                }
            }
            1 => {
                let at = rng.below(file.len());
                if let Some(b) = file.get_mut(at) {
                    *b = rng.next() as u8;
                }
            }
            2 => {
                let to = rng.below(file.len() + 1);
                file.truncate(to);
            }
            3 => {
                let at = rng.below(file.len() + 1);
                let n = rng.below(80);
                file.splice(at..at, std::iter::repeat_n(rng.next() as u8, n));
            }
            4 => {
                // A whole little-endian field set to a boundary value.
                let at = rng.below(file.len());
                let edge = [0u64, 1, 63, 64, u64::from(u32::MAX), u64::MAX, 1 << 32][rng.below(7)];
                for (i, b) in edge.to_le_bytes().iter().enumerate() {
                    if let Some(x) = file.get_mut(at + i) {
                        *x = *b;
                    }
                }
            }
            _ => {
                let from = rng.below(file.len());
                let to = (from + rng.below(64)).min(file.len());
                file.drain(from..to);
            }
        }
    }
    if rng.below(4) != 0 {
        reseal(&mut file);
    }
    file
}

#[test]
fn the_reader_never_panics_on_a_mutated_file() {
    let bases = [Raw::static_model().build(), Raw::graph_model().build()];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut accepted = 0u64;
    for case in 0..FUZZ_CASES {
        let base = &bases[usize::try_from(case % 2).unwrap()];
        let file = mutate(&mut rng, base);
        if let Ok(model) = ModelFile::parse(&file) {
            accepted += 1;
            let range = file.as_ptr_range();
            for t in model.tensors() {
                assert!(t.bytes().is_empty() || range.contains(&t.bytes().as_ptr()));
            }
        }
    }
    assert!(accepted < FUZZ_CASES);
}

// Safetensors.

fn safetensors(header: &str, buffer: &[u8]) -> Vec<u8> {
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(buffer);
    out
}

const ST_HEADER: &str = r#"{"__metadata__":{"format":"pt"},"b":{"dtype":"F32","shape":[2],"data_offsets":[4,12]},"a":{"dtype":"I8","shape":[2,2],"data_offsets":[0,4]}}  "#;

fn st_buffer() -> Vec<u8> {
    let mut b = vec![1u8, 2, 3, 0xFF];
    b.extend_from_slice(&1.5f32.to_le_bytes());
    b.extend_from_slice(&(-2.0f32).to_le_bytes());
    b
}

fn st_reject(file: &[u8]) -> SafetensorsError {
    match SafeTensors::parse(file) {
        Ok(_) => panic!("the file was accepted"),
        Err(e) => e,
    }
}

fn st_reject_header(header: &str, buffer: &[u8]) -> SafetensorsError {
    st_reject(&safetensors(header, buffer))
}

#[test]
fn reads_safetensors_without_copying_the_tensors() {
    let file = safetensors(ST_HEADER, &st_buffer());
    let st = SafeTensors::parse(&file).unwrap();
    assert_eq!(st.tensors().len(), 2);
    let a = st.tensor("a").unwrap();
    assert_eq!(a.dtype(), SafeDType::I8);
    assert_eq!(a.shape().dims(), &[2, 2]);
    assert_eq!(a.bytes(), &[1, 2, 3, 0xFF]);
    let b = st.tensor("b").unwrap();
    assert_eq!(b.dtype(), SafeDType::F32);
    assert_eq!(b.bytes(), &st_buffer()[4..]);
    let range = file.as_ptr_range();
    assert!(range.contains(&a.bytes().as_ptr()) && range.contains(&b.bytes().as_ptr()));
    assert_eq!(st.metadata(), &[("format".to_owned(), "pt".to_owned())]);
    assert!(st.tensor("c").is_none());
}

#[test]
fn reads_every_safetensors_type_it_takes() {
    let types = [
        ("BOOL", SafeDType::Bool, 1),
        ("U8", SafeDType::U8, 1),
        ("I8", SafeDType::I8, 1),
        ("I16", SafeDType::I16, 2),
        ("U16", SafeDType::U16, 2),
        ("F16", SafeDType::F16, 2),
        ("BF16", SafeDType::BF16, 2),
        ("I32", SafeDType::I32, 4),
        ("U32", SafeDType::U32, 4),
        ("F32", SafeDType::F32, 4),
        ("I64", SafeDType::I64, 8),
        ("U64", SafeDType::U64, 8),
        ("F64", SafeDType::F64, 8),
    ];
    for (name, dtype, size) in types {
        let header =
            format!(r#"{{"t":{{"dtype":"{name}","shape":[3],"data_offsets":[0,{}]}}}}"#, 3 * size);
        let file = safetensors(&header, &vec![0; 3 * size]);
        let st = SafeTensors::parse(&file).unwrap();
        assert_eq!(st.tensor("t").unwrap().dtype(), dtype, "{name}");
        assert_eq!(dtype.size(), size);
    }
}

#[test]
fn reads_an_empty_tensor_and_a_scalar() {
    let header = r#"{"e":{"dtype":"F32","shape":[0,3],"data_offsets":[0,0]},"s":{"dtype":"F32","shape":[],"data_offsets":[0,4]}}"#;
    let file = safetensors(header, &[0, 0, 128, 63]);
    let st = SafeTensors::parse(&file).unwrap();
    assert!(st.tensor("e").unwrap().bytes().is_empty());
    assert_eq!(st.tensor("s").unwrap().bytes(), &1.0f32.to_le_bytes());
}

#[test]
fn rejects_safetensors_cut_in_its_length() {
    let file = safetensors(ST_HEADER, &st_buffer());
    for cut in 0..8 {
        assert!(matches!(st_reject(&file[..cut]), SafetensorsError::Truncated), "cut at {cut}");
    }
}

#[test]
fn rejects_a_header_length_over_the_cap_or_past_the_file() {
    let mut file = (17u64 << 20).to_le_bytes().to_vec();
    file.extend_from_slice(b"{}");
    assert!(matches!(st_reject(&file), SafetensorsError::HeaderTooLong { .. }));
    let mut file = 100u64.to_le_bytes().to_vec();
    file.extend_from_slice(b"{}");
    assert!(matches!(st_reject(&file), SafetensorsError::HeaderOutOfBounds));
}

#[test]
fn rejects_a_header_that_is_not_a_json_object() {
    assert!(matches!(st_reject_header(" {}", &[]), SafetensorsError::HeaderNotObject));
    assert!(matches!(st_reject_header("[]", &[]), SafetensorsError::HeaderNotObject));
    assert!(matches!(st_reject_header("{\"a\":", &[]), SafetensorsError::Json(_)));
    assert!(matches!(
        st_reject_header(r#"{"a":{"dtype":"F32","shape":[[[1]]],"data_offsets":[0,4]}}"#, &[0; 4]),
        SafetensorsError::Json(_)
    ));
    assert!(
        matches!(st_reject_header(r#"{"a":1}"#, &[]), SafetensorsError::EntryNotObject(n) if n == "a")
    );
}

#[test]
fn rejects_an_entry_with_a_missing_or_unknown_field() {
    assert!(matches!(
        st_reject_header(r#"{"a":{"dtype":"F32","shape":[1]}}"#, &[0; 4]),
        SafetensorsError::MissingField { field, .. } if field == "data_offsets"
    ));
    assert!(matches!(
        st_reject_header(r#"{"a":{"dtype":"F32","shape":[1],"data_offsets":[0,4],"x":1}}"#, &[0; 4]),
        SafetensorsError::UnknownField { field, .. } if field == "x"
    ));
}

#[test]
fn rejects_a_type_it_does_not_take() {
    for dtype in ["F8_E4M3", "F4", "C64", "f32", "X"] {
        let header = format!(r#"{{"a":{{"dtype":"{dtype}","shape":[1],"data_offsets":[0,1]}}}}"#);
        assert!(
            matches!(st_reject_header(&header, &[0]), SafetensorsError::UnsupportedType { dtype: d, .. } if d == dtype),
            "{dtype}"
        );
    }
}

#[test]
fn rejects_a_shape_that_is_not_a_list_of_sizes() {
    for shape in [r#""2""#, "[-1]", "[1.5]", "[1,1,1,1,1,1,1,1,1]"] {
        let header = format!(r#"{{"a":{{"dtype":"U8","shape":{shape},"data_offsets":[0,1]}}}}"#);
        assert!(
            matches!(st_reject_header(&header, &[0]), SafetensorsError::InvalidShape(_)),
            "{shape}"
        );
    }
}

#[test]
fn rejects_offsets_that_are_not_a_pair_in_order() {
    for offsets in ["[0]", "[4,0]", "[0,\"4\"]", "[0,4,8]", "4"] {
        let header = format!(r#"{{"a":{{"dtype":"U8","shape":[4],"data_offsets":{offsets}}}}}"#);
        assert!(
            matches!(st_reject_header(&header, &[0; 4]), SafetensorsError::InvalidOffsets(_)),
            "{offsets}"
        );
    }
}

#[test]
fn rejects_a_safetensors_length_that_is_not_the_shape_times_the_type() {
    let header = r#"{"a":{"dtype":"F32","shape":[2],"data_offsets":[0,4]}}"#;
    assert!(
        matches!(st_reject_header(header, &[0; 4]), SafetensorsError::LengthMismatch(n) if n == "a")
    );
    let header = r#"{"a":{"dtype":"F64","shape":[4611686018427387904,4],"data_offsets":[0,4]}}"#;
    assert!(
        matches!(st_reject_header(header, &[0; 4]), SafetensorsError::LengthMismatch(n) if n == "a")
    );
}

#[test]
fn rejects_two_safetensors_tensors_that_overlap() {
    let header = r#"{"a":{"dtype":"U8","shape":[4],"data_offsets":[0,4]},"b":{"dtype":"U8","shape":[4],"data_offsets":[2,6]}}"#;
    assert!(matches!(st_reject_header(header, &[0; 6]), SafetensorsError::Overlap { .. }));
}

#[test]
fn rejects_a_gap_between_tensors_and_bytes_after_the_last() {
    let header = r#"{"a":{"dtype":"U8","shape":[2],"data_offsets":[0,2]},"b":{"dtype":"U8","shape":[2],"data_offsets":[4,6]}}"#;
    assert!(matches!(st_reject_header(header, &[0; 6]), SafetensorsError::Gap(n) if n == "b"));
    let header = r#"{"a":{"dtype":"U8","shape":[2],"data_offsets":[0,2]}}"#;
    assert!(matches!(st_reject_header(header, &[0; 3]), SafetensorsError::IncompleteBuffer { .. }));
}

#[test]
fn rejects_a_tensor_past_the_buffer() {
    let header = r#"{"a":{"dtype":"U8","shape":[4],"data_offsets":[0,4]}}"#;
    assert!(
        matches!(st_reject_header(header, &[0; 3]), SafetensorsError::OutOfBounds(n) if n == "a")
    );
}

#[test]
fn rejects_metadata_that_is_not_text_to_text() {
    assert!(matches!(
        st_reject_header(r#"{"__metadata__":{"a":1}}"#, &[]),
        SafetensorsError::InvalidMetadata
    ));
    assert!(matches!(
        st_reject_header(r#"{"__metadata__":[]}"#, &[]),
        SafetensorsError::InvalidMetadata
    ));
}

#[test]
fn rejects_an_empty_tensor_name() {
    let header = r#"{"":{"dtype":"U8","shape":[1],"data_offsets":[0,1]}}"#;
    assert!(matches!(st_reject_header(header, &[0]), SafetensorsError::InvalidName));
}

#[test]
fn the_safetensors_reader_never_panics_on_a_mutated_file() {
    let base = safetensors(ST_HEADER, &st_buffer());
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for _ in 0..FUZZ_CASES {
        let mut file = base.clone();
        for _ in 0..=rng.below(3) {
            let at = rng.below(file.len());
            match rng.below(3) {
                0 => file[at] = b"{}[]\":,0123456789-eE.FUI \\"[rng.below(26)],
                1 => file[at] ^= 1 << rng.below(8),
                _ => file.truncate(at),
            }
            if file.is_empty() {
                break;
            }
        }
        let _ = SafeTensors::parse(&file);
    }
}

#[test]
fn a_shape_holds_at_most_the_rank_of_the_format() {
    use super::format::{MAX_RANK, Shape};
    let dims = vec![2u64; MAX_RANK + 1];
    assert!(Shape::new(&dims).is_none());
    let shape = Shape::new(&dims[..MAX_RANK]).expect("a shape of the largest rank");
    assert_eq!(shape.dims(), &dims[..MAX_RANK]);
}
