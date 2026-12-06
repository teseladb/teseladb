//! What the reader and the writer of the model file share (`contracts/model-catalog.md`): the sizes and limits of the
//! format, the tensor types, the shape of a tensor and a little-endian cursor over borrowed bytes.
//!
//! The file is a 40-byte header, the descriptor, the graph section, the tensor table, the tensors and the SHA-256 of
//! every byte before it. The header holds, in this order and little-endian: the magic `TSLMODEL`, the format version
//! (u32), the number of tensors (u32), the length of the descriptor (u64), the length of the graph section (u64) and
//! the length of the whole file (u64). A table entry is the name (u16 length and UTF-8), the type (u8), the rank (u8),
//! one u64 per dimension, the offset from the start of the file (u64, a multiple of 64) and the length in bytes (u64).
//! The bytes between the end of the table and the digest that no tensor covers are zero.

/// The magic the file starts with.
pub const MAGIC: [u8; 8] = *b"TSLMODEL";
/// The version of the format this reader and this writer speak.
pub const FORMAT_VERSION: u32 = 1;
/// Length of the header.
pub const HEADER_LEN: usize = 40;
/// Length of the closing SHA-256.
pub const DIGEST_LEN: usize = 32;
/// Alignment of the offset of every tensor, from the start of the file.
pub const TENSOR_ALIGN: u64 = 64;
/// Largest model file (`contracts/model-catalog.md`, «Límites»).
pub const MAX_FILE_LEN: u64 = 4 << 30;
/// Largest descriptor. The contract gives no figure; a descriptor is a few hundred bytes of fields and texts.
pub const MAX_DESCRIPTOR_LEN: u64 = 1 << 20;
/// Largest graph section (`contracts/graph-runtime.md`, «Límites»).
pub const MAX_GRAPH_LEN: u64 = 64 << 20;
/// Most tensors in a file (`contracts/graph-runtime.md`, «Límites»).
pub const MAX_TENSORS: u32 = 100_000;
/// Most dimensions of a tensor (`contracts/graph-runtime.md`, «Límites»).
pub const MAX_RANK: usize = 8;
/// Most dimensions of the output of a model (`contracts/model-catalog.md`, «Límites»).
pub const MAX_DIMENSIONS: u32 = 4096;
/// Most terms of the vocabulary of a graph model (`contracts/encoder.md`, «Límites»). A sparse model gives one weight
/// per term, so its dimensions are its vocabulary and this is their limit (`data-model.md` §1).
pub const MAX_GRAPH_VOCABULARY: u32 = 300_000;
/// Longest tensor name, in bytes.
pub const MAX_TENSOR_NAME_LEN: usize = 1024;

pub(crate) const AT_VERSION: usize = 8;
pub(crate) const AT_TENSOR_COUNT: usize = 12;
pub(crate) const AT_DESCRIPTOR_LEN: usize = 16;
pub(crate) const AT_GRAPH_LEN: usize = 24;
pub(crate) const AT_TOTAL_LEN: usize = 32;

/// The smallest table entry: name length, a name of one byte, type, rank, offset and length.
pub(crate) const MIN_TABLE_ENTRY: usize = 2 + 1 + 1 + 1 + 8 + 8;

/// Type of the elements of a tensor, with its code in the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DType {
    /// One byte, 0 or 1.
    Bool,
    /// Signed 8-bit integer.
    I8,
    /// Unsigned 8-bit integer.
    U8,
    /// Signed 16-bit integer.
    I16,
    /// Unsigned 16-bit integer.
    U16,
    /// Signed 32-bit integer.
    I32,
    /// Unsigned 32-bit integer.
    U32,
    /// Signed 64-bit integer.
    I64,
    /// Unsigned 64-bit integer.
    U64,
    /// IEEE 754 binary32.
    F32,
    /// IEEE 754 binary64.
    F64,
}

impl DType {
    /// Every type, in the order of its code.
    pub const ALL: [DType; 11] = [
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

    /// Code of the type in the table.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            DType::Bool => 0,
            DType::I8 => 1,
            DType::U8 => 2,
            DType::I16 => 3,
            DType::U16 => 4,
            DType::I32 => 5,
            DType::U32 => 6,
            DType::I64 => 7,
            DType::U64 => 8,
            DType::F32 => 9,
            DType::F64 => 10,
        }
    }

    /// The type of a code, if the format has it.
    #[must_use]
    pub fn from_code(code: u8) -> Option<DType> {
        DType::ALL.into_iter().find(|t| t.code() == code)
    }

    /// Bytes of one element.
    #[must_use]
    pub const fn size(self) -> usize {
        match self {
            DType::Bool | DType::I8 | DType::U8 => 1,
            DType::I16 | DType::U16 => 2,
            DType::I32 | DType::U32 | DType::F32 => 4,
            DType::I64 | DType::U64 | DType::F64 => 8,
        }
    }
}

/// Shape of a tensor: up to [`MAX_RANK`] dimensions, kept inline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    dims: [u64; MAX_RANK],
    rank: u8,
}

impl Shape {
    /// A shape from its dimensions, or `None` with more than [`MAX_RANK`].
    #[must_use]
    pub fn new(dims: &[u64]) -> Option<Shape> {
        if dims.len() > MAX_RANK {
            return None;
        }
        let mut all = [0u64; MAX_RANK];
        all[..dims.len()].copy_from_slice(dims);
        Some(Shape { dims: all, rank: u8::try_from(dims.len()).ok()? })
    }

    /// The dimensions.
    #[must_use]
    pub fn dims(&self) -> &[u64] {
        &self.dims[..usize::from(self.rank)]
    }

    /// Number of dimensions.
    #[must_use]
    pub fn rank(&self) -> usize {
        usize::from(self.rank)
    }

    /// Bytes of a tensor of this shape with elements of `elem_size` bytes, or `None` if it does not fit in a u64.
    /// A shape with a zero has no bytes, and its other dimensions still have to fit.
    #[must_use]
    pub fn byte_len(&self, elem_size: usize) -> Option<u64> {
        let size = u64::try_from(elem_size).ok()?;
        let product =
            self.dims().iter().filter(|&&d| d != 0).try_fold(size, |acc, &d| acc.checked_mul(d))?;
        Some(if self.dims().contains(&0) { 0 } else { product })
    }
}

/// Little-endian reading over borrowed bytes; every read is `None` past the end.
pub(crate) struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Cursor<'a> {
        Cursor { data, pos: 0 }
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }

    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub(crate) fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|b| b[0])
    }

    pub(crate) fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub(crate) fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    pub(crate) fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }
}

/// The u32 at a fixed place of the header, which the caller has checked is whole.
pub(crate) fn header_u32(header: &[u8; HEADER_LEN], at: usize) -> u32 {
    let mut b = [0u8; 4];
    b.copy_from_slice(&header[at..at + 4]);
    u32::from_le_bytes(b)
}

/// The u64 at a fixed place of the header, which the caller has checked is whole.
pub(crate) fn header_u64(header: &[u8; HEADER_LEN], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&header[at..at + 8]);
    u64::from_le_bytes(b)
}
