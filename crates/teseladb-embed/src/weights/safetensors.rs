//! The reader of safetensors weights, over a borrowed byte slice (026 FR-016).
//!
//! A safetensors file is a u64 little-endian length, a JSON header of that length and the buffer of the tensors. The
//! header maps each tensor name to its type, its shape and its offsets in the buffer, and `__metadata__` to a map of
//! texts. The reader caps the length of the header before reading it, reads the JSON with `teseladb-json` and its
//! limits, and checks each tensor: a type it takes, a shape of at most eight sizes, a length equal to the shape times
//! the type, and offsets that lie in the buffer. Ordered by offset, the tensors follow one another with no overlap
//! and no gap and end where the buffer ends, as the format's own validation asks. Nothing of the file is executed, and
//! the tensors are views of the slice. Only the conversion and the importer use it; the node reads model files.

use std::fmt;

use super::format::{MAX_RANK, MAX_TENSORS, Shape};
use teseladb_json::{Limits, Value};

/// Longest header. The format's own reader stops at 100 MB; the headers of the pinned models are a few hundred KiB.
pub const MAX_HEADER_LEN: u64 = 16 << 20;
/// Nesting of the header: the object, an entry and its shape.
const MAX_JSON_DEPTH: usize = 3;
/// Key of the metadata.
const METADATA_KEY: &str = "__metadata__";
const FIELD_DTYPE: &str = "dtype";
const FIELD_SHAPE: &str = "shape";
const FIELD_OFFSETS: &str = "data_offsets";

/// Type of the elements of a safetensors tensor, among those the reader takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SafeDType {
    /// `BOOL`.
    Bool,
    /// `U8`.
    U8,
    /// `I8`.
    I8,
    /// `I16`.
    I16,
    /// `U16`.
    U16,
    /// `F16`, IEEE 754 binary16.
    F16,
    /// `BF16`, bfloat16.
    BF16,
    /// `I32`.
    I32,
    /// `U32`.
    U32,
    /// `F32`.
    F32,
    /// `I64`.
    I64,
    /// `U64`.
    U64,
    /// `F64`.
    F64,
}

impl SafeDType {
    /// Every type the reader takes.
    pub const ALL: [SafeDType; 13] = [
        SafeDType::Bool,
        SafeDType::U8,
        SafeDType::I8,
        SafeDType::I16,
        SafeDType::U16,
        SafeDType::F16,
        SafeDType::BF16,
        SafeDType::I32,
        SafeDType::U32,
        SafeDType::F32,
        SafeDType::I64,
        SafeDType::U64,
        SafeDType::F64,
    ];

    /// Its name in the header.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SafeDType::Bool => "BOOL",
            SafeDType::U8 => "U8",
            SafeDType::I8 => "I8",
            SafeDType::I16 => "I16",
            SafeDType::U16 => "U16",
            SafeDType::F16 => "F16",
            SafeDType::BF16 => "BF16",
            SafeDType::I32 => "I32",
            SafeDType::U32 => "U32",
            SafeDType::F32 => "F32",
            SafeDType::I64 => "I64",
            SafeDType::U64 => "U64",
            SafeDType::F64 => "F64",
        }
    }

    /// The type of a name, if the reader takes it.
    #[must_use]
    pub fn from_name(name: &str) -> Option<SafeDType> {
        SafeDType::ALL.into_iter().find(|t| t.name() == name)
    }

    /// Bytes of one element.
    #[must_use]
    pub const fn size(self) -> usize {
        match self {
            SafeDType::Bool | SafeDType::U8 | SafeDType::I8 => 1,
            SafeDType::I16 | SafeDType::U16 | SafeDType::F16 | SafeDType::BF16 => 2,
            SafeDType::I32 | SafeDType::U32 | SafeDType::F32 => 4,
            SafeDType::I64 | SafeDType::U64 | SafeDType::F64 => 8,
        }
    }
}

/// Why a safetensors file is rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SafetensorsError {
    /// The file is shorter than the length of its header.
    Truncated,
    /// The header is longer than [`MAX_HEADER_LEN`].
    HeaderTooLong {
        /// Declared length.
        len: u64,
    },
    /// The header runs past the file.
    HeaderOutOfBounds,
    /// The header does not start with `{`, or its JSON is not an object.
    HeaderNotObject,
    /// The header is not JSON within the limits.
    Json(teseladb_json::Error),
    /// More tensors than the limit of a model file.
    TooManyTensors(usize),
    /// A tensor without a name.
    InvalidName,
    /// The entry of a tensor is not an object.
    EntryNotObject(String),
    /// The entry of a tensor lacks a field.
    MissingField {
        /// The tensor.
        tensor: String,
        /// The field.
        field: &'static str,
    },
    /// The entry of a tensor has a field the format does not have.
    UnknownField {
        /// The tensor.
        tensor: String,
        /// The field.
        field: String,
    },
    /// A type the reader does not take.
    UnsupportedType {
        /// The tensor.
        tensor: String,
        /// The type as the header writes it.
        dtype: String,
    },
    /// A shape that is not a list of at most eight sizes.
    InvalidShape(String),
    /// Offsets that are not two sizes in order.
    InvalidOffsets(String),
    /// The length of the offsets is not the shape times the type.
    LengthMismatch(String),
    /// A tensor past the end of the buffer.
    OutOfBounds(String),
    /// A tensor that starts before the previous one ends.
    Overlap {
        /// The tensor that starts first.
        first: String,
        /// The tensor that starts inside it.
        second: String,
    },
    /// Bytes between the previous tensor and this one.
    Gap(String),
    /// Bytes of the buffer after the last tensor.
    IncompleteBuffer {
        /// Where the last tensor ends.
        end: u64,
        /// Length of the buffer.
        len: u64,
    },
    /// `__metadata__` is not a map of texts.
    InvalidMetadata,
}

impl fmt::Display for SafetensorsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SafetensorsError::Truncated => {
                f.write_str("safetensors file cut before the length of its header")
            }
            SafetensorsError::HeaderTooLong { len } => {
                write!(f, "safetensors header of {len} bytes, over its cap")
            }
            SafetensorsError::HeaderOutOfBounds => {
                f.write_str("the safetensors header runs past the file")
            }
            SafetensorsError::HeaderNotObject => {
                f.write_str("the safetensors header is not a JSON object")
            }
            SafetensorsError::Json(e) => write!(f, "safetensors header: {e:?}"),
            SafetensorsError::TooManyTensors(n) => write!(f, "{n} tensors, over the limit"),
            SafetensorsError::InvalidName => f.write_str("a tensor without a name"),
            SafetensorsError::EntryNotObject(t) => {
                write!(f, "the entry of tensor {t} is not an object")
            }
            SafetensorsError::MissingField { tensor, field } => {
                write!(f, "tensor {tensor} lacks {field}")
            }
            SafetensorsError::UnknownField { tensor, field } => {
                write!(f, "tensor {tensor} has an unknown field {field}")
            }
            SafetensorsError::UnsupportedType { tensor, dtype } => {
                write!(f, "tensor {tensor} has type {dtype}, which is not taken")
            }
            SafetensorsError::InvalidShape(t) => write!(f, "tensor {t} has an invalid shape"),
            SafetensorsError::InvalidOffsets(t) => write!(f, "tensor {t} has invalid offsets"),
            SafetensorsError::LengthMismatch(t) => {
                write!(f, "the offsets of tensor {t} do not match its shape")
            }
            SafetensorsError::OutOfBounds(t) => write!(f, "tensor {t} runs past the buffer"),
            SafetensorsError::Overlap { first, second } => {
                write!(f, "tensors {first} and {second} overlap")
            }
            SafetensorsError::Gap(t) => write!(f, "bytes before tensor {t} belong to no tensor"),
            SafetensorsError::IncompleteBuffer { end, len } => {
                write!(f, "the tensors end at {end} and the buffer has {len} bytes")
            }
            SafetensorsError::InvalidMetadata => f.write_str("__metadata__ is not a map of texts"),
        }
    }
}

impl std::error::Error for SafetensorsError {}

/// A tensor of a safetensors file, as a view of its bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeTensor<'a> {
    name: String,
    dtype: SafeDType,
    shape: Shape,
    /// Offset of its first byte in the buffer.
    offset: usize,
    bytes: &'a [u8],
}

impl<'a> SafeTensor<'a> {
    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Type of its elements.
    #[must_use]
    pub fn dtype(&self) -> SafeDType {
        self.dtype
    }

    /// Its shape.
    #[must_use]
    pub fn shape(&self) -> &Shape {
        &self.shape
    }

    /// Its bytes, little-endian, as they are in the file.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

/// A safetensors file that passed every check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeTensors<'a> {
    tensors: Vec<SafeTensor<'a>>,
    metadata: Vec<(String, String)>,
}

impl<'a> SafeTensors<'a> {
    /// Reads and checks a safetensors file.
    ///
    /// # Errors
    ///
    /// The first reason the file is rejected for, see [`SafetensorsError`].
    pub fn parse(data: &'a [u8]) -> Result<SafeTensors<'a>, SafetensorsError> {
        let (len, rest) = data.split_first_chunk::<8>().ok_or(SafetensorsError::Truncated)?;
        let header_len = u64::from_le_bytes(*len);
        if header_len > MAX_HEADER_LEN {
            return Err(SafetensorsError::HeaderTooLong { len: header_len });
        }
        let header_len =
            usize::try_from(header_len).map_err(|_| SafetensorsError::HeaderOutOfBounds)?;
        let header = rest.get(..header_len).ok_or(SafetensorsError::HeaderOutOfBounds)?;
        let buffer = &rest[header_len..];
        if header.first() != Some(&b'{') {
            return Err(SafetensorsError::HeaderNotObject);
        }
        let limits = Limits { max_depth: MAX_JSON_DEPTH, max_size: header_len };
        let json = teseladb_json::parse_with(header, limits).map_err(SafetensorsError::Json)?;
        let object = json.as_object().ok_or(SafetensorsError::HeaderNotObject)?;
        if object.len() > MAX_TENSORS as usize + 1 {
            return Err(SafetensorsError::TooManyTensors(object.len()));
        }
        let mut tensors = Vec::with_capacity(object.len());
        let mut metadata = Vec::new();
        for (key, value) in object.iter() {
            if key == METADATA_KEY {
                metadata = read_metadata(value)?;
            } else {
                tensors.push(read_entry(key, value, buffer)?);
            }
        }
        check_contiguous(&tensors, buffer.len())?;
        Ok(SafeTensors { tensors, metadata })
    }

    /// The tensors, in the order of the header.
    #[must_use]
    pub fn tensors(&self) -> &[SafeTensor<'a>] {
        &self.tensors
    }

    /// The tensor of a name.
    #[must_use]
    pub fn tensor(&self, name: &str) -> Option<&SafeTensor<'a>> {
        self.tensors.iter().find(|t| t.name == name)
    }

    /// The pairs of `__metadata__`, in the order of the header.
    #[must_use]
    pub fn metadata(&self) -> &[(String, String)] {
        &self.metadata
    }
}

fn read_metadata(value: &Value) -> Result<Vec<(String, String)>, SafetensorsError> {
    let object = value.as_object().ok_or(SafetensorsError::InvalidMetadata)?;
    object
        .iter()
        .map(|(k, v)| {
            v.as_str()
                .map(|s| (k.to_owned(), s.to_owned()))
                .ok_or(SafetensorsError::InvalidMetadata)
        })
        .collect()
}

fn size(value: &Value) -> Option<u64> {
    value.as_u64()
}

fn read_entry<'a>(
    name: &str,
    value: &Value,
    buffer: &'a [u8],
) -> Result<SafeTensor<'a>, SafetensorsError> {
    if name.is_empty() {
        return Err(SafetensorsError::InvalidName);
    }
    let entry =
        value.as_object().ok_or_else(|| SafetensorsError::EntryNotObject(name.to_owned()))?;
    if let Some((field, _)) =
        entry.iter().find(|(k, _)| ![FIELD_DTYPE, FIELD_SHAPE, FIELD_OFFSETS].contains(k))
    {
        return Err(SafetensorsError::UnknownField {
            tensor: name.to_owned(),
            field: field.to_owned(),
        });
    }
    let field = |field: &'static str| {
        entry
            .get(field)
            .ok_or_else(|| SafetensorsError::MissingField { tensor: name.to_owned(), field })
    };
    let dtype_value = field(FIELD_DTYPE)?;
    let shape_value = field(FIELD_SHAPE)?;
    let offsets_value = field(FIELD_OFFSETS)?;
    let dtype = dtype_value.as_str().and_then(SafeDType::from_name).ok_or_else(|| {
        let dtype = dtype_value.as_str().map_or_else(|| format!("{dtype_value:?}"), str::to_owned);
        SafetensorsError::UnsupportedType { tensor: name.to_owned(), dtype }
    })?;
    let invalid_shape = || SafetensorsError::InvalidShape(name.to_owned());
    let dims = shape_value.as_array().ok_or_else(invalid_shape)?;
    if dims.len() > MAX_RANK {
        return Err(invalid_shape());
    }
    let mut all = [0u64; MAX_RANK];
    for (slot, d) in all.iter_mut().zip(dims) {
        *slot = size(d).ok_or_else(invalid_shape)?;
    }
    let shape = Shape::new(&all[..dims.len()]).ok_or_else(invalid_shape)?;
    let invalid_offsets = || SafetensorsError::InvalidOffsets(name.to_owned());
    let (begin, end) = match offsets_value.as_array() {
        Some([b, e]) => {
            (size(b).ok_or_else(invalid_offsets)?, size(e).ok_or_else(invalid_offsets)?)
        }
        _ => return Err(invalid_offsets()),
    };
    if end < begin {
        return Err(invalid_offsets());
    }
    if shape.byte_len(dtype.size()) != Some(end - begin) {
        return Err(SafetensorsError::LengthMismatch(name.to_owned()));
    }
    let out_of_bounds = || SafetensorsError::OutOfBounds(name.to_owned());
    let offset = usize::try_from(begin).map_err(|_| out_of_bounds())?;
    let bytes =
        usize::try_from(end).ok().and_then(|e| buffer.get(offset..e)).ok_or_else(out_of_bounds)?;
    Ok(SafeTensor { name: name.to_owned(), dtype, shape, offset, bytes })
}

/// Ordered by offset, each tensor starts where the previous ends and the last ends with the buffer.
fn check_contiguous(tensors: &[SafeTensor<'_>], buffer_len: usize) -> Result<(), SafetensorsError> {
    let mut order: Vec<(usize, usize, &str)> =
        tensors.iter().map(|t| (t.offset, t.bytes.len(), t.name.as_str())).collect();
    order.sort_unstable();
    let mut cursor = 0usize;
    let mut previous = "";
    for (offset, len, name) in order {
        if offset < cursor {
            return Err(SafetensorsError::Overlap {
                first: previous.to_owned(),
                second: name.to_owned(),
            });
        }
        if offset > cursor {
            return Err(SafetensorsError::Gap(name.to_owned()));
        }
        cursor = offset + len;
        previous = name;
    }
    if cursor != buffer_len {
        return Err(SafetensorsError::IncompleteBuffer {
            end: cursor as u64,
            len: buffer_len as u64,
        });
    }
    Ok(())
}
