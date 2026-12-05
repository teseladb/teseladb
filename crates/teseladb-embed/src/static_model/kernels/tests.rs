//! Each kernel the CPU has against the scalar sum (026 T074, FR-027): generated rows of every length up to past four
//! blocks, at every alignment of the rows and of the accumulators, in batches of several sizes, and with
//! accumulators near the ends of the i32 range, where the sums wrap.

use super::super::pool::add_row;
use super::{BATCH, RowSums, WeightedRow};

/// Lengths 0 to 70: empty, shorter than a block, whole blocks and every tail.
const MAX_LEN: usize = 70;
/// The lengths compared: every one natively; under Miri, which interprets each instruction, every length up to one
/// past the first block of 16 and the lengths around each later block's end, and the last.
fn lengths() -> Vec<usize> {
    if cfg!(miri) {
        let ends = [31, 32, 33, 47, 48, 49, 63, 64, 65, MAX_LEN];
        (0..=17).chain(ends).collect()
    } else {
        (0..=MAX_LEN).collect()
    }
}
/// Offsets of the rows and of the accumulators from the start of their buffers: 0 to 15 natively, and under Miri,
/// which interprets each instruction and only looks for undefined behaviour, the aligned one and three misaligned
/// ones, the last among them.
const ALIGNMENTS: &[usize] = if cfg!(miri) {
    &[0, 1, 7, 15]
} else {
    &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
};

/// A fixed sequence of pseudo-random numbers (a 64-bit linear congruential generator, top bits).
struct Numbers(u64);

impl Numbers {
    fn next(&mut self) -> u32 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }

    /// An int8 from the whole range, -128 included.
    fn int8(&mut self) -> i8 {
        self.next().to_le_bytes()[0] as i8
    }

    /// A weight from 0 to 255.
    fn weight(&mut self) -> u8 {
        self.next().to_le_bytes()[1]
    }
}

/// Runs `kernel` and the scalar sum on the same rows and accumulators and compares them.
fn compare(
    kernel: RowSums,
    len: usize,
    offset: usize,
    rows: usize,
    start: i32,
    numbers: &mut Numbers,
) {
    let buffers: Vec<Vec<i8>> =
        (0..rows).map(|_| (0..offset + len).map(|_| numbers.int8()).collect()).collect();
    let weights: Vec<u8> = (0..rows).map(|_| numbers.weight()).collect();
    let batch: Vec<WeightedRow<'_>> =
        buffers.iter().zip(&weights).map(|(b, &w)| (&b[offset..], w)).collect();
    let initial: Vec<i32> =
        (0..offset + len).map(|i| start.wrapping_add(i32::try_from(i).unwrap())).collect();
    let mut expected = initial[offset..].to_vec();
    for &(row, weight) in &batch {
        add_row(&mut expected, row, weight);
    }
    let mut ours = initial.clone();
    kernel.add_rows(&mut ours[offset..], &batch);
    assert_eq!(
        ours[offset..],
        expected[..],
        "{} length {len} offset {offset} rows {rows}",
        kernel.name()
    );
    assert_eq!(ours[..offset], initial[..offset], "{} wrote before its slice", kernel.name());
}

#[test]
fn each_kernel_equals_the_scalar_sum_at_every_length_and_alignment() {
    let mut numbers = Numbers(26);
    for kernel in RowSums::available() {
        for len in lengths() {
            for &offset in ALIGNMENTS {
                for rows in [0, 1, 5] {
                    compare(kernel, len, offset, rows, 0, &mut numbers);
                }
            }
        }
    }
}

#[test]
fn each_kernel_equals_the_scalar_sum_on_a_full_batch() {
    let mut numbers = Numbers(74);
    for kernel in RowSums::available() {
        for len in [16, 33, 64] {
            compare(kernel, len, 3, BATCH, 0, &mut numbers);
        }
    }
}

#[test]
fn each_kernel_wraps_like_the_scalar_sum() {
    let mut numbers = Numbers(127);
    for kernel in RowSums::available() {
        for start in [i32::MAX - 40_000, i32::MIN + 40_000] {
            compare(kernel, 48, 0, BATCH, start, &mut numbers);
        }
    }
}

#[test]
fn the_kernel_chosen_at_start_is_one_the_cpu_has_and_the_scalar_one_is_always_there() {
    let available = RowSums::available();
    assert_eq!(available[0], RowSums::scalar());
    assert!(available.contains(&RowSums::detect()));
    #[cfg(target_arch = "aarch64")]
    assert_eq!(RowSums::detect().name(), "neon");
    #[cfg(target_arch = "x86_64")]
    assert!(available.iter().any(|k| k.name() == "sse2"));
}

#[test]
fn the_file_s_bytes_are_read_as_int8_in_place() {
    let bytes = [0u8, 1, 0x7F, 0x80, 0xFF, 0xFE];
    let rows = super::int8_rows(&bytes);
    assert_eq!(rows, [0, 1, 127, -128, -1, -2]);
    assert_eq!(rows.as_ptr().cast::<u8>(), bytes.as_ptr());
    assert!(super::int8_rows(&[]).is_empty());
    // Any start, as a tensor's offset is aligned to 64 bytes only from the start of the file.
    assert_eq!(super::int8_rows(&bytes[3..]), [-128, -1, -2]);
}

#[test]
#[should_panic(expected = "a row of another length than the accumulators")]
fn a_row_of_another_length_is_refused() {
    let row = [1i8, 2, 3];
    RowSums::detect().add_rows(&mut [0; 2], &[(&row, 1)]);
}
