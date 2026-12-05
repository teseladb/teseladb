// Origin: 443de3d168ea532023d81474507d4cde85ef0b121325922d9e077c12310b5bee
//! The portable kernel of the 8-bit products (`MlasGemmQuantDispatchDefault`): [`ROWS`] rows of packed `A` by one
//! panel of `B`, each output the plain sum of `a · b` over the packed depth in 32 bits, with the bytes taken as the
//! signs they are packed with. The product takes the zero points out afterwards with the sums of the packing.

use super::pack::{GROUP_BYTES, PANEL, ROWS, value};

/// `out[r · PANEL + j] = Σ a[r][k] · b[k][j]` over `kp` (a multiple of 4).
///
/// # Panics
///
/// If `a` holds fewer than `ROWS · kp` bytes or `b` fewer than its groups: the products never call it so.
pub(crate) fn raw(
    a: &[u8],
    kp: usize,
    b: &[u8],
    (a_signed, b_signed): (bool, bool),
    out: &mut [i32; ROWS * PANEL],
) {
    for r in 0..ROWS {
        let row = &a[r * kp..(r + 1) * kp];
        for j in 0..PANEL {
            let mut sum = 0i32;
            for (kk, &x) in row.iter().enumerate() {
                let y = b[kk / 4 * GROUP_BYTES + 4 * j + kk % 4];
                sum = sum.wrapping_add(value(x, a_signed) * value(y, b_signed));
            }
            out[r * PANEL + j] = sum;
        }
    }
}
