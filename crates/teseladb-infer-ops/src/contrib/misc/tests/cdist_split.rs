//! CDist runs its product as the original's `CalculateSqeuclidean` (026 T280, FR-124): on x86_64 `math::Gemm` with the
//! operator's pool, elsewhere a product on one thread (`cdist.cc:61-82`), against one thread with the same bits.

use teseladb_infer::tensor::Element;
use teseladb_infer_math::gemm::{Element as GemmElement, batch_split};
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

/// The threads of the split runs.
const THREADS: usize = 4;

/// The tasks the original's product of `m × n × k` runs on [`THREADS`] threads: none off x86_64 or when it stays on
/// the calling thread.
fn product_tasks<T: GemmElement>(m: usize, n: usize, k: usize) -> usize {
    if !cfg!(target_arch = "x86_64") {
        return 0;
    }
    match batch_split::<T>((m, n, k), 1, THREADS).tasks(1) {
        1 => 0,
        tasks => tasks,
    }
}

/// CDist of `m` rows against `n` rows of `k` features at `threads` threads: the bits of the output and the tasks.
fn run<T: Element + Into<f64>>(
    (m, n, k): (usize, usize, usize),
    threads: usize,
    of: fn(f32) -> T,
) -> (Vec<u64>, usize) {
    let mut t = OpTester::with_domain("CDist", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_string("metric", "sqeuclidean");
    let values =
        |seed, count| uniform(seed, count, -1.0, 1.0).into_iter().map(of).collect::<Vec<T>>();
    t.add_input::<T>(&[m, k], &values(1, m * k));
    t.add_input::<T>(&[n, k], &values(2, n * k));
    t.add_output::<T>(&[m, n], &vec![of(0.0); m * n]);
    t.set_threads(threads);
    let outputs = t.outputs().expect("the node runs");
    let bits = outputs[0]
        .as_slice::<T>()
        .expect("floats")
        .iter()
        .map(|&x| Into::<f64>::into(x).to_bits())
        .collect();
    (bits, t.tasks_run())
}

/// 64 rows against 48 of 32 features: a product the original splits on x86_64, for `f32` and `f64`.
#[test]
fn the_product_runs_on_the_pool_where_the_original_passes_it() {
    let (m, n, k) = (64, 48, 32);
    let (alone, none) = run::<f32>((m, n, k), 1, |v| v);
    assert_eq!(none, 0);
    let (shared, tasks) = run::<f32>((m, n, k), THREADS, |v| v);
    assert_eq!(shared, alone);
    assert_eq!(tasks, product_tasks::<f32>(m, n, k));
    let (alone, none) = run::<f64>((m, n, k), 1, f64::from);
    assert_eq!(none, 0);
    let (shared, tasks) = run::<f64>((m, n, k), THREADS, f64::from);
    assert_eq!(shared, alone);
    assert_eq!(tasks, product_tasks::<f64>(m, n, k));
    if cfg!(target_arch = "x86_64") {
        assert!(product_tasks::<f32>(m, n, k) > 0);
    }
}
