//! The counting allocator of the fuzzing targets (`peak_allocator!`) measures the most bytes a closure held at once
//! on its thread, and the bound of a decoder's allocation fails past it.

use teseladb_sqltest::fuzz::assert_bounded;

teseladb_sqltest::peak_allocator!();

#[test]
fn the_peak_is_the_most_bytes_held_at_once_not_their_sum() {
    let ((), peak) = peak_bytes(|| {
        for _ in 0..10 {
            let held = vec![1u8; 1 << 20];
            std::hint::black_box(&held);
        }
    });
    assert!((1 << 20..2 << 20).contains(&peak), "{peak}");
}

#[test]
fn bytes_held_before_the_closure_do_not_count() {
    let before = vec![1u8; 4 << 20];
    let (len, peak) = peak_bytes(|| vec![0u8; 1024].len());
    assert_eq!(len, 1024);
    assert!(peak < 4096, "{peak}");
    std::hint::black_box(before);
}

#[test]
fn a_grown_vector_counts_its_largest_buffer() {
    let (_, peak) = peak_bytes(|| {
        let mut grown: Vec<u8> = Vec::new();
        for i in 0..100_000u32 {
            grown.push(i as u8);
        }
        grown
    });
    assert!(peak >= 100_000, "{peak}");
}

#[test]
fn the_bound_holds_up_to_its_bytes_and_fails_past_them() {
    assert_bounded(100, 10, 8, 20, "ten bytes");
    let past = std::panic::catch_unwind(|| assert_bounded(101, 10, 8, 20, "ten bytes"));
    assert!(past.is_err());
}
