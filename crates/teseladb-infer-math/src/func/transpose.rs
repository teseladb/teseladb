// Origin: 50c0a3791bcae04f805145d158b206d57059d643090e4e6832b1910fd76db506
//! The transpose of a matrix (`transpose.cpp`): blocks of columns at a time, and within them square blocks of rows,
//! then the columns and rows left over one at a time, as the original walks them. The original moves each square
//! block through vector registers (4 by 4 of 32 and 16 bits, 8 by 8 and 16 by 16 of 8 bits); a transpose only moves
//! elements, so the blocks here are moved by index with the same result. The original spreads the rows over its
//! thread pool; the parallel trait of T280 spreads work in this crate.

/// The side of the square blocks for elements of `size` bytes: 8 for bytes, 4 otherwise.
fn block_side(size: usize) -> usize {
    if size == 1 { 8 } else { 4 }
}

/// `output[c * m + r] = input[r * n + c]`; the caller checked that both hold `m * n` elements.
pub(super) fn transpose<T: Copy>(input: &[T], output: &mut [T], m: usize, n: usize) {
    let b = block_side(std::mem::size_of::<T>());
    let mut col = 0;
    while n - col >= b {
        let mut row = 0;
        while m - row >= b {
            for c in col..col + b {
                for r in row..row + b {
                    output[c * m + r] = input[r * n + c];
                }
            }
            row += b;
        }
        for r in row..m {
            for c in col..col + b {
                output[c * m + r] = input[r * n + c];
            }
        }
        col += b;
    }
    for c in col..n {
        for r in 0..m {
            output[c * m + r] = input[r * n + c];
        }
    }
}
