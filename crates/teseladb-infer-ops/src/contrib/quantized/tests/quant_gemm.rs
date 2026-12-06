// Origin: 05fb5388217148682d7050c809d2f0d6e42c851053edeb538dadba3302cb1210
//! The original's tests of `test/contrib_ops/quant_gemm_test.cc`, translated (026 FR-117, FR-128): each test keeps its
//! name, opset, data
//! and expected values.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use super::{QuantType, quantize_linear_params, uniform_int_inclusive};
use crate::tests::support::{OpTester, RandomValueGenerator};

/// The original's `GetMiddle`: the mean of the least and the greatest element, in integers.
fn get_middle<T: QuantType>(v: &[T]) -> T {
    let min = v.iter().map(|e| e.to_i32()).min().expect("a value");
    let max = v.iter().map(|e| e.to_i32()).max().expect("a value");
    T::clamp_from_i32((min + max) / 2)
}

/// The original's `RunQuantGemmU8X8Test`. Its engine is one `std::default_random_engine(123)` for the whole run of the
/// tests; here each test starts its own from that seed, so that a test draws the same values whatever runs before it.
/// The matrices of the original are column-major Eigen matrices whose data are A (M by K), B (K by N), C and Y (M by
/// N) in row-major order; `quantized_output` gives Y as `A` with its scale and zero point computed from the floats.
#[allow(clippy::too_many_arguments)]
fn run_quant_gemm_u8x8_test<A: QuantType, W: QuantType>(
    e: &mut RandomValueGenerator,
    (m, n, k): (usize, usize, usize),
    is_a_trans: bool,
    is_b_trans: bool,
    has_c: bool,
    b_is_initializer: bool,
    per_column: bool,
    quantized_output: bool,
) {
    let overflow_adjust = if W::MIN_I32 < 0 { 2 } else { 1 };
    let (random_b_min, random_b_max) = (W::MIN_I32 / overflow_adjust, W::MAX_I32 / overflow_adjust);
    // matrix_a(k, m) at m * K + k: A in row-major order.
    let matrix_a: Vec<i32> = uniform_int_inclusive(e, k * m, A::MIN_I32, A::MAX_I32);
    let matrix_a_data: Vec<A> = if is_a_trans {
        (0..k)
            .flat_map(|ki| (0..m).map(move |mi| (mi, ki)))
            .map(|(mi, ki)| matrix_a[mi * k + ki])
            .map(A::clamp_from_i32)
            .collect()
    } else {
        matrix_a.iter().copied().map(A::clamp_from_i32).collect()
    };
    let a_zero_point = get_middle(&matrix_a_data);
    let a_scale = e.uniform(1, 0.003, 0.004)[0];
    // matrix_b(n, k) at k * N + n: B in row-major order.
    let matrix_b: Vec<i32> = uniform_int_inclusive(e, n * k, random_b_min, random_b_max);
    let matrix_b_data: Vec<W> = if is_b_trans {
        (0..n)
            .flat_map(|ni| (0..k).map(move |ki| (ni, ki)))
            .map(|(ni, ki)| matrix_b[ki * n + ni])
            .map(W::clamp_from_i32)
            .collect()
    } else {
        matrix_b.iter().copied().map(W::clamp_from_i32).collect()
    };
    let b_zero_point = get_middle(&matrix_b_data);
    let mut b_scale = vec![e.uniform(1, 0.003, 0.004)[0]];
    let mut b_zp_per_column = vec![b_zero_point];
    if per_column {
        b_zp_per_column.resize(n, W::default());
        b_scale.resize(n, 0.0);
        for (i, (zp, scale)) in b_zp_per_column.iter_mut().zip(b_scale.iter_mut()).enumerate() {
            // The original writes `b_zero_point + i % 2 == 0 ? 1 : -1`, which C++ reads as
            // `(b_zero_point + i % 2 == 0) ? 1 : -1`.
            *zp =
                W::wrap_from_i32(if b_zero_point.to_i32() + (i % 2) as i32 == 0 { 1 } else { -1 });
            *scale = e.uniform(1, 0.003, 0.004)[0];
        }
    }
    let b_zp_of =
        |ni: usize| if per_column { b_zp_per_column[ni].to_i32() } else { b_zero_point.to_i32() };
    let b_scale_of = |ni: usize| if per_column { b_scale[ni] } else { b_scale[0] };
    let alpha = e.uniform(1, 1.0, 2.0)[0];
    // matrix_c(n, m) at m * N + n: C in row-major order.
    let matrix_c: Vec<i32> = uniform_int_inclusive(e, n * m, A::MIN_I32, A::MAX_I32);
    let mut matrix_output = vec![0.0f32; m * n];
    for mi in 0..m {
        for ni in 0..n {
            let mut acc: i32 = (0..k)
                .map(|ki| {
                    (matrix_b[ki * n + ni] - b_zp_of(ni))
                        * (matrix_a[mi * k + ki] - a_zero_point.to_i32())
                })
                .sum();
            if has_c {
                acc += matrix_c[mi * n + ni];
            }
            matrix_output[mi * n + ni] = alpha * a_scale * (b_scale_of(ni) * acc as f32);
        }
    }
    let mut test = OpTester::with_domain("QGemm", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("transA", i64::from(is_a_trans));
    test.add_attribute_int("transB", i64::from(is_b_trans));
    test.add_attribute_float("alpha", alpha);
    let a_dims = if is_a_trans { [k, m] } else { [m, k] };
    let b_dims = if is_b_trans { [n, k] } else { [k, n] };
    test.add_input::<A>(&a_dims, &matrix_a_data);
    test.add_input::<f32>(&[], &[a_scale]);
    test.add_input::<A>(&[], &[a_zero_point]);
    test.add_input_initializer::<W>(&b_dims, &matrix_b_data, b_is_initializer);
    test.add_input::<f32>(&[b_scale.len()], &b_scale);
    test.add_input::<W>(&[b_zp_per_column.len()], &b_zp_per_column);
    if has_c {
        test.add_input::<i32>(&[m, n], &matrix_c);
    } else {
        test.add_optional_input_edge::<i32>();
    }
    if quantized_output {
        let (quant_output, quant_param) = quantize_linear_params::<A>(&matrix_output);
        test.add_input::<f32>(&[], &[quant_param.scale]);
        test.add_input::<A>(&[], &[quant_param.zero_point]);
        test.add_output::<A>(&[m, n], &quant_output);
    } else {
        test.add_optional_input_edge::<f32>();
        test.add_optional_input_edge::<A>();
        test.add_output::<f32>(&[m, n], &matrix_output);
    }
    test.run();
}

/// The original's `RunQuantGemmTest`: each pair of types, with float and quantized outputs.
#[allow(clippy::too_many_arguments)]
fn run_quant_gemm_test(
    e: &mut RandomValueGenerator,
    mnk: (usize, usize, usize),
    is_a_trans: bool,
    is_b_trans: bool,
    has_c: bool,
    b_is_initializer: bool,
    per_column: bool,
) {
    let flags = (is_a_trans, is_b_trans, has_c, b_is_initializer, per_column);
    let (ta, tb, c, init, pc) = flags;
    run_quant_gemm_u8x8_test::<u8, i8>(e, mnk, ta, tb, c, init, pc, false);
    run_quant_gemm_u8x8_test::<u8, i8>(e, mnk, ta, tb, c, init, pc, true);
    run_quant_gemm_u8x8_test::<u8, u8>(e, mnk, ta, tb, c, init, pc, false);
    run_quant_gemm_u8x8_test::<u8, u8>(e, mnk, ta, tb, c, init, pc, true);
    run_quant_gemm_u8x8_test::<i8, i8>(e, mnk, ta, tb, c, init, pc, false);
    run_quant_gemm_u8x8_test::<i8, i8>(e, mnk, ta, tb, c, init, pc, true);
}

/// The original's `RunQuantGemmTestBatch`.
fn run_quant_gemm_test_batch(e: &mut RandomValueGenerator, m: usize, n: usize, k: usize) {
    let mnk = (m, n, k);
    // No transposition.
    run_quant_gemm_test(e, mnk, false, false, false, false, false);
    run_quant_gemm_test(e, mnk, false, false, true, true, true);
    // A transposed.
    run_quant_gemm_test(e, mnk, true, false, false, true, false);
    run_quant_gemm_test(e, mnk, true, false, true, false, true);
    // B transposed.
    run_quant_gemm_test(e, mnk, false, true, false, false, false);
    run_quant_gemm_test(e, mnk, false, true, true, true, true);
    // A and B transposed.
    run_quant_gemm_test(e, mnk, true, true, false, true, true);
    run_quant_gemm_test(e, mnk, true, true, true, false, false);
}

// QuantGemmTest.Scalar
#[test]
fn scalar() {
    let mut e = RandomValueGenerator::new(123);
    run_quant_gemm_test_batch(&mut e, 1, 1, 32);
    run_quant_gemm_test_batch(&mut e, 1, 1, 260);
    run_quant_gemm_test_batch(&mut e, 1, 1, 288);
}

// QuantGemmTest.GEMV
#[test]
fn gemv() {
    let mut e = RandomValueGenerator::new(123);
    run_quant_gemm_test_batch(&mut e, 1, 2, 16);
    run_quant_gemm_test_batch(&mut e, 1, 2, 64);
    run_quant_gemm_test_batch(&mut e, 1, 8, 36);
    run_quant_gemm_test_batch(&mut e, 1, 8, 68);
    run_quant_gemm_test_batch(&mut e, 1, 8, 400);
    // The largest size, half a million products 48 times, is left to the native runs under Miri.
    if !cfg!(miri) {
        run_quant_gemm_test_batch(&mut e, 1, 512, 1024);
    }
}

/// One QGemm of `u8` A (3 by 7) and `i8` B per column, with C, B transposed or not and given as a weight of the graph
/// or as an input: its float output and the number of weights the kernel packed.
fn qgemm_with_b(trans_b: bool, b_constant: bool) -> (Vec<f32>, usize) {
    let (m, n, k) = (3usize, 5usize, 7usize);
    let a: Vec<u8> = (0..m * k).map(|i| (i * 37 % 251) as u8).collect();
    let b: Vec<i8> = (0..n * k).map(|i| ((i * 53 % 200) as i32 - 100) as i8).collect();
    let b_scale: Vec<f32> = (0..n).map(|i| 0.002 + 0.0005 * i as f32).collect();
    let b_zero_point: Vec<i8> = (0..n).map(|i| i as i8 - 2).collect();
    let c: Vec<i32> = (0..m * n).map(|i| i as i32 * 11 - 70).collect();
    let mut test = OpTester::with_domain("QGemm", 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("transB", i64::from(trans_b));
    test.add_attribute_float("alpha", 1.5);
    test.add_input::<u8>(&[m, k], &a);
    test.add_input::<f32>(&[], &[0.0035]);
    test.add_input::<u8>(&[], &[121]);
    let b_dims = if trans_b { [n, k] } else { [k, n] };
    test.add_input_initializer::<i8>(&b_dims, &b, b_constant);
    test.add_input::<f32>(&[n], &b_scale);
    test.add_input::<i8>(&[n], &b_zero_point);
    test.add_input::<i32>(&[m, n], &c);
    test.add_optional_input_edge::<f32>();
    test.add_optional_input_edge::<u8>();
    test.add_output::<f32>(&[m, n], &vec![0.0; m * n]);
    test.set_pre_pack(true);
    let outputs = test.outputs().unwrap_or_else(|e| panic!("QGemm: {e}"));
    let y = outputs[0].to_vec::<f32>().expect("float output");
    (y, test.pre_packed_weights())
}

// A weight B of the graph, transposed or not, is packed before the first run (the original's `PrePack`) and gives the
// values of the same B given as an input.
#[test]
fn constant_b_is_packed_and_matches_the_input_b() {
    for trans_b in [false, true] {
        let (from_input, packed_input) = qgemm_with_b(trans_b, false);
        let (from_constant, packed_constant) = qgemm_with_b(trans_b, true);
        assert_eq!(packed_input, 0, "transB {trans_b}: an input B is not packed");
        assert_eq!(packed_constant, 1, "transB {trans_b}: a constant B is packed");
        assert_eq!(from_constant, from_input, "transB {trans_b}");
    }
}

// QuantGemmTest.GEMM
#[test]
fn gemm() {
    let mut e = RandomValueGenerator::new(123);
    run_quant_gemm_test_batch(&mut e, 2, 2, 40);
    run_quant_gemm_test_batch(&mut e, 2, 48, 33);
    run_quant_gemm_test_batch(&mut e, 2, 51, 40);
    run_quant_gemm_test_batch(&mut e, 4, 8, 68);
}
