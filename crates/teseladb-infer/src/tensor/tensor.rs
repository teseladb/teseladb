// Origin: eb7fca8a6f3b4b311df371814f49c9c68dd1661efd1c8cf5d7fff9bef2335cde
// Origin: b8e02112bea5518c2530c83c5905af22ff117f009d49e548d1f9ad867c5fdcc7
// Origin: e65335df3931aa3e7302f60341706476c920dc122bb42627fcb662ec15ca2883
// Origin: 87bbd1716a3f5bb962f38d8c22ad6acb712a1ad672c7e002dad07e93f89a1f33
// Origin: 5eb14307d9fa4b3682dcd8426a1bb215bfb48116b132295a29b24a7d81da2983
//! Dense tensors (026 FR-117), from the original's tensor and the value that holds it.
//!
//! A tensor is an element type, a shape and its elements in row-major order. The elements are borrowed bytes (a
//! weight of a model file, which the tensor reads where it lies, never copied, as the original's tensor over a
//! buffer it does not own) or a buffer the tensor owns, reserved from the memory of its job ([`JobMemory`], the
//! original's allocator) and given back to it with [`Tensor::release`]. Borrowed bytes are checked when the tensor is
//! made: their length, their alignment to the element size and, for bools, that each byte is 0 or 1. The original has
//! no check of a bool byte; the format writes bools as 0 or 1, and the executor refuses a weight that does not.
//!
//! The crate has no unsafe code (FR-130): a borrowed tensor's typed slice ([`Tensor::as_slice`]) is the view of its
//! bytes that `teseladb-infer-math` gives ([`teseladb_infer_math::plain::view`]), read in place, so a kernel reads a
//! weight of the file as it reads any tensor. Bytes the preparation finds not aligned are copied once into a buffer the
//! prepared model owns. An owned tensor is a typed slice of its buffer.

use std::fmt;

use super::dtype::{DataType, Element};
use super::shape::{ShapeError, TensorShape};

/// A tensor the executor refuses to make.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TensorError {
    /// The shape is refused.
    Shape(ShapeError),
    /// The size in bytes does not fit in memory.
    Overflow,
    /// The bytes or the elements do not match the shape.
    LengthMismatch {
        /// What the shape and the type ask for.
        expected: usize,
        /// What was given.
        actual: usize,
    },
    /// Borrowed bytes not aligned to the element size.
    Misaligned {
        /// The alignment asked for.
        align: usize,
    },
    /// An offset past the borrowed bytes.
    OffsetOutOfRange {
        /// The offset.
        offset: usize,
        /// Length of the bytes.
        len: usize,
    },
    /// A byte of a bool tensor that is neither 0 nor 1.
    InvalidBool {
        /// Index of the element.
        index: usize,
    },
    /// The memory of the job does not hold the tensor.
    OutOfMemory {
        /// Bytes asked for.
        requested: usize,
        /// Bytes left.
        available: usize,
    },
    /// The element type asked for is not the tensor's.
    TypeMismatch {
        /// Type asked for.
        expected: DataType,
        /// Type of the tensor.
        actual: DataType,
    },
    /// A slice to write asked of a tensor over borrowed bytes, or a typed slice of borrowed bytes the CPU cannot read in
    /// place.
    Borrowed,
    /// An element past the end of the tensor.
    IndexOutOfRange {
        /// The index.
        index: usize,
        /// Number of elements.
        len: usize,
    },
}

impl fmt::Display for TensorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TensorError::Shape(e) => write!(f, "{e}"),
            TensorError::Overflow => f.write_str("the size in bytes of the tensor overflows"),
            TensorError::LengthMismatch { expected, actual } => {
                write!(f, "the tensor needs {expected} and has {actual}")
            }
            TensorError::Misaligned { align } => write!(f, "tensor bytes not aligned to {align}"),
            TensorError::OffsetOutOfRange { offset, len } => {
                write!(f, "offset {offset} past the {len} bytes of the buffer")
            }
            TensorError::InvalidBool { index } => {
                write!(f, "bool element {index} is neither 0 nor 1")
            }
            TensorError::OutOfMemory { requested, available } => {
                write!(f, "the job has {available} bytes left and the tensor needs {requested}")
            }
            TensorError::TypeMismatch { expected, actual } => {
                write!(f, "a tensor of {actual} read as {expected}")
            }
            TensorError::Borrowed => {
                f.write_str("the borrowed bytes of the tensor cannot be viewed as that slice")
            }
            TensorError::IndexOutOfRange { index, len } => {
                write!(f, "element {index} of a tensor of {len}")
            }
        }
    }
}

impl std::error::Error for TensorError {}

impl From<ShapeError> for TensorError {
    fn from(e: ShapeError) -> TensorError {
        match e {
            ShapeError::Overflow => TensorError::Overflow,
            ShapeError::RankTooLarge { .. } | ShapeError::NegativeDim { .. } => {
                TensorError::Shape(e)
            }
        }
    }
}

/// The memory a job has for its tensors (`contracts/graph-runtime.md`, «Ejecución»): a limit in bytes and what is
/// reserved. A tensor that does not fit fails before it reserves anything. It keeps the statistics of the original's
/// arena (`AllocatorStats`): the reservations of one byte or more, the most bytes reserved at once and the largest
/// reservation.
#[derive(Debug)]
pub struct JobMemory {
    limit: usize,
    used: usize,
    allocations: u64,
    peak: usize,
    largest: usize,
}

impl JobMemory {
    /// Memory of `limit` bytes, none reserved.
    #[must_use]
    pub fn new(limit: usize) -> JobMemory {
        JobMemory { limit, used: 0, allocations: 0, peak: 0, largest: 0 }
    }

    /// The limit in bytes.
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Bytes reserved.
    #[must_use]
    pub fn used(&self) -> usize {
        self.used
    }

    /// Reservations of one byte or more so far.
    #[must_use]
    pub fn allocations(&self) -> u64 {
        self.allocations
    }

    /// The most bytes reserved at once so far.
    #[must_use]
    pub fn peak(&self) -> usize {
        self.peak
    }

    /// The largest reservation so far.
    #[must_use]
    pub fn largest(&self) -> usize {
        self.largest
    }

    /// Bytes left.
    #[must_use]
    pub fn available(&self) -> usize {
        self.limit - self.used
    }

    /// Reserves `bytes`.
    ///
    /// # Errors
    ///
    /// [`TensorError::OutOfMemory`] if they do not fit; nothing is reserved then.
    pub fn reserve(&mut self, bytes: usize) -> Result<(), TensorError> {
        self.check(bytes)?;
        if bytes > 0 {
            self.used += bytes;
            self.allocations += 1;
            self.peak = self.peak.max(self.used);
            self.largest = self.largest.max(bytes);
        }
        Ok(())
    }

    /// Whether `bytes` fit, without reserving them.
    ///
    /// # Errors
    ///
    /// [`TensorError::OutOfMemory`] if they do not.
    pub fn check(&self, bytes: usize) -> Result<(), TensorError> {
        if bytes > self.available() {
            return Err(TensorError::OutOfMemory { requested: bytes, available: self.available() });
        }
        Ok(())
    }

    /// Gives back `bytes` reserved before.
    pub fn release(&mut self, bytes: usize) {
        self.used = self.used.saturating_sub(bytes);
    }
}

/// The elements of an owned tensor, typed.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub enum Buffer {
    /// Bools.
    Bool(Vec<bool>),
    /// Signed bytes.
    I8(Vec<i8>),
    /// Bytes.
    U8(Vec<u8>),
    /// Signed 16-bit integers.
    I16(Vec<i16>),
    /// 16-bit integers.
    U16(Vec<u16>),
    /// Signed 32-bit integers.
    I32(Vec<i32>),
    /// 32-bit integers.
    U32(Vec<u32>),
    /// Signed 64-bit integers.
    I64(Vec<i64>),
    /// 64-bit integers.
    U64(Vec<u64>),
    /// binary32.
    F32(Vec<f32>),
    /// binary64.
    F64(Vec<f64>),
}

impl Buffer {
    fn zeroed(dtype: DataType, len: usize) -> Buffer {
        match dtype {
            DataType::Bool => Buffer::Bool(vec![false; len]),
            DataType::I8 => Buffer::I8(vec![0; len]),
            DataType::U8 => Buffer::U8(vec![0; len]),
            DataType::I16 => Buffer::I16(vec![0; len]),
            DataType::U16 => Buffer::U16(vec![0; len]),
            DataType::I32 => Buffer::I32(vec![0; len]),
            DataType::U32 => Buffer::U32(vec![0; len]),
            DataType::I64 => Buffer::I64(vec![0; len]),
            DataType::U64 => Buffer::U64(vec![0; len]),
            DataType::F32 => Buffer::F32(vec![0.0; len]),
            DataType::F64 => Buffer::F64(vec![0.0; len]),
        }
    }

    /// Its elements as bytes, where they lie.
    fn bytes(&self) -> &[u8] {
        use teseladb_infer_math::plain::bytes_of;
        match self {
            Buffer::Bool(v) => bytes_of(v),
            Buffer::I8(v) => bytes_of(v),
            Buffer::U8(v) => v,
            Buffer::I16(v) => bytes_of(v),
            Buffer::U16(v) => bytes_of(v),
            Buffer::I32(v) => bytes_of(v),
            Buffer::U32(v) => bytes_of(v),
            Buffer::I64(v) => bytes_of(v),
            Buffer::U64(v) => bytes_of(v),
            Buffer::F32(v) => bytes_of(v),
            Buffer::F64(v) => bytes_of(v),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Data<'a> {
    Borrowed(&'a [u8]),
    Owned(Buffer),
}

/// A dense tensor.
#[derive(Clone, Debug, PartialEq)]
pub struct Tensor<'a> {
    dtype: DataType,
    shape: TensorShape,
    len: usize,
    data: Data<'a>,
}

/// Number of elements and bytes of a tensor of `dtype` and `shape`.
fn sizes(dtype: DataType, shape: &TensorShape) -> Result<(usize, usize), TensorError> {
    let len = shape.size()?;
    let bytes = len
        .checked_mul(dtype.size())
        .filter(|&b| b <= isize::MAX as usize)
        .ok_or(TensorError::Overflow)?;
    Ok((len, bytes))
}

impl<'a> Tensor<'a> {
    /// A tensor over `bytes`, which hold its elements little-endian and in row-major order, aligned to the element
    /// size. The bytes are not copied.
    ///
    /// # Errors
    ///
    /// [`TensorError::Overflow`], [`TensorError::LengthMismatch`], [`TensorError::Misaligned`] and
    /// [`TensorError::InvalidBool`].
    pub fn borrowed(
        dtype: DataType,
        shape: TensorShape,
        bytes: &'a [u8],
    ) -> Result<Tensor<'a>, TensorError> {
        let (len, size) = sizes(dtype, &shape)?;
        if bytes.len() != size {
            return Err(TensorError::LengthMismatch { expected: size, actual: bytes.len() });
        }
        if size > 0 && !(bytes.as_ptr() as usize).is_multiple_of(dtype.size()) {
            return Err(TensorError::Misaligned { align: dtype.size() });
        }
        if dtype == DataType::Bool
            && let Some(index) = bytes.iter().position(|&b| b > 1)
        {
            return Err(TensorError::InvalidBool { index });
        }
        Ok(Tensor { dtype, shape, len, data: Data::Borrowed(bytes) })
    }

    /// A tensor over the bytes of `buffer` from `offset` on, as many as its shape asks for.
    ///
    /// # Errors
    ///
    /// [`TensorError::OffsetOutOfRange`] when the tensor does not fit in the buffer from `offset`, and the errors of
    /// [`Tensor::borrowed`].
    pub fn borrowed_at(
        dtype: DataType,
        shape: TensorShape,
        buffer: &'a [u8],
        offset: usize,
    ) -> Result<Tensor<'a>, TensorError> {
        let (_, size) = sizes(dtype, &shape)?;
        let bytes = offset
            .checked_add(size)
            .and_then(|end| buffer.get(offset..end))
            .ok_or(TensorError::OffsetOutOfRange { offset, len: buffer.len() })?;
        Tensor::borrowed(dtype, shape, bytes)
    }

    /// The bytes of a tensor over borrowed bytes, `None` for an owned one.
    #[must_use]
    pub fn borrowed_bytes(&self) -> Option<&'a [u8]> {
        match self.data {
            Data::Borrowed(b) => Some(b),
            Data::Owned(_) => None,
        }
    }

    /// The bytes of a tensor that owns its elements, where they lie; `None` for one over borrowed bytes.
    #[must_use]
    pub fn owned_bytes(&self) -> Option<&[u8]> {
        match &self.data {
            Data::Borrowed(_) => None,
            Data::Owned(buffer) => Some(buffer.bytes()),
        }
    }
}

impl Tensor<'static> {
    /// A tensor of zeros, reserved from `memory`.
    ///
    /// # Errors
    ///
    /// [`TensorError::Overflow`] and [`TensorError::OutOfMemory`]; nothing is reserved then.
    pub fn zeroed(
        dtype: DataType,
        shape: TensorShape,
        memory: &mut JobMemory,
    ) -> Result<Tensor<'static>, TensorError> {
        let (len, size) = sizes(dtype, &shape)?;
        memory.reserve(size)?;
        Ok(Tensor { dtype, shape, len, data: Data::Owned(Buffer::zeroed(dtype, len)) })
    }

    /// A tensor with `values`, reserved from `memory`.
    ///
    /// # Errors
    ///
    /// [`TensorError::LengthMismatch`] when the values are not as many as the shape's elements, and the errors of
    /// [`Tensor::zeroed`]; nothing is reserved then.
    pub fn from_vec<T: Element>(
        shape: TensorShape,
        values: Vec<T>,
        memory: &mut JobMemory,
    ) -> Result<Tensor<'static>, TensorError> {
        let (len, size) = sizes(T::DATA_TYPE, &shape)?;
        if values.len() != len {
            return Err(TensorError::LengthMismatch { expected: len, actual: values.len() });
        }
        memory.reserve(size)?;
        Ok(Tensor { dtype: T::DATA_TYPE, shape, len, data: Data::Owned(T::wrap(values)) })
    }
}

impl Tensor<'_> {
    /// The element type.
    #[must_use]
    pub fn dtype(&self) -> DataType {
        self.dtype
    }

    /// The shape.
    #[must_use]
    pub fn shape(&self) -> &TensorShape {
        &self.shape
    }

    /// Number of elements.
    #[must_use]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the tensor has no elements.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Size of the elements in bytes.
    #[must_use]
    pub fn size_in_bytes(&self) -> usize {
        self.len * self.dtype.size()
    }

    /// Whether the tensor owns its buffer, reserved from the memory of a job.
    #[must_use]
    pub fn owns_buffer(&self) -> bool {
        matches!(self.data, Data::Owned(_))
    }

    /// Gives the buffer of an owned tensor back to `memory`; a borrowed tensor has nothing to give back.
    pub fn release(self, memory: &mut JobMemory) {
        if self.owns_buffer() {
            memory.release(self.size_in_bytes());
        }
    }

    fn check_type<T: Element>(&self) -> Result<(), TensorError> {
        if T::DATA_TYPE == self.dtype {
            Ok(())
        } else {
            Err(TensorError::TypeMismatch { expected: T::DATA_TYPE, actual: self.dtype })
        }
    }

    /// The elements, read where they lie: an owned tensor's buffer, or the borrowed bytes viewed as the element type
    /// ([`teseladb_infer_math::plain::view`]), which [`Tensor::borrowed`] checked to be aligned and whole.
    ///
    /// # Errors
    ///
    /// [`TensorError::TypeMismatch`] for another type, and [`TensorError::Borrowed`] for borrowed bytes the CPU cannot
    /// read in place (a big-endian one).
    pub fn as_slice<T: Element>(&self) -> Result<&[T], TensorError> {
        self.check_type::<T>()?;
        match &self.data {
            Data::Owned(buffer) => T::view(buffer).ok_or(TensorError::Borrowed),
            Data::Borrowed(bytes) => {
                teseladb_infer_math::plain::view::<T>(bytes).ok_or(TensorError::Borrowed)
            }
        }
    }

    /// The elements of an owned tensor, to write.
    ///
    /// # Errors
    ///
    /// [`TensorError::TypeMismatch`] for another type and [`TensorError::Borrowed`] for a tensor over borrowed bytes,
    /// which are the model file's and never written.
    pub fn as_mut_slice<T: Element>(&mut self) -> Result<&mut [T], TensorError> {
        self.check_type::<T>()?;
        match &mut self.data {
            Data::Owned(buffer) => T::view_mut(buffer).ok_or(TensorError::Borrowed),
            Data::Borrowed(_) => Err(TensorError::Borrowed),
        }
    }

    /// The element at `index` in row-major order.
    ///
    /// # Errors
    ///
    /// [`TensorError::TypeMismatch`] and [`TensorError::IndexOutOfRange`].
    pub fn get<T: Element>(&self, index: usize) -> Result<T, TensorError> {
        self.check_type::<T>()?;
        if index >= self.len {
            return Err(TensorError::IndexOutOfRange { index, len: self.len });
        }
        match &self.data {
            Data::Borrowed(bytes) => {
                let size = self.dtype.size();
                Ok(T::read_le(&bytes[index * size..(index + 1) * size]))
            }
            Data::Owned(buffer) => T::view(buffer).map(|v| v[index]).ok_or(TensorError::Borrowed),
        }
    }

    /// The elements, copied.
    ///
    /// # Errors
    ///
    /// [`TensorError::TypeMismatch`].
    pub fn to_vec<T: Element>(&self) -> Result<Vec<T>, TensorError> {
        self.check_type::<T>()?;
        match &self.data {
            Data::Borrowed(bytes) => {
                Ok(bytes.chunks_exact(self.dtype.size()).map(T::read_le).collect())
            }
            Data::Owned(buffer) => T::view(buffer).map(<[T]>::to_vec).ok_or(TensorError::Borrowed),
        }
    }
}
