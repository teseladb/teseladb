// Origin: 95cb8a21aa1d893c1773c8778af92beaf192ab8e5e36bb489f723d5b1d095302
// Origin: f4c9232a1a0800fdda3e653729477a28868237cea91406336c32aaaa74598193
// Origin: d927980ea249406de707a9875ecdee5fcc359b37ad59aae39ddd9de8e7aca25d
// Origin: 38fcee4190f839e0a13e43d2b4d64f8a9a9bff9cbd77e7a144b129977c140a6e
//! The `f32` and `f64` matrix products (026 T225, FR-081, FR-128), from the original's tests of its products.
//!
//! The original fills the matrices with whole numbers from 21 to 63, whose products and sums are exact in both types,
//! and asks every kernel for the same bits as a plain triple loop: [`exact_cases`] does the same, for every kernel the
//! CPU has, with and without `B` packed beforehand in `f32` (the original packs only `f32`), batch by batch. Its short
//! list of shapes is here whole; its long list, which it runs only on request, is here in a bounded form: every
//! `alpha` and `beta` of its list on its edge shapes, and every size up to past one block. The scalar kernel is one
//! more kernel in these tests.
//!
//! With fractions the kernels round differently (fused or not, other order of the last step), so [`tolerance_cases`]
//! compares each kernel with the scalar one within the bound of `research.md` R4 for a sum of `K` products,
//! `K · u · Σ|aᵢ·bᵢ|` with `u` the unit roundoff of the type, scaled by `|alpha|`, plus the rounding of the last
//! step (`alpha` and `beta`) on the two sides: on strided matrices, every transposition, every `alpha` and `beta`, and
//! matrices that do not fit in one block. Under Miri every list keeps its smallest shapes.

use super::kernels::{KernelElement, SingleRowKernel};
use super::{Element, Gemm, GemmError, PackedB, PackedGemm, Transpose, pack, single_row};
use crate::miri_sample;
use crate::platform::{FloatChoice, FloatKernel};

const MIRI: bool = cfg!(miri);

/// The original's `alpha` and `beta` list of its long tests.
const MULTIPLIERS: [f32; 6] = [0.0, -0.0, 0.25, -0.5, 1.0, -1.0];

/// Under Miri, the long list runs one pair of `alpha` and `beta` in this many on each edge shape.
const MIRI_PAIR_STRIDE: usize = 18;

/// Under Miri, the tolerance tests run one case in this many of their shapes, transpositions and multipliers: prime
/// to the four transpositions and the three multipliers, so that each one stays in the sample.
const MIRI_TOLERANCE_STRIDE: usize = 5;

const NN: (Transpose, Transpose) = (Transpose::No, Transpose::No);

const TRANSPOSITIONS: [(Transpose, Transpose); 4] = [
    (Transpose::No, Transpose::No),
    (Transpose::No, Transpose::Yes),
    (Transpose::Yes, Transpose::No),
    (Transpose::Yes, Transpose::Yes),
];

/// The original's fill: whole numbers from 21 to 63, in steps of 7 modulo 43.
fn original_fill<T: Element>(len: usize) -> Vec<T> {
    let mut value = 11.0f32;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push(T::from(value + 21.0));
        value += 7.0;
        if value >= 43.0 {
            value -= 43.0;
        }
    }
    out
}

/// A fixed sequence of fractions in [-1, 1) with every bit of the mantissa in use (a linear congruential generator).
fn fractions<T: Element>(len: usize, seed: u64) -> Vec<T> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let unit = (state >> 11) as f64 / (1u64 << 53) as f64;
            T::from_f64(unit * 2.0 - 1.0)
        })
        .collect()
}

/// The element `(row, col)` of `op(X)` for a matrix stored with leading dimension `ld`.
fn at<T: Copy>(x: &[T], ld: usize, trans: Transpose, row: usize, col: usize) -> T {
    match trans {
        Transpose::No => x[row * ld + col],
        Transpose::Yes => x[col * ld + row],
    }
}

/// The original's reference: a plain triple loop, `c = c·beta + (Σ a·b)·alpha`.
fn reference<T: Element>(g: &Gemm<'_, T>, c: &mut [T], ldc: usize) {
    for m in 0..g.m {
        for n in 0..g.n {
            let mut sum = T::default();
            for k in 0..g.k {
                sum = sum + at(g.b, g.ldb, g.trans_b, k, n) * at(g.a, g.lda, g.trans_a, m, k);
            }
            let cell = &mut c[m * ldc + n];
            *cell = *cell * g.beta + sum * g.alpha;
        }
    }
}

/// One case of the original's `Test`: `batch` products of the same shape, each kernel with and without `B` packed,
/// against the reference, bit for bit.
fn exact_case<T: PackedPath>(
    packed: bool,
    ta: Transpose,
    tb: Transpose,
    dims: [usize; 4],
    alpha: T,
    beta: T,
) {
    let [m, n, k, batch] = dims;
    let a_all: Vec<T> = original_fill(m * k * batch);
    let b_all: Vec<T> = original_fill(k * n * batch);
    let lda = if ta == Transpose::Yes { m } else { k };
    let ldb = if tb == Transpose::Yes { k } else { n };
    let ldc = n;
    let mut expected = vec![T::from(-0.5); m * n * batch];
    for i in 0..batch {
        let g = gemm_of(
            (ta, tb),
            [m, n, k],
            (alpha, beta),
            (&a_all[i * m * k..], lda),
            (&b_all[i * k * n..], ldb),
        );
        reference(&g, &mut expected[i * m * n..], ldc);
    }
    for kernel in FloatKernel::available() {
        let mut c = vec![T::from(-0.5); m * n * batch];
        for i in 0..batch {
            let a = &a_all[i * m * k..(i + 1) * m * k];
            let b = &b_all[i * k * n..(i + 1) * k * n];
            let out = &mut c[i * m * n..(i + 1) * m * n];
            let g = gemm_of((ta, tb), [m, n, k], (alpha, beta), (a, lda), (b, ldb));
            if packed {
                T::run_packed(&g, kernel, out, ldc);
            } else {
                g.run(kernel, out, ldc).expect("a valid product");
            }
        }
        for (f, (got, want)) in c.iter().zip(&expected).enumerate() {
            assert!(
                got == want,
                "kernel {} packed {packed} {ta:?}/{tb:?} M{m} N{n} K{k} batch {batch} alpha {alpha:?} beta {beta:?}: \
                 element {f} is {got:?}, the reference {want:?}",
                kernel.name()
            );
        }
    }
}

/// A product from its transpositions, shape, `alpha` and `beta`, and its operands with their leading dimensions.
fn gemm_of<'a, T: Element>(
    (trans_a, trans_b): (Transpose, Transpose),
    [m, n, k]: [usize; 3],
    (alpha, beta): (T, T),
    (a, lda): (&'a [T], usize),
    (b, ldb): (&'a [T], usize),
) -> Gemm<'a, T> {
    Gemm { trans_a, trans_b, m, n, k, alpha, a, lda, b, ldb, beta }
}

/// The packed path of the tests: `f32` packs `B` first, as the original's packed tests; `f64` has no packed path in
/// the original, and runs the plain one.
trait PackedPath: Element {
    /// Whether the original has a packed path for the type.
    const HAS_PACKED: bool;

    fn run_packed(g: &Gemm<'_, Self>, kernel: FloatKernel, c: &mut [Self], ldc: usize);
}

impl PackedPath for f32 {
    const HAS_PACKED: bool = true;

    fn run_packed(g: &Gemm<'_, f32>, kernel: FloatKernel, c: &mut [f32], ldc: usize) {
        let packed = PackedB::new(g.trans_b, g.n, g.k, g.b, g.ldb).expect("a valid B");
        let p = PackedGemm {
            trans_a: g.trans_a,
            m: g.m,
            alpha: g.alpha,
            a: g.a,
            lda: g.lda,
            b: &packed,
            beta: g.beta,
        };
        p.run(kernel, c, ldc).expect("a valid packed product");
    }
}

impl PackedPath for f64 {
    const HAS_PACKED: bool = false;

    fn run_packed(g: &Gemm<'_, f64>, kernel: FloatKernel, c: &mut [f64], ldc: usize) {
        g.run(kernel, c, ldc).expect("a valid product");
    }
}

/// The four transpositions of one shape, as the original's `RegisterTestTransposeABProduct`.
fn exact_all<T: Element + PackedPath>(dims: [usize; 4], alpha: f32, beta: f32) {
    for (ta, tb) in TRANSPOSITIONS {
        exact_case::<T>(false, ta, tb, dims, T::from(alpha), T::from(beta));
        // The original skips the packed test of a B it cannot pack.
        if T::HAS_PACKED && dims[1] != 0 && dims[2] != 0 {
            exact_case::<T>(true, ta, tb, dims, T::from(alpha), T::from(beta));
        }
    }
}

/// The original's short list (`RegisterShortExecuteTests`).
fn short_list<T: Element + PackedPath>() {
    let small = if MIRI { 4 } else { 16 };
    for b in 0..small {
        exact_all::<T>([b, b, b, 1], 1.0, 0.0);
        exact_all::<T>([b, b, b, 3], 1.0, 0.0);
    }
    if MIRI {
        exact_all::<T>([1, 1, 16, 1], 1.0, 0.0);
        exact_all::<T>([5, 17, 3, 2], 0.5, 0.5);
        return;
    }
    let mut b = 16;
    while b <= 256 {
        exact_all::<T>([b, b, b, 1], 1.0, 0.0);
        b <<= 1;
    }
    for b in (256..320).step_by(32) {
        exact_all::<T>([b, b, b, 1], 1.0, 0.0);
    }
    exact_all::<T>([128, 3072, 768, 1], 1.0, 0.0);
    exact_all::<T>([128, 768, 3072, 1], 1.0, 0.0);
    exact_all::<T>([25, 81, 79, 7], 1.0, 0.0);
    exact_all::<T>([1024, 1, 512, 1], 1.0, 0.0);
    let mut b = 16;
    while b <= 256 {
        exact_all::<T>([1, b, b, 1], 1.0, 0.0);
        exact_all::<T>([b, 1, b, 1], 1.0, 0.0);
        b <<= 1;
    }
    exact_all::<T>([1, 1, 16, 1], 1.0, 0.0);
    exact_all::<T>([1, 1, 31, 1], 1.0, 0.0);
    exact_all::<T>([1, 1, 64, 1], 1.0, 0.0);
    exact_all::<T>([1, 1, 16, 3], 1.0, 0.0);
    for batch in [2, 4, 8] {
        exact_all::<T>([25, 81, 79, batch], 1.0, 0.0);
        exact_all::<T>([25, 81, 79, batch], 0.0, 0.25);
        exact_all::<T>([25, 81, 0, batch], 0.0, 0.25);
        exact_all::<T>([1, 64, 31, batch], 0.0, -1.0);
        exact_all::<T>([64, 1, 31, batch], 0.5, 0.5);
        exact_all::<T>([1, 1, 31, batch], 0.0, 0.25);
    }
}

/// The original's long list, bounded: every `alpha` and `beta` on its edge shapes, its offsets around 16 and 48, and
/// every shape up to 17 in each dimension (past the 16 columns of a panel), with zeros.
fn long_list<T: Element + PackedPath>() {
    let edges: &[usize] =
        if MIRI { &[1, 5] } else { &[1, 2, 3, 5, 8, 15, 16, 17, 31, 33, 64, 127] };
    let mut shape = 0;
    for &n in edges {
        for &k in edges {
            let pairs = MULTIPLIERS.iter().flat_map(|&a| MULTIPLIERS.iter().map(move |&b| (a, b)));
            // Under Miri, one pair of `alpha` and `beta` in `MIRI_PAIR_STRIDE`, shifted by one per shape.
            for (i, (alpha, beta)) in pairs.enumerate() {
                if miri_sample::runs(i + shape, MIRI_PAIR_STRIDE) {
                    exact_all::<T>([1, n, k, 1], alpha, beta);
                    exact_all::<T>([n, 1, k, 1], alpha, beta);
                    exact_all::<T>([1, n, k, 3], alpha, beta);
                }
            }
            shape += 1;
        }
    }
    if MIRI {
        return;
    }
    const OFFSETS: [(usize, usize); 15] = [
        (0, 0),
        (1, 0),
        (0, 1),
        (1, 1),
        (3, 2),
        (4, 0),
        (0, 4),
        (4, 4),
        (3, 7),
        (8, 0),
        (0, 8),
        (12, 12),
        (13, 0),
        (0, 15),
        (15, 15),
    ];
    for alpha in MULTIPLIERS {
        for beta in MULTIPLIERS {
            for base in [16, 48] {
                for k in [1, 2, 3, 7, 9, 20, 121] {
                    for (dm, dn) in OFFSETS {
                        exact_all::<T>([base + dm, base + dn, k, 1], alpha, beta);
                    }
                    exact_all::<T>([base + 3, base + 1, k, 7], alpha, beta);
                    exact_all::<T>([base + 13, base + 2, k, 9], alpha, beta);
                }
            }
        }
    }
    for m in 0..18 {
        for n in 0..18 {
            for k in 0..18 {
                exact_all::<T>([m, n, k, 1], 1.0, 0.0);
            }
        }
    }
    for m in [160, 184] {
        for n in [112, 136] {
            for k in [0, 1, 15, 16, 48, 144] {
                exact_all::<T>([m, n, k, 1], 1.0, 0.0);
            }
        }
    }
}

#[test]
fn sgemm_gives_the_reference_bits_on_the_short_list() {
    short_list::<f32>();
}

#[test]
fn dgemm_gives_the_reference_bits_on_the_short_list() {
    short_list::<f64>();
}

#[test]
fn sgemm_gives_the_reference_bits_on_the_long_list() {
    long_list::<f32>();
}

#[test]
fn dgemm_gives_the_reference_bits_on_the_long_list() {
    long_list::<f64>();
}

/// The bound of R4 for one output, scaled by `alpha`, plus the rounding of the last step on both sides.
fn bound<T: Element>(g: &Gemm<'_, T>, c0: T, m: usize, n: usize) -> f64 {
    let u = T::UNIT_ROUNDOFF;
    let mut abs_sum = 0.0f64;
    for k in 0..g.k {
        abs_sum += (at(g.a, g.lda, g.trans_a, m, k).to_f64()
            * at(g.b, g.ldb, g.trans_b, k, n).to_f64())
        .abs();
    }
    let alpha = g.alpha.to_f64().abs();
    let last = alpha * abs_sum + (g.beta.to_f64() * c0.to_f64()).abs();
    g.k as f64 * u * alpha * abs_sum + 4.0 * u * last
}

/// Each kernel against the scalar one on fractions, within [`bound`]: strided matrices (each leading dimension
/// three past the smallest), with `C` starting from fractions.
fn tolerance_case<T: Element>(
    ta: Transpose,
    tb: Transpose,
    [m, n, k]: [usize; 3],
    alpha: f32,
    beta: f32,
) {
    let (a_rows, a_cols) = if ta == Transpose::Yes { (k, m) } else { (m, k) };
    let (b_rows, b_cols) = if tb == Transpose::Yes { (n, k) } else { (k, n) };
    let (lda, ldb, ldc) = (a_cols + 3, b_cols + 3, n + 3);
    let a: Vec<T> = fractions(a_rows * lda, 1 + (m * 31 + k) as u64);
    let b: Vec<T> = fractions(b_rows * ldb, 2 + (n * 17 + k) as u64);
    let c0: Vec<T> = fractions(m * ldc, 3 + (m * n) as u64);
    let g = gemm_of((ta, tb), [m, n, k], (T::from(alpha), T::from(beta)), (&a, lda), (&b, ldb));
    let mut scalar = c0.clone();
    g.run(FloatKernel::scalar(), &mut scalar, ldc).expect("a valid product");
    for kernel in FloatKernel::available() {
        let mut c = c0.clone();
        g.run(kernel, &mut c, ldc).expect("a valid product");
        for row in 0..m {
            for col in 0..n {
                let i = row * ldc + col;
                let diff = (c[i].to_f64() - scalar[i].to_f64()).abs();
                let limit = bound(&g, c0[i], row, col);
                assert!(
                    diff <= limit,
                    "kernel {} {ta:?}/{tb:?} M{m} N{n} K{k} alpha {alpha} beta {beta} at ({row}, {col}): {:?} against \
                     {:?}, {diff:e} past {limit:e}",
                    kernel.name(),
                    c[i],
                    scalar[i]
                );
            }
            // The padding past each row of C is not written.
            for col in n..ldc {
                assert!(
                    c[row * ldc + col] == c0[row * ldc + col],
                    "kernel {} wrote past row {row}",
                    kernel.name()
                );
            }
        }
    }
}

fn tolerance_cases<T: Element>() {
    let shapes: &[[usize; 3]] = if MIRI {
        &[[3, 5, 7], [2, 17, 4]]
    } else {
        &[
            [1, 1, 1],
            [3, 5, 7],
            [13, 17, 9],
            [1, 300, 257],
            [300, 1, 257],
            [40, 300, 290],
            [130, 70, 300],
            [7, 129, 513],
        ]
    };
    let multipliers: &[f32] = if MIRI { &[0.0, -0.5, 1.0] } else { &MULTIPLIERS };
    let mut i = 0;
    for &dims in shapes {
        for (ta, tb) in TRANSPOSITIONS {
            for &alpha in multipliers {
                for &beta in multipliers {
                    if miri_sample::runs(i, MIRI_TOLERANCE_STRIDE) {
                        tolerance_case::<T>(ta, tb, dims, alpha, beta);
                    }
                    i += 1;
                }
            }
        }
    }
}

#[test]
fn each_sgemm_kernel_is_within_the_tolerance_of_the_scalar_one() {
    tolerance_cases::<f32>();
}

#[test]
fn each_dgemm_kernel_is_within_the_tolerance_of_the_scalar_one() {
    tolerance_cases::<f64>();
}

#[test]
fn a_packed_b_gives_what_the_plain_product_gives_on_fractions() {
    let (m, n, k) = if MIRI { (3, 18, 5) } else { (37, 300, 600) };
    for (ta, tb) in TRANSPOSITIONS {
        let a: Vec<f32> = fractions(m * k, 7);
        let b: Vec<f32> = fractions(k * n, 8);
        let lda = if ta == Transpose::Yes { m } else { k };
        let ldb = if tb == Transpose::Yes { k } else { n };
        let g = gemm_of((ta, tb), [m, n, k], (0.5, 0.0), (&a, lda), (&b, ldb));
        for kernel in FloatKernel::available() {
            let mut plain = vec![0.0f32; m * n];
            g.run(kernel, &mut plain, n).expect("a valid product");
            let mut packed = vec![0.0f32; m * n];
            f32::run_packed(&g, kernel, &mut packed, n);
            for row in 0..m {
                for col in 0..n {
                    let i = row * n + col;
                    let diff = f64::from((plain[i] - packed[i]).abs());
                    let limit = bound(&g, 0.0, row, col);
                    assert!(
                        diff <= limit,
                        "kernel {} at ({row}, {col}): {diff:e} past {limit:e}",
                        kernel.name()
                    );
                }
            }
        }
    }
}

#[test]
fn a_product_without_k_only_scales_c_by_beta() {
    for kernel in FloatKernel::available() {
        let mut c = vec![2.0f32, 4.0, -8.0, 1.0];
        let g = gemm_of(NN, [2, 2, 0], (3.0, 0.5), (&[], 0), (&[], 2));
        g.run(kernel, &mut c, 2).expect("a valid product");
        assert_eq!(c, [1.0, 2.0, -4.0, 0.5], "{}", kernel.name());
    }
}

#[test]
fn a_product_without_rows_or_columns_writes_nothing() {
    for kernel in FloatKernel::available() {
        let mut c: Vec<f64> = vec![];
        gemm_of(NN, [0, 3, 4], (1.0, 0.0), (&[], 4), (&[1.0; 12], 3))
            .run(kernel, &mut c, 3)
            .expect("a valid product");
        gemm_of(NN, [3, 0, 4], (1.0, 0.0), (&[1.0; 12], 4), (&[], 0))
            .run(kernel, &mut c, 0)
            .expect("a valid product");
    }
}

#[test]
fn short_operands_and_leading_dimensions_are_refused() {
    let k = FloatKernel::scalar();
    let a = [1.0f32; 6];
    let b = [1.0f32; 6];
    let mut c = [0.0f32; 4];
    let ok = gemm_of(NN, [2, 2, 3], (1.0, 0.0), (&a, 3), (&b, 2));
    assert_eq!(ok.run(k, &mut c, 2), Ok(()));
    let short_a = Gemm { a: &a[..5], ..ok };
    assert_eq!(short_a.run(k, &mut c, 2), Err(GemmError::ShortA));
    let short_b = Gemm { b: &b[..5], ..ok };
    assert_eq!(short_b.run(k, &mut c, 2), Err(GemmError::ShortB));
    assert_eq!(ok.run(k, &mut c[..3], 2), Err(GemmError::ShortC));
    assert_eq!(Gemm { lda: 2, ..ok }.run(k, &mut c, 2), Err(GemmError::LeadingDimension));
    assert_eq!(Gemm { ldb: 1, ..ok }.run(k, &mut c, 2), Err(GemmError::LeadingDimension));
    assert_eq!(ok.run(k, &mut c, 1), Err(GemmError::LeadingDimension));
    let transposed_a = Gemm { trans_a: Transpose::Yes, lda: 2, ..ok };
    assert_eq!(transposed_a.run(k, &mut c, 2), Ok(()));
    assert_eq!(PackedB::new(Transpose::No, 2, 3, &b[..5], 2).err(), Some(GemmError::ShortB));
}

#[test]
fn a_packed_b_refuses_an_a_of_another_k() {
    let b = [1.0f32; 6];
    let packed = PackedB::new(Transpose::No, 2, 3, &b, 2).expect("a valid B");
    let a = [1.0f32; 8];
    let mut c = [0.0f32; 4];
    let p = PackedGemm {
        trans_a: Transpose::No,
        m: 2,
        alpha: 1.0,
        a: &a,
        lda: 4,
        b: &packed,
        beta: 0.0,
    };
    assert_eq!(p.run(FloatKernel::scalar(), &mut c, 2), Ok(()));
    assert_eq!(c, [3.0; 4]);
    assert_eq!(
        PackedGemm { a: &a[..6], ..p }.run(FloatKernel::scalar(), &mut c, 2),
        Err(GemmError::ShortA)
    );
    assert_eq!(
        PackedGemm { lda: 2, ..p }.run(FloatKernel::scalar(), &mut c, 2),
        Err(GemmError::LeadingDimension)
    );
}

#[test]
fn a_packed_b_reports_its_shape_and_bytes_and_packs_without_columns_or_depth() {
    let b = [1.0f32; 6];
    let packed = PackedB::new(Transpose::No, 2, 3, &b, 2).expect("a valid B");
    assert_eq!((packed.n(), packed.k()), (2, 3));
    assert_eq!(packed.bytes().len(), packed.size_in_bytes());
    assert_eq!(PackedB::bytes_for(2, 3), Some(packed.size_in_bytes()));
    assert_eq!(PackedB::bytes_for(usize::MAX, 3), None);
    let empty = PackedB::new(Transpose::No, 0, 3, &[], 0).expect("no column");
    assert_eq!(empty.size_in_bytes(), 0);
    // A product with a `B` of no depth only scales `C` by beta; one of no row writes nothing.
    let flat = PackedB::new(Transpose::No, 2, 0, &[], 2).expect("no depth");
    let p = PackedGemm {
        trans_a: Transpose::No,
        m: 2,
        alpha: 1.0,
        a: &[],
        lda: 0,
        b: &flat,
        beta: 0.5,
    };
    let mut c = [4.0f32; 4];
    assert_eq!(p.run(FloatKernel::scalar(), &mut c, 2), Ok(()));
    assert_eq!(c, [2.0; 4]);
    assert_eq!(PackedGemm { m: 0, ..p }.run(FloatKernel::scalar(), &mut c, 2), Ok(()));
    assert_eq!(c, [2.0; 4]);
}

#[test]
fn a_region_of_c_smaller_than_the_product_is_refused() {
    let (a, b) = ([1.0f32; 6], [1.0f32; 6]);
    let g = gemm_of(NN, [2, 2, 3], (1.0, 0.0), (&a, 3), (&b, 2));
    let mut c = [7.0f32; 4];
    for (rows, cols) in [(1, 2), (2, 1)] {
        let region = crate::inplace::StridedMut::new(&mut c, rows, cols, 2).expect("fits");
        assert_eq!(g.run_strided(FloatKernel::scalar(), region), Err(GemmError::ShortC));
    }
    assert_eq!(c, [7.0; 4]);
    let messages = [
        GemmError::LeadingDimension,
        GemmError::ShortA,
        GemmError::ShortB,
        GemmError::ShortC,
        GemmError::TooLarge,
        GemmError::BatchShape,
    ]
    .map(|e| e.to_string());
    assert_eq!(
        messages,
        [
            "a leading dimension is shorter than its row",
            "matrix A ends before its last row",
            "matrix B ends before its last row",
            "matrix C ends before its last row",
            "the shape of the product does not fit in memory",
            "the products of a batch differ in shape or in number from their outputs",
        ]
    );
}

/// The path of the original for a product of one row, by kernel: the AVX kernels of one row on x86_64 from AVX up,
/// the NEON vector kernel on aarch64 when `B` is not transposed, the kernels of many rows otherwise.
fn expected_single_row(kernel: FloatKernel, tb: Transpose) -> SingleRowKernel {
    match (kernel.choice(), tb) {
        #[cfg(target_arch = "x86_64")]
        (FloatChoice::Avx | FloatChoice::Fma3 | FloatChoice::Avx512F, Transpose::No) => {
            SingleRowKernel::AvxM1
        }
        #[cfg(target_arch = "x86_64")]
        (FloatChoice::Avx | FloatChoice::Fma3 | FloatChoice::Avx512F, Transpose::Yes) => {
            SingleRowKernel::AvxM1TransposeB
        }
        #[cfg(target_arch = "aarch64")]
        (FloatChoice::Neon, Transpose::No) => SingleRowKernel::NeonGemv,
        _ => SingleRowKernel::None,
    }
}

#[test]
fn a_product_of_one_row_takes_the_path_of_the_original() {
    let a = [1.0f32; 64];
    let b = [1.0f32; 64];
    for kernel in FloatKernel::available() {
        for tb in [Transpose::No, Transpose::Yes] {
            let g = gemm_of((Transpose::No, tb), [1, 4, 4], (1.0f32, 0.0), (&a, 4), (&b, 4));
            assert_eq!(single_row::path(&g, kernel, 4), expected_single_row(kernel, tb));
            let g1 = Gemm { beta: 1.0, ..g };
            assert_eq!(single_row::path(&g1, kernel, 4), expected_single_row(kernel, tb));
            // Another alpha or beta, or a transposed A, takes the kernels of many rows.
            for other in [Gemm { alpha: 0.5, ..g }, Gemm { beta: 0.5, ..g }] {
                assert_eq!(single_row::path(&other, kernel, 4), SingleRowKernel::None);
            }
            let ta = Gemm { trans_a: Transpose::Yes, ..g };
            assert_eq!(single_row::path(&ta, kernel, 4), SingleRowKernel::None);
            // `f64` has no path of one row in the original.
            let (a64, b64) = ([1.0f64; 16], [1.0f64; 16]);
            let g64 = gemm_of((Transpose::No, tb), [1, 4, 4], (1.0f64, 0.0), (&a64, 4), (&b64, 4));
            assert_eq!(single_row::path(&g64, kernel, 4), SingleRowKernel::None);
        }
        // One column with contiguous B and C: the same kernels on x86_64, with A and B swapped and A's
        // transposition flipped; never on aarch64.
        for ta in [Transpose::No, Transpose::Yes] {
            let g = gemm_of((ta, Transpose::No), [4, 1, 4], (1.0f32, 1.0), (&a, 4), (&b, 1));
            let flipped = match ta {
                Transpose::No => Transpose::Yes,
                Transpose::Yes => Transpose::No,
            };
            let want = if cfg!(target_arch = "aarch64") {
                SingleRowKernel::None
            } else {
                expected_single_row(kernel, flipped)
            };
            assert_eq!(single_row::path(&g, kernel, 1), want);
            assert_eq!(single_row::path(&g, kernel, 2), SingleRowKernel::None);
        }
    }
}

/// A product of one row (or one column) against the scalar kernel within [`bound`], with the leading dimensions
/// given, and `C` full of NaN when `beta` is 0: the original's paths of one row never read `C` then.
fn single_row_case(
    (ta, tb): (Transpose, Transpose),
    [m, n, k]: [usize; 3],
    beta: f32,
    (lda, ldb, ldc): (usize, usize, usize),
) {
    let (a_rows, b_rows) =
        (if ta == Transpose::Yes { k } else { m }, if tb == Transpose::Yes { n } else { k });
    let a: Vec<f32> = fractions(a_rows * lda, 7 + (m * 13 + k) as u64);
    let b: Vec<f32> = fractions(b_rows * ldb, 8 + (n * 11 + k) as u64);
    let c0: Vec<f32> =
        if beta == 0.0 { vec![f32::NAN; m * ldc] } else { fractions(m * ldc, 9 + n as u64) };
    let g = gemm_of((ta, tb), [m, n, k], (1.0, beta), (&a, lda), (&b, ldb));
    let mut scalar = c0.clone();
    g.run(FloatKernel::scalar(), &mut scalar, ldc).expect("a valid product");
    for kernel in FloatKernel::available() {
        let mut c = c0.clone();
        g.run(kernel, &mut c, ldc).expect("a valid product");
        for row in 0..m {
            for col in 0..n {
                let i = row * ldc + col;
                let start = if beta == 0.0 { 0.0 } else { c0[i] };
                let diff = (f64::from(c[i]) - f64::from(scalar[i])).abs();
                let limit = bound(&g, start, row, col);
                assert!(
                    diff <= limit,
                    "kernel {} {ta:?}/{tb:?} M{m} N{n} K{k} beta {beta} at ({row}, {col}): {:?} against {:?}",
                    kernel.name(),
                    c[i],
                    scalar[i]
                );
            }
            for col in n..ldc {
                let i = row * ldc + col;
                assert!(
                    c[i].to_bits() == c0[i].to_bits(),
                    "kernel {} wrote past row {row}",
                    kernel.name()
                );
            }
        }
    }
}

#[test]
fn products_of_one_row_or_one_column_are_within_the_tolerance_of_the_scalar_one() {
    let sizes: &[usize] = if MIRI {
        &[1, 3, 9, 17]
    } else {
        &[1, 2, 3, 4, 5, 7, 8, 9, 12, 15, 16, 17, 24, 31, 33, 63, 64, 65, 100, 129, 300]
    };
    let depths: &[usize] = if MIRI { &[1, 6] } else { &[1, 2, 3, 4, 5, 7, 8, 9, 17, 33, 257] };
    for &n in sizes {
        for &k in depths {
            for beta in [0.0, 1.0] {
                for t in [Transpose::No, Transpose::Yes] {
                    // One row: tight and strided leading dimensions.
                    let ldb = if t == Transpose::Yes { k } else { n };
                    single_row_case((Transpose::No, t), [1, n, k], beta, (k, ldb, n));
                    single_row_case((Transpose::No, t), [1, n, k], beta, (k, ldb + 3, n + 2));
                    // One column, `B` and `C` contiguous: `n` is the rows of A here.
                    let lda = if t == Transpose::Yes { n } else { k };
                    single_row_case((t, Transpose::No), [n, 1, k], beta, (lda, 1, 1));
                    single_row_case((t, Transpose::No), [n, 1, k], beta, (lda + 1, 1, 1));
                }
            }
        }
    }
}

#[test]
fn the_transposed_panels_of_each_kernel_match_the_portable_copy() {
    let cols_list: &[usize] = if MIRI { &[5, 16, 33] } else { &[1, 4, 15, 16, 17, 32, 33, 48, 70] };
    let rows_list: &[usize] = if MIRI { &[3, 9] } else { &[1, 2, 3, 4, 5, 8, 13, 128] };
    for &cols in cols_list {
        for &rows in rows_list {
            let ldb = rows + 2;
            let b: Vec<f32> = fractions(cols * ldb, (cols * 3 + rows) as u64);
            let len = pack::packed_len::<f32>(cols, rows);
            let mut want = vec![f32::NAN; len + 5];
            pack::transpose_pack_b(&mut want, &b, ldb, cols, rows);
            for kernel in FloatKernel::available() {
                let mut got = vec![f32::NAN; len + 5];
                <f32 as KernelElement>::transpose_pack_b(
                    kernel.choice(),
                    &mut got,
                    &b,
                    ldb,
                    cols,
                    rows,
                );
                let same = got.iter().zip(&want).all(|(x, y)| x.to_bits() == y.to_bits());
                assert!(same, "kernel {} cols {cols} rows {rows}", kernel.name());
            }
        }
    }
}
