// Origin: d73f61643af8e3bc509b9c25a9cd787cecfc600a7a8aab1ac91a4c81b4f126ba
// Origin: d14ab35419d8ea97c61bf70d5ee48a680cf5586c2a05fef9bac0c7d566cfa20d
// Origin: ea672052f5b80ff278613183f554ed44e75e1b5dac476bf77dd129941378f3cc
//! The symmetric product (026 T223, FR-081), from the original's `test_symm_qgemm*`: its short list of shapes, batches
//! and zero points of `A` on the original's fill, and its cases of extreme signed values, each with and without the
//! split among threads, against a plain triple loop over `(a - zero point of A) · b`. The original registers them only
//! where `MlasSymmQgemmPackBSize(16, 16, true)` is not 0 (aarch64, outside Miri here); elsewhere the tests check that it
//! is 0.
//!
//! The cases of extreme values run on every kernel against the exact sum, as the original's since its NEON kernel
//! adds each product into 32 bits before the next. Each kernel runs with the kernel of the cores with narrow loads
//! and with the other.

use super::{
    BENCH_CASES, SymmPackedB, SymmQgemm, SymmQgemmData, SymmShape, SymmSplit, symm_pack_b_size,
};
use crate::qgemm::{QGemmError, QuantKernel};

/// The bytes the kernels may read past the end of `A` in the original (`OVERRUN`).
const OVERRUN: usize = 15;
/// The threads of the split runs.
const THREADS: usize = 4;

/// The original's fill: whole numbers from 21 to 63, in steps of 7 modulo 43.
fn original_fill(len: usize) -> Vec<u8> {
    let mut value = 11u32;
    (0..len)
        .map(|_| {
            let out = (value + 21) as u8;
            value += 7;
            if value >= 43 {
                value -= 43;
            }
            out
        })
        .collect()
}

/// Every symmetric product of this CPU, each with the kernel of the cores with narrow loads and with the other.
fn products() -> Vec<SymmQgemm> {
    let mut out: Vec<SymmQgemm> = Vec::new();
    for s in QuantKernel::available().into_iter().filter_map(SymmQgemm::new) {
        for narrow in [false, true] {
            let p = s.on_narrow_load_core(narrow);
            if !out.iter().any(|q| q.name() == p.name() && q.takes_narrow_load_kernel() == narrow) {
                out.push(p);
            }
        }
    }
    out
}

/// Runs the tasks over [`THREADS`] threads; test code, as the whole module (the dependency check reads the attribute).
#[cfg(test)]
fn threads(tasks: &mut [&mut (dyn FnMut() + Send)]) {
    let per = tasks.len().div_ceil(THREADS).max(1);
    std::thread::scope(|scope| {
        for chunk in tasks.chunks_mut(per) {
            scope.spawn(move || {
                for task in chunk.iter_mut() {
                    task();
                }
            });
        }
    });
}

/// One case of the original's `Test`.
struct Case<'a> {
    shape: SymmShape,
    batch: usize,
    offa: i32,
    a: &'a [u8],
    b: &'a [i8],
}

impl Case<'_> {
    /// The original's `ReferenceQgemm`: `Σ (b - 0) · (a - offa)` in 32 bits.
    fn reference(&self) -> Vec<i32> {
        let SymmShape { m, n, k } = self.shape;
        let mut out = vec![0i32; m * n * self.batch];
        for batch in 0..self.batch {
            let a = &self.a[m * k * batch..];
            let b = &self.b[k * n * batch..];
            for row in 0..m {
                for col in 0..n {
                    let av = |kk: usize| i32::from(a[row * k + kk] as i8);
                    let bv = |kk: usize| i32::from(b[kk * n + col]);
                    out[batch * m * n + row * n + col] = (0..k)
                        .fold(0i32, |acc, kk| acc.wrapping_add(bv(kk) * (av(kk) - self.offa)));
                }
            }
        }
        out
    }

    /// Runs the case on every product, whole and split among threads, against the reference.
    fn run(&self, products: &[SymmQgemm]) {
        let SymmShape { m, n, k } = self.shape;
        let want = &self.reference();
        for p in products {
            let packed: Vec<SymmPackedB> = (0..self.batch)
                .map(|i| {
                    p.pack_b((n, k), &self.b[k * n * i..], n, true, self.offa).expect("packed")
                })
                .collect();
            for split in [false, true] {
                let mut c = vec![-1i32; m * n * self.batch];
                let mut data: Vec<SymmQgemmData<'_>> = c
                    .chunks_mut(m * n)
                    .zip(&packed)
                    .enumerate()
                    .map(|(i, (c, b))| SymmQgemmData {
                        a: &self.a[m * k * i..],
                        lda: k,
                        b,
                        c,
                        ldc: n,
                    })
                    .collect();
                let done = if split {
                    p.batch_parallel(self.shape, &mut data, THREADS, &threads)
                } else {
                    p.batch(self.shape, &mut data)
                };
                assert_eq!(done, Ok(()));
                assert!(
                    c == *want,
                    "{} narrow={} split={split}: Batch={} M={m}, N={n}, K={k}, offa={}",
                    p.name(),
                    p.takes_narrow_load_kernel(),
                    self.batch,
                    self.offa
                );
            }
        }
    }
}

/// The original's `Test(M, N, K, BatchSize, offa)` on its fill.
fn test(products: &[SymmQgemm], (m, n, k): (usize, usize, usize), batch: usize, offa: i32) {
    let a = original_fill(k * m * batch + OVERRUN);
    let b: Vec<i8> = original_fill(n * k * batch).into_iter().map(|x| x as i8).collect();
    Case { shape: SymmShape { m, n, k }, batch, offa, a: &a, b: &b }.run(products);
}

/// The products of this CPU, or `None` after checking that the original has none here.
fn products_or_none() -> Option<Vec<SymmQgemm>> {
    let products = products();
    if products.is_empty() {
        assert_eq!(symm_pack_b_size(QuantKernel::detect(), 16, 16, true), 0);
        return None;
    }
    Some(products)
}

#[test]
fn the_short_list_of_the_original_gives_the_reference_bits() {
    let Some(products) = products_or_none() else { return };
    for b in 1..16 {
        test(&products, (b, b, b), 1, 21);
        test(&products, (b, b, b), 2 + b / 4, -21);
    }
    for b in 1..16 {
        test(&products, (b, b, b), 1, 17);
    }
    let mut b = 16;
    while b <= 256 {
        test(&products, (b, b, b), 1, -1);
        b <<= 1;
    }
    for b in (256..320).step_by(32) {
        test(&products, (b, b, b), 1, 85);
    }
    for b in 1..96 {
        test(&products, (1, b, 32), 1, 0);
        test(&products, (1, 32, b), 1, 0);
        test(&products, (1, b, b), 1, 0);
        test(&products, (1, b, 32), 3, 0);
        test(&products, (1, 32, b), 5, 0);
    }
}

#[test]
fn the_large_shapes_of_the_original_give_the_reference_bits() {
    let Some(products) = products_or_none() else { return };
    test(&products, (43, 500, 401), 7, 113);
    test(&products, (2003, 212, 1020), 3, -5);
    test(&products, (202, 2003, 1023), 3, 15);
}

/// The original's `SymmQgemmS8SignedInputTest`: `A` and `B` cycle through extreme signed values.
#[test]
fn the_extreme_signed_values_give_the_reference_bits() {
    const A_VALUES: [i8; 8] = [-128, -1, 0, 1, 127, -64, 64, -33];
    const B_VALUES: [i8; 8] = [-128, -1, 0, 1, 127, -100, 100, 42];
    let Some(products) = products_or_none() else { return };
    for k in [1, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33] {
        for m in [1, 2, 3, 4, 5, 7, 8, 9] {
            for n in [16, 32] {
                for offa in [0, -128, 127] {
                    let a: Vec<u8> = (0..m * k + OVERRUN).map(|i| A_VALUES[i % 8] as u8).collect();
                    let b: Vec<i8> = (0..k * n).map(|i| B_VALUES[i % 8]).collect();
                    Case { shape: SymmShape { m, n, k }, batch: 1, offa, a: &a, b: &b }
                        .run(&products);
                }
            }
        }
    }
}

#[test]
fn every_kernel_sums_two_products_of_minus_128_exactly() {
    let Some(products) = products_or_none() else { return };
    let a = vec![0x80u8; 16 + OVERRUN];
    let b = vec![-128i8; 16];
    let case = Case { shape: SymmShape { m: 1, n: 1, k: 16 }, batch: 1, offa: 0, a: &a, b: &b };
    assert_eq!(case.reference(), vec![16 * 16_384]);
    case.run(&products);
}

#[test]
fn the_symmetric_product_is_only_on_aarch64_for_a_signed_a() {
    assert!(SymmQgemm::new(QuantKernel::scalar()).is_none());
    for kernel in QuantKernel::available() {
        let want = match kernel.name() {
            _ if !cfg!(target_arch = "aarch64") || cfg!(miri) => None,
            "neon" => Some("neon"),
            "dot" | "i8mm" => Some("sdot"),
            _ => None,
        };
        let got = SymmQgemm::new(kernel);
        assert_eq!(got.map(|s| s.name()), want, "{kernel}");
        let Some(s) = got else {
            assert_eq!(symm_pack_b_size(kernel, 16, 16, true), 0);
            continue;
        };
        assert_eq!(s.kernel_output_count(), 4);
        assert_eq!(s.pack_b_size(16, 16, false), 0);
        assert_eq!(s.pack_b_size(16, 16, true), 320);
        // 32 columns: 32 sums of 4 bytes and 32 panels of 16 bytes, 640 bytes, already a multiple of 64.
        assert_eq!(s.pack_b_size(17, 1, true), 640);
        assert_eq!(
            s.pack_b((16, 16), &[0; 256], 16, false, 0).map(|_| ()),
            Err(QGemmError::Unsupported)
        );
    }
}

#[test]
fn short_operands_and_other_packings_are_refused() {
    let Some(products) = products_or_none() else { return };
    let shape = SymmShape { m: 3, n: 5, k: 7 };
    for p in &products {
        assert_eq!(p.pack_b((5, 7), &[0; 34], 5, true, 0).map(|_| ()), Err(QGemmError::ShortB));
        let b = p.pack_b((5, 7), &[1; 35], 5, true, 3).expect("packed");
        let other = p.pack_b((5, 6), &[1; 30], 5, true, 3).expect("packed");
        let a = [1u8; 21];
        let mut c = [0i32; 15];
        let run = |a: &[u8], b: &SymmPackedB, c: &mut [i32]| {
            p.batch(shape, &mut [SymmQgemmData { a, lda: 7, b, c, ldc: 5 }])
        };
        assert_eq!(run(&a[..20], &b, &mut c), Err(QGemmError::ShortA));
        assert_eq!(run(&a, &b, &mut c[..14]), Err(QGemmError::ShortC));
        assert_eq!(run(&a, &other, &mut c), Err(QGemmError::PackedMismatch));
        assert_eq!(c, [0; 15]);
        assert_eq!(run(&a, &b, &mut c), Ok(()));
        assert_eq!(c, [7 * (1 - 3); 15]);
    }
}

#[test]
fn a_packing_for_other_columns_or_another_dispatch_is_refused_and_a_packing_reports_its_bytes() {
    let Some(products) = products_or_none() else { return };
    let shape = SymmShape { m: 1, n: 5, k: 7 };
    for p in &products {
        let b = p.pack_b((5, 7), &[1; 35], 5, true, 3).expect("packed");
        assert_eq!((b.n(), b.k()), (5, 7));
        assert_eq!(b.size_in_bytes(), b.buffers().iter().map(|x| x.len()).sum::<usize>());
        if let Some(own) = SymmQgemm::new(QuantKernel::detect()) {
            let size = symm_pack_b_size(QuantKernel::detect(), 16, 16, true);
            assert_eq!(size, own.pack_b_size(16, 16, true));
        }
        let wider = p.pack_b((6, 7), &[1; 42], 6, true, 3).expect("packed");
        let a = [1u8; 7];
        let mut c = [0i32; 5];
        let mismatch =
            p.batch(shape, &mut [SymmQgemmData { a: &a, lda: 7, b: &wider, c: &mut c, ldc: 5 }]);
        assert_eq!(mismatch, Err(QGemmError::PackedMismatch));
        // Another dispatch's packing of the same shape.
        if let Some(q) = products.iter().find(|q| q.name() != p.name()) {
            let theirs = q.pack_b((5, 7), &[1; 35], 5, true, 3).expect("packed");
            let data = SymmQgemmData { a: &a, lda: 7, b: &theirs, c: &mut c, ldc: 5 };
            assert_eq!(p.batch(shape, &mut [data]), Err(QGemmError::PackedMismatch));
        }
        // An `A` of one row shorter than its packed depth is copied before the kernel reads it.
        let data = SymmQgemmData { a: &a, lda: 7, b: &b, c: &mut c, ldc: 5 };
        assert_eq!(p.batch(shape, &mut [data]), Ok(()));
        assert_eq!(c, [7 * (1 - 3); 5], "{}", p.name());
    }
}

#[test]
fn products_without_rows_columns_or_depth_write_what_the_original_writes() {
    let Some(products) = products_or_none() else { return };
    for p in &products {
        let b = p.pack_b((5, 0), &[], 5, true, 3).expect("packed");
        let mut c = [-1i32; 10];
        let data = SymmQgemmData { a: &[], lda: 0, b: &b, c: &mut c, ldc: 5 };
        // No depth: every sum of `C` is 0.
        assert_eq!(p.batch(SymmShape { m: 2, n: 5, k: 0 }, &mut [data]), Ok(()));
        assert_eq!(c, [0; 10], "{}", p.name());
        // No column packs nothing, so a product without columns has no packed `B` to run with.
        assert_eq!(p.pack_b((0, 7), &[], 0, true, 3).map(|_| ()), Err(QGemmError::Unsupported));
        let b = p.pack_b((5, 7), &[1; 35], 5, true, 3).expect("packed");
        let mut c = [-1i32; 10];
        let rowless = SymmShape { m: 0, n: 5, k: 7 };
        let data = SymmQgemmData { a: &[1; 14], lda: 7, b: &b, c: &mut c, ldc: 5 };
        assert_eq!(p.batch(rowless, &mut [data]), Ok(()));
        let data = SymmQgemmData { a: &[1; 14], lda: 7, b: &b, c: &mut c, ldc: 5 };
        assert_eq!(p.batch_parallel(rowless, &mut [data], 4, &threads), Ok(()));
        for shape in [SymmShape { m: 2, n: 0, k: 7 }, SymmShape { m: 2, n: 5, k: 7 }] {
            assert_eq!(p.batch_parallel(shape, &mut [], 4, &threads), Ok(()));
        }
        assert_eq!(c, [-1; 10], "{}", p.name());
    }
}

#[test]
fn the_split_of_a_batch_covers_every_element_once() {
    // Under Miri the first of each three run: the small shapes.
    let shapes =
        [(1, 1, 1), (2003, 212, 1020), (202, 2003, 1023), (5, 17, 3), (64, 64, 64), (16, 300, 9)];
    for (i, &(m, n, k)) in shapes.iter().enumerate() {
        if !crate::miri_sample::runs(i, 3) {
            continue;
        }
        for batch in [1, 3, 7] {
            for max_threads in [1, 2, 4, 6, 64] {
                let split = SymmSplit::new(SymmShape { m, n, k }, batch, max_threads, 4);
                let mut seen = vec![0u8; batch * m * n];
                for tid in 0..split.tasks() {
                    let t = split.task(tid);
                    assert!(t.mc >= 1 && t.mc <= 4 && t.nc >= 1, "{t:?}");
                    assert_eq!(t.n0 % 16, 0, "{t:?}");
                    for r in t.m0..t.m0 + t.mc {
                        for c in t.n0..t.n0 + t.nc {
                            seen[t.gemm * m * n + r * n + c] += 1;
                        }
                    }
                }
                assert!(
                    seen.iter().all(|&x| x == 1),
                    "{m}x{n}x{k} batch {batch} threads {max_threads}"
                );
            }
        }
    }
}

#[test]
fn the_bench_cases_are_the_original_ones() {
    assert_eq!(BENCH_CASES.len(), 21);
    assert!(BENCH_CASES.iter().all(|c| c[0] == 512 && [1, 4, 6].contains(&c[4])));
    assert_eq!(BENCH_CASES[0], [512, 32128, 768, 1, 1]);
    assert_eq!(BENCH_CASES[20], [512, 64, 512, 12, 6]);
}
