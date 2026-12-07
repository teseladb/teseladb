//! The split of a batch of products (`MlasGemmBatch`): the number of tasks, and the same result as each product run
//! whole on the calling thread.

use super::{BatchSplit, batch_split, gemm_batch, packed_gemm_batch};
use crate::gemm::{Element, Gemm, GemmError, PackedB, PackedGemm, Transpose};
use crate::parallel::testing::Counting;
use crate::platform::FloatKernel;

fn values<T: Element>(len: usize, seed: usize) -> Vec<T> {
    (0..len).map(|i| T::from_f64((((i * 7 + seed * 13) % 23) as f64 - 11.0) / 8.0)).collect()
}

#[test]
fn split_follows_the_complexity_of_one_product() {
    // 64 × 64 × 16 = 65,536 multiplications ask for 2 threads.
    assert_eq!(
        batch_split::<f32>((64, 64, 16), 1, 8),
        BatchSplit { threads_per_gemm: 2, count_m: 2, count_n: 1 }
    );
    // A small product asks for one thread, and a batch of them for one task each.
    assert_eq!(batch_split::<f32>((4, 4, 4), 1, 8).tasks(1), 1);
    assert_eq!(batch_split::<f32>((4, 4, 4), 12, 8).tasks(12), 12);
    // The pool caps the threads; the batch shares them, rounded up.
    assert_eq!(batch_split::<f32>((512, 512, 512), 1, 6).threads_per_gemm, 6);
    assert_eq!(batch_split::<f32>((512, 512, 512), 4, 6).threads_per_gemm, 2);
    // More columns than rows: shares of 16 columns, no more shares than blocks.
    assert_eq!(
        batch_split::<f32>((1, 40, 65_536), 1, 8),
        BatchSplit { threads_per_gemm: 3, count_m: 1, count_n: 3 }
    );
    // No more shares of rows than rows.
    assert_eq!(batch_split::<f32>((3, 2, 1_000_000), 1, 8).threads_per_gemm, 3);
    // A pool of one thread.
    assert_eq!(batch_split::<f32>((512, 512, 512), 1, 1).threads_per_gemm, 1);
}

#[test]
fn split_of_double_is_capped_by_the_platform() {
    assert_eq!(batch_split::<f64>((1024, 1024, 1024), 1, 32).threads_per_gemm, 16);
    assert_eq!(batch_split::<f32>((1024, 1024, 1024), 1, 32).threads_per_gemm, 32);
    // Columns of a double share are a multiple of 8.
    assert_eq!(batch_split::<f64>((1, 20, 1_000_000), 1, 8).count_n, 3);
}

/// Runs `batch` products of `m × n × k` whole and as a batch on a pool of `threads`, and compares them.
fn check_batch<T: Element + Send + Sync>(
    (m, n, k): (usize, usize, usize),
    batch: usize,
    trans: (Transpose, Transpose),
    beta: T,
    threads: usize,
) -> usize {
    let a = values::<T>(batch * m * k, 1);
    let b = values::<T>(batch * k * n, 2);
    let c0 = values::<T>(batch * m * n, 3);
    let lda = if trans.0 == Transpose::No { k } else { m };
    let ldb = if trans.1 == Transpose::No { n } else { k };
    let products: Vec<Gemm<'_, T>> = (0..batch)
        .map(|i| Gemm {
            trans_a: trans.0,
            trans_b: trans.1,
            m,
            n,
            k,
            alpha: T::from(1.5),
            a: &a[i * m * k..],
            lda,
            b: &b[i * k * n..],
            ldb,
            beta,
        })
        .collect();
    let kernel = FloatKernel::scalar();
    let mut whole = c0.clone();
    for (g, c) in products.iter().zip(whole.chunks_mut(m * n)) {
        g.run(kernel, c, n).expect("a valid product");
    }
    let pool = Counting::new(threads);
    let mut split = c0;
    gemm_batch(&pool, kernel, &products, split.chunks_mut(m * n).collect(), n)
        .expect("a valid batch");
    assert_eq!(whole, split);
    pool.tasks.get()
}

/// Under Miri, where the cases at the original's sizes ran for over ten minutes each (each product runs whole and
/// split through the scalar kernel), the tests run smaller cases that take the same paths of the split: a share needs
/// 65,536 multiplications, so they stay near that. Natively both sets run.
const MIRI: bool = cfg!(miri);

#[test]
fn batch_split_along_rows_matches_the_whole_products() {
    let no = (Transpose::No, Transpose::No);
    let yes = (Transpose::Yes, Transpose::Yes);
    if !MIRI {
        assert_eq!(check_batch::<f32>((96, 32, 128), 2, yes, 0.5, 8), 8);
        assert_eq!(check_batch::<f64>((64, 64, 16), 3, no, 1.0, 4), 3);
        assert_eq!(check_batch::<f32>((64, 64, 16), 1, no, 0.0, 1), 0);
    }
    assert_eq!(check_batch::<f32>((64, 64, 16), 1, no, 0.0, 8), 2);
    // 64 × 32 × 65 multiplications ask for 3 threads, 2 for each of the two products.
    assert_eq!(check_batch::<f32>((64, 32, 65), 2, yes, 0.5, 8), 4);
    // Small products: one task each, and none on a pool of one thread.
    assert_eq!(check_batch::<f64>((8, 8, 8), 3, no, 1.0, 4), 3);
    assert_eq!(check_batch::<f32>((8, 8, 8), 1, no, 0.0, 1), 0);
}

#[test]
fn batch_split_along_columns_matches_the_whole_products() {
    let (no, no_yes, yes_no) = (
        (Transpose::No, Transpose::No),
        (Transpose::No, Transpose::Yes),
        (Transpose::Yes, Transpose::No),
    );
    if !MIRI {
        assert_eq!(check_batch::<f32>((2, 100, 1024), 1, no, 0.0, 8), 4);
        assert_eq!(check_batch::<f32>((3, 70, 1024), 2, no_yes, 2.0, 8), 4);
        assert_eq!(check_batch::<f64>((2, 50, 2048), 1, yes_no, 1.0, 8), 4);
    }
    // 2 × 40 × 820 multiplications ask for 2 threads, shares of 16 columns.
    assert_eq!(check_batch::<f32>((2, 40, 820), 1, no, 0.0, 8), 2);
    // 3 × 40 × 1093 ask for 3 threads, 2 for each of the two products.
    assert_eq!(check_batch::<f32>((3, 40, 1093), 2, no_yes, 2.0, 8), 4);
    // 2 × 24 × 1366 ask for 2 threads, shares of 8 columns of doubles.
    assert_eq!(check_batch::<f64>((2, 24, 1366), 1, yes_no, 1.0, 8), 2);
}

#[test]
fn shares_of_columns_write_c_in_place_with_its_leading_dimension() {
    // 2 × 40 by 65,536 asks for 3 shares of columns (16, 16, 8), and by half that for 2 (the only case under Miri);
    // `C` has 4 more columns per row than the product, which no share may touch. Every kernel of the CPU gives the
    // same bits split as whole, at 1 and 8 threads.
    let cases: &[(usize, usize)] =
        if MIRI { &[(820, 2)] } else { &[(65_536 / 40 + 1, 3), (820, 2)] };
    for &(k, shares) in cases {
        shares_of_columns(k, shares);
    }
}

/// [`shares_of_columns_write_c_in_place_with_its_leading_dimension`] with `k` columns of `A`, in `shares` shares.
fn shares_of_columns(k: usize, shares: usize) {
    let (m, n, ldc) = (2, 40, 44);
    let a = values::<f32>(m * k, 1);
    let b = values::<f32>(k * n, 2);
    let c0 = values::<f32>(m * ldc, 3);
    for kernel in FloatKernel::available() {
        for beta in [0.0, 0.5] {
            let g = Gemm {
                trans_a: Transpose::No,
                trans_b: Transpose::No,
                m,
                n,
                k,
                alpha: 1.0,
                a: &a,
                lda: k,
                b: &b,
                ldb: n,
                beta,
            };
            let mut whole = c0.clone();
            g.run(kernel, &mut whole, ldc).expect("a valid product");
            for threads in [1, 8] {
                let pool = Counting::new(threads);
                let mut split = c0.clone();
                gemm_batch(&pool, kernel, &[g], vec![&mut split[..]], ldc).expect("a valid batch");
                assert_eq!(
                    pool.tasks.get(),
                    if threads == 1 { 0 } else { shares },
                    "{}",
                    kernel.name()
                );
                assert_eq!(
                    whole.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    split.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                    "{} beta {beta} threads {threads}",
                    kernel.name()
                );
                for row in 0..m {
                    assert_eq!(split[row * ldc + n..][..ldc - n], c0[row * ldc + n..][..ldc - n]);
                }
            }
        }
    }
}

#[test]
fn packed_batch_matches_the_whole_products() {
    // A split along the rows and along the columns; under Miri only the columns as few as a split allows.
    let shapes: &[(usize, usize, usize)] = if MIRI {
        &[(64, 64, 16), (2, 40, 820)]
    } else {
        &[(64, 64, 16), (2, 100, 1024), (2, 40, 820)]
    };
    for &(m, n, k) in shapes {
        let a = values::<f32>(m * k, 1);
        let b = values::<f32>(k * n, 2);
        let packed = PackedB::new(Transpose::No, n, k, &b, n).expect("a valid B");
        let g = PackedGemm {
            trans_a: Transpose::No,
            m,
            alpha: 1.0,
            a: &a,
            lda: k,
            b: &packed,
            beta: 0.5,
        };
        let kernel = FloatKernel::scalar();
        let mut whole = values::<f32>(m * n, 3);
        let mut split = whole.clone();
        g.run(kernel, &mut whole, n).expect("a valid product");
        let pool = Counting::new(8);
        packed_gemm_batch(&pool, kernel, &[g], vec![&mut split[..]], n).expect("a valid batch");
        assert_eq!(whole, split);
        assert!(pool.tasks.get() > 1);
    }
}

#[test]
fn batch_of_mixed_shapes_is_refused() {
    let a = [1.0_f32; 4];
    let g = |m| Gemm {
        trans_a: Transpose::No,
        trans_b: Transpose::No,
        m,
        n: 1,
        k: 1,
        alpha: 1.0,
        a: &a,
        lda: 1,
        b: &a,
        ldb: 1,
        beta: 0.0,
    };
    let (mut c1, mut c2) = ([0.0_f32; 2], [0.0_f32; 2]);
    let pool = Counting::new(4);
    let err = gemm_batch(&pool, FloatKernel::scalar(), &[g(1), g(2)], vec![&mut c1, &mut c2], 1);
    assert_eq!(err, Err(GemmError::BatchShape));
    let err = gemm_batch(&pool, FloatKernel::scalar(), &[g(1)], vec![&mut c1, &mut c2], 1);
    assert_eq!(err, Err(GemmError::BatchShape));
}

#[test]
fn an_empty_batch_or_products_without_rows_or_columns_write_nothing() {
    let a = [1.0_f32; 4];
    let g = |m, n| Gemm {
        trans_a: Transpose::No,
        trans_b: Transpose::No,
        m,
        n,
        k: 1,
        alpha: 1.0,
        a: &a,
        lda: 1,
        b: &a,
        ldb: n.max(1),
        beta: 0.0,
    };
    let pool = Counting::new(4);
    let kernel = FloatKernel::scalar();
    let none: &[Gemm<'_, f32>] = &[];
    assert_eq!(gemm_batch(&pool, kernel, none, Vec::new(), 1), Ok(()));
    let mut c = [5.0_f32; 2];
    assert_eq!(gemm_batch(&pool, kernel, none, vec![&mut c], 1), Err(GemmError::BatchShape));
    for (m, n) in [(0, 2), (2, 0)] {
        assert_eq!(gemm_batch(&pool, kernel, &[g(m, n)], vec![&mut c], 2), Ok(()), "{m}×{n}");
    }
    let packed = PackedB::new(Transpose::No, 2, 1, &a, 2).expect("a valid B");
    let rowless = PackedGemm {
        trans_a: Transpose::No,
        m: 0,
        alpha: 1.0,
        a: &a,
        lda: 1,
        b: &packed,
        beta: 0.0,
    };
    assert_eq!(packed_gemm_batch(&pool, kernel, &[rowless], vec![&mut c], 2), Ok(()));
    assert_eq!(c, [5.0; 2]);
    assert_eq!(pool.tasks.get(), 0);
}
