// Origin: db59b5283754d7e323a96d8f4014c4e2c3ba78e892062185091fe66e378c821c
// Origin: 443de3d168ea532023d81474507d4cde85ef0b121325922d9e077c12310b5bee
//! The copies an 8-bit product makes before its kernel runs, from the original's `qgemm` and its portable kernel:
//! the rows of `A` and the panels of `B`, each byte taken to the signs of the kernel, with the sum of each row of `A`
//! and of each column of `B`, which take the zero points out of the product afterwards.
//!
//! A row of `A` holds `K` rounded up to [`K_ALIGN`] bytes, the rows grouped by [`ROWS`]. A panel of `B` holds
//! [`PANEL`] columns: for each group of 4 consecutive `K`, the 4 bytes of each column, one column after another (the
//! layout of the original's dot and VNNI kernels). Padding is the byte 0, worth 0 in either sign, so it adds nothing
//! to a product or a sum.

/// The columns of one panel of `B`.
pub(crate) const PANEL: usize = 16;
/// The rows of `A` one kernel call takes.
pub(crate) const ROWS: usize = 4;
/// What the depth of the packed rows is rounded up to: two groups of 4, for the 8-deep products of I8MM.
pub(crate) const K_ALIGN: usize = 8;
/// The bytes of one group of 4 `K` across a panel.
pub(crate) const GROUP_BYTES: usize = 4 * PANEL;

/// The packed depth for `k`.
pub(crate) fn padded_k(k: usize) -> usize {
    k.div_ceil(K_ALIGN) * K_ALIGN
}

/// A byte as the value of its type.
pub(crate) fn value(x: u8, signed: bool) -> i32 {
    if signed { i32::from(x as i8) } else { i32::from(x) }
}

/// A byte of sign `from` as a byte of sign `to` with the same value plus or minus 128: the top bit flipped when the
/// signs differ. Used on both the data and its zero point, it leaves every `x - zero point` as it was.
pub(crate) fn to_sign(x: u8, from: bool, to: bool) -> u8 {
    if from == to { x } else { x ^ 0x80 }
}

/// Rows `0..m` of `a` (`k` bytes each, `lda` apart, sign `from`), taken to sign `to`, and the sum of each row.
pub(crate) fn pack_a(
    a: &[u8],
    lda: usize,
    (m, k): (usize, usize),
    (from, to): (bool, bool),
) -> (Vec<u8>, Vec<i32>) {
    let kp = padded_k(k);
    let mut out = vec![0u8; m.div_ceil(ROWS) * ROWS * kp];
    let mut sums = Vec::with_capacity(m);
    for (r, row) in out.chunks_exact_mut(kp).take(m).enumerate() {
        let mut sum = 0i32;
        for (d, &x) in row.iter_mut().zip(&a[r * lda..r * lda + k]) {
            *d = to_sign(x, from, to);
            sum += value(*d, to);
        }
        sums.push(sum);
    }
    (out, sums)
}

/// Columns `0..n` of `b` (`k` rows, `ldb` apart, sign `from`) in panels, taken to sign `to`, and the sum of each
/// column.
pub(crate) fn pack_b(
    b: &[u8],
    ldb: usize,
    (n, k): (usize, usize),
    (from, to): (bool, bool),
) -> (Vec<u8>, Vec<i32>) {
    let kp = padded_k(k);
    let panel_len = kp / 4 * GROUP_BYTES;
    let mut out = vec![0u8; n.div_ceil(PANEL) * panel_len];
    let mut sums = vec![0i32; n];
    for (p, panel) in out.chunks_exact_mut(panel_len).enumerate() {
        for kk in 0..k {
            let row = &b[kk * ldb..];
            let base = kk / 4 * GROUP_BYTES + kk % 4;
            for j in 0..PANEL.min(n - p * PANEL) {
                let col = p * PANEL + j;
                let x = to_sign(row[col], from, to);
                panel[base + 4 * j] = x;
                sums[col] += value(x, to);
            }
        }
    }
    (out, sums)
}
