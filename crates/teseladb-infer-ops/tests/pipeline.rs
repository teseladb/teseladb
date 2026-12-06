//! The optimization pipeline run against the graph it optimizes (026 T295, FR-126): every pinned test graph of the
//! optimizers, optimized by the whole pipeline with constant folding on the registry of the kernels, gives the
//! outputs of the graph as loaded within tolerance, both run by the executor on the same inputs. The graphs run with
//! every dimension that has no fixed size at [`SYMBOLIC_DIM`] and inputs of a fixed seed.

use std::fs;
use std::path::{Path, PathBuf};

use teseladb_infer::exec::{
    Arena, Budget, Job, KernelRegistry, NoDeadline, NotCancelled, Sequential, SequentialExecutor,
};
use teseladb_infer::model::{self, Graph, Model, Weight};
use teseladb_infer::onnx::{Limits, NoExternalFiles};
use teseladb_infer::optimize::OptimizeError;
use teseladb_infer::optimize::pipeline::{PipelineOptions, optimize};
use teseladb_infer::plan::memory_plan::PlanCache;
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::shape::infer::infer_model;
// `tensor` and `model` are also the paths the transpose optimizer's case files name their types by.
use teseladb_infer::tensor::{self, DataType, Dim, Element, JobMemory, Tensor, TensorShape};

#[path = "pipeline/builder.rs"]
mod builder;
#[path = "pipeline/cases.rs"]
mod cases;
#[path = "pipeline/fusion_cases.rs"]
mod fusion_cases;
#[path = "pipeline/transpose.rs"]
mod transpose;

/// The folder of the optimizers, whose `testdata` folders hold the pinned graphs.
const OPTIMIZE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../teseladb-infer/src/optimize");
/// The size a dimension without a fixed size runs at.
const SYMBOLIC_DIM: usize = 2;
/// The seed of the inputs.
const SEED: u32 = 2026;
/// The memory of a run.
const RUN_MEMORY_BYTES: usize = 1 << 30;
/// The relative tolerance between the two results, the original's in its tests that compare an optimized graph.
const RTOL: f64 = 1e-4;
/// The absolute one, the same.
const ATOL: f64 = 1e-4;

/// Inputs of a fixed seed, from a linear congruential generator: the same in every run and on every CPU.
struct RandomValueGenerator(u64);

impl RandomValueGenerator {
    fn new(seed: u32) -> RandomValueGenerator {
        RandomValueGenerator(u64::from(seed))
    }

    fn next(&mut self) -> u64 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    /// `count` values from `low` to `high`, in steps of a thousandth of the range.
    fn uniform(&mut self, count: usize, low: f32, high: f32) -> Vec<f32> {
        (0..count).map(|_| low + (high - low) * (self.next() % 1001) as f32 / 1000.0).collect()
    }

    /// `count` values, each one of `candidates`.
    fn discrete<T: Copy>(&mut self, count: usize, candidates: &[T]) -> Vec<T> {
        (0..count)
            .map(|_| candidates[usize::try_from(self.next()).unwrap_or(0) % candidates.len()])
            .collect()
    }
}

/// Whether two outputs are equal: of the same type and shape, floating elements within the tolerances and the
/// others the same.
fn compare(expected: &Tensor<'_>, got: &Tensor<'_>, rtol: f64, atol: f64) -> Result<(), String> {
    if got.dtype() != expected.dtype() || got.shape() != expected.shape() {
        return Err(format!(
            "{} {:?}, expected {} {:?}",
            got.dtype(),
            got.shape().dims(),
            expected.dtype(),
            expected.shape().dims()
        ));
    }
    let close = |want: f64, have: f64| {
        (want.is_nan() && have.is_nan())
            || want == have
            || (have - want).abs() <= atol + rtol * want.abs()
    };
    let pairs: Vec<(f64, f64)> = match expected.dtype() {
        DataType::F32 => pairs::<f32>(expected, got, f64::from)?,
        DataType::F64 => pairs::<f64>(expected, got, |v| v)?,
        DataType::Bool => return same::<bool>(expected, got),
        DataType::I8 => return same::<i8>(expected, got),
        DataType::U8 => return same::<u8>(expected, got),
        DataType::I16 => return same::<i16>(expected, got),
        DataType::U16 => return same::<u16>(expected, got),
        DataType::I32 => return same::<i32>(expected, got),
        DataType::U32 => return same::<u32>(expected, got),
        DataType::I64 => return same::<i64>(expected, got),
        DataType::U64 => return same::<u64>(expected, got),
    };
    match pairs.iter().position(|&(w, h)| !close(w, h)) {
        None => Ok(()),
        Some(i) => Err(format!(
            "element {i} is {}, expected {} (rtol {rtol}, atol {atol})",
            pairs[i].1, pairs[i].0
        )),
    }
}

fn pairs<T: Element>(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
    to: impl Fn(T) -> f64,
) -> Result<Vec<(f64, f64)>, String> {
    let want = expected.to_vec::<T>().map_err(|e| e.to_string())?;
    let have = got.to_vec::<T>().map_err(|e| e.to_string())?;
    Ok(want.into_iter().zip(have).map(|(w, h)| (to(w), to(h))).collect())
}

fn same<T: Element + PartialEq + std::fmt::Debug>(
    expected: &Tensor<'_>,
    got: &Tensor<'_>,
) -> Result<(), String> {
    let want = expected.to_vec::<T>().map_err(|e| e.to_string())?;
    let have = got.to_vec::<T>().map_err(|e| e.to_string())?;
    match want.iter().zip(&have).position(|(w, h)| w != h) {
        None => Ok(()),
        Some(i) => Err(format!("element {i} is {:?}, expected {:?}", have[i], want[i])),
    }
}

/// The pinned graphs, sorted by path.
fn graph_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .expect("the folder of the optimizers")
            .map(|e| e.expect("an entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "onnx") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(Path::new(OPTIMIZE_DIR), &mut out);
    out
}

/// The inputs a graph runs on: a tensor of the fixed seed for each graph input that is not a weight.
fn inputs(graph: &Graph, memory: &mut JobMemory) -> Result<Vec<Tensor<'static>>, String> {
    let mut random = RandomValueGenerator::new(SEED);
    let weights: Vec<u32> = graph.initializers.iter().map(|i| i.value).collect();
    graph
        .inputs
        .iter()
        .filter(|id| !weights.contains(id))
        .map(|&id| {
            let value = graph.value(id).ok_or("an input without its value")?;
            let ty =
                value.ty.as_ref().ok_or_else(|| format!("input '{}' has no type", value.name))?;
            let shape =
                ty.shape.as_ref().ok_or_else(|| format!("input '{}' has no shape", value.name))?;
            let dims: Vec<usize> = shape
                .dims()
                .iter()
                .map(|d| match d {
                    Dim::Value(v) => *v,
                    Dim::Param(_) | Dim::Unknown => SYMBOLIC_DIM,
                })
                .collect();
            let shape = TensorShape::new(&dims).map_err(|e| e.to_string())?;
            let count: usize = dims.iter().product();
            let tensor = match ty.dtype {
                DataType::F32 => Tensor::from_vec(shape, random.uniform(count, -1.0, 1.0), memory),
                DataType::I64 => {
                    Tensor::from_vec(shape, random.discrete(count, &[0i64, 1]), memory)
                }
                DataType::I32 => {
                    Tensor::from_vec(shape, random.discrete(count, &[0i32, 1]), memory)
                }
                DataType::U8 => {
                    Tensor::from_vec(shape, random.discrete(count, &[0u8, 7, 200]), memory)
                }
                DataType::I8 => {
                    Tensor::from_vec(shape, random.discrete(count, &[-5i8, 0, 9]), memory)
                }
                DataType::Bool => {
                    Tensor::from_vec(shape, random.discrete(count, &[false, true]), memory)
                }
                other => return Err(format!("input '{}' of type {other}", value.name)),
            };
            tensor.map_err(|e| e.to_string())
        })
        .collect()
}

/// The outputs of a model run by the executor on `data`, fed to the graph inputs that are not weights; a graph input
/// that is a weight runs with its weight, as when no value is fed for it.
fn run(
    registry: &KernelRegistry,
    mut model: Model,
    weights: &[Weight<'_>],
    data: &[Tensor<'static>],
) -> Result<Vec<Tensor<'static>>, String> {
    let initialized: Vec<u32> = model.graph.initializers.iter().map(|i| i.value).collect();
    model.graph.inputs.retain(|id| !initialized.contains(id));
    if model.graph.inputs.len() != data.len() {
        return Err(format!("{} inputs, {} fed", model.graph.inputs.len(), data.len()));
    }
    let fed = data.to_vec();
    let prepared =
        prepare(model, weights, registry, teseladb_infer_ops::cpu::detected_cpu(), usize::MAX)
            .map_err(|e| e.to_string())?;
    let executor = SequentialExecutor::new(&prepared);
    let mut arena = Arena::new(RUN_MEMORY_BYTES);
    let mut plans = PlanCache::new();
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    executor
        .execute(Job {
            inputs: &fed,
            arena: &mut arena,
            plans: &mut plans,
            budget: &mut budget,
            parallel: &Sequential,
            l2_cache_size: 0,
        })
        .map_err(|e| e.to_string())
}

/// The pipeline's options for a model: the defaults, with the version of the standard domain it imports.
fn options_of(model: &Model) -> PipelineOptions {
    let standard_opset = model.opsets.iter().find(|o| o.domain.is_empty()).map(|o| o.version);
    PipelineOptions { standard_opset, ..PipelineOptions::default() }
}

/// What a pinned graph gives: the outputs as loaded and once optimized, or why the graph as loaded does not run.
enum Outcome {
    Compared(Result<(), String>),
    NotRunnable(String),
}

fn check_file(registry: &KernelRegistry, path: &Path) -> Outcome {
    let bytes = fs::read(path).expect("a pinned graph");
    let loaded = match model::load(&bytes, &Limits::default(), &NoExternalFiles) {
        Ok(l) => l,
        Err(e) => return Outcome::NotRunnable(format!("load: {e}")),
    };
    let model = match infer_model(&loaded.model, &loaded.weights) {
        Ok(m) => m,
        Err(e) => return Outcome::NotRunnable(format!("inference: {e}")),
    };
    let mut memory = JobMemory::new(RUN_MEMORY_BYTES);
    let data = match inputs(&model.graph, &mut memory) {
        Ok(d) => d,
        Err(e) => return Outcome::NotRunnable(e),
    };
    let expected = match run(registry, model.clone(), &loaded.weights, &data) {
        Ok(o) => o,
        Err(e) => return Outcome::NotRunnable(format!("run: {e}")),
    };
    let mut graph = model.graph.clone();
    let mut weights = loaded.weights.clone();
    let result = optimize(&mut graph, &mut weights, &options_of(&model), registry)
        .map_err(|e| format!("optimize: {e}"))
        .and_then(|_| {
            let optimized = Model { graph, ..model };
            run(registry, optimized, &weights, &data).map_err(|e| format!("optimized run: {e}"))
        })
        .and_then(|got| {
            if got.len() != expected.len() {
                return Err(format!("{} outputs, expected {}", got.len(), expected.len()));
            }
            expected.iter().zip(&got).enumerate().try_for_each(|(i, (want, have))| {
                compare(want, have, RTOL, ATOL).map_err(|e| format!("output {i}: {e}"))
            })
        });
    Outcome::Compared(result)
}

/// The pinned graphs the executor does not run as loaded, with why: the comparison has no reference for them.
const NOT_RUNNABLE: &[(&str, &str)] = &[
    (
        "basic/testdata/cast_elimination_complex.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/constant_folding_remove_dangling_inputs.onnx",
        "RandomUniform, outside the operator set",
    ),
    ("basic/testdata/cse_random.onnx", "RandomUniform, outside the operator set"),
    (
        "basic/testdata/div_mul.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/fuse-conv-bn-mul-add-unsqueeze.negative_axes.onnx",
        "a graph output no node writes",
    ),
    ("basic/testdata/fuse-conv-bn-mul-add-unsqueeze.onnx", "a graph output no node writes"),
    (
        "basic/testdata/fuse-matmul-bn-directly-dont-fuse.onnx",
        "a declared shape the inference contradicts",
    ),
    (
        "basic/testdata/fuse-matmul-bn-only-reshape.onnx",
        "a BatchNormalization scale of more than one channel",
    ),
    (
        "basic/testdata/fuse-matmul-bn-only-transpose.onnx",
        "a BatchNormalization scale of more than one channel",
    ),
    ("basic/testdata/matmul_add_missing_shape.onnx", "an input of no shape"),
    (
        "basic/testdata/noop-add.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/pre_shape_node_elimination.onnx",
        "a declared shape the inference contradicts",
    ),
    (
        "basic/testdata/reshape_fusion_concat_subgraph_mul.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    (
        "basic/testdata/reshape_fusion_concat_subgraph_not_triggered.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    (
        "basic/testdata/reshape_fusion_input_is_graph_input.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    (
        "basic/testdata/reshape_fusion_multiple_values_in_initializer_tensor_1.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    ("basic/testdata/scan9_sum.onnx", "a declared shape the inference contradicts"),
    (
        "basic/testdata/transpose_cast_matmul_4d_fusion0.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/transpose_cast_matmul_4d_fusion1.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/transpose_cast_matmul_4d_fusion2.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/transpose_cast_matmul_4d_fusion3.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/transpose_cast_matmul_4d_fusion4.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "basic/testdata/transpose_cast_matmul_4d_fusion5.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "extended/testdata/fusion/attention_distilbert.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    (
        "extended/testdata/fusion/layer_norm_fusion_scale_bias.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "extended/testdata/fusion/layer_norm_with_cast_2.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "extended/testdata/fusion/layer_norm_with_cast_3.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "extended/testdata/fusion/layer_norm_with_cast_4.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "extended/testdata/fusion/skip_layer_norm_input_output_with_cast_check.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "extended/testdata/fusion/skip_layer_norm_no_beta_with_cast.onnx",
        "half-precision values, which the importer turns into single precision before the optimizers (step 4)",
    ),
    (
        "qdq/testdata/matmul_integer_to_float_int8_bias_initializer_index0.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    (
        "qdq/testdata/matmul_integer_to_float_int8_bias_initializer_index1.onnx",
        "inputs whose sizes depend on each other, which one size for every free dimension does not satisfy",
    ),
    (
        "qdq/testdata/qdq_with_multi_consumer_dq_nodes.onnx",
        "the blocked-layout domain, outside the operator set",
    ),
    (
        "extended/testdata/fusion/attention_public_past_key_transpose.onnx",
        "imports the blocked-layout domain, outside the operator set; the optimizer test loads it without that import",
    ),
    (
        "extended/testdata/fusion/gather_to_slice_public_range.onnx",
        "its Range reads a delta the feeds of this test make zero; the original only initializes its session",
    ),
];

/// The pinned graphs the pipeline does not keep equal, with why; each one is a defect of the pipeline or of the original
/// that the test keeps in view: it fails when one of them starts to pass.
const NOT_EQUAL: &[(&str, &str)] = &[];

/// A graph with its values by name, so that two graphs that differ only in the numbering of their values compare
/// equal: each node's operator, attributes and value names, the graph inputs and outputs, and each weight's name and
/// bytes.
fn canonical(graph: &Graph, weights: &[Weight<'_>]) -> Vec<String> {
    let name = |id: &Option<u32>| id.and_then(|v| graph.value(v)).map_or("", |v| v.name.as_str());
    let mut out: Vec<String> = graph
        .nodes
        .iter()
        .map(|n| {
            let inputs: Vec<&str> = n.inputs.iter().map(name).collect();
            let outputs: Vec<&str> = n.outputs.iter().map(name).collect();
            format!(
                "{}:{}:{}:{inputs:?}:{outputs:?}:{:?}",
                n.domain, n.op_type, n.version, n.attributes
            )
        })
        .collect();
    out.push(format!("in {:?}", graph.inputs.iter().map(|i| name(&Some(*i))).collect::<Vec<_>>()));
    out.push(format!(
        "out {:?}",
        graph.outputs.iter().map(|o| name(&Some(*o))).collect::<Vec<_>>()
    ));
    for init in &graph.initializers {
        let w = &weights[init.tensor as usize];
        out.push(format!("{} {:?} {:?} {:?}", name(&Some(init.value)), w.dtype, w.dims, w.data));
    }
    out
}

/// The first node, value or weight list where two graphs differ, to name in a failure.
fn first_difference(a: &Graph, b: &Graph) -> String {
    if let Some((x, y)) = a.nodes.iter().zip(&b.nodes).find(|(x, y)| x != y) {
        return format!("node {x:?} became {y:?}");
    }
    if let Some((x, y)) = a.values.iter().zip(&b.values).find(|(x, y)| x != y) {
        return format!("value {x:?} became {y:?}");
    }
    format!(
        "{} values to {}, {} weights to {}",
        a.values.len(),
        b.values.len(),
        a.initializers.len(),
        b.initializers.len()
    )
}

/// A copy of a graph and its weights, optimized.
fn optimized<'w>(
    registry: &KernelRegistry,
    options: &PipelineOptions,
    graph: &Graph,
    weights: &[Weight<'w>],
) -> Result<(Graph, Vec<Weight<'w>>), OptimizeError> {
    let (mut graph, mut weights) = (graph.clone(), weights.to_vec());
    optimize(&mut graph, &mut weights, options, registry).map(|_| (graph, weights))
}

/// The pinned graphs a second pass of the pipeline changes, as a second optimization of the original changes them: the
/// original's session runs level 1 once, before level 2, and never again ("We do not run Level 1 again",
/// `InferenceSession::TransformGraph`), and its manager skips ConstantSharing after the first step of level 1, where
/// the TransposeOptimizer runs last (`GenerateTransformers`, `GraphTransformerManager::ApplyTransformers`). So what
/// level 2 leaves for level 1, and the equal constants the TransposeOptimizer adds, stay until the next optimization.
/// The test fails when one of them stops changing.
const SECOND_PASS_CHANGES: &[(&str, &str)] = &[
    (
        "basic/testdata/matmul_add_from_attention.onnx",
        "ReshapeFusion (level 1) joins the Reshapes the MatMulAddFusion of level 2 put around each Gemm: 63 to 55 nodes",
    ),
    (
        "basic/testdata/transpose_matmul_2d_fusion_with_preserved_transpose.onnx",
        "the Identity after the Transpose, which the MatMul also read until MatmulTransposeFusion (level 2), goes \
         (level 1)",
    ),
    (
        "transpose/testdata/gh_issue_9671.onnx",
        "ConstantSharing (level 1, first step only) shares the axes constant the TransposeOptimizer added after it",
    ),
    (
        "transpose/testdata/transpose_optimizer_shared_initializers_broadcast2.onnx",
        "ConstantSharing (level 1, first step only) shares the Unsqueeze axes constant the TransposeOptimizer added \
         after it",
    ),
    (
        "extended/testdata/fusion/fast_gelu_public_entry.onnx",
        "ReshapeFusion (level 1, after ConstantSharing) turns the shape Concats of the query and the key, outputs \
         `55` and `70`, into weights of those names with equal bytes; ConstantSharing (level 1, first step only) \
         shares them on the next optimization, and the Reshape of the key reads `55`",
    ),
];

/// Each pinned graph that loads, optimized twice from the start and once more after that: the same graph and weights
/// each time, and a second pass that changes nothing.
#[test]
fn each_test_graph_gives_the_same_graph_in_two_runs_and_a_second_pass_changes_nothing() {
    let registry = teseladb_infer_ops::cpu_kernels().expect("the registry");
    let mut failures = Vec::new();
    for path in graph_files() {
        let name = path.strip_prefix(OPTIMIZE_DIR).unwrap_or(&path).display().to_string();
        let bytes = fs::read(&path).expect("a pinned graph");
        let Ok(loaded) = model::load(&bytes, &Limits::default(), &NoExternalFiles) else {
            continue;
        };
        let Ok(model) = infer_model(&loaded.model, &loaded.weights) else { continue };
        let options = options_of(&model);
        let (Ok(first), Ok(second)) = (
            optimized(&registry, &options, &model.graph, &loaded.weights),
            optimized(&registry, &options, &model.graph, &loaded.weights),
        ) else {
            continue;
        };
        if first != second {
            failures.push(format!("{name}: two runs give different graphs"));
        }
        match optimized(&registry, &options, &first.0, &first.1) {
            Ok(again) if canonical(&again.0, &again.1) == canonical(&first.0, &first.1) => {
                if SECOND_PASS_CHANGES.iter().any(|(n, _)| *n == name) {
                    failures.push(format!(
                        "{name}: a second pass changes nothing, take it off the list"
                    ));
                }
            }
            Ok(_) if SECOND_PASS_CHANGES.iter().any(|(n, _)| *n == name) => {}
            Ok(again) => {
                let (a, b) = (canonical(&first.0, &first.1), canonical(&again.0, &again.1));
                let named = a.iter().zip(&b).find(|(x, y)| x != y);
                failures.push(format!(
                    "{name}: a second pass changes the graph: {} nodes to {}; {}; by name {named:?}",
                    first.0.nodes.len(),
                    again.0.nodes.len(),
                    first_difference(&first.0, &again.0)
                ))
            }
            Err(e) => failures.push(format!("{name}: a second pass fails: {e}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn each_test_graph_optimized_gives_the_result_of_the_graph_as_loaded() {
    let registry = teseladb_infer_ops::cpu_kernels().expect("the registry");
    let mut failures = Vec::new();
    let mut compared = 0;
    for path in graph_files() {
        let name = path.strip_prefix(OPTIMIZE_DIR).unwrap_or(&path).display().to_string();
        let listed = |list: &[(&str, &str)]| list.iter().any(|(n, _)| *n == name);
        match check_file(&registry, &path) {
            Outcome::Compared(Ok(())) if listed(NOT_RUNNABLE) || listed(NOT_EQUAL) => {
                failures.push(format!("{name}: compares equal, take it off its list"));
            }
            Outcome::Compared(Ok(())) => compared += 1,
            Outcome::Compared(Err(_)) if listed(NOT_EQUAL) => {}
            Outcome::Compared(Err(e)) => failures.push(format!("{name}: {e}")),
            Outcome::NotRunnable(_) if listed(NOT_RUNNABLE) => {}
            Outcome::NotRunnable(why) => failures.push(format!("{name}: does not run: {why}")),
        }
    }
    assert!(failures.is_empty(), "{compared} compared; failures:\n{}", failures.join("\n"));
    assert!(compared > 0);
}
