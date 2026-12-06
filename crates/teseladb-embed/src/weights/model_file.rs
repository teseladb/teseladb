//! The reader of the model file (`contracts/model-catalog.md`, 026 FR-011, FR-013, FR-016, FR-119).
//!
//! It reads over a borrowed byte slice, the projection of the file in memory, and checks the whole file before it
//! hands out anything, in this order: the header, the descriptor, the tensor table, the executor's own rules
//! ([`crate::executor`]) on what the descriptor and the table declare, the closing SHA-256, and last that every tensor
//! lies aligned inside the file without overlapping another and that the bytes no tensor covers are zero. A declared
//! shape the executor does not take is refused before a byte of the weights is read. A tensor is a view of the slice and its weights are never copied; the graph
//! section goes out as a borrowed slice for the executor `graph`, whose own checks (`contracts/graph-runtime.md`) run
//! when the node prepares the model. What it reserves is bounded by the limits of the format: the table of at most
//! [`MAX_TENSORS`] entries and the descriptor's parameters.

use std::fmt;

use super::descriptor::Descriptor;
use super::format::{
    AT_DESCRIPTOR_LEN, AT_GRAPH_LEN, AT_TENSOR_COUNT, AT_TOTAL_LEN, AT_VERSION, Cursor, DIGEST_LEN,
    DType, FORMAT_VERSION, HEADER_LEN, MAGIC, MAX_DESCRIPTOR_LEN, MAX_FILE_LEN, MAX_GRAPH_LEN,
    MAX_RANK, MAX_TENSOR_NAME_LEN, MAX_TENSORS, MIN_TABLE_ENTRY, Shape, TENSOR_ALIGN, header_u32,
    header_u64,
};
use crate::executor::Executor;

/// Why a model file is rejected: one variant per reason of the contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelFileError {
    /// The file is shorter than its header, or declares a length shorter than its header and its digest.
    Truncated {
        /// Length of the slice.
        len: usize,
    },
    /// The file is longer than the 4 GiB of the format.
    TooLarge {
        /// Length of the slice.
        len: usize,
    },
    /// The file does not start with `TSLMODEL`.
    BadMagic,
    /// A format version this reader does not speak.
    UnsupportedVersion(u32),
    /// The total length of the header is not the file's.
    LengthMismatch {
        /// Length in the header.
        declared: u64,
        /// Length of the slice.
        actual: u64,
    },
    /// The closing SHA-256 is not that of the bytes before it.
    DigestMismatch,
    /// The descriptor is longer than its limit.
    DescriptorTooLong {
        /// Declared length.
        len: u64,
    },
    /// The graph section is longer than its limit.
    GraphSectionTooLarge {
        /// Declared length.
        len: u64,
    },
    /// More tensors than the limit.
    TooManyTensors {
        /// Declared count.
        count: u32,
    },
    /// The descriptor and the graph section do not fit before the digest.
    SectionOutOfBounds,
    /// A field of the descriptor runs past its end.
    DescriptorTruncated,
    /// The descriptor has bytes after its last field.
    DescriptorTrailing,
    /// A text that is not UTF-8.
    InvalidUtf8,
    /// A text longer than its limit.
    TextTooLong,
    /// The model has no name.
    EmptyModelName,
    /// A level code outside the format.
    InvalidLevel(u8),
    /// A kind code outside the format.
    InvalidKind(u8),
    /// A pooling code outside the format.
    InvalidPooling(u8),
    /// A tokenizer code outside the format.
    InvalidTokenizer(u8),
    /// `normalize` is neither 0 nor 1.
    InvalidFlag(u8),
    /// Dimensions of 0 or over 4,096.
    DimensionsOutOfRange(u32),
    /// Matryoshka dimensions that are not increasing within the dimensions of the model, or too many.
    InvalidMatryoshka,
    /// A maximum length of 0 or over the executor's.
    MaxTokensOutOfRange(u32),
    /// More parameters than the limit.
    TooManyParameters(usize),
    /// A parameter without a name.
    EmptyParameterKey,
    /// A parameter given twice.
    DuplicateParameter(String),
    /// A parameter tag outside the format.
    InvalidParameterTag(u8),
    /// An executor the node does not have.
    UnknownExecutor(String),
    /// The executor does not run models of the level of the descriptor.
    ExecutorLevelMismatch {
        /// The executor.
        executor: &'static str,
        /// Code of the level of the descriptor.
        level: u8,
    },
    /// The executor does not produce the kind of the descriptor.
    KindNotRun {
        /// The executor.
        executor: &'static str,
        /// Code of the kind of the descriptor.
        kind: u8,
    },
    /// The executor does not run the tokenizer of the descriptor.
    TokenizerNotRun {
        /// The executor.
        executor: &'static str,
        /// Code of the tokenizer of the descriptor.
        tokenizer: u8,
    },
    /// A graph section in a model whose executor has none.
    GraphSectionUnexpected,
    /// A model of the executor `graph` without its graph section.
    GraphSectionMissing,
    /// A parameter the executor needs is missing.
    MissingParameter(&'static str),
    /// A parameter the executor does not read.
    UnexpectedParameter(String),
    /// A parameter with a value of another type or out of its range.
    InvalidParameter(&'static str),
    /// The graph needs a later operator set than the node's.
    OperatorSetTooNew {
        /// Operator set of the file.
        file: u64,
        /// Operator set of the node.
        node: u32,
        /// The operators of the graph the node does not run, with their domain, name and opset.
        missing: Vec<String>,
    },
    /// The tensor table runs past the space before the digest.
    TensorTableTruncated,
    /// A tensor name that is empty, too long or not UTF-8.
    InvalidTensorName,
    /// Two tensors with one name.
    DuplicateTensor(String),
    /// A type code outside the format.
    UnsupportedType(u8),
    /// A tensor of more than eight dimensions.
    RankTooLarge(usize),
    /// The length of a tensor is not its shape times the size of its type.
    TensorLengthMismatch(String),
    /// The offset of a tensor is not a multiple of 64.
    UnalignedOffset(String),
    /// A tensor outside the space between the table and the digest.
    TensorOutOfBounds(String),
    /// Two tensors share bytes.
    TensorsOverlap {
        /// The tensor that starts first.
        first: String,
        /// The tensor that starts inside it.
        second: String,
    },
    /// A byte no tensor covers is not zero.
    NonZeroPadding {
        /// Its offset in the file.
        at: u64,
    },
    /// A tensor the executor needs is missing.
    MissingTensor(&'static str),
    /// A tensor the executor does not define.
    UnexpectedTensor(String),
    /// A tensor of a type the executor does not take.
    TensorTypeMismatch(&'static str),
    /// A tensor whose shape does not match the descriptor or the executor.
    TensorShapeMismatch(&'static str),
    /// More rows of the vocabulary than the executor takes.
    VocabularyTooLarge {
        /// Rows of the file.
        rows: u64,
        /// The executor's limit.
        limit: u64,
    },
}

impl fmt::Display for ModelFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelFileError::Truncated { len } => write!(f, "model file cut short at {len} bytes"),
            ModelFileError::TooLarge { len } => {
                write!(f, "model file of {len} bytes, over the 4 GiB limit")
            }
            ModelFileError::BadMagic => f.write_str("not a model file: wrong magic"),
            ModelFileError::UnsupportedVersion(v) => {
                write!(f, "model file format version {v} is not supported")
            }
            ModelFileError::LengthMismatch { declared, actual } => {
                write!(f, "model file declares {declared} bytes and has {actual}")
            }
            ModelFileError::DigestMismatch => {
                f.write_str("the SHA-256 of the model file does not match")
            }
            ModelFileError::DescriptorTooLong { len } => {
                write!(f, "descriptor of {len} bytes, over its limit")
            }
            ModelFileError::GraphSectionTooLarge { len } => {
                write!(f, "graph section of {len} bytes, over 64 MiB")
            }
            ModelFileError::TooManyTensors { count } => {
                write!(f, "{count} tensors, over the limit of 100,000")
            }
            ModelFileError::SectionOutOfBounds => {
                f.write_str("the descriptor and the graph section leave the file")
            }
            ModelFileError::DescriptorTruncated => {
                f.write_str("a field of the descriptor runs past its end")
            }
            ModelFileError::DescriptorTrailing => {
                f.write_str("bytes after the last field of the descriptor")
            }
            ModelFileError::InvalidUtf8 => f.write_str("a text of the descriptor is not UTF-8"),
            ModelFileError::TextTooLong => {
                f.write_str("a text of the descriptor is over its limit")
            }
            ModelFileError::EmptyModelName => f.write_str("the model has no name"),
            ModelFileError::InvalidLevel(v) => write!(f, "level code {v} is not in the format"),
            ModelFileError::InvalidKind(v) => write!(f, "kind code {v} is not in the format"),
            ModelFileError::InvalidPooling(v) => write!(f, "pooling code {v} is not in the format"),
            ModelFileError::InvalidTokenizer(v) => {
                write!(f, "tokenizer code {v} is not in the format")
            }
            ModelFileError::InvalidFlag(v) => write!(f, "normalize is {v}, not 0 or 1"),
            ModelFileError::DimensionsOutOfRange(v) => {
                write!(f, "{v} dimensions, outside 1 to 4,096")
            }
            ModelFileError::InvalidMatryoshka => {
                f.write_str("the Matryoshka dimensions are not increasing within the model's")
            }
            ModelFileError::MaxTokensOutOfRange(v) => {
                write!(f, "maximum length of {v} tokens, outside the executor's range")
            }
            ModelFileError::TooManyParameters(n) => write!(f, "{n} parameters, over the limit"),
            ModelFileError::EmptyParameterKey => f.write_str("a parameter has no name"),
            ModelFileError::DuplicateParameter(k) => write!(f, "parameter {k} given twice"),
            ModelFileError::InvalidParameterTag(t) => {
                write!(f, "parameter tag {t} is not in the format")
            }
            ModelFileError::UnknownExecutor(e) => write!(f, "executor {e} is not in this node"),
            ModelFileError::ExecutorLevelMismatch { executor, level } => {
                write!(f, "executor {executor} does not run models of level {level}")
            }
            ModelFileError::KindNotRun { executor, kind } => {
                write!(f, "executor {executor} does not produce models of kind code {kind}")
            }
            ModelFileError::TokenizerNotRun { executor, tokenizer } => {
                write!(f, "executor {executor} does not run the tokenizer of code {tokenizer}")
            }
            ModelFileError::GraphSectionUnexpected => {
                f.write_str("a graph section in a model whose executor has none")
            }
            ModelFileError::GraphSectionMissing => {
                f.write_str("a graph model without its graph section")
            }
            ModelFileError::MissingParameter(k) => write!(f, "parameter {k} is missing"),
            ModelFileError::UnexpectedParameter(k) => {
                write!(f, "parameter {k} is not read by the executor")
            }
            ModelFileError::InvalidParameter(k) => {
                write!(f, "parameter {k} has a wrong type or value")
            }
            ModelFileError::OperatorSetTooNew { file, node, missing } => {
                write!(f, "the graph needs operator set {file} and this node has {node}")?;
                if !missing.is_empty() {
                    write!(f, "; missing: {}", missing.join("; "))?;
                }
                Ok(())
            }
            ModelFileError::TensorTableTruncated => {
                f.write_str("the tensor table runs past the file")
            }
            ModelFileError::InvalidTensorName => {
                f.write_str("a tensor name is empty, too long or not UTF-8")
            }
            ModelFileError::DuplicateTensor(n) => write!(f, "tensor {n} appears twice"),
            ModelFileError::UnsupportedType(t) => {
                write!(f, "tensor type code {t} is not in the format")
            }
            ModelFileError::RankTooLarge(r) => write!(f, "a tensor of {r} dimensions, over 8"),
            ModelFileError::TensorLengthMismatch(n) => {
                write!(f, "the length of tensor {n} is not its shape's")
            }
            ModelFileError::UnalignedOffset(n) => {
                write!(f, "tensor {n} is not aligned to 64 bytes")
            }
            ModelFileError::TensorOutOfBounds(n) => {
                write!(f, "tensor {n} leaves the space of the tensors")
            }
            ModelFileError::TensorsOverlap { first, second } => {
                write!(f, "tensors {first} and {second} overlap")
            }
            ModelFileError::NonZeroPadding { at } => write!(f, "padding byte at {at} is not zero"),
            ModelFileError::MissingTensor(n) => write!(f, "tensor {n} is missing"),
            ModelFileError::UnexpectedTensor(n) => {
                write!(f, "tensor {n} is not defined by the executor")
            }
            ModelFileError::TensorTypeMismatch(n) => {
                write!(f, "tensor {n} has a type the executor does not take")
            }
            ModelFileError::TensorShapeMismatch(n) => {
                write!(f, "the shape of tensor {n} does not match the descriptor")
            }
            ModelFileError::VocabularyTooLarge { rows, limit } => {
                write!(f, "a vocabulary of {rows} tokens, over the limit of {limit}")
            }
        }
    }
}

impl std::error::Error for ModelFileError {}

/// A tensor of a model file: its entry in the table and a view of its bytes in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tensor<'a> {
    name: &'a str,
    dtype: DType,
    shape: Shape,
    offset: u64,
    bytes: &'a [u8],
}

impl<'a> Tensor<'a> {
    /// Its name.
    #[must_use]
    pub fn name(&self) -> &'a str {
        self.name
    }

    /// Type of its elements.
    #[must_use]
    pub fn dtype(&self) -> DType {
        self.dtype
    }

    /// Its shape.
    #[must_use]
    pub fn shape(&self) -> &Shape {
        &self.shape
    }

    /// Offset of its first byte from the start of the file, a multiple of 64.
    #[must_use]
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// Its bytes, little-endian, as they are in the file.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

/// A model file that passed every check, over the bytes it was read from.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelFile<'a> {
    descriptor: Descriptor<'a>,
    executor: Executor,
    graph: &'a [u8],
    tensors: Vec<Tensor<'a>>,
    digest: &'a [u8; DIGEST_LEN],
}

/// The sections the header declares, checked against the file.
struct Layout {
    descriptor_len: usize,
    graph_len: usize,
    tensor_count: u32,
    /// Where the digest starts, which is also the end of the space of the tensors.
    body_end: usize,
}

impl<'a> ModelFile<'a> {
    /// Reads and checks a model file.
    ///
    /// # Errors
    ///
    /// The first reason the file is rejected for, see [`ModelFileError`].
    pub fn parse(data: &'a [u8]) -> Result<ModelFile<'a>, ModelFileError> {
        let layout = check_header(data)?;
        let (body, digest) = data.split_at(layout.body_end);
        let digest: &'a [u8; DIGEST_LEN] =
            digest.try_into().map_err(|_| ModelFileError::Truncated { len: data.len() })?;
        let descriptor_end = HEADER_LEN + layout.descriptor_len;
        let table_start = descriptor_end + layout.graph_len;
        let descriptor = Descriptor::decode(&body[HEADER_LEN..descriptor_end])?;
        let executor = Executor::from_name(descriptor.executor)
            .ok_or_else(|| ModelFileError::UnknownExecutor(descriptor.executor.to_owned()))?;
        let graph = &body[descriptor_end..table_start];
        let (entries, table_end) = read_table(body, table_start, layout.tensor_count)?;
        check_names(&entries)?;
        // What the descriptor and the table declare is checked before hashing the file, so that a declared shape
        // the executor does not take is refused without reading the weights.
        executor.check(&descriptor, graph, &entries)?;
        if teseladb_hash::sha256(body) != *digest {
            return Err(ModelFileError::DigestMismatch);
        }
        let tensors = place(body, table_end, &entries)?;
        Ok(ModelFile { descriptor, executor, graph, tensors, digest })
    }

    /// The descriptor.
    #[must_use]
    pub fn descriptor(&self) -> &Descriptor<'a> {
        &self.descriptor
    }

    /// The executor the descriptor names.
    #[must_use]
    pub fn executor(&self) -> Executor {
        self.executor
    }

    /// The graph section, empty with an executor that has none.
    #[must_use]
    pub fn graph(&self) -> &'a [u8] {
        self.graph
    }

    /// The tensors, in the order of the table.
    #[must_use]
    pub fn tensors(&self) -> &[Tensor<'a>] {
        &self.tensors
    }

    /// The tensor of a name.
    #[must_use]
    pub fn tensor(&self, name: &str) -> Option<&Tensor<'a>> {
        self.tensors.iter().find(|t| t.name == name)
    }

    /// The closing SHA-256, which is the file's in the catalog.
    #[must_use]
    pub fn digest(&self) -> &'a [u8; DIGEST_LEN] {
        self.digest
    }
}

fn check_header(data: &[u8]) -> Result<Layout, ModelFileError> {
    let Some(header) = data.first_chunk::<HEADER_LEN>() else {
        return Err(ModelFileError::Truncated { len: data.len() });
    };
    let actual =
        u64::try_from(data.len()).map_err(|_| ModelFileError::TooLarge { len: data.len() })?;
    if actual > MAX_FILE_LEN {
        return Err(ModelFileError::TooLarge { len: data.len() });
    }
    if header[..MAGIC.len()] != MAGIC {
        return Err(ModelFileError::BadMagic);
    }
    let version = header_u32(header, AT_VERSION);
    if version != FORMAT_VERSION {
        return Err(ModelFileError::UnsupportedVersion(version));
    }
    let declared = header_u64(header, AT_TOTAL_LEN);
    if declared != actual {
        return Err(ModelFileError::LengthMismatch { declared, actual });
    }
    if data.len() < HEADER_LEN + DIGEST_LEN {
        return Err(ModelFileError::Truncated { len: data.len() });
    }
    let descriptor_len = header_u64(header, AT_DESCRIPTOR_LEN);
    if descriptor_len > MAX_DESCRIPTOR_LEN {
        return Err(ModelFileError::DescriptorTooLong { len: descriptor_len });
    }
    let graph_len = header_u64(header, AT_GRAPH_LEN);
    if graph_len > MAX_GRAPH_LEN {
        return Err(ModelFileError::GraphSectionTooLarge { len: graph_len });
    }
    let tensor_count = header_u32(header, AT_TENSOR_COUNT);
    if tensor_count > MAX_TENSORS {
        return Err(ModelFileError::TooManyTensors { count: tensor_count });
    }
    let body_end = data.len() - DIGEST_LEN;
    // Both lengths are under their limits, so the sum does not overflow.
    let descriptor_len =
        usize::try_from(descriptor_len).map_err(|_| ModelFileError::SectionOutOfBounds)?;
    let graph_len = usize::try_from(graph_len).map_err(|_| ModelFileError::SectionOutOfBounds)?;
    if HEADER_LEN + descriptor_len + graph_len > body_end {
        return Err(ModelFileError::SectionOutOfBounds);
    }
    Ok(Layout { descriptor_len, graph_len, tensor_count, body_end })
}

fn table_field<T>(v: Option<T>) -> Result<T, ModelFileError> {
    v.ok_or(ModelFileError::TensorTableTruncated)
}

/// An entry of the tensor table, before its place in the file is checked.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry<'a> {
    pub(crate) name: &'a str,
    pub(crate) dtype: DType,
    pub(crate) shape: Shape,
    pub(crate) offset: u64,
    pub(crate) len: u64,
}

/// Reads the table, which starts at `start` of `body`, and gives its entries and where it ends.
fn read_table<'a>(
    body: &'a [u8],
    start: usize,
    count: u32,
) -> Result<(Vec<Entry<'a>>, usize), ModelFileError> {
    let count = usize::try_from(count).map_err(|_| ModelFileError::TensorTableTruncated)?;
    let mut c = Cursor::new(&body[start..]);
    // Every entry takes at least MIN_TABLE_ENTRY bytes: a count the space cannot hold reserves nothing.
    if count.checked_mul(MIN_TABLE_ENTRY).is_none_or(|need| need > c.remaining()) {
        return Err(ModelFileError::TensorTableTruncated);
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let name_len = usize::from(table_field(c.u16())?);
        let name = table_field(c.take(name_len))?;
        let name = std::str::from_utf8(name).map_err(|_| ModelFileError::InvalidTensorName)?;
        if name.is_empty() || name.len() > MAX_TENSOR_NAME_LEN {
            return Err(ModelFileError::InvalidTensorName);
        }
        let code = table_field(c.u8())?;
        let dtype = DType::from_code(code).ok_or(ModelFileError::UnsupportedType(code))?;
        let rank = usize::from(table_field(c.u8())?);
        if rank > MAX_RANK {
            return Err(ModelFileError::RankTooLarge(rank));
        }
        let mut dims = [0u64; MAX_RANK];
        for d in dims.iter_mut().take(rank) {
            *d = table_field(c.u64())?;
        }
        let shape = Shape::new(&dims[..rank]).ok_or(ModelFileError::RankTooLarge(rank))?;
        let offset = table_field(c.u64())?;
        let len = table_field(c.u64())?;
        if shape.byte_len(dtype.size()) != Some(len) {
            return Err(ModelFileError::TensorLengthMismatch(name.to_owned()));
        }
        if offset % TENSOR_ALIGN != 0 {
            return Err(ModelFileError::UnalignedOffset(name.to_owned()));
        }
        out.push(Entry { name, dtype, shape, offset, len });
    }
    Ok((out, start + c.pos()))
}

fn check_names(tensors: &[Entry<'_>]) -> Result<(), ModelFileError> {
    let mut names: Vec<&str> = tensors.iter().map(|t| t.name).collect();
    names.sort_unstable();
    match names.windows(2).find(|w| w[0] == w[1]) {
        Some(w) => Err(ModelFileError::DuplicateTensor(w[0].to_owned())),
        None => Ok(()),
    }
}

/// Gives each entry its bytes, after checking that every tensor lies between the end of the table and the digest,
/// that no two overlap and that the bytes between them are zero.
fn place<'a>(
    body: &'a [u8],
    table_end: usize,
    entries: &[Entry<'a>],
) -> Result<Vec<Tensor<'a>>, ModelFileError> {
    let mut tensors = Vec::with_capacity(entries.len());
    for e in entries {
        let range = e
            .offset
            .checked_add(e.len)
            .and_then(|end| Some(usize::try_from(e.offset).ok()?..usize::try_from(end).ok()?))
            .filter(|range| range.start >= table_end)
            .ok_or_else(|| ModelFileError::TensorOutOfBounds(e.name.to_owned()))?;
        let bytes =
            body.get(range).ok_or_else(|| ModelFileError::TensorOutOfBounds(e.name.to_owned()))?;
        tensors.push(Tensor {
            name: e.name,
            dtype: e.dtype,
            shape: e.shape,
            offset: e.offset,
            bytes,
        });
    }
    let mut order: Vec<&Tensor<'a>> = tensors.iter().collect();
    order.sort_unstable_by_key(|t| (t.offset, t.bytes.len()));
    let mut cursor = table_end;
    let mut previous: Option<&Tensor<'a>> = None;
    for t in order {
        // The loop above checked that the tensor lies inside the body, so its offset fits in a usize.
        let start = usize::try_from(t.offset)
            .map_err(|_| ModelFileError::TensorOutOfBounds(t.name.to_owned()))?;
        if start < cursor {
            let first = previous.map_or_else(String::new, |p| p.name.to_owned());
            return Err(ModelFileError::TensorsOverlap { first, second: t.name.to_owned() });
        }
        check_zero(body, cursor, start)?;
        cursor = start + t.bytes.len();
        previous = Some(t);
    }
    check_zero(body, cursor, body.len())?;
    Ok(tensors)
}

fn check_zero(body: &[u8], from: usize, to: usize) -> Result<(), ModelFileError> {
    match body[from..to].iter().position(|&b| b != 0) {
        Some(i) => Err(ModelFileError::NonZeroPadding { at: (from + i) as u64 }),
        None => Ok(()),
    }
}
