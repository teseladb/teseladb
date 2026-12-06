//! The preparation of a loaded model (026 FR-081, FR-121, T271): one kernel per node built for the CPU of the node,
//! constant weights packed once in the layout of that kernel, `i8` weights turned into `u8` on x86_64 where the
//! product of an unsigned by a signed byte saturates in 16 bits and only there, a prepared model that does not change
//! and that threads share, the weights no kernel reads any more released, and the memory of the prepared model within
//! the bound the importer works out for every instruction set.
//!
//! The kernels of these tests stand for those of `teseladb-infer-ops`: a product of `f32` that packs its weight in
//! panels whose width depends on the float kernel of the CPU (16 columns for the widest, 8 for the others), a product
//! of 8-bit integers that packs its weight as 32-bit values, and an addition that packs nothing.

use super::cpu_adjust::CpuTarget;
use super::memory_bound::{bound_graphs, memory_bound};
use super::prepare::{PrepareError, PreparedModel, prepare};
use crate::exec::kernel::{
    KernelContext, KernelError, KernelInfo, KernelOutput, OpKernel, Sequential,
};
use crate::exec::registry::{KernelDef, KernelRegistry};
use crate::model::{Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight};
use crate::tensor::{DataType, JobMemory, SymbolicShape, Tensor, TensorError, TensorShape};
use teseladb_infer_math::plain::bytes_of;

/// The standard opset of the test model.
const OPSET: i64 = 17;
/// The first version of the schemas the test kernels are registered for.
const MATMUL_SINCE: i64 = 13;
const ADD_SINCE: i64 = 14;
const MATMUL_INTEGER_SINCE: i64 = 10;

/// Names of the float kernels of the targets, as the math crate names them.
const FLOAT_WIDEST: &str = "avx512f";
const FLOAT_NARROW: &str = "sse2";
const FLOAT_NEON: &str = "neon";
/// Names of the quantized kernels of the targets.
const QUANT_SATURATING: &str = "avx2";
const QUANT_VNNI: &str = "avx512vnni";
const QUANT_DOT: &str = "dot";

/// Columns of a panel of the packed `f32` weight: the widest float kernel's, and every other's.
const PANEL_WIDE: usize = 16;
const PANEL_NARROW: usize = 8;

/// Rows of the inputs, and the inner and outer dimensions of the products.
const M: usize = 2;
const K: usize = 3;
const N: usize = 4;

/// Values of the main graph.
const A: u32 = 0;
const W: u32 = 1;
const SHARED: u32 = 2;
const BIAS: u32 = 3;
const Y: u32 = 4;
const Y2: u32 = 5;
const Z: u32 = 6;
const QA: u32 = 7;
const QW: u32 = 8;
const QW_ZP: u32 = 9;
const QY: u32 = 10;

/// Tensors of the table of the model file.
const W_TENSOR: u32 = 0;
const SHARED_TENSOR: u32 = 1;
const QW_TENSOR: u32 = 2;
const QW_ZP_TENSOR: u32 = 3;

/// Nodes of the main graph.
const MATMUL_NODE: usize = 0;
const MATMUL_SHARED_NODE: usize = 1;
const ADD_NODE: usize = 2;
const MATMUL_INTEGER_NODE: usize = 3;

/// The zero point of the `i8` weight, and a weight value that the 16-bit sum of two products would saturate on.
const QW_ZERO_POINT: i8 = 3;
const QW_WIDE: i8 = 100;

// -------------------------------------------------------------------------------------------------------------------
// Test kernels.

/// The shape of an `m × n` matrix.
fn matrix(m: usize, n: usize) -> Result<TensorShape, KernelError> {
    TensorShape::new(&[m, n]).map_err(|e| KernelError::Tensor(TensorError::from(e)))
}

/// The panel width of the packed `f32` weight for a float kernel.
fn panel(float_kernel: &str) -> usize {
    if float_kernel == FLOAT_WIDEST { PANEL_WIDE } else { PANEL_NARROW }
}

/// A product of `f32` that packs a constant `B` of rank 2 in panels of its CPU's width.
struct TestMatMul {
    panel: usize,
    packed: Option<(Vec<f32>, usize, usize)>,
}

impl TestMatMul {
    fn create(info: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
        Ok(Box::new(TestMatMul { panel: panel(info.cpu().float_kernel()), packed: None }))
    }
}

impl OpKernel for TestMatMul {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?.to_vec::<f32>()?;
        let (b, n, k, stride) = match &self.packed {
            Some((b, k, n)) => (b.clone(), *n, *k, n.div_ceil(self.panel) * self.panel),
            None => {
                let b = ctx.required_input(1)?;
                let dims = b.shape().dims().to_vec();
                (b.to_vec::<f32>()?, dims[1], dims[0], dims[1])
            }
        };
        let m = a.len() / k;
        let out = ctx.required_output(0, matrix(m, n)?)?.as_mut_slice::<f32>()?;
        for i in 0..m {
            for j in 0..n {
                out[i * n + j] = (0..k).map(|p| a[i * k + p] * b[p * stride + j]).sum();
            }
        }
        Ok(())
    }

    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != 1 {
            return Ok(false);
        }
        if self.packed.is_some() {
            return Err(KernelError::Invalid("weight packed twice".into()));
        }
        let (k, n) = (weight.shape().dims()[0], weight.shape().dims()[1]);
        let stride = n.div_ceil(self.panel) * self.panel;
        let values = weight.to_vec::<f32>()?;
        let mut packed = vec![0.0; k * stride];
        for p in 0..k {
            packed[p * stride..p * stride + n].copy_from_slice(&values[p * n..(p + 1) * n]);
        }
        self.packed = Some((packed, k, n));
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed.as_ref().map_or(0, |(b, _, _)| b.len() * size_of::<f32>())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(self.packed.as_ref().map(|(b, _, _)| bytes_of(b)));
    }

    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        (input == 1).then(|| {
            let (k, n) = (weight.shape().dims()[0], weight.shape().dims()[1]);
            k * n.div_ceil(PANEL_WIDE) * PANEL_WIDE * size_of::<f32>()
        })
    }
}

/// A product of 8-bit integers, `A` unsigned, that packs a constant `B` as 32-bit values and reads the zero point of
/// `B` from its input 3.
struct TestMatMulInteger {
    packed: Option<(Vec<i32>, usize, usize)>,
}

impl TestMatMulInteger {
    fn create(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
        Ok(Box::new(TestMatMulInteger { packed: None }))
    }
}

/// The elements of an 8-bit tensor as 32-bit values, by its sign.
fn widen(t: &Tensor<'_>) -> Result<Vec<i32>, KernelError> {
    Ok(match t.dtype() {
        DataType::I8 => t.to_vec::<i8>()?.into_iter().map(i32::from).collect(),
        _ => t.to_vec::<u8>()?.into_iter().map(i32::from).collect(),
    })
}

impl OpKernel for TestMatMulInteger {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = widen(ctx.required_input(0)?)?;
        let (b, k, n) = match &self.packed {
            Some((b, k, n)) => (b.clone(), *k, *n),
            None => {
                let b = ctx.required_input(1)?;
                let dims = b.shape().dims().to_vec();
                (widen(b)?, dims[0], dims[1])
            }
        };
        let b_zero = ctx.input(3).map(widen).transpose()?.map_or(0, |z| z[0]);
        let m = a.len() / k;
        let out = ctx.required_output(0, matrix(m, n)?)?.as_mut_slice::<i32>()?;
        for i in 0..m {
            for j in 0..n {
                out[i * n + j] = (0..k).map(|p| a[i * k + p] * (b[p * n + j] - b_zero)).sum();
            }
        }
        Ok(())
    }

    fn pre_pack(&mut self, input: usize, weight: &Tensor<'_>) -> Result<bool, KernelError> {
        if input != 1 {
            return Ok(false);
        }
        if self.packed.is_some() {
            return Err(KernelError::Invalid("weight packed twice".into()));
        }
        let dims = weight.shape().dims().to_vec();
        self.packed = Some((widen(weight)?, dims[0], dims[1]));
        Ok(true)
    }

    fn packed_bytes(&self) -> usize {
        self.packed.as_ref().map_or(0, |(b, _, _)| b.len() * size_of::<i32>())
    }

    fn packed_buffers<'s>(&'s self, out: &mut Vec<&'s [u8]>) {
        out.extend(self.packed.as_ref().map(|(b, _, _)| bytes_of(b)));
    }

    fn pre_pack_bound(&self, input: usize, weight: &Tensor<'_>) -> Option<usize> {
        (input == 1).then(|| weight.len() * size_of::<i32>())
    }
}

/// An addition of `f32` that packs nothing.
struct TestAdd;

impl TestAdd {
    fn create(_: &KernelInfo<'_>) -> Result<Box<dyn OpKernel>, KernelError> {
        Ok(Box::new(TestAdd))
    }
}

impl OpKernel for TestAdd {
    fn compute(&self, ctx: &mut KernelContext<'_>) -> Result<(), KernelError> {
        let a = ctx.required_input(0)?;
        let shape = *a.shape();
        let a = a.to_vec::<f32>()?;
        let b = ctx.required_input(1)?.to_vec::<f32>()?;
        let out = ctx.required_output(0, shape)?.as_mut_slice::<f32>()?;
        for (o, (x, y)) in out.iter_mut().zip(a.iter().zip(&b)) {
            *o = x + y;
        }
        Ok(())
    }
}

fn registry(with_add: bool) -> KernelRegistry {
    let mut r = KernelRegistry::new();
    let matmul = KernelDef::builder("MatMul")
        .since_version(MATMUL_SINCE)
        .type_constraint("T", &[DataType::F32])
        .build();
    r.register(matmul, TestMatMul::create).expect("registered");
    let integer = KernelDef::builder("MatMulInteger")
        .since_version(MATMUL_INTEGER_SINCE)
        .type_constraint("T1", &[DataType::U8])
        .type_constraint("T2", &[DataType::U8, DataType::I8])
        .type_constraint("T3", &[DataType::I32])
        .build();
    r.register(integer, TestMatMulInteger::create).expect("registered");
    if with_add {
        let add = KernelDef::builder("Add")
            .since_version(ADD_SINCE)
            .type_constraint("T", &[DataType::F32])
            .build();
        r.register(add, TestAdd::create).expect("registered");
    }
    r
}

// -------------------------------------------------------------------------------------------------------------------
// The test model.

fn typed(name: &str, dtype: DataType, dims: &[usize]) -> Value {
    let shape = SymbolicShape::from_fixed(&TensorShape::new(dims).expect("a shape"));
    Value { name: name.into(), ty: Some(ValueType { dtype, shape: Some(shape) }) }
}

fn node(name: &str, op: &str, inputs: &[Option<u32>], outputs: &[u32]) -> Node {
    Node {
        name: name.into(),
        domain: String::new(),
        op_type: op.into(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.to_vec(),
        outputs: outputs.iter().map(|&o| Some(o)).collect(),
        attributes: Vec::new(),
    }
}

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn weight(name: &str, dtype: DataType, dims: &[usize], data: Vec<u8>) -> Weight<'static> {
    Weight { name: name.into(), dtype, dims: dims.to_vec(), data: data.into() }
}

/// The `i8` weight of the integer product: values within 7 bits and two that are not.
fn qw_values() -> Vec<i8> {
    vec![1, -2, 3, -4, QW_WIDE, 6, -7, 8, 9, -10, -QW_WIDE, 12]
}

/// The test model: `y = a·w`, `y2 = a·shared`, `z = shared + bias` and `qy = qa·(qw - zp)`; `w` and `shared` are
/// `f32` weights of `K × N`, `qw` an `i8` weight of `K × N` and `zp` its zero point, an `i8` weight of one element
/// (or none, with `with_zero_point` false).
fn model(with_zero_point: bool) -> (Model, Vec<Weight<'static>>) {
    let mut values = vec![
        typed("a", DataType::F32, &[M, K]),
        typed("w", DataType::F32, &[K, N]),
        typed("shared", DataType::F32, &[K, N]),
        typed("bias", DataType::F32, &[K, N]),
        typed("y", DataType::F32, &[M, N]),
        typed("y2", DataType::F32, &[M, N]),
        typed("z", DataType::F32, &[K, N]),
        typed("qa", DataType::U8, &[M, K]),
        typed("qw", DataType::I8, &[K, N]),
        typed("qw_zp", DataType::I8, &[]),
        typed("qy", DataType::I32, &[M, N]),
    ];
    let mut initializers = vec![
        Initializer { value: W, tensor: W_TENSOR },
        Initializer { value: SHARED, tensor: SHARED_TENSOR },
        Initializer { value: QW, tensor: QW_TENSOR },
    ];
    let w: Vec<f32> = (0..K * N).map(|i| i as f32 * 0.5).collect();
    let shared: Vec<f32> = (0..K * N).map(|i| 1.0 - i as f32).collect();
    let mut weights = vec![
        weight("w", DataType::F32, &[K, N], f32_bytes(&w)),
        weight("shared", DataType::F32, &[K, N], f32_bytes(&shared)),
        weight(
            "qw",
            DataType::I8,
            &[K, N],
            qw_values().iter().map(|&v| v.to_le_bytes()[0]).collect(),
        ),
    ];
    let zero_point = if with_zero_point {
        initializers.push(Initializer { value: QW_ZP, tensor: QW_ZP_TENSOR });
        weights.push(weight("qw_zp", DataType::I8, &[], QW_ZERO_POINT.to_le_bytes().to_vec()));
        Some(QW_ZP)
    } else {
        values[QW_ZP as usize] = typed("unused", DataType::I8, &[]);
        None
    };
    let mut integer_inputs = vec![Some(QA), Some(QW)];
    if let Some(zp) = zero_point {
        integer_inputs.extend([None, Some(zp)]);
    }
    let graph = Graph {
        name: "main".into(),
        values,
        inputs: vec![A, BIAS, QA],
        outputs: vec![Y, Y2, Z, QY],
        initializers,
        nodes: vec![
            node("product", "MatMul", &[Some(A), Some(W)], &[Y]),
            node("product_shared", "MatMul", &[Some(A), Some(SHARED)], &[Y2]),
            node("sum", "Add", &[Some(SHARED), Some(BIAS)], &[Z]),
            node("integer_product", "MatMulInteger", &integer_inputs, &[QY]),
        ],
    };
    let model = Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph,
        functions: Vec::new(),
    };
    (model, weights)
}

/// The targets of the tests: the widest float kernel, a narrow one, x86_64 without VNNI and aarch64.
fn targets() -> [CpuTarget; 4] {
    [
        CpuTarget::new(FLOAT_WIDEST, QUANT_VNNI, false),
        CpuTarget::new(FLOAT_NARROW, QUANT_VNNI, false),
        CpuTarget::new(FLOAT_NARROW, QUANT_SATURATING, true),
        CpuTarget::new(FLOAT_NEON, QUANT_DOT, false),
    ]
}

fn prepared<'w>(model: Model, weights: &'w [Weight<'w>], cpu: CpuTarget) -> PreparedModel<'w> {
    prepare(model, weights, &registry(true), cpu, usize::MAX).expect("the model is prepared")
}

// -------------------------------------------------------------------------------------------------------------------
// Running one node of a prepared model.

fn graph_inputs() -> Vec<(u32, Tensor<'static>)> {
    let mut memory = JobMemory::new(usize::MAX);
    let a: Vec<f32> = (0..M * K).map(|i| i as f32 + 1.0).collect();
    let bias: Vec<f32> = (0..K * N).map(|i| i as f32 * 0.25).collect();
    let qa: Vec<u8> = vec![1, 2, 250, 4, 5, 6];
    let shape = |d: &[usize]| TensorShape::new(d).expect("a shape");
    vec![
        (A, Tensor::from_vec(shape(&[M, K]), a, &mut memory).expect("a")),
        (BIAS, Tensor::from_vec(shape(&[K, N]), bias, &mut memory).expect("bias")),
        (QA, Tensor::from_vec(shape(&[M, K]), qa, &mut memory).expect("qa")),
    ]
}

/// Runs node `index` of the main graph and gives its first output.
fn run(prepared: &PreparedModel<'_>, index: usize) -> Tensor<'static> {
    let fed = graph_inputs();
    let node = &prepared.graph().nodes[index];
    let inputs: Vec<Option<&Tensor<'_>>> = node
        .inputs
        .iter()
        .map(|v| {
            let v = (*v)?;
            fed.iter().find(|(id, _)| *id == v).map(|(_, t)| t).or_else(|| prepared.constant(v))
        })
        .collect();
    let dtype = |v: &Option<u32>| prepared.graph().value((*v)?)?.ty.as_ref().map(|t| t.dtype);
    let mut outputs: Vec<KernelOutput> = node
        .outputs
        .iter()
        .map(|v| dtype(v).map_or_else(KernelOutput::unused, KernelOutput::new))
        .collect();
    let mut memory = JobMemory::new(usize::MAX);
    let kernel = prepared.kernel(index).expect("a kernel");
    let mut ctx = KernelContext::new(node, &inputs, &mut outputs, &mut memory, &Sequential);
    kernel.compute(&mut ctx).expect("the node runs");
    outputs[0].take().expect("an output")
}

/// `a·b` of row-major `f32` matrices.
fn reference_product(a: &[f32], b: &[f32], m: usize, k: usize, n: usize) -> Vec<f32> {
    (0..m * n).map(|ij| (0..k).map(|p| a[(ij / n) * k + p] * b[p * n + ij % n]).sum()).collect()
}

fn weight_f32(weights: &[Weight<'_>], tensor: u32) -> Vec<f32> {
    weights[tensor as usize]
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect()
}

// -------------------------------------------------------------------------------------------------------------------
// The cases of T271.

#[test]
fn each_node_gets_one_kernel_built_for_the_cpu_it_runs_on() {
    let (model, weights) = model(true);
    for cpu in targets() {
        let p = prepared(model.clone(), &weights, cpu);
        assert_eq!(p.kernel_count(), model.graph.nodes.len(), "one kernel per node");
        assert_eq!(p.cpu(), cpu);
        let matmul = p.kernel(MATMUL_NODE).expect("the product has its kernel");
        let stride = N.div_ceil(panel(cpu.float_kernel())) * panel(cpu.float_kernel());
        assert_eq!(
            matmul.packed_bytes(),
            K * stride * size_of::<f32>(),
            "the weight is packed in the panels of {}",
            cpu.float_kernel()
        );
    }
}

#[test]
fn a_node_without_a_kernel_is_refused_with_its_operator() {
    let (model, weights) = model(true);
    let e = prepare(model, &weights, &registry(false), targets()[0], usize::MAX)
        .expect_err("no kernel of Add");
    assert!(matches!(e, PrepareError::Kernel(_)), "{e:?}");
    assert!(e.to_string().contains("Add"), "«{e}» names the operator");
}

#[test]
fn constant_weights_are_packed_once_and_the_kernels_compute_with_them() {
    let (model, weights) = model(true);
    let a: Vec<f32> = (0..M * K).map(|i| i as f32 + 1.0).collect();
    for cpu in targets() {
        let p = prepared(model.clone(), &weights, cpu);
        // w and shared by their products, qw by the integer product; the zero point and the addition pack nothing.
        assert_eq!(p.prepack_count(), 3, "every weight a kernel packs is packed once");
        let y = run(&p, MATMUL_NODE).to_vec::<f32>().expect("f32");
        assert_eq!(y, reference_product(&a, &weight_f32(&weights, W_TENSOR), M, K, N));
        let y2 = run(&p, MATMUL_SHARED_NODE).to_vec::<f32>().expect("f32");
        assert_eq!(y2, reference_product(&a, &weight_f32(&weights, SHARED_TENSOR), M, K, N));
    }
}

#[test]
fn i8_weights_become_u8_only_on_x86_64_where_the_product_saturates() {
    for with_zero_point in [true, false] {
        let (model, weights) = model(with_zero_point);
        let mut products = Vec::new();
        for cpu in targets() {
            let p = prepared(model.clone(), &weights, cpu);
            let node = &p.graph().nodes[MATMUL_INTEGER_NODE];
            let dtype = |i: usize| {
                let v = node.inputs.get(i).copied().flatten()?;
                p.graph().value(v)?.ty.as_ref().map(|t| t.dtype)
            };
            let converts = cpu.converts_i8_weights();
            assert_eq!(
                converts,
                cfg!(target_arch = "x86_64") && cpu.quant_kernel() == QUANT_SATURATING
            );
            let expected = if converts { DataType::U8 } else { DataType::I8 };
            assert_eq!(dtype(1), Some(expected), "the weight on {}", cpu.quant_kernel());
            if converts || with_zero_point {
                assert_eq!(dtype(3), Some(expected), "its zero point on {}", cpu.quant_kernel());
            } else {
                assert_eq!(dtype(3), None, "no zero point is added on {}", cpu.quant_kernel());
            }
            products.push(run(&p, MATMUL_INTEGER_NODE).to_vec::<i32>().expect("i32"));
        }
        assert!(products.windows(2).all(|w| w[0] == w[1]), "the same product on every CPU");
    }
}

#[test]
fn a_weight_within_seven_bits_stays_i8() {
    let (model, mut weights) = model(true);
    let narrow: Vec<u8> = qw_values().iter().map(|&v| v.clamp(-64, 64).to_le_bytes()[0]).collect();
    weights[QW_TENSOR as usize].data = narrow.into();
    let p = prepared(model, &weights, CpuTarget::new(FLOAT_NARROW, QUANT_SATURATING, true));
    let weight = p.graph().nodes[MATMUL_INTEGER_NODE].inputs[1].expect("the weight");
    let dtype = p.graph().value(weight).and_then(|v| v.ty.as_ref()).map(|t| t.dtype);
    assert_eq!(dtype, Some(DataType::I8), "no sum of two products saturates");
}

/// Threads that run a prepared model at once.
const THREADS: usize = 4;

/// Runs `f` on `threads` threads at once and gives what each returned. Test code: the crate starts no thread.
#[cfg(test)]
fn on_threads<T: Send>(threads: usize, f: impl Fn() -> T + Sync) -> Vec<T> {
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(&f)).collect();
        handles.into_iter().map(|h| h.join().expect("the thread ends")).collect()
    })
}

#[test]
fn a_prepared_model_is_shared_by_threads_and_does_not_change() {
    fn shared<T: Send + Sync>(_: &T) {}
    let (model, weights) = model(true);
    let p = prepared(model, &weights, targets()[0]);
    shared(&p);
    let memory = p.memory_bytes();
    let first = run(&p, MATMUL_NODE).to_vec::<f32>().expect("f32");
    let results = on_threads(THREADS, || run(&p, MATMUL_NODE).to_vec::<f32>().expect("f32"));
    assert_eq!(results.len(), THREADS);
    assert!(results.iter().all(|r| *r == first), "every thread computes the same");
    assert_eq!(p.memory_bytes(), memory, "running the model does not change it");
    assert_eq!(p.prepack_count(), 3, "nothing is packed again");
}

#[test]
fn weights_every_consumer_packed_are_released_and_the_others_kept() {
    let (model, weights) = model(true);
    let p = prepared(model, &weights, targets()[0]);
    assert!(p.constant(W).is_none(), "w is read by its packing only");
    assert!(p.constant(QW).is_none(), "qw is read by its packing only");
    assert!(p.constant(SHARED).is_some(), "the addition still reads shared");
    assert!(p.constant(QW_ZP).is_some(), "the zero point is read at each run");
    assert_eq!(p.released_weights(), &[W_TENSOR, QW_TENSOR], "the pages of w and qw can go");
    let z = run(&p, ADD_NODE).to_vec::<f32>().expect("f32");
    let shared = weight_f32(&weights, SHARED_TENSOR);
    let expected: Vec<f32> = shared.iter().enumerate().map(|(i, s)| s + i as f32 * 0.25).collect();
    assert_eq!(z, expected, "the addition reads the weight it keeps");
}

#[test]
fn an_i8_weight_turned_into_u8_releases_the_pages_of_the_file() {
    let (model, weights) = model(true);
    let p = prepared(model, &weights, CpuTarget::new(FLOAT_NARROW, QUANT_SATURATING, true));
    let released = p.released_weights();
    if cfg!(target_arch = "x86_64") {
        // The integer product packs the copy in u8; the zero point is read in its copy in u8.
        assert_eq!(released, &[W_TENSOR, QW_TENSOR, QW_ZP_TENSOR]);
    } else {
        assert_eq!(released, &[W_TENSOR, QW_TENSOR]);
    }
}

#[test]
fn the_memory_of_the_prepared_model_is_within_the_import_bound_on_every_cpu() {
    for with_zero_point in [true, false] {
        let (model, weights) = model(with_zero_point);
        let bound = memory_bound(&model, &weights, &registry(true)).expect("a bound");
        let mut widest = 0;
        for cpu in targets() {
            let p = prepared(model.clone(), &weights, cpu);
            assert!(
                p.memory_bytes() <= bound,
                "{} bytes on {}/{} over the bound of {bound}",
                p.memory_bytes(),
                cpu.float_kernel(),
                cpu.quant_kernel()
            );
            widest = widest.max(p.memory_bytes());
        }
        if with_zero_point {
            assert_eq!(widest, bound, "the bound is the memory of the kernel that takes the most");
        }
        // Kept: shared and the zero point. Packed, with the widest panels: w and shared, and qw as 32-bit values.
        let zero_point = usize::from(with_zero_point);
        let packed_f32 = 2 * K * N.div_ceil(PANEL_WIDE) * PANEL_WIDE * size_of::<f32>();
        let kept = K * N * size_of::<f32>() + zero_point;
        let added = usize::from(!with_zero_point);
        assert_eq!(bound, kept + packed_f32 + K * N * size_of::<i32>() + added);
    }
}

/// The bound adjusts the model as the preparation does on each CPU: the graph a target prepares is one the bound works
/// out, and a weight within 7 bits stays `i8` in every one of them, as on every CPU.
#[test]
fn the_preparation_and_the_bound_turn_the_same_weights_into_u8() {
    for narrow in [false, true] {
        let (model, mut weights) = model(true);
        if narrow {
            let values: Vec<u8> =
                qw_values().iter().map(|&v| v.clamp(-64, 64).to_le_bytes()[0]).collect();
            weights[QW_TENSOR as usize].data = values.into();
        }
        let graphs =
            bound_graphs(&model, &weights, &registry(true)).expect("the graphs of the bound");
        for cpu in targets() {
            let p = prepared(model.clone(), &weights, cpu);
            assert!(
                graphs.contains(p.graph()),
                "the graph of {} is in the bound",
                cpu.quant_kernel()
            );
        }
        let converted = graphs.iter().filter(|g| **g != model.graph).count();
        assert_eq!(converted, usize::from(!narrow), "the graphs that turn a weight into u8");
    }
}

/// The test kernels, with an integer product of `i8` activations that reads `i8` weights only, as the kernels of
/// QLinearConv of `i8` activations do.
fn registry_with_i8_activations() -> KernelRegistry {
    let mut r = registry(true);
    let integer = KernelDef::builder("MatMulInteger")
        .since_version(MATMUL_INTEGER_SINCE)
        .type_constraint("T1", &[DataType::I8])
        .type_constraint("T2", &[DataType::I8])
        .type_constraint("T3", &[DataType::I32])
        .build();
    r.register(integer, TestMatMulInteger::create).expect("registered");
    r
}

/// A wide `i8` weight of a node of `i8` activations stays `i8` where no kernel reads `i8` activations with `u8`
/// weights (FR-081): the bound works out the graph of the file for both adjustments, and every CPU, x86_64 without
/// VNNI too, prepares it within the bound.
#[test]
fn a_node_whose_converted_form_has_no_kernel_keeps_its_i8_weight() {
    let registry = registry_with_i8_activations();
    for with_zero_point in [true, false] {
        let (mut model, weights) = model(with_zero_point);
        model.graph.values[QA as usize] = typed("qa", DataType::I8, &[M, K]);
        let graphs = bound_graphs(&model, &weights, &registry).expect("the graphs of the bound");
        assert!(graphs.iter().all(|g| *g == model.graph), "no adjustment turns the weight into u8");
        let bound = memory_bound(&model, &weights, &registry).expect("a bound");
        for cpu in targets() {
            let p = prepare(model.clone(), &weights, &registry, cpu, usize::MAX)
                .unwrap_or_else(|e| panic!("prepared on {}: {e}", cpu.quant_kernel()));
            assert_eq!(p.graph(), &model.graph, "the weight stays i8 on {}", cpu.quant_kernel());
            assert!(p.memory_bytes() <= bound, "{} bytes over {bound}", p.memory_bytes());
        }
    }
}

/// Whether `inner` lies within `outer`.
fn within(inner: &[u8], outer: &[u8]) -> bool {
    let (start, end) = (outer.as_ptr() as usize, outer.as_ptr() as usize + outer.len());
    let at = inner.as_ptr() as usize;
    at >= start && at + inner.len() <= end
}

/// 026 T312 (FR-121): the memory of the prepared model outside the file, the packed weights and the copied constants,
/// is exposed read-only so that the node locks it; with the constants borrowed from the file it is all its memory.
#[test]
fn the_heap_buffers_of_a_prepared_model_are_its_packed_weights_and_copies() {
    for cpu in targets() {
        let (model, weights) = model(true);
        let p = prepared(model, &weights, cpu);
        let heap = p.heap_buffers();
        let in_file = |b: &[u8]| weights.iter().any(|w| within(b, &w.data));
        assert!(heap.iter().all(|b| !in_file(b)), "no buffer of the file");
        let heap_bytes: usize = heap.iter().map(|b| b.len()).sum();
        let borrowed: usize = (0..64)
            .filter_map(|t| p.constant_at(t))
            .filter_map(Tensor::borrowed_bytes)
            .map(<[u8]>::len)
            .sum();
        assert_eq!(heap_bytes + borrowed, p.memory_bytes(), "on {}", cpu.float_kernel());
        let packed_f32 = 2 * K * N.div_ceil(panel(cpu.float_kernel())) * panel(cpu.float_kernel());
        assert!(heap_bytes >= packed_f32 * size_of::<f32>(), "the packed weights are there");
    }
}

#[test]
fn a_model_over_its_bound_is_refused_when_it_is_prepared() {
    let (model, weights) = model(true);
    let bound = memory_bound(&model, &weights, &registry(true)).expect("a bound");
    let cpu = targets()[0];
    let e = prepare(model, &weights, &registry(true), cpu, bound - 1).expect_err("over its bound");
    assert_eq!(e, PrepareError::OverBound { bound: bound - 1, needed: bound });
    assert!(e.to_string().contains(&bound.to_string()), "«{e}» gives what it needs");
}
