//! The split of a batch of quantized products (`MlasGemmBatch` of `qgemm.cpp`): the number of tasks, and the same
//! bits as each product run whole on the calling thread.

use super::{qgemm_batch, qgemm_batch_split};
use crate::gemm::BatchSplit;
use crate::parallel::testing::Counting;
use crate::qgemm::{
    PackedQuantB, QGemm, QGemmError, QuantB, QuantKernel, QuantOperand, ZeroPointB,
};

/// Under Miri, where the split along the columns at its original size (131,000 multiplications, whole and split, with
/// every kernel) ran for minutes, the tests take a product of half that, split in two shares: a share needs 65,536
/// multiplications. Natively both run.
const MIRI: bool = cfg!(miri);

/// The product split along the columns: its shape and its shares, those of the original's size natively.
fn column_cases() -> &'static [((usize, usize, usize), usize)] {
    if MIRI { &[((2, 40, 820), 2)] } else { &[((2, 40, 1_639), 3), ((2, 40, 820), 2)] }
}

fn bytes(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 37 + seed * 101) % 251) as u8).collect()
}

#[test]
fn split_follows_the_complexity_of_the_whole_batch() {
    // 64 × 64 × 16 = 65,536 multiplications ask for 2 threads.
    assert_eq!(
        qgemm_batch_split((64, 64, 16), 1, 8),
        BatchSplit { threads_per_gemm: 2, count_m: 2, count_n: 1 }
    );
    // The batch's work counts whole and its threads are divided rounding down: 4 products of 64 × 64 × 16 ask for 5
    // threads, 1 each; 12 small ones get 1 each.
    assert_eq!(qgemm_batch_split((64, 64, 16), 4, 8).threads_per_gemm, 1);
    assert_eq!(qgemm_batch_split((4, 4, 4), 12, 8).tasks(12), 12);
    assert_eq!(qgemm_batch_split((512, 512, 512), 2, 6).threads_per_gemm, 3);
    // More columns than rows: shares of 16 columns, no more shares than blocks.
    assert_eq!(
        qgemm_batch_split((1, 40, 65_536), 1, 8),
        BatchSplit { threads_per_gemm: 3, count_m: 1, count_n: 3 }
    );
    assert_eq!(qgemm_batch_split((3, 2, 1_000_000), 1, 8).threads_per_gemm, 3);
    assert_eq!(qgemm_batch_split((512, 512, 512), 1, 1).threads_per_gemm, 1);
}

/// Runs `batch` products of `m × n × k` whole and as a batch on `threads` threads with every kernel, `C` with 3
/// columns more than `n`, and returns the tasks of the split.
fn check_batch(
    (m, n, k): (usize, usize, usize),
    batch: usize,
    packed: bool,
    threads: usize,
) -> usize {
    let ldc = n + 3;
    let a = bytes(batch * m * k, 1);
    let b = bytes(k * n, 2);
    let zb = bytes(n, 3);
    let mut tasks = 0;
    const SIGNS: [(bool, bool); 3] = [(false, false), (false, true), (true, true)];
    for (kernel_index, kernel) in QuantKernel::available().into_iter().enumerate() {
        for (sign_index, signs) in SIGNS.into_iter().enumerate() {
            // Under Miri every kernel with one of the signs, another for each kernel: a split needs 65,536
            // multiplications, and every pair ran for over half an hour in all.
            if !crate::miri_sample::runs(kernel_index * SIGNS.len() + sign_index, SIGNS.len() + 1) {
                continue;
            }
            let plain = QuantOperand { data: &b, ld: n, signed: signs.1 };
            let packed_b = PackedQuantB::new(kernel, signs.0, n, k, plain).expect("a valid B");
            let products: Vec<QGemm<'_>> = (0..batch)
                .map(|i| QGemm {
                    m,
                    n,
                    k,
                    a: QuantOperand { data: &a[i * m * k..], ld: k, signed: signs.0 },
                    zero_point_a: 3,
                    b: if packed { QuantB::Packed(&packed_b) } else { QuantB::Plain(plain) },
                    zero_point_b: if i % 2 == 0 {
                        ZeroPointB::Column(&zb)
                    } else {
                        ZeroPointB::Tensor(7)
                    },
                })
                .collect();
            let c0: Vec<i32> = (0..batch * m * ldc).map(|i| i as i32 - 50).collect();
            let mut whole = c0.clone();
            for (g, c) in products.iter().zip(whole.chunks_mut(m * ldc)) {
                g.run(kernel, c, ldc).expect("a valid product");
            }
            let pool = Counting::new(threads);
            let mut split = c0.clone();
            qgemm_batch(&pool, kernel, &products, split.chunks_mut(m * ldc).collect(), ldc)
                .expect("a valid batch");
            assert_eq!(whole, split, "{} {signs:?}", kernel.name());
            tasks = pool.tasks.get();
        }
    }
    tasks
}

#[test]
fn batch_split_along_rows_writes_c_in_place() {
    assert_eq!(check_batch((64, 64, 16), 1, false, 8), 2);
    // 2 · 33 × 20 × 200 asks for 5 threads, 4 on this pool: 2 shares of rows per product.
    assert_eq!(check_batch((33, 20, 200), 2, true, 4), 4);
    assert_eq!(check_batch((64, 64, 16), 1, false, 1), 0);
}

#[test]
fn batch_split_along_columns_writes_c_in_place() {
    // 2 × 40 by 1,639 asks for 3 threads: shares of 16, 16 and 8 columns, the last ones of a packed B included; by
    // 820, 2 threads: shares of 32 and 8 columns.
    for &(shape, shares) in column_cases() {
        assert_eq!(check_batch(shape, 1, false, 8), shares);
        assert_eq!(check_batch(shape, 1, true, 8), shares);
    }
}

/// The output processor runs inside each share on its sums and writes the share's own rows and columns of the
/// processed output, every element once (`MLAS_QGEMM_OUTPUT_PROCESSOR::Process`): sums doubled into `i64` here, against the
/// sums of the batch without a processor.
#[test]
fn processor_runs_inside_each_share_on_its_rows_and_columns() {
    use super::qgemm_batch_with;
    use crate::inplace::StridedMut;
    use std::ops::Range;
    let columns = column_cases().iter().map(|&(shape, shares)| (shape, 1, 8, shares));
    let cases = [((33, 20, 200), 2, 4, 4), ((64, 64, 16), 1, 1, 0)].into_iter().chain(columns);
    for ((m, n, k), batch, threads, tasks) in cases {
        let a = bytes(batch * m * k, 1);
        let b = bytes(k * n, 2);
        let kernel = QuantKernel::scalar();
        let products: Vec<QGemm<'_>> = (0..batch)
            .map(|i| QGemm {
                m,
                n,
                k,
                a: QuantOperand { data: &a[i * m * k..], ld: k, signed: false },
                zero_point_a: 3,
                b: QuantB::Plain(QuantOperand { data: &b, ld: n, signed: false }),
                zero_point_b: ZeroPointB::Tensor(7),
            })
            .collect();
        let mut plain = vec![0i32; batch * m * n];
        qgemm_batch(&Counting::new(1), kernel, &products, plain.chunks_mut(m * n).collect(), n)
            .expect("a valid batch");
        let process = |index: usize,
                       columns: Range<usize>,
                       sums: &mut StridedMut<'_, i32>,
                       out: &mut StridedMut<'_, i64>| {
            assert!(index < batch && columns.len() == sums.cols() && columns.end <= n);
            for row in 0..sums.rows() {
                for (o, &s) in out.row_mut(row).iter_mut().zip(sums.row(row)) {
                    *o = 2 * i64::from(s);
                }
            }
            Ok(())
        };
        let pool = Counting::new(threads);
        let mut sums = vec![0i32; batch * m * n];
        let mut doubled = vec![-1i64; batch * m * n];
        qgemm_batch_with(
            &pool,
            kernel,
            (&products, sums.chunks_mut(m * n).collect(), n),
            (doubled.chunks_mut(m * n).collect(), n),
            &process,
        )
        .expect("a valid batch");
        assert_eq!(sums, plain);
        assert_eq!(doubled, plain.iter().map(|&s| 2 * i64::from(s)).collect::<Vec<_>>());
        assert_eq!(pool.tasks.get(), tasks, "[{m},{n},{k}] × {batch} on {threads}");
    }
}

#[test]
fn batch_of_mixed_shapes_or_short_outputs_is_refused() {
    let a = [1u8; 8];
    let g = |m| QGemm {
        m,
        n: 1,
        k: 1,
        a: QuantOperand { data: &a, ld: 1, signed: false },
        zero_point_a: 0,
        b: QuantB::Plain(QuantOperand { data: &a, ld: 1, signed: false }),
        zero_point_b: ZeroPointB::Tensor(0),
    };
    let (mut c1, mut c2) = ([0i32; 2], [0i32; 2]);
    let pool = Counting::new(4);
    let kernel = QuantKernel::scalar();
    let err = qgemm_batch(&pool, kernel, &[g(1), g(2)], vec![&mut c1, &mut c2], 1);
    assert_eq!(err, Err(QGemmError::ShortC));
    let err = qgemm_batch(&pool, kernel, &[g(3)], vec![&mut c1], 1);
    assert_eq!(err, Err(QGemmError::ShortC));
    assert_eq!(c1, [0, 0]);
    // As many outputs as products, and as many processed outputs as products.
    let err = qgemm_batch(&pool, kernel, &[g(1)], vec![&mut c1, &mut c2], 1);
    assert_eq!(err, Err(QGemmError::ShortC));
    let process = |_: usize,
                   _: std::ops::Range<usize>,
                   _: &mut crate::inplace::StridedMut<'_, i32>,
                   _: &mut crate::inplace::StridedMut<'_, i32>| Ok(());
    let mut p = [0i32; 2];
    let err = super::qgemm_batch_with(
        &pool,
        kernel,
        (&[g(1), g(1)], vec![&mut c1, &mut c2], 1),
        (vec![&mut p], 1),
        &process,
    );
    assert_eq!(err, Err(QGemmError::ShortC));
    assert_eq!(c1, [0, 0]);
}

#[test]
fn an_empty_batch_or_a_product_without_rows_or_columns_writes_nothing() {
    let a = [1u8; 4];
    let g = |m, n| QGemm {
        m,
        n,
        k: 1,
        a: QuantOperand { data: &a, ld: 1, signed: false },
        zero_point_a: 0,
        b: QuantB::Plain(QuantOperand { data: &a, ld: n.max(1), signed: false }),
        zero_point_b: ZeroPointB::Tensor(0),
    };
    let pool = Counting::new(4);
    let kernel = QuantKernel::scalar();
    assert_eq!(qgemm_batch(&pool, kernel, &[], Vec::new(), 1), Ok(()));
    let mut c = [5i32; 2];
    assert_eq!(qgemm_batch(&pool, kernel, &[], vec![&mut c], 1), Err(QGemmError::ShortC));
    for (m, n) in [(0, 2), (2, 0)] {
        assert_eq!(qgemm_batch(&pool, kernel, &[g(m, n)], vec![&mut c], 2), Ok(()), "{m}×{n}");
        assert_eq!(c, [5, 5]);
    }
    assert_eq!(pool.tasks.get(), 0);
}
