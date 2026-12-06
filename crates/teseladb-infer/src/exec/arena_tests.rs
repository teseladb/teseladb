// Origin: 1c1c4f340fbe4bdb13fb43fef4cd554f2d2876940498328487cc693b43928d50
//! The original's tests of its arena (`test/framework/bfc_arena_test.cc`) that hold for the memory of an inference
//! thread (026 FR-123, T275): the statistics it keeps (`CheckStats`: reservations, bytes in use, the most bytes in use
//! and the largest reservation), a reservation of nothing, and the limit, past which a reservation fails and leaves
//! the arena as it was. The arena here counts the bytes of the buffers its job reserves and does not place them, so
//! the tests of the original's placing (its bins, chunks, coalescing addresses, growth, shrinking and streams) stay
//! out, and its rounding of a size up to 256 bytes with them.

use super::{AllocatorStats, Arena};
use crate::tensor::TensorError;

/// The original's `CheckStats`.
fn check_stats(
    a: &Arena,
    num_allocs: u64,
    bytes_in_use: usize,
    max_bytes_in_use: usize,
    max_alloc_size: usize,
) {
    let stats: AllocatorStats = a.stats();
    assert_eq!(stats.num_allocs, num_allocs, "{stats:?}");
    assert_eq!(stats.bytes_in_use, bytes_in_use, "{stats:?}");
    assert_eq!(stats.max_bytes_in_use, max_bytes_in_use, "{stats:?}");
    assert_eq!(stats.max_alloc_size, max_alloc_size, "{stats:?}");
}

/// Reserves `bytes` from the arena.
fn alloc(a: &mut Arena, bytes: usize) -> Result<usize, TensorError> {
    a.memory().reserve(bytes).map(|()| bytes)
}

fn free(a: &mut Arena, bytes: usize) {
    a.memory().release(bytes);
}

#[test]
fn exercise_coalescing() {
    let mut a = Arena::new(1 << 30);
    check_stats(&a, 0, 0, 0, 0);
    let first = alloc(&mut a, 4096).unwrap();
    free(&mut a, first);
    check_stats(&a, 1, 0, 4096, 4096);
    for _ in 0..1024 {
        let t1 = alloc(&mut a, 4096).unwrap();
        let t2 = alloc(&mut a, 1_048_576 * size_of::<i64>()).unwrap();
        let t3 = alloc(&mut a, 2048 * size_of::<f64>()).unwrap();
        let t4 = alloc(&mut a, 1_048_576 * size_of::<i64>() * size_of::<f32>()).unwrap();
        for t in [t1, t2, t3, t4] {
            free(&mut a, t);
        }
    }
    check_stats(
        &a,
        4097,
        0,
        1024 * size_of::<f32>()
            + 1_048_576 * size_of::<i64>()
            + 2048 * size_of::<f64>()
            + 1_048_576 * size_of::<i64>() * size_of::<f32>(),
        1_048_576 * size_of::<i64>() * size_of::<f32>(),
    );
    assert!(a.is_idle());
}

#[test]
fn allocate_zero_buf_size() {
    let mut a = Arena::new(1 << 30);
    alloc(&mut a, 0).unwrap();
    check_stats(&a, 0, 0, 0, 0);
}

// BFCArenaTest.RoundedBytesOverflowThrows (fix between 1.29.0 and 1.31.1, 026 T338): the largest size refuses with an
// error, with no overflow.
#[test]
fn rounded_bytes_overflow_throws() {
    let mut a = Arena::new(1 << 30);
    alloc(&mut a, 256).unwrap();
    free(&mut a, 256);
    assert!(alloc(&mut a, usize::MAX).is_err());
}

#[test]
fn test_custom_memory_limit() {
    let mut a = Arena::new(1 << 20);
    let first = alloc(&mut a, size_of::<f32>() * (1 << 6)).unwrap();
    let err = alloc(&mut a, size_of::<f32>() * (1 << 20)).unwrap_err();
    assert_eq!(
        err,
        TensorError::OutOfMemory {
            requested: size_of::<f32>() << 20,
            available: (1 << 20) - first
        }
    );
    // The refused reservation changed nothing, and one within the limit still fits.
    check_stats(&a, 1, first, first, first);
    let second = alloc(&mut a, (1 << 20) - first).unwrap();
    assert_eq!(a.stats().bytes_in_use, 1 << 20);
    free(&mut a, first);
    free(&mut a, second);
    assert!(a.is_idle());
}

#[test]
fn allocations_and_deallocations_keep_the_bytes_in_use() {
    // The original's `AllocationsAndDeallocations` and `BytesRequestedInUse` with sizes from a fixed seed: half
    // the reservations given back, more taken, and every byte back at the end.
    let mut a = Arena::new(1 << 30);
    let mut state: u64 = 7;
    let mut size = || {
        state =
            state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((state >> 33) as usize % 1_048_576).clamp(100, 1_048_576)
    };
    let initial: Vec<usize> = (1..256).map(|_| alloc(&mut a, size()).unwrap()).collect();
    let mut kept = Vec::new();
    for (i, s) in initial.into_iter().enumerate() {
        if i % 2 == 1 { free(&mut a, s) } else { kept.push(s) }
    }
    assert!(alloc(&mut a, (1 << 30) + 1).is_err());
    kept.extend((1..256).map(|_| alloc(&mut a, size()).unwrap()));
    assert_eq!(a.stats().bytes_in_use, kept.iter().sum::<usize>());
    assert_eq!(a.stats().num_allocs, 2 * 255);
    for s in kept {
        free(&mut a, s);
    }
    assert!(a.is_idle());
}
