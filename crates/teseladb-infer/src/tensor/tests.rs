// Origin: 535e68e41812739feac57645eaddb6c6f4562014b07101f63dab690bfe2886b4
// Origin: dcefbb2c8d8811a96a9ed064f1773ea6a0fc362347c1091ba25d6a0429822bd7
// Origin: b50594a612fd9897b34606f5a12bbc56c5385148bb2e3d537af27522c2ccfdfb
//! Tests of element types, shapes, tensors and broadcasting (026 T207, FR-117).
//!
//! The tests of the original's tensor and tensor shape come first, translated one by one: a tensor over a buffer it
//! does not own, with and without an offset, for every element type the executor has; a tensor over the memory of a
//! job; an empty tensor; the text of a shape; a shape from part of a list; and the overflow of a shape and of a size in
//! bytes. The original's string tensor and strided tensor have no counterpart: strings are outside the executor's types
//! (`contracts/graph-runtime.md`, «Tipos») and its tensors are dense. Shapes over nine dimensions, which the original
//! copies, are refused here: the limit is eight. Of the original's data type tests, the one that names a tensor type
//! in text is translated; the others are about sequences, maps, opaque types and 16-bit floats, which the executor
//! does not have (the importer turns 16-bit floats into float32).

use super::broadcast::{broadcast_all, broadcast_shapes, broadcast_strides, broadcast_symbolic};
use super::dense::{JobMemory, Tensor, TensorError};
use super::dtype::{DataType, Element, UnsupportedType};
use super::shape::{Dim, MAX_RANK, ShapeError, SymbolicShape, TensorShape};

const ALIGN: usize = 64;

/// A buffer whose bytes from `ALIGN` on are aligned to `ALIGN`, so that a tensor can borrow a part of it.
struct Aligned {
    bytes: Vec<u8>,
    start: usize,
}

impl Aligned {
    fn new(len: usize) -> Aligned {
        let bytes = vec![0u8; len + ALIGN];
        let addr = bytes.as_ptr() as usize;
        let start = (ALIGN - addr % ALIGN) % ALIGN;
        Aligned { bytes, start }
    }

    fn slice(&self) -> &[u8] {
        &self.bytes[self.start..self.bytes.len() - ALIGN + self.start]
    }

    fn slice_mut(&mut self) -> &mut [u8] {
        let end = self.bytes.len() - ALIGN + self.start;
        &mut self.bytes[self.start..end]
    }
}

fn shape(dims: &[usize]) -> TensorShape {
    TensorShape::new(dims).unwrap()
}

// TensorShapeTest.

fn shape_with_vector(dims: &[usize]) {
    let s = TensorShape::new(dims).unwrap();
    assert_eq!(s.dims(), dims);
    let copy = s;
    assert_eq!(s, copy);
    let again = copy;
    assert_eq!(again, s);
}

#[test]
fn tensor_shape_various_sizes() {
    shape_with_vector(&[]);
    shape_with_vector(&[10]);
    shape_with_vector(&[10, 20]);
    shape_with_vector(&[10, 20, 30]);
    shape_with_vector(&[10, 20, 30, 40]);
    shape_with_vector(&[12, 23, 34, 45, 56, 67, 78, 89]);
    // The original copies nine and ten dimensions; the executor's limit is eight (`contracts/graph-runtime.md`).
    assert_eq!(
        TensorShape::new(&[12, 23, 34, 45, 56, 67, 78, 89, 90]),
        Err(ShapeError::RankTooLarge { rank: 9 })
    );
    let small = [1, 2, 3];
    let large = [1, 2, 3, 4, 5, 6, 7, 8];
    let mut s = shape(&small);
    assert_eq!(s.dims(), small);
    s = shape(&large);
    assert_eq!(s.dims(), large);
    s = shape(&small);
    assert_eq!(s.dims(), small);
}

#[test]
fn tensor_shape_from_existing_buffer() {
    let buffer = vec![12i64, 23, 34, 45, 56, 67, 78, 89];
    let s = TensorShape::from_i64(&buffer).unwrap();
    let copy = s;
    assert_eq!(s.rank(), buffer.len());
    assert_eq!(copy.rank(), buffer.len());
    assert_eq!(s, copy);
    let empty = TensorShape::scalar();
    let copy = empty;
    assert_eq!(copy, empty);
    assert_eq!(TensorShape::from_i64(&[2, -1]), Err(ShapeError::NegativeDim { dim: -1 }));
}

// TensorTest.

fn cpu_tensor_test<T: Element>(dims: &[usize], offset_elements: usize) {
    let s = shape(dims);
    let elem = T::DATA_TYPE.size();
    let num_bytes = (s.size().unwrap() + offset_elements) * elem;
    let buffer = Aligned::new(num_bytes);
    let data = buffer.slice();
    let t = Tensor::borrowed_at(T::DATA_TYPE, s, data, offset_elements * elem).unwrap();
    assert_eq!(t.shape().dims(), dims);
    assert_eq!(t.dtype(), T::DATA_TYPE);
    assert!(!t.owns_buffer());
    let first = t.borrowed_bytes().unwrap();
    assert_eq!(first.as_ptr(), data[offset_elements * elem..].as_ptr());
    assert_eq!(first.len(), s.size().unwrap() * elem);

    // The tensor that reserves its own buffer, from the memory of a job.
    if offset_elements == 0 {
        let mut memory = JobMemory::new(1 << 20);
        let new_t = Tensor::zeroed(T::DATA_TYPE, s, &mut memory).unwrap();
        assert!(new_t.owns_buffer());
        assert_eq!(new_t.shape().dims(), dims);
        assert_eq!(new_t.dtype(), T::DATA_TYPE);
        assert_eq!(memory.used(), s.size().unwrap() * elem);
        new_t.release(&mut memory);
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn tensor_cpu_float() {
    cpu_tensor_test::<f32>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_int32() {
    cpu_tensor_test::<i32>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_uint8() {
    cpu_tensor_test::<u8>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_uint16() {
    cpu_tensor_test::<u16>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_int16() {
    cpu_tensor_test::<i16>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_int64() {
    cpu_tensor_test::<i64>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_double() {
    cpu_tensor_test::<f64>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_uint32() {
    cpu_tensor_test::<u32>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_uint64() {
    cpu_tensor_test::<u64>(&[3, 2, 4], 0);
}

#[test]
fn tensor_cpu_float_offset() {
    cpu_tensor_test::<f32>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_int32_offset() {
    cpu_tensor_test::<i32>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_uint8_offset() {
    cpu_tensor_test::<u8>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_uint16_offset() {
    cpu_tensor_test::<u16>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_int16_offset() {
    cpu_tensor_test::<i16>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_int64_offset() {
    cpu_tensor_test::<i64>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_double_offset() {
    cpu_tensor_test::<f64>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_uint32_offset() {
    cpu_tensor_test::<u32>(&[3, 2, 4], 5);
}

#[test]
fn tensor_cpu_uint64_offset() {
    cpu_tensor_test::<u64>(&[3, 2, 4], 5);
}

#[test]
fn tensor_empty() {
    let t = Tensor::borrowed(DataType::F32, shape(&[1, 0]), &[]).unwrap();
    assert_eq!(t.shape().size().unwrap(), 0);
    assert_eq!(t.dtype(), DataType::F32);
    assert_eq!(t.borrowed_bytes().unwrap().len(), 0);
    let mut memory = JobMemory::new(0);
    let owned = Tensor::zeroed(DataType::F32, shape(&[1, 0]), &mut memory).unwrap();
    assert!(owned.as_slice::<f32>().unwrap().is_empty());
}

/// An empty weight's bytes may sit at an address of no alignment: its slice is still read, empty (the Transpose of an
/// empty weight read it so).
#[test]
fn an_empty_borrowed_tensor_at_any_address_reads_an_empty_slice() {
    let buffer = Aligned::new(8);
    let t = Tensor::borrowed(DataType::F32, shape(&[0, 3]), &buffer.slice()[1..1]).unwrap();
    assert_eq!(t.as_slice::<f32>().map(<[f32]>::len), Ok(0));
    assert_eq!(t.to_vec::<f32>(), Ok(Vec::new()));
}

#[test]
fn tensor_convert_to_string() {
    let s = shape(&[2, 3, 4]);
    assert_eq!(s.to_string(), "{2,3,4}");
    assert_eq!(format!("{s}"), "{2,3,4}");
}

#[test]
fn tensor_int64_ptr_constructor() {
    let dimensions = [2usize, 3, 4];
    let s = shape(&dimensions[..2]);
    assert_eq!(s.size().unwrap(), 6);
    assert_eq!(s.rank(), 2);
    assert_eq!(s.dims(), [2, 3]);
}

#[test]
fn tensor_size_overflow() {
    let big = usize::try_from(i64::MAX / 2).unwrap();
    assert_eq!(shape(&[big, 3]).size(), Err(ShapeError::Overflow));
    // The size in bytes overflows with four bytes an element.
    let s = shape(&[usize::MAX / 3]);
    let mut memory = JobMemory::new(usize::MAX);
    assert_eq!(Tensor::zeroed(DataType::F32, s, &mut memory).err(), Some(TensorError::Overflow));
    assert_eq!(memory.used(), 0);
    assert_eq!(Tensor::borrowed(DataType::F32, s, &[]).err(), Some(TensorError::Overflow));
}

// DataTypeTest.DataUtilsTest, the tensor part.

#[test]
fn data_type_names_a_tensor_type() {
    assert_eq!(DataType::U64.type_string(), "tensor(uint64)");
    assert_eq!(DataType::from_type_string("tensor(uint64)"), Some(DataType::U64));
    for t in DataType::ALL {
        assert_eq!(DataType::from_type_string(&t.type_string()), Some(t));
    }
    // 16-bit floats are converted by the importer; the executor has no such tensor.
    assert_eq!(DataType::from_type_string("tensor(bfloat16)"), None);
}

// The executor's own cases (026 T207).

#[test]
fn the_eleven_types_have_their_size_and_their_format_code() {
    let expected = [
        (DataType::Bool, 1, 9),
        (DataType::I8, 1, 3),
        (DataType::U8, 1, 2),
        (DataType::I16, 2, 5),
        (DataType::U16, 2, 4),
        (DataType::I32, 4, 6),
        (DataType::U32, 4, 12),
        (DataType::I64, 8, 7),
        (DataType::U64, 8, 13),
        (DataType::F32, 4, 1),
        (DataType::F64, 8, 11),
    ];
    assert_eq!(DataType::ALL.len(), expected.len());
    for (t, size, code) in expected {
        assert_eq!(t.size(), size, "{t:?}");
        assert_eq!(t.format_code(), code, "{t:?}");
        assert_eq!(DataType::from_format_code(code), Ok(t));
    }
    // String, 16-bit floats, complex numbers, 8-, 4- and 2-bit types, and codes the format does not define.
    for code in [0, 8, 10, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, -1] {
        assert_eq!(DataType::from_format_code(code), Err(UnsupportedType { code }));
    }
    assert!(UnsupportedType { code: 8 }.to_string().contains("string"));
}

#[test]
fn elements_read_from_little_endian_bytes() {
    assert_eq!(f32::read_le(&1.5f32.to_le_bytes()), 1.5);
    assert_eq!(i64::read_le(&(-3i64).to_le_bytes()), -3);
    assert!(bool::read_le(&[1]));
    assert!(!bool::read_le(&[0]));
}

#[test]
fn symbolic_shapes_keep_named_and_unknown_dimensions() {
    let s = SymbolicShape::new(vec![Dim::Param("batch".into()), Dim::Value(128), Dim::Unknown])
        .unwrap();
    assert_eq!(s.rank(), 3);
    assert!(!s.is_fixed());
    assert_eq!(s.to_string(), "{batch,128,?}");
    assert_eq!(s.fixed(), None);
    let bound = s.bind(&[("batch", 4)]);
    assert_eq!(bound.dims(), [Dim::Value(4), Dim::Value(128), Dim::Unknown]);
    let fixed = SymbolicShape::new(vec![Dim::Value(2), Dim::Value(3)]).unwrap();
    assert!(fixed.is_fixed());
    assert_eq!(fixed.fixed(), Some(shape(&[2, 3])));
    assert_eq!(
        SymbolicShape::new(vec![Dim::Value(1); MAX_RANK + 1]),
        Err(ShapeError::RankTooLarge { rank: MAX_RANK + 1 })
    );
}

#[test]
fn a_borrowed_tensor_must_be_aligned_and_of_its_length() {
    let buffer = Aligned::new(65);
    let data = &buffer.slice()[..64];
    let t = Tensor::borrowed(DataType::F32, shape(&[4, 4]), data).unwrap();
    assert_eq!(t.size_in_bytes(), 64);
    assert_eq!(t.borrowed_bytes().unwrap().as_ptr(), data.as_ptr());
    assert_eq!(
        Tensor::borrowed(DataType::F32, shape(&[4, 4]), &buffer.slice()[1..]).err(),
        Some(TensorError::Misaligned { align: 4 })
    );
    assert_eq!(
        Tensor::borrowed(DataType::F32, shape(&[4, 3]), data).err(),
        Some(TensorError::LengthMismatch { expected: 48, actual: 64 })
    );
    assert_eq!(
        Tensor::borrowed_at(DataType::F32, shape(&[4, 4]), data, 4).err(),
        Some(TensorError::OffsetOutOfRange { offset: 4, len: 64 })
    );
    // A byte of a bool tensor that is neither 0 nor 1.
    let mut buffer = Aligned::new(4);
    buffer.slice_mut()[2] = 2;
    assert_eq!(
        Tensor::borrowed(DataType::Bool, shape(&[4]), buffer.slice()).err(),
        Some(TensorError::InvalidBool { index: 2 })
    );
}

#[test]
fn a_borrowed_tensor_reads_its_elements_without_a_copy() {
    let mut buffer = Aligned::new(16);
    for (i, v) in [1.0f32, -2.0, 3.5, 4.25].iter().enumerate() {
        buffer.slice_mut()[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    let t = Tensor::borrowed(DataType::F32, shape(&[2, 2]), buffer.slice()).unwrap();
    assert_eq!(t.get::<f32>(2), Ok(3.5));
    assert_eq!(t.get::<f32>(4), Err(TensorError::IndexOutOfRange { index: 4, len: 4 }));
    assert_eq!(
        t.get::<i32>(0),
        Err(TensorError::TypeMismatch { expected: DataType::I32, actual: DataType::F32 })
    );
    assert_eq!(t.to_vec::<f32>(), Ok(vec![1.0, -2.0, 3.5, 4.25]));
    // The typed slice is the borrowed bytes themselves, read in place; they are never written.
    let slice = t.as_slice::<f32>().unwrap();
    assert_eq!(slice, [1.0, -2.0, 3.5, 4.25]);
    assert_eq!(slice.as_ptr().cast::<u8>(), buffer.slice().as_ptr());
    let mut t = t;
    assert_eq!(t.as_mut_slice::<f32>().err(), Some(TensorError::Borrowed));
}

#[test]
fn job_memory_is_reserved_and_given_back() {
    let mut memory = JobMemory::new(100);
    let a = Tensor::from_vec(shape(&[2, 3]), vec![1i64, 2, 3, 4, 5, 6], &mut memory).unwrap();
    assert_eq!(memory.used(), 48);
    assert_eq!(a.as_slice::<i64>().unwrap(), [1, 2, 3, 4, 5, 6]);
    assert_eq!(
        Tensor::zeroed(DataType::F64, shape(&[8]), &mut memory).err(),
        Some(TensorError::OutOfMemory { requested: 64, available: 52 })
    );
    assert_eq!(memory.used(), 48);
    let mut b = Tensor::zeroed(DataType::F32, shape(&[13]), &mut memory).unwrap();
    assert_eq!(memory.available(), 0);
    b.as_mut_slice::<f32>().unwrap()[12] = 7.0;
    assert_eq!(b.get::<f32>(12), Ok(7.0));
    b.release(&mut memory);
    a.release(&mut memory);
    assert_eq!(memory.used(), 0);
    assert_eq!(
        Tensor::from_vec(shape(&[4]), vec![1u8, 2, 3], &mut memory).err(),
        Some(TensorError::LengthMismatch { expected: 4, actual: 3 })
    );
    assert_eq!(memory.used(), 0);
}

#[test]
fn shapes_broadcast_as_the_format_says() {
    assert_eq!(broadcast_shapes(&shape(&[2, 3, 4, 5]), &shape(&[])), Ok(shape(&[2, 3, 4, 5])));
    assert_eq!(broadcast_shapes(&shape(&[2, 3, 4, 5]), &shape(&[5])), Ok(shape(&[2, 3, 4, 5])));
    assert_eq!(broadcast_shapes(&shape(&[4, 5]), &shape(&[2, 3, 4, 5])), Ok(shape(&[2, 3, 4, 5])));
    assert_eq!(
        broadcast_shapes(&shape(&[1, 4, 5]), &shape(&[2, 3, 1, 1])),
        Ok(shape(&[2, 3, 4, 5]))
    );
    assert_eq!(
        broadcast_shapes(&shape(&[3, 4, 5]), &shape(&[2, 1, 1, 1])),
        Ok(shape(&[2, 3, 4, 5]))
    );
    // A zero broadcasts against a one and stays a zero.
    assert_eq!(broadcast_shapes(&shape(&[0, 3]), &shape(&[1, 3])), Ok(shape(&[0, 3])));
    assert!(broadcast_shapes(&shape(&[2, 3]), &shape(&[3, 3])).is_err());
    assert!(broadcast_shapes(&shape(&[0]), &shape(&[2])).is_err());
    assert_eq!(broadcast_all(&[shape(&[3, 1]), shape(&[1, 4]), shape(&[4])]), Ok(shape(&[3, 4])));
    assert_eq!(broadcast_all(&[]), Ok(TensorShape::scalar()));
}

#[test]
fn broadcast_strides_repeat_the_broadcast_axes() {
    let out = shape(&[2, 3, 4]);
    assert_eq!(broadcast_strides(&shape(&[3, 1]), &out).unwrap(), [0, 1, 0]);
    assert_eq!(broadcast_strides(&shape(&[2, 3, 4]), &out).unwrap(), [12, 4, 1]);
    assert_eq!(broadcast_strides(&shape(&[]), &out).unwrap(), [0, 0, 0]);
    assert!(broadcast_strides(&shape(&[2, 4]), &out).is_err());
}

#[test]
fn symbolic_shapes_broadcast_and_keep_their_names() {
    let p = |s: &str| Dim::Param(s.into());
    let a = SymbolicShape::new(vec![p("batch"), p("seq"), Dim::Value(768)]).unwrap();
    let b = SymbolicShape::new(vec![Dim::Value(1), Dim::Value(768)]).unwrap();
    assert_eq!(broadcast_symbolic(&a, &b).unwrap(), a);
    let c = SymbolicShape::new(vec![p("batch"), Dim::Value(1), Dim::Value(1)]).unwrap();
    assert_eq!(broadcast_symbolic(&a, &c).unwrap(), a);
    // Two different names give a dimension that is not known before the data.
    let d = SymbolicShape::new(vec![p("other")]).unwrap();
    let e = SymbolicShape::new(vec![p("seq")]).unwrap();
    assert_eq!(broadcast_symbolic(&d, &e).unwrap().dims(), [Dim::Unknown]);
    // A name against a fixed dimension over one takes the fixed one.
    let f = SymbolicShape::new(vec![Dim::Value(4)]).unwrap();
    assert_eq!(broadcast_symbolic(&e, &f).unwrap().dims(), [Dim::Value(4)]);
    let g = SymbolicShape::new(vec![Dim::Value(3)]).unwrap();
    assert!(broadcast_symbolic(&f, &g).is_err());
}

/// An input of more axes than the output does not broadcast to it; a shape error becomes the error of a tensor or of
/// a broadcast; a rank past the limit from the format's dimensions is refused; a name with no binding stays.
#[test]
fn shapes_refuse_what_they_cannot_hold_and_keep_unbound_names() {
    use super::broadcast::BroadcastError;
    assert!(matches!(
        broadcast_strides(&shape(&[2, 3]), &shape(&[3])),
        Err(BroadcastError::Incompatible { axis_from_end: 1, .. })
    ));
    assert_eq!(TensorError::from(ShapeError::Overflow), TensorError::Overflow);
    let rank = ShapeError::RankTooLarge { rank: MAX_RANK + 1 };
    assert_eq!(TensorError::from(rank), TensorError::Shape(rank));
    assert_eq!(BroadcastError::from(rank), BroadcastError::Shape(rank));
    assert!(matches!(
        TensorShape::from_i64(&[1; MAX_RANK + 1]),
        Err(ShapeError::RankTooLarge { .. })
    ));
    let named = SymbolicShape::new(vec![Dim::Param("n".into()), Dim::Param("m".into())]).unwrap();
    assert_eq!(named.bind(&[("n", 2)]).dims(), [Dim::Value(2), Dim::Param("m".into())]);
}

/// An owned tensor gives its bytes and tells whether it is empty; booleans over bytes of 0 and 1 are taken; a
/// borrowed tensor gives nothing back to the memory of the job.
#[test]
fn tensors_give_their_bytes_take_valid_booleans_and_release_only_what_they_own() {
    let mut memory = JobMemory::new(64);
    let owned = Tensor::from_vec(shape(&[2]), vec![1u16, 2], &mut memory).unwrap();
    assert_eq!(owned.owned_bytes(), Some(&[1u8, 0, 2, 0][..]));
    assert!(!owned.is_empty());
    let empty = Tensor::from_vec(shape(&[0]), Vec::<u16>::new(), &mut memory).unwrap();
    assert!(empty.is_empty());
    let bools = [0u8, 1, 1];
    let borrowed = Tensor::borrowed(DataType::Bool, shape(&[3]), &bools).unwrap();
    assert_eq!(borrowed.owned_bytes(), None);
    let used = memory.used();
    borrowed.release(&mut memory);
    assert_eq!(memory.used(), used);
    owned.release(&mut memory);
    empty.release(&mut memory);
    assert_eq!(memory.used(), 0);
}
