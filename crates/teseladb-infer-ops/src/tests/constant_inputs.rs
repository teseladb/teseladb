//! A prepared model gives each kernel the constants its node reads when it builds it (026 FR-121), as the original's
//! session state hands its kernels the constant initializers: QLinearConv packs its filters for the route its constant
//! zero points and bias allow, within the import bound, and Div checks a constant divisor at creation, a divisor of 0
//! failing the preparation. The bound turns `i8` filters into `u8` only as the preparation does on x86_64 without VNNI:
//! a convolution of `i8` activations keeps its `i8` filters, a kernel and a bound on every CPU.

use std::borrow::Cow;

use teseladb_infer::exec::kernel::{KernelContext, KernelOutput, OpKernel, Sequential};
use teseladb_infer::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer::plan::memory_bound::memory_bound;
use teseladb_infer::plan::prepare::{PrepareError, prepare};
use teseladb_infer::tensor::{DataType, Element, JobMemory, Tensor, TensorShape};

use crate::cpu::detected_cpu;

/// The standard opset of the test models.
const OPSET: i64 = 17;
/// The name of the portable kernels in both families.
const PORTABLE: &str = "scalar";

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

fn model_of(graph: Graph) -> Model {
    Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph,
        functions: Vec::new(),
    }
}

/// `q = a / d` of `i32`, `d` a weight of value `divisor`.
fn division(divisor: i32) -> (Model, Vec<Weight<'static>>) {
    let weights = vec![Weight {
        name: "d".into(),
        dtype: DataType::I32,
        dims: vec![1],
        data: Cow::Owned(divisor.to_le_bytes().to_vec()),
    }];
    let graph = Graph {
        name: "division".into(),
        values: vec![
            value("a", DataType::I32),
            value("d", DataType::I32),
            value("q", DataType::I32),
        ],
        inputs: vec![0],
        outputs: vec![2],
        initializers: vec![Initializer { value: 1, tensor: 0 }],
        nodes: vec![node("Div", &[0, 1], &[2])],
    };
    (model_of(graph), weights)
}

/// Output and input channels of the convolution, and the side of its square filters: a shape the symmetric
/// convolution packs on every architecture (aarch64 asks for 64 input channels or more).
const CONV_M: usize = 16;
const CONV_C: usize = 64;
const CONV_K: usize = 3;
/// QLinearConv's filter input.
const CONV_W_INPUT: usize = 3;

/// A weight of the table and the same tensor built in memory.
fn conv_weight<T: Element>(
    name: &str,
    dtype: DataType,
    dims: &[usize],
    values: Vec<T>,
    bytes: Vec<u8>,
) -> (Weight<'static>, Tensor<'static>) {
    let mut memory = JobMemory::new(usize::MAX);
    let shape = TensorShape::new(dims).expect("a shape");
    let tensor = Tensor::from_vec(shape, values, &mut memory).expect("a tensor");
    let weight = Weight { name: name.into(), dtype, dims: dims.to_vec(), data: Cow::Owned(bytes) };
    (weight, tensor)
}

/// A zero point of the activations of `dtype`, `u8` or `i8`.
fn activation_zero_point(name: &str, dtype: DataType) -> (Weight<'static>, Tensor<'static>) {
    if dtype == DataType::I8 {
        conv_weight(name, DataType::I8, &[], vec![0i8], vec![0])
    } else {
        conv_weight(name, DataType::U8, &[], vec![128u8], vec![128])
    }
}

/// Filters of values within 7 bits, which no CPU turns into `u8`.
fn narrow_filters() -> Vec<i8> {
    (0..CONV_M * CONV_C * CONV_K * CONV_K).map(|i| (i % 7) as i8 - 3).collect()
}

/// Filters with values outside 7 bits, which x86_64 without VNNI turns into `u8`.
fn wide_filters() -> Vec<i8> {
    (0..CONV_M * CONV_C * CONV_K * CONV_K).map(|i| ((i % 201) as i16 - 100) as i8).collect()
}

/// `y = QLinearConv(x)` of `u8` activations with symmetric `i8` filters of values within 7 bits.
fn convolution() -> (Model, Vec<Weight<'static>>, Vec<Tensor<'static>>) {
    convolution_of(DataType::U8, narrow_filters())
}

/// `y = QLinearConv(x)` of activations of `activation` (`u8` or `i8`) with symmetric `i8` `filters`: every input but
/// `x` is a weight. The tensors of the weights in memory come with it.
fn convolution_of(
    activation: DataType,
    filters: Vec<i8>,
) -> (Model, Vec<Weight<'static>>, Vec<Tensor<'static>>) {
    let f32_of = |v: f32| v.to_le_bytes().to_vec();
    let filter_bytes = filters.iter().map(|v| v.to_le_bytes()[0]).collect();
    let bias: Vec<i32> = (0..CONV_M).map(|i| i as i32 * 10 - 15).collect();
    let bias_bytes = bias.iter().flat_map(|v| v.to_le_bytes()).collect();
    let (weights, tensors): (Vec<_>, Vec<_>) = [
        conv_weight("x_scale", DataType::F32, &[], vec![0.05f32], f32_of(0.05)),
        activation_zero_point("x_zp", activation),
        conv_weight("w", DataType::I8, &[CONV_M, CONV_C, CONV_K, CONV_K], filters, filter_bytes),
        conv_weight("w_scale", DataType::F32, &[], vec![0.02f32], f32_of(0.02)),
        conv_weight("w_zp", DataType::I8, &[], vec![0i8], vec![0]),
        conv_weight("y_scale", DataType::F32, &[], vec![0.1f32], f32_of(0.1)),
        activation_zero_point("y_zp", activation),
        conv_weight("bias", DataType::I32, &[CONV_M], bias, bias_bytes),
    ]
    .into_iter()
    .unzip();
    let names = ["x_scale", "x_zp", "w", "w_scale", "w_zp", "y_scale", "y_zp", "bias"];
    let mut values = vec![value("x", activation)];
    values.extend(names.iter().zip(&weights).map(|(n, w)| value(n, w.dtype)));
    values.push(value("y", activation));
    let graph = Graph {
        name: "convolution".into(),
        values,
        inputs: vec![0],
        outputs: vec![9],
        initializers: (1..=8u32).map(|value| Initializer { value, tensor: value - 1 }).collect(),
        nodes: vec![node("QLinearConv", &[0, 1, 2, 3, 4, 5, 6, 7, 8], &[9])],
    };
    (model_of(graph), weights, tensors)
}

#[test]
fn a_prepared_convolution_takes_the_route_its_constant_zero_points_and_bias_allow() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let cpu = detected_cpu();
    let (model, weights, tensors) = convolution();
    let graph = model.graph.clone();
    let node = &graph.nodes[0];
    let kind = registry.find(&graph, node).expect("the kernel of QLinearConv");
    // The kernel as the operator tests build it: with the constants of the graph, then packing its filters.
    let constants: Vec<(u32, &Tensor<'static>)> = (1..=8u32).zip(&tensors).collect();
    let mut with_constants =
        kind.create_for_with_constants(node, &graph, cpu, &constants).expect("built");
    assert!(with_constants.pre_pack(CONV_W_INPUT, &tensors[2]).expect("packed"));

    let bound = memory_bound(&model, &weights, &registry).expect("a bound");
    let p = prepare(model, &weights, &registry, cpu, usize::MAX).expect("prepared");
    let prepared = p.kernel(0).expect("a kernel");
    assert_eq!(prepared.packed_bytes(), with_constants.packed_bytes(), "the filters packed alike");
    assert!(p.memory_bytes() <= bound, "{} bytes over the bound of {bound}", p.memory_bytes());
    // The routes differ in where the bias comes from: the symmetric ones fold the constant bias into the column sums
    // when they pack, the general one reads it at each run. A run that is given another bias shows the route taken.
    let other_bias =
        conv_weight("bias", DataType::I32, &[CONV_M], vec![0i32; CONV_M], Vec::new()).1;
    let y = conv_output(prepared, node, &tensors, &other_bias);
    assert_eq!(
        y,
        conv_output(with_constants.as_ref(), node, &tensors, &other_bias),
        "the route of the kernel built with its constants on {}",
        cpu.quant_kernel()
    );
}

/// QLinearConv's input of the zero point of its filters.
const CONV_W_ZP_INPUT: usize = 5;

/// The element type and the name of input `input` of the only node of `model`.
fn input_of(model: &Model, input: usize) -> (Option<DataType>, String) {
    let graph = &model.graph;
    let value = graph.nodes[0].inputs[input].and_then(|v| graph.value(v)).expect("the input");
    (value.ty.as_ref().map(|t| t.dtype), value.name.clone())
}

#[test]
fn a_convolution_of_i8_activations_is_accepted_by_the_bound_and_prepared_within_it() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let (model, weights, _) = convolution_of(DataType::I8, narrow_filters());
    let bound = memory_bound(&model, &weights, &registry).expect("a bound of the i8 convolution");
    let p = prepare(model, &weights, &registry, detected_cpu(), usize::MAX).expect("prepared");
    assert_eq!(input_of(p.model(), CONV_W_INPUT).0, Some(DataType::I8), "the filters stay i8");
    assert!(p.memory_bytes() <= bound, "{} bytes over the bound of {bound}", p.memory_bytes());
    // Filters outside 7 bits stay i8 on x86_64 without VNNI too: no kernel reads i8 activations with u8 filters, so
    // the preparation does not turn them, and every CPU prepares the model within the bound.
    let (model, weights, _) = convolution_of(DataType::I8, wide_filters());
    let bound = memory_bound(&model, &weights, &registry).expect("a bound of the wide filters");
    let saturating = CpuTarget::new(PORTABLE, PORTABLE, true);
    for cpu in [CpuTarget::portable(), saturating, detected_cpu()] {
        let p = prepare(model.clone(), &weights, &registry, cpu, usize::MAX)
            .unwrap_or_else(|e| panic!("prepared on {}: {e}", cpu.quant_kernel()));
        assert_eq!(p.graph(), &model.graph, "the filters stay i8 on {}", cpu.quant_kernel());
        assert!(p.memory_bytes() <= bound, "{} bytes over the bound of {bound}", p.memory_bytes());
    }
}

#[test]
fn a_convolution_of_u8_activations_turns_its_wide_filters_into_u8_where_the_products_saturate() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let (model, weights, _) = convolution_of(DataType::U8, wide_filters());
    let bound = memory_bound(&model, &weights, &registry).expect("a bound");
    // x86_64 without VNNI, on the portable kernels: only there do the sums of products saturate.
    let saturating = CpuTarget::new(PORTABLE, PORTABLE, true);
    for cpu in [CpuTarget::portable(), saturating, detected_cpu()] {
        let p = prepare(model.clone(), &weights, &registry, cpu, usize::MAX).expect("prepared");
        let (filters, filters_name) = input_of(p.model(), CONV_W_INPUT);
        let (zero_point, zero_point_name) = input_of(p.model(), CONV_W_ZP_INPUT);
        if cpu.converts_i8_weights() {
            assert_eq!((filters, filters_name.as_str()), (Some(DataType::U8), "w_s8_2_u8"));
            assert_eq!(
                (zero_point, zero_point_name.as_str()),
                (Some(DataType::U8), "w_zp_s8_2_u8")
            );
            let tensor = p.constant(p.model().graph.nodes[0].inputs[CONV_W_ZP_INPUT].expect("zp"));
            let zp =
                tensor.expect("the zero point is read at each run").to_vec::<u8>().expect("u8");
            assert_eq!(zp, vec![128], "the zero point of 0 gets its top bit flipped");
        } else {
            assert_eq!((filters, filters_name.as_str()), (Some(DataType::I8), "w"));
            assert_eq!((zero_point, zero_point_name.as_str()), (Some(DataType::I8), "w_zp"));
        }
        assert!(
            p.memory_bytes() <= bound,
            "{} bytes on {}/{} over the bound of {bound}",
            p.memory_bytes(),
            cpu.quant_kernel(),
            cpu.converts_i8_weights()
        );
    }
}

/// The output of `kernel` for an input of every value, the weights of the graph and `bias` in place of its own.
fn conv_output(
    kernel: &dyn OpKernel,
    node: &Node,
    tensors: &[Tensor<'static>],
    bias: &Tensor<'static>,
) -> Vec<u8> {
    const SIDE: usize = 5;
    let x_values: Vec<u8> = (0..CONV_C * SIDE * SIDE).map(|i| (i * 37 % 256) as u8).collect();
    let x = conv_weight("x", DataType::U8, &[1, CONV_C, SIDE, SIDE], x_values, Vec::new()).1;
    let mut inputs: Vec<Option<&Tensor<'_>>> = vec![Some(&x)];
    inputs.extend(tensors[..tensors.len() - 1].iter().map(Some));
    inputs.push(Some(bias));
    let mut outputs = vec![KernelOutput::new(DataType::U8)];
    let mut memory = JobMemory::new(usize::MAX);
    let mut ctx = KernelContext::new(node, &inputs, &mut outputs, &mut memory, &Sequential);
    kernel.compute(&mut ctx).expect("the convolution runs");
    outputs[0].take().expect("an output").to_vec::<u8>().expect("u8")
}

#[test]
fn a_constant_integer_divisor_of_zero_fails_the_preparation() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let (model, weights) = division(0);
    let e = prepare(model, &weights, &registry, detected_cpu(), usize::MAX)
        .expect_err("a constant divisor of 0");
    assert!(matches!(e, PrepareError::Create { .. }), "{e:?}");
    assert!(e.to_string().contains("Div"), "«{e}» names the node");
}

#[test]
fn a_constant_divisor_that_is_not_zero_is_prepared() {
    let registry = crate::cpu_kernels().expect("the kernels");
    let (model, weights) = division(3);
    prepare(model, &weights, &registry, detected_cpu(), usize::MAX).expect("prepared");
}
