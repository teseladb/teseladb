//! The bounds the kernels' entry points check before any `unsafe` call (D-151): each refusal with its message, and the
//! entry points of one row a type without such kernels never reaches.

use super::{KernelArgs, KernelElement, SingleRowArgs, SingleRowKernel, check_single_row, run};
use crate::gemm::pack::packed_len;
use crate::inplace::StridedMut;
use crate::platform::FloatChoice;

/// The sizes of one call of [`run`]: the shape, the leading dimension of `A`, and the lengths of `A`, `B` and the
/// region of `C`.
#[derive(Clone, Copy)]
struct Call {
    m: usize,
    n: usize,
    k: usize,
    lda: usize,
    a_len: usize,
    b_len: usize,
    c_rows: usize,
    c_cols: usize,
}

/// A call of 2 rows, 3 columns and depth 4 whose slices hold exactly what the kernel touches.
fn fitting() -> Call {
    Call {
        m: 2,
        n: 3,
        k: 4,
        lda: 4,
        a_len: 8,
        b_len: packed_len::<f32>(3, 4),
        c_rows: 2,
        c_cols: 3,
    }
}

/// Runs the scalar kernel on whole numbers with the sizes of `call`; returns the rows it took and `C`.
fn run_call(call: Call) -> (usize, Vec<f32>) {
    let a: Vec<f32> = (0..call.a_len).map(|i| i as f32).collect();
    let b: Vec<f32> = (0..call.b_len).map(|i| (i % 5) as f32).collect();
    let mut c = vec![1.0f32; call.c_rows.max(1) * call.c_cols.max(1)];
    let ld = call.c_cols.max(1);
    let region = StridedMut::new(&mut c, call.c_rows, call.c_cols, ld).expect("a region inside C");
    let args = KernelArgs {
        a: &a,
        lda: call.lda,
        b: &b,
        c: region,
        m: call.m,
        n: call.n,
        k: call.k,
        alpha: 1.0,
        zero_mode: false,
    };
    let rows = run(FloatChoice::Scalar, args);
    (rows, c)
}

#[test]
fn the_scalar_kernel_takes_every_row_of_a_fitting_call_and_adds_to_c() {
    let (rows, c) = run_call(fitting());
    assert_eq!(rows, 2);
    // Row 0 of A is 0..4; column 0 of the packed B holds elements 0, 16, 32, 48 of the panel (16 columns), i.e. 0, 1,
    // 2, 3 modulo 5: 0·0 + 1·1 + 2·2 + 3·3 = 14, plus the initial 1.
    assert_eq!(c[0], 15.0);
}

#[test]
#[should_panic(expected = "a kernel call without work")]
fn a_call_without_rows_is_refused() {
    run_call(Call { m: 0, ..fitting() });
}

#[test]
#[should_panic(expected = "a kernel call without work")]
fn a_call_without_columns_is_refused() {
    run_call(Call { n: 0, ..fitting() });
}

#[test]
#[should_panic(expected = "a kernel call without work")]
fn a_call_without_depth_is_refused() {
    run_call(Call { k: 0, ..fitting() });
}

#[test]
#[should_panic(expected = "matrix A shorter than its rows")]
fn a_leading_dimension_of_a_below_its_depth_is_refused() {
    run_call(Call { lda: 3, ..fitting() });
}

#[test]
#[should_panic(expected = "matrix A shorter than its rows")]
fn an_a_shorter_than_its_rows_is_refused() {
    run_call(Call { a_len: 7, ..fitting() });
}

#[test]
#[should_panic(expected = "matrix B shorter than its panels")]
fn a_b_shorter_than_its_panels_is_refused() {
    run_call(Call { b_len: packed_len::<f32>(3, 4) - 1, ..fitting() });
}

#[test]
#[should_panic(expected = "matrix C shorter than its rows")]
fn a_c_with_fewer_rows_is_refused() {
    run_call(Call { c_rows: 1, ..fitting() });
}

#[test]
#[should_panic(expected = "matrix C shorter than its rows")]
fn a_c_with_fewer_columns_is_refused() {
    run_call(Call { c_cols: 2, ..fitting() });
}

/// The sizes of one call of a kernel of one row: `k`, `n`, the leading dimension of `B` and the lengths of `A`, `B`
/// and `C`.
#[derive(Clone, Copy)]
struct Row {
    k: usize,
    n: usize,
    ldb: usize,
    a_len: usize,
    b_len: usize,
    c_len: usize,
}

/// `k = 3`, `n = 2`, `B` stored `3 × 2` with leading dimension 2.
fn fitting_row() -> Row {
    Row { k: 3, n: 2, ldb: 2, a_len: 3, b_len: 6, c_len: 2 }
}

fn check_row(row: Row, transposed: bool) {
    let a = vec![0.0f32; row.a_len];
    let b = vec![0.0f32; row.b_len];
    let mut c = vec![0.0f32; row.c_len];
    let args = SingleRowArgs {
        a: &a,
        b: &b,
        ldb: row.ldb,
        c: &mut c,
        k: row.k,
        n: row.n,
        zero_mode: true,
    };
    check_single_row(&args, transposed);
}

#[test]
fn fitting_rows_pass_the_check_stored_either_way() {
    check_row(fitting_row(), false);
    // Transposed, `B` is `n × k`: 2 rows of 3 with leading dimension 3.
    check_row(Row { ldb: 3, ..fitting_row() }, true);
}

#[test]
#[should_panic(expected = "a kernel call without work")]
fn a_row_without_depth_is_refused() {
    check_row(Row { k: 0, ..fitting_row() }, false);
}

#[test]
#[should_panic(expected = "a kernel call without work")]
fn a_row_without_columns_is_refused() {
    check_row(Row { n: 0, ..fitting_row() }, false);
}

#[test]
#[should_panic(expected = "vector A or C shorter than its shape")]
fn a_short_vector_a_is_refused() {
    check_row(Row { a_len: 2, ..fitting_row() }, false);
}

#[test]
#[should_panic(expected = "vector A or C shorter than its shape")]
fn a_short_vector_c_is_refused() {
    check_row(Row { c_len: 1, ..fitting_row() }, false);
}

#[test]
#[should_panic(expected = "matrix B shorter than its rows")]
fn a_leading_dimension_of_b_below_its_columns_is_refused() {
    check_row(Row { ldb: 1, ..fitting_row() }, false);
}

#[test]
#[should_panic(expected = "matrix B shorter than its rows")]
fn a_transposed_b_with_a_leading_dimension_below_the_depth_is_refused() {
    check_row(fitting_row(), true);
}

#[test]
#[should_panic(expected = "matrix B shorter than its rows")]
fn a_b_shorter_than_its_rows_is_refused() {
    check_row(Row { b_len: 5, ..fitting_row() }, false);
}

#[test]
#[should_panic(expected = "a kernel of one row for a type without one")]
fn a_type_without_kernels_of_one_row_never_runs_one() {
    let (a, b, mut c) = ([1.0f64], [1.0f64], [0.0f64]);
    let args = SingleRowArgs { a: &a, b: &b, ldb: 1, c: &mut c, k: 1, n: 1, zero_mode: true };
    <f64 as KernelElement>::run_single_row(SingleRowKernel::None, args);
}

#[test]
#[should_panic(expected = "the kernels of many rows run elsewhere")]
fn the_choice_of_many_rows_never_runs_as_one_row() {
    let (a, b, mut c) = ([1.0f32], [1.0f32], [0.0f32]);
    let args = SingleRowArgs { a: &a, b: &b, ldb: 1, c: &mut c, k: 1, n: 1, zero_mode: true };
    <f32 as KernelElement>::run_single_row(SingleRowKernel::None, args);
}
