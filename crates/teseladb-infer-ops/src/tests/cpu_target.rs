//! The kernels compute with the math kernels of the CPU the model is prepared for (026 FR-081, FR-121): a model
//! prepared for the portable target gets portable kernels in every node that chooses one, and one prepared for the
//! CPU's own target gets that CPU's fastest, whatever this CPU could run.

use std::borrow::Cow;

use teseladb_infer::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::tensor::DataType;
use teseladb_infer_math::platform::FloatKernel;
use teseladb_infer_math::qgemm::QuantKernel;

use crate::cpu::{cpu_target, detected_cpu};

/// The standard opset of the test model.
const OPSET: i64 = 17;
/// The inner and outer dimensions of the products.
const K: usize = 3;
const N: usize = 4;
/// The name of the portable kernels in both families.
const PORTABLE: &str = "scalar";

/// Which families of math kernels a node of the model chooses.
#[derive(Clone, Copy, Debug)]
enum Family {
    Float,
    Quant,
}

fn value(name: &str, dtype: DataType) -> Value {
    Value { name: name.to_string(), ty: Some(ValueType { dtype, shape: None }) }
}

fn node(op_type: &str, inputs: &[u32], outputs: &[u32]) -> Node {
    Node {
        name: op_type.to_string(),
        domain: String::new(),
        op_type: op_type.to_string(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.iter().map(|&v| Some(v)).collect(),
        outputs: outputs.iter().map(|&v| Some(v)).collect(),
        attributes: Vec::new(),
    }
}

/// A model with a product of `f32` and one of 8-bit integers that pack their weights, a general product, a softmax and
/// a dynamic quantization, with the family each node chooses its math kernel in.
fn model() -> (Model, Vec<Weight<'static>>, Vec<Family>) {
    let f32_bytes: Vec<u8> = (0..K * N).flat_map(|i| (i as f32).to_le_bytes()).collect();
    let u8_bytes: Vec<u8> = (0..K * N).map(|i| i as u8).collect();
    let weights = vec![
        Weight {
            name: "w".into(),
            dtype: DataType::F32,
            dims: vec![K, N],
            data: Cow::Owned(f32_bytes),
        },
        Weight {
            name: "qw".into(),
            dtype: DataType::U8,
            dims: vec![K, N],
            data: Cow::Owned(u8_bytes),
        },
    ];
    let values = vec![
        value("a", DataType::F32),   // 0
        value("w", DataType::F32),   // 1
        value("y", DataType::F32),   // 2
        value("g", DataType::F32),   // 3
        value("s", DataType::F32),   // 4
        value("qa", DataType::U8),   // 5
        value("qw", DataType::U8),   // 6
        value("qy", DataType::I32),  // 7
        value("dq", DataType::U8),   // 8
        value("dqs", DataType::F32), // 9
        value("dqz", DataType::U8),  // 10
    ];
    let nodes = vec![
        node("MatMul", &[0, 1], &[2]),
        node("Gemm", &[0, 1], &[3]),
        node("Softmax", &[2], &[4]),
        node("MatMulInteger", &[5, 6], &[7]),
        node("DynamicQuantizeLinear", &[0], &[8, 9, 10]),
    ];
    let families = vec![Family::Float, Family::Float, Family::Float, Family::Quant, Family::Float];
    let graph = Graph {
        name: "cpu".into(),
        values,
        inputs: vec![0, 5],
        outputs: vec![3, 4, 7, 8, 9, 10],
        initializers: vec![
            Initializer { value: 1, tensor: 0 },
            Initializer { value: 6, tensor: 1 },
        ],
        nodes,
    };
    let model = Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph,
        functions: Vec::new(),
    };
    (model, weights, families)
}

/// The math kernel each node of the model prepared for `cpu` computes with, by its family.
fn chosen(cpu: CpuTarget) -> Vec<(String, Option<&'static str>)> {
    let registry = crate::cpu_kernels().expect("the kernels of the CPU");
    let (model, weights, families) = model();
    let prepared =
        prepare(model, &weights, &registry, cpu, usize::MAX).expect("the prepared model");
    families
        .iter()
        .enumerate()
        .map(|(i, family)| {
            let kernel = prepared.kernel(i).expect("a kernel per node");
            let (float, quant) = kernel.math_kernels();
            let label = prepared.graph().nodes[i].op_type.clone();
            (
                label,
                match family {
                    Family::Float => float,
                    Family::Quant => quant,
                },
            )
        })
        .collect()
}

#[test]
fn a_model_prepared_for_the_portable_target_computes_with_the_portable_kernels() {
    for (op, kernel) in chosen(CpuTarget::portable()) {
        assert_eq!(kernel, Some(PORTABLE), "{op}");
    }
}

#[test]
fn a_model_prepared_for_this_cpu_computes_with_its_fastest_kernels() {
    let cpu = detected_cpu();
    let (_, _, families) = model();
    for ((op, kernel), family) in chosen(cpu).into_iter().zip(families) {
        let want = match family {
            Family::Float => cpu.float_kernel(),
            Family::Quant => cpu.quant_kernel(),
        };
        assert_eq!(kernel, Some(want), "{op}");
    }
}

#[test]
fn the_target_of_this_cpu_names_its_fastest_kernels() {
    let cpu = detected_cpu();
    assert_eq!(cpu.float_kernel(), FloatKernel::detect().name());
    assert_eq!(cpu.quant_kernel(), QuantKernel::detect().name());
    assert_eq!(cpu, cpu_target(FloatKernel::detect(), QuantKernel::detect()));
    let portable = cpu_target(FloatKernel::scalar(), QuantKernel::scalar());
    assert_eq!(portable, CpuTarget::portable());
}
