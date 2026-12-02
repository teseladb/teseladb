//! Tests of the buffers as the node uses them: memory shared within one thread and counted without an atomic
//! counter, the alignment the kernels rely on, masks of nulls, offsets, and the 256-bit integer.

use std::rc::Rc;

use teseladb_columns::buffer::{
    ArrowNativeType, BooleanBuffer, Buffer, MutableBuffer, NullBuffer, OffsetBuffer, ScalarBuffer,
    i256,
};

/// The alignment every buffer is allocated with: a cache line, which is also what the widest vector register asks.
const ALIGNMENT: usize = 64;

#[test]
fn a_slice_shares_the_memory_of_its_buffer() {
    let whole = Buffer::from_vec(vec![1_u32, 2, 3, 4]);
    let part = whole.slice_with_length(4, 8);
    assert_eq!(part.as_slice(), &[2, 0, 0, 0, 3, 0, 0, 0]);
    assert_eq!(part.as_ptr(), whole.as_ptr().wrapping_add(4));
    assert_eq!(whole.strong_count(), 2);
    drop(part);
    assert_eq!(whole.strong_count(), 1);
}

#[test]
fn a_buffer_is_not_sent_to_another_thread() {
    // What is shared without an atomic counter stays in the thread that made it: the compiler refuses the rest.
    fn local<T: 'static>(_: &T) -> bool {
        std::any::TypeId::of::<T>() == std::any::TypeId::of::<Buffer>()
    }
    let buffer = Buffer::from_vec(vec![0_u8; 3]);
    let shared = Rc::new(buffer.clone());
    assert!(local(&buffer));
    assert_eq!(Rc::strong_count(&shared), 1);
    assert_eq!(buffer.strong_count(), 2);
}

#[test]
fn a_buffer_built_in_place_is_aligned_for_the_kernels() {
    let mut building = MutableBuffer::new(0);
    for value in 0..1000_i64 {
        building.push(value);
    }
    let buffer: Buffer = building.into();
    assert_eq!(buffer.as_ptr() as usize % ALIGNMENT, 0);
    assert_eq!(buffer.len(), 1000 * size_of::<i64>());
    assert_eq!(buffer.typed_data::<i64>()[999], 999);
}

#[test]
fn a_buffer_whose_memory_nobody_else_holds_is_built_on_again() {
    let buffer = Buffer::from_vec(vec![7_u64, 8]);
    let held = buffer.clone();
    let buffer = buffer.into_mutable().expect_err("two hold the memory");
    drop(held);
    let mut building = buffer.into_mutable().expect("only one holds the memory");
    building.push(9_u64);
    assert_eq!(Buffer::from(building).typed_data::<u64>(), &[7, 8, 9]);
}

#[test]
fn a_mask_counts_its_bits_and_slices_by_bit() {
    let mask = BooleanBuffer::from_iter((0..100).map(|i| i % 3 == 0));
    assert_eq!(mask.count_set_bits(), 34);
    let part = mask.slice(10, 20);
    assert_eq!(part.len(), 20);
    assert_eq!(part.count_set_bits(), 6);
    assert!(part.value(2) && !part.value(3));
    assert_eq!(part.set_indices().collect::<Vec<_>>(), [2, 5, 8, 11, 14, 17]);
}

#[test]
fn a_mask_of_nulls_knows_how_many_values_are_null() {
    let nulls = NullBuffer::from(vec![true, false, true, true, false]);
    assert_eq!((nulls.len(), nulls.null_count()), (5, 2));
    assert!(nulls.is_valid(0) && nulls.is_null(1));
    let both = NullBuffer::union(
        Some(&nulls),
        Some(&NullBuffer::from(vec![false, true, true, true, true])),
    );
    assert_eq!(both.map(|n| n.null_count()), Some(3));
    assert!(
        NullBuffer::new_valid(8).null_count() == 0 && NullBuffer::new_null(8).null_count() == 8
    );
}

#[test]
fn values_are_read_from_a_buffer_at_an_offset() {
    let values = ScalarBuffer::<i32>::from(vec![10, 20, 30, 40, 50]);
    let part = values.slice(1, 3);
    assert_eq!(&*part, &[20, 30, 40]);
    assert_eq!(ScalarBuffer::<i32>::new(values.into_inner(), 2, 2).as_ref(), &[30, 40]);
}

#[test]
fn offsets_start_at_zero_and_never_decrease() {
    let offsets = OffsetBuffer::<i32>::from_lengths([2, 0, 3]);
    assert_eq!(&*offsets, &[0, 2, 2, 5]);
    assert_eq!(OffsetBuffer::<i64>::new_empty().len(), 1);
    let decreasing =
        std::panic::catch_unwind(|| OffsetBuffer::new(ScalarBuffer::from(vec![0_i32, 3, 2])));
    assert!(decreasing.is_err());
}

#[test]
fn the_256_bit_integer_takes_a_float_as_the_arithmetic_says() {
    for (float, integer) in [
        (0.0, Some(i256::ZERO)),
        (-0.0, Some(i256::ZERO)),
        (1.9, Some(i256::ONE)),
        (-1.9, Some(i256::MINUS_ONE)),
        (2_f64.powi(64), Some(i256::from_parts(1 << 64, 0))),
        (-(2_f64.powi(64)), Some(i256::from_parts((-(1_i128 << 64)) as u128, -1))),
        (2_f64.powi(128), Some(i256::from_parts(0, 1))),
        (4.9e-324, Some(i256::ZERO)),
        (-0.999, Some(i256::ZERO)),
        (9_007_199_254_740_993.0, Some(i256::from_i128(9_007_199_254_740_992))),
        (-1e30, Some(i256::from_i128(-1_000_000_000_000_000_019_884_624_838_656))),
        (2_f64.powi(200) * 1.5, Some(i256::from_parts(0, 3 << 71))),
        (-(2_f64.powi(255)), Some(i256::MIN)),
        (2_f64.powi(255), None),
        (f64::NAN, None),
        (f64::INFINITY, None),
        (f64::NEG_INFINITY, None),
    ] {
        assert_eq!(i256::from_f64(float), integer, "{float}");
    }
}

#[test]
fn the_256_bit_integer_is_written_in_decimal() {
    assert_eq!(
        i256::MAX.to_string(),
        "57896044618658097711785492504343953926634992332820282019728792003956564819967"
    );
    assert_eq!(
        i256::MIN.to_string(),
        "-57896044618658097711785492504343953926634992332820282019728792003956564819968"
    );
    assert_eq!(
        "-340282366920938463463374607431768211456".parse::<i256>().ok(),
        Some(i256::from_parts(0, -1))
    );
    assert_eq!(i256::from_i128(-42).to_string(), "-42");
}

#[test]
fn a_native_value_converts_to_an_index_only_when_it_fits() {
    assert_eq!(ArrowNativeType::to_usize(-1_i64), None);
    assert_eq!(ArrowNativeType::to_usize(7_i32), Some(7));
    assert_eq!(<i16 as ArrowNativeType>::from_usize(70_000), None);
}

#[test]
fn a_buffer_reads_the_first_values_of_a_vector_another_owner_keeps() {
    use std::rc::Rc;
    use teseladb_columns::buffer::{Buffer, ScalarBuffer};

    let owner: Rc<Vec<i32>> = Rc::new((0..8).collect());
    let short = Buffer::from_shared_values(&owner, 3);
    let whole = Buffer::from_shared_values(&owner, 8);
    assert_eq!((short.len(), whole.len()), (12, 32));
    assert_eq!(ScalarBuffer::<i32>::new(short.clone(), 0, 3).as_ref(), &[0, 1, 2]);
    assert_eq!(
        short.as_ptr(),
        whole.as_ptr(),
        "both read the memory of the vector, without a copy"
    );
    assert_eq!(Rc::strong_count(&owner), 3, "each buffer keeps the vector alive");
    drop(owner);
    assert_eq!(ScalarBuffer::<i32>::new(whole, 0, 8).as_ref(), &[0, 1, 2, 3, 4, 5, 6, 7]);
    drop(short);
    let empty = Buffer::from_shared_values(&Rc::new(Vec::<i64>::new()), 0);
    assert!(empty.is_empty());
}

#[test]
fn an_empty_buffer_gives_its_memory_back_and_bits_of_an_unsized_iterator_are_packed() {
    let mut buffer = MutableBuffer::with_capacity(256);
    assert!(buffer.capacity() >= 256);
    buffer.shrink_to_fit();
    assert_eq!(buffer.capacity(), 0);
    buffer.shrink_to_fit();
    assert_eq!(buffer.capacity(), 0);
    // An iterator that does not say how long it is: its bits still land in order.
    let mut n = 0_usize;
    let bits = std::iter::from_fn(|| {
        n += 1;
        (n <= 100).then_some(n.is_multiple_of(3))
    });
    let packed: MutableBuffer = bits.collect();
    let packed: Buffer = packed.into();
    let flags = BooleanBuffer::new(packed, 0, 100);
    assert_eq!(flags.count_set_bits(), 33);
    assert!(flags.value(2) && !flags.value(0) && flags.value(98));
}

#[test]
#[should_panic(expected = "the vector holds 2 values and 3 were asked for")]
fn a_buffer_does_not_read_past_the_vector_it_shares() {
    use std::rc::Rc;
    let owner: Rc<Vec<i32>> = Rc::new(vec![1, 2]);
    let _ = teseladb_columns::buffer::Buffer::from_shared_values(&owner, 3);
}
