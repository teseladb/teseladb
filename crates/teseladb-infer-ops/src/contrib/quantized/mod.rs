//! The quantized operators of the original's own domain (026 T266, FR-117), translated from
//! `contrib_ops/cpu/quantization` and registered as the original's `cpu_contrib_kernels.cc` registers them.

use teseladb_infer::exec::{KernelRegistry, KernelRegistryError};
use teseladb_infer::tensor::DataType;

use crate::quantization::quantize_linear::{create_dequantize, create_quantize};
use common::{BYTES, def};

/// The type constraint of the data.
const T: &str = "T";
const FLOAT: &[DataType] = &[DataType::F32];

/// Registers the quantized kernels of the original's own domain.
///
/// # Errors
///
/// Those of [`KernelRegistry::register`].
pub fn register(registry: &mut KernelRegistry) -> Result<(), KernelRegistryError> {
    registry.register(
        def("QLinearAdd", &[(T, &[DataType::U8])]),
        qlinear_binary_op::create_add::<u8>,
    )?;
    registry.register(
        def("QLinearAdd", &[(T, &[DataType::I8])]),
        qlinear_binary_op::create_add::<i8>,
    )?;
    registry.register(
        def("QLinearMul", &[(T, &[DataType::U8])]),
        qlinear_binary_op::create_mul::<u8>,
    )?;
    registry.register(
        def("QLinearMul", &[(T, &[DataType::I8])]),
        qlinear_binary_op::create_mul::<i8>,
    )?;
    registry.register(
        def("QLinearLeakyRelu", &[(T, &[DataType::I8])]),
        qlinear_activations::create_leaky_relu::<i8>,
    )?;
    registry.register(
        def("QLinearLeakyRelu", &[(T, &[DataType::U8])]),
        qlinear_activations::create_leaky_relu::<u8>,
    )?;
    registry.register(
        def("QLinearSigmoid", &[(T, &[DataType::I8])]),
        qlinear_activations::create_sigmoid::<i8>,
    )?;
    registry.register(
        def("QLinearSigmoid", &[(T, &[DataType::U8])]),
        qlinear_activations::create_sigmoid::<u8>,
    )?;
    registry.register(def("QLinearSoftmax", &[(T, BYTES)]), qlinear_softmax::create)?;
    registry.register(def("QLinearWhere", &[(T, BYTES)]), qlinear_where::create)?;
    registry.register(def("QLinearConcat", &[]), qlinear_concat::create)?;
    registry.register(def("QLinearGlobalAveragePool", &[]), qlinear_global_average_pool::create)?;
    registry.register(def("QLinearAveragePool", &[]), qlinear_pool::create)?;
    let int16: &[DataType] = &[DataType::I16];
    registry.register(
        def("MatMulInteger16", &[("T1", int16), ("T2", int16), ("T3", &[DataType::I32])]),
        matmul_integer16::create,
    )?;
    // The standard kernel of QLinearConv (`qlinearconv.cc` registers it in this domain too).
    let (u8s, i8s, i32s): (&[DataType], &[DataType], &[DataType]) =
        (&[DataType::U8], &[DataType::I8], &[DataType::I32]);
    for (act, filter) in [(u8s, BYTES), (i8s, i8s)] {
        registry.register(
            def("QLinearConv", &[("T1", act), ("T2", filter), ("T3", act), ("T4", i32s)]),
            crate::quantization::qlinearconv::create,
        )?;
    }
    registry.register(
        def("DynamicQuantizeMatMul", &[("T1", FLOAT), ("T2", BYTES)]),
        dynamic_quantize_matmul::create_dynamic,
    )?;
    for (a, b) in [(u8s, BYTES), (i8s, i8s)] {
        registry.register(
            def("MatMulIntegerToFloat", &[("T1", a), ("T2", b), ("T3", FLOAT)]),
            dynamic_quantize_matmul::create_to_float,
        )?;
    }
    let (u8_out, i8_out): (&[DataType], &[DataType]) =
        (&[DataType::F32, DataType::U8], &[DataType::F32, DataType::I8]);
    for (a, b, y) in [(u8s, BYTES, u8_out), (i8s, i8s, i8_out)] {
        let constraints = [("T", FLOAT), ("TA", a), ("TB", b), ("TC", i32s), ("TYZ", a), ("TY", y)];
        registry.register(def("QGemm", &constraints), quant_gemm::create)?;
    }
    registry.register(
        def("QAttention", &[("T1", u8s), ("T2", BYTES), ("T3", FLOAT), ("T4", i32s)]),
        attention_quant::create,
    )?;
    registry.register(def("QEmbedLayerNormalization", &[(T, FLOAT)]), qembed_layer_norm::create)?;
    registry.register(
        def("DynamicQuantizeLSTM", &[(T, FLOAT), ("T1", i32s), ("T2", BYTES)]),
        dynamic_quantize_lstm::create,
    )?;
    // The standard kernels of QuantizeLinear and DequantizeLinear, with the 16-bit types (`quantize_linear.cc`).
    for ty in [DataType::U8, DataType::I8, DataType::U16, DataType::I16, DataType::I32] {
        let one = std::slice::from_ref(&ty);
        registry
            .register(def("DequantizeLinear", &[("T1", one), ("T2", FLOAT)]), create_dequantize)?;
        if ty != DataType::I32 {
            registry
                .register(def("QuantizeLinear", &[("T1", FLOAT), ("T2", one)]), create_quantize)?;
        }
    }
    Ok(())
}

mod attention_quant;
mod common;
mod dynamic_quantize_lstm;
mod dynamic_quantize_matmul;
mod matmul_integer16;
mod qembed_layer_norm;
mod qlinear_activations;
mod qlinear_binary_op;
mod qlinear_concat;
mod qlinear_global_average_pool;
mod qlinear_lookup_table;
mod qlinear_pool;
mod qlinear_softmax;
mod qlinear_where;
mod quant_gemm;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
