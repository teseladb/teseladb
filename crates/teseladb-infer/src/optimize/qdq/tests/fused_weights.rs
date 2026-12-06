// Origin: 2dc093b5759da5d6a32aa398cb12e8ada8c855c29f2e51a76c2e12adb147fb86
//! The original's tests of level 2 whose weights other optimizers turn into quantized ones before the selectors fuse
//! them: `DQ_S8_to_U8` (the `i8` weight of a MatMul turned into `u8`) and `WeightBiasQuantization_Gemm_Bias`.
//!
//! The original's `WeightBiasQuantization_Conv_Bias`, `Conv_Weight_Bias`, `Gemm_Weight` and `Gemm_Weight_Bias` also
//! need the folding of constants of level 1: the quantized weight and bias come from a Q node and from Mul, Div, Round
//! and Cast nodes on constants, and the selector of a Conv reads the scale of its bias as a constant. They run with the
//! pipeline (T295).

use super::{CONTRIB, Options, QdqBuilder, count, count_in, dq_count, level2, q_count};
use crate::model::{AttrValue, Graph};
use crate::tensor::DataType;

const U8: DataType = DataType::U8;
const I8: DataType = DataType::I8;
const F32: DataType = DataType::F32;

/// `n` values from `lo` to `hi`, in place of the original's random values of that range.
fn sweep(n: usize, lo: f64, hi: f64) -> Vec<f64> {
    let last = (n.max(2) - 1) as f64;
    (0..n).map(|i| lo + (hi - lo) * i as f64 / last).collect()
}

fn at_level2(t: QdqBuilder, options: Options) -> Graph {
    let (mut g, mut w) = t.build();
    level2(&mut g, &mut w, options);
    g
}

#[test]
fn dq_s8_to_u8() {
    // The original's x86 build in its precision mode of AVX2: the `i8` weight becomes `u8`.
    let options = Options { avx2_precision_mode: true, ..Options::default() };
    for contrib in [false, true] {
        for opset in [12, 18, 19] {
            let mut t = QdqBuilder::new(opset, contrib);
            let input = t.input(F32, &[19, 37]);
            let weight = t.initializer(I8, &[37, 23], &sweep(37 * 23, -128.0, 127.0));
            let output = t.output();
            // The zero point of the activation is `(u8 max + u8 min) / 2 + 1` taken as an `i8`: -128.
            let dq1 = t.qdq_pair(&input, 0.039, (I8, -128.0));
            let dq_w = t.intermediate();
            t.dq(&weight, 0.003, Some((I8, -10.0)), &dq_w);
            t.node("MatMul", &[&dq1, &dq_w], &[&output]);
            let g = at_level2(t, options);
            let at = format!("contrib {contrib} opset {opset}");
            assert_eq!(count_in(&g, CONTRIB, "MatMulIntegerToFloat"), 1, "{at}");
            assert_eq!(count(&g, "MatMul"), 0, "{at}");
            assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (1, 0), "{at}");
        }
    }
}

#[test]
fn weight_bias_quantization_gemm_bias() {
    for contrib in [false, true] {
        for opset in [18, 19] {
            let mut t = QdqBuilder::new(opset, contrib);
            let input = t.input(U8, &[1, 32]);
            let weight = t.initializer(U8, &[16, 32], &sweep(512, 0.0, 255.0));
            let bias = t.initializer(F32, &[16], &sweep(16, -0.1, 0.1));
            let (input_dq, weight_dq, gemm_output) =
                (t.intermediate(), t.intermediate(), t.intermediate());
            let output = t.output();
            t.dq(&input, 0.001, Some((U8, 0.0)), &input_dq);
            t.dq(&weight, 0.26, Some((U8, 0.0)), &weight_dq);
            let gemm = t.node("Gemm", &[&input_dq, &weight_dq, &bias], &[&gemm_output]);
            t.attribute(gemm, "transB", AttrValue::Int(1));
            t.q(&gemm_output, 0.144, Some((U8, 69.0)), &output);
            let g = at_level2(t, Options::default());
            let at = format!("contrib {contrib} opset {opset}");
            assert_eq!((q_count(&g, contrib), dq_count(&g, contrib)), (0, 0), "{at}");
            assert_eq!(count_in(&g, CONTRIB, "QGemm"), 1, "{at}");
        }
    }
}
