//! On x86_64 without VNNI the preparation turns the wide constant `i8` weights of the operators of its table into `u8`
//! only when the converted node has a kernel (026 FR-081): every operator of the table that takes activations of both
//! types converts with `u8` activations, and with `i8` activations keeps its weight `i8` where no kernel reads `i8`
//! activations with `u8` weights. The bound accepts each model and covers its preparation on every CPU.

use std::borrow::Cow;

use teseladb_infer::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer::plan::memory_bound::memory_bound;
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::tensor::DataType;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::cpu::detected_cpu;

/// The opsets of the test models.
const OPSET: i64 = 17;
const CONTRIB_OPSET: i64 = 1;
/// The name of the portable kernels in both families.
const PORTABLE: &str = "scalar";
/// The inner and outer dimensions of the products (the channels of the convolution).
const K: usize = 8;
const N: usize = 4;
/// The suffix the preparation gives the name of a converted weight.
const U8_SUFFIX: &str = "_s8_2_u8";

/// An input of the node under test: the activations (a graph input) or a weight of the table.
enum Input {
    Activation(DataType),
    Weight(Weight<'static>),
}

fn weight(name: &str, dtype: DataType, dims: &[usize], data: Vec<u8>) -> Input {
    Input::Weight(Weight { name: name.into(), dtype, dims: dims.to_vec(), data: Cow::Owned(data) })
}

fn scale(name: &str) -> Input {
    weight(name, DataType::F32, &[], 0.05f32.to_le_bytes().to_vec())
}

/// A zero point of 0 of `dtype`.
fn zero_point(name: &str, dtype: DataType) -> Input {
    weight(name, dtype, &[], vec![0])
}

/// A weight of `i8` with values outside 7 bits, which x86_64 without VNNI turns into `u8`.
fn wide(name: &str, dims: &[usize]) -> Input {
    let len = dims.iter().product::<usize>();
    let data = (0..len).map(|i| ((i * 37 % 201) as i16 - 100).to_le_bytes()[0]).collect();
    weight(name, DataType::I8, dims, data)
}

fn bias(name: &str, len: usize) -> Input {
    weight(name, DataType::I32, &[len], (0..len).flat_map(|i| (i as i32).to_le_bytes()).collect())
}

/// An operator of the conversion table that takes activations of both types.
struct Case {
    op: &'static str,
    contrib: bool,
    /// The inputs of the weight and of its zero point.
    weight: usize,
    zero_point: usize,
    /// Whether a kernel reads `i8` activations with `u8` weights, so that the weight converts with `i8` activations.
    i8_activations_convert: bool,
    /// The inputs of the node and the element type of its output, for activations of a type.
    inputs: fn(DataType) -> (Vec<Input>, DataType),
}

const CASES: [Case; 5] = [
    Case {
        op: "QLinearConv",
        contrib: false,
        weight: 3,
        zero_point: 5,
        i8_activations_convert: false,
        inputs: |act| {
            let inputs = vec![
                Input::Activation(act),
                scale("x_scale"),
                zero_point("x_zp", act),
                wide("w", &[N, K, 1, 1]),
                scale("w_scale"),
                zero_point("w_zp", DataType::I8),
                scale("y_scale"),
                zero_point("y_zp", act),
                bias("b", N),
            ];
            (inputs, act)
        },
    },
    Case {
        op: "QLinearMatMul",
        contrib: false,
        weight: 3,
        zero_point: 5,
        i8_activations_convert: false,
        inputs: |act| {
            let inputs = vec![
                Input::Activation(act),
                scale("a_scale"),
                zero_point("a_zp", act),
                wide("b", &[K, N]),
                scale("b_scale"),
                zero_point("b_zp", DataType::I8),
                scale("y_scale"),
                zero_point("y_zp", act),
            ];
            (inputs, act)
        },
    },
    // Its kernel of `i8` activations takes weights of either type.
    Case {
        op: "MatMulInteger",
        contrib: false,
        weight: 1,
        zero_point: 3,
        i8_activations_convert: true,
        inputs: |act| {
            let inputs = vec![
                Input::Activation(act),
                wide("b", &[K, N]),
                zero_point("a_zp", act),
                zero_point("b_zp", DataType::I8),
            ];
            (inputs, DataType::I32)
        },
    },
    Case {
        op: "QGemm",
        contrib: true,
        weight: 3,
        zero_point: 5,
        i8_activations_convert: false,
        inputs: |act| {
            let inputs = vec![
                Input::Activation(act),
                scale("a_scale"),
                zero_point("a_zp", act),
                wide("b", &[K, N]),
                scale("b_scale"),
                zero_point("b_zp", DataType::I8),
            ];
            (inputs, DataType::F32)
        },
    },
    Case {
        op: "MatMulIntegerToFloat",
        contrib: true,
        weight: 1,
        zero_point: 5,
        i8_activations_convert: false,
        inputs: |act| {
            let inputs = vec![
                Input::Activation(act),
                wide("b", &[K, N]),
                scale("a_scale"),
                scale("b_scale"),
                zero_point("a_zp", act),
                zero_point("b_zp", DataType::I8),
            ];
            (inputs, DataType::F32)
        },
    },
];

fn value(name: &str, dtype: DataType) -> Value {
    Value { name: name.to_string(), ty: Some(ValueType { dtype, shape: None }) }
}

/// The model of one node of `case` with activations of `act`, and its table of tensors.
fn model(case: &Case, act: DataType) -> (Model, Vec<Weight<'static>>) {
    let (inputs, output) = (case.inputs)(act);
    let mut values = Vec::new();
    let mut weights = Vec::new();
    let mut initializers = Vec::new();
    for input in inputs {
        let index = u32::try_from(values.len()).expect("a value");
        match input {
            Input::Activation(dtype) => values.push(value("x", dtype)),
            Input::Weight(w) => {
                values.push(value(&w.name, w.dtype));
                let tensor = u32::try_from(weights.len()).expect("a tensor");
                initializers.push(Initializer { value: index, tensor });
                weights.push(w);
            }
        }
    }
    let count = u32::try_from(values.len()).expect("a value");
    values.push(value("y", output));
    let (domain, version) = if case.contrib {
        (ONNX_DOMAIN_CONTRIB.to_string(), CONTRIB_OPSET)
    } else {
        (String::new(), OPSET)
    };
    let node = Node {
        name: case.op.to_string(),
        domain: domain.clone(),
        op_type: case.op.to_string(),
        overload: String::new(),
        version,
        inputs: (0..count).map(Some).collect(),
        outputs: vec![Some(count)],
        attributes: Vec::new(),
    };
    let graph = Graph {
        name: case.op.into(),
        values,
        inputs: vec![0],
        outputs: vec![count],
        initializers,
        nodes: vec![node],
    };
    let mut opsets = vec![Opset { domain: String::new(), version: OPSET }];
    if case.contrib {
        opsets.push(Opset { domain, version: CONTRIB_OPSET });
    }
    (Model { opsets, graph, functions: Vec::new() }, weights)
}

/// The element type and the name of input `input` of the only node of `graph`.
fn input_of(graph: &Graph, input: usize) -> (Option<DataType>, String) {
    let value = graph.nodes[0].inputs[input].and_then(|v| graph.value(v)).expect("the input");
    (value.ty.as_ref().map(|t| t.dtype), value.name.clone())
}

#[test]
fn each_operator_of_the_table_converts_its_wide_i8_weight_only_when_a_kernel_reads_it_in_u8() {
    let registry = crate::cpu_kernels().expect("the kernels");
    // x86_64 without VNNI, on the portable kernels: only there do the sums of products saturate.
    let saturating = CpuTarget::new(PORTABLE, PORTABLE, true);
    for case in &CASES {
        for act in [DataType::U8, DataType::I8] {
            let (model, weights) = model(case, act);
            let bound = memory_bound(&model, &weights, &registry)
                .unwrap_or_else(|e| panic!("a bound of {} of {act}: {e}", case.op));
            for cpu in [CpuTarget::portable(), saturating, detected_cpu()] {
                let label = format!(
                    "{} of {act} on {}/{}",
                    case.op,
                    cpu.quant_kernel(),
                    cpu.converts_i8_weights()
                );
                let p = prepare(model.clone(), &weights, &registry, cpu, usize::MAX)
                    .unwrap_or_else(|e| panic!("{label} is prepared: {e}"));
                let converts = cpu.converts_i8_weights()
                    && (act == DataType::U8 || case.i8_activations_convert);
                let (weight, weight_name) = input_of(p.graph(), case.weight);
                let (zp, zp_name) = input_of(p.graph(), case.zero_point);
                if converts {
                    assert_eq!(weight, Some(DataType::U8), "the weight of {label}");
                    let original = |input| input_of(&model.graph, input).1;
                    assert_eq!(weight_name, format!("{}{U8_SUFFIX}", original(case.weight)));
                    assert_eq!(zp, Some(DataType::U8), "the zero point of {label}");
                    assert_eq!(zp_name, format!("{}{U8_SUFFIX}", original(case.zero_point)));
                } else {
                    assert_eq!(p.graph(), &model.graph, "the weights of {label} stay as they were");
                }
                assert!(
                    p.memory_bytes() <= bound,
                    "{label}: {} bytes over the bound of {bound}",
                    p.memory_bytes()
                );
            }
        }
    }
}
