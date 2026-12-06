//! The original's `ModelTestBuilder` and `TransformerTester` for the cases of the optimizers that only pass with the
//! whole pipeline (026 T295): a graph built by hand with the inputs it is fed, run as built and once optimized up to a
//! level, whose optimized graph a case checks and whose outputs must match within the case's tolerance.

use std::borrow::Cow;
use std::path::Path;

use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::model::{
    self, AttrValue, Attribute, Graph, Initializer, Model, Node, Opset, Value, ValueType, Weight,
};
use teseladb_infer::onnx::{Limits, NoExternalFiles, normalize_domain};
use teseladb_infer::optimize::pipeline::{PipelineOptions, TransformerLevel, manager};
use teseladb_infer::plan::prepare::prepare;
use teseladb_infer::shape::function::{self, SchemaFunctions, expand_model};
use teseladb_infer::shape::infer::infer_model;
use teseladb_infer::tensor::{DataType, Dim, JobMemory, SymbolicShape, Tensor, TensorShape};

use super::{OPTIMIZE_DIR, RUN_MEMORY_BYTES, compare, run};

/// A weight that owns its bytes.
fn owned_weight(w: &Weight<'_>) -> Weight<'static> {
    Weight {
        name: w.name.clone(),
        dtype: w.dtype,
        dims: w.dims.clone(),
        data: Cow::Owned(w.data.to_vec()),
    }
}

/// The domain of the contributed operators.
pub const CONTRIB: &str = teseladb_names::ONNX_DOMAIN_CONTRIB;
/// The quantize and dequantize operators.
pub const Q: &str = "QuantizeLinear";
pub const DQ: &str = "DequantizeLinear";

/// An input the graph is fed: its type, shape and the range of its values, or its values.
struct Feed {
    dtype: DataType,
    dims: Vec<usize>,
    low: f64,
    high: f64,
    values: Option<Vec<f64>>,
}

/// A graph built by hand at one opset of the standard domain, the contributed domain at version 1.
pub struct GraphBuilder {
    opset: i64,
    graph: Graph,
    weights: Vec<Weight<'static>>,
    feeds: Vec<Feed>,
    next: usize,
}

fn value_type(dtype: DataType, dims: &[usize]) -> ValueType {
    let dims = dims.iter().map(|&d| Dim::Value(d)).collect();
    ValueType { dtype, shape: Some(SymbolicShape::new(dims).expect("a shape")) }
}

/// The little-endian bytes of `values` as elements of `dtype`.
fn bytes(dtype: DataType, values: &[f64]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|&v| match dtype {
            DataType::F32 => (v as f32).to_le_bytes().to_vec(),
            DataType::F64 => v.to_le_bytes().to_vec(),
            DataType::U8 => vec![v as u8],
            DataType::I8 => (v as i8).to_le_bytes().to_vec(),
            DataType::U16 => (v as u16).to_le_bytes().to_vec(),
            DataType::I16 => (v as i16).to_le_bytes().to_vec(),
            DataType::I32 => (v as i32).to_le_bytes().to_vec(),
            DataType::U32 => (v as u32).to_le_bytes().to_vec(),
            DataType::I64 => (v as i64).to_le_bytes().to_vec(),
            DataType::U64 => (v as u64).to_le_bytes().to_vec(),
            DataType::Bool => vec![u8::from(v != 0.0)],
        })
        .collect()
}

/// `n` values from `low` to `high`, in place of the original's random values of that range.
pub fn sweep(n: usize, low: f64, high: f64) -> Vec<f64> {
    let last = (n.max(2) - 1) as f64;
    (0..n).map(|i| low + (high - low) * i as f64 / last).collect()
}

impl GraphBuilder {
    pub fn new(opset: i64) -> GraphBuilder {
        GraphBuilder {
            opset,
            graph: Graph { name: "TransformerTester".to_string(), ..Graph::default() },
            weights: Vec::new(),
            feeds: Vec::new(),
            next: 0,
        }
    }

    fn value(&mut self, prefix: &str, ty: Option<ValueType>) -> String {
        let name = format!("{prefix}_{}", self.next);
        self.next += 1;
        self.graph.values.push(Value { name: name.clone(), ty });
        name
    }

    fn id(&self, name: &str) -> u32 {
        self.graph.value_id(name).expect("a value of the graph")
    }

    /// An input of `dtype` and `dims` fed with values from `low` to `high`.
    pub fn input(&mut self, dtype: DataType, dims: &[usize], low: f64, high: f64) -> String {
        let name = self.value("input", Some(value_type(dtype, dims)));
        let id = self.id(&name);
        self.graph.inputs.push(id);
        self.feeds.push(Feed { dtype, dims: dims.to_vec(), low, high, values: None });
        name
    }

    /// An input of `dtype` and `dims` fed with `values`.
    pub fn input_values(&mut self, dtype: DataType, dims: &[usize], values: &[f64]) -> String {
        let name = self.input(dtype, dims, 0.0, 0.0);
        if let Some(feed) = self.feeds.last_mut() {
            feed.values = Some(values.to_vec());
        }
        name
    }

    /// An input of `dtype` whose declared shape is `shape` (`None` for an unknown rank), fed as [`GraphBuilder::feed`]
    /// says.
    pub fn input_declared(&mut self, dtype: DataType, shape: Option<SymbolicShape>) -> String {
        let name = self.value("input", Some(ValueType { dtype, shape }));
        let id = self.id(&name);
        self.graph.inputs.push(id);
        self.feeds.push(Feed { dtype, dims: Vec::new(), low: 0.0, high: 0.0, values: None });
        name
    }

    /// Feeds the input `name` with a tensor of `dims` whose elements are `values`.
    pub fn feed(&mut self, name: &str, dims: &[usize], values: &[f64]) {
        let id = self.id(name);
        let index = self.graph.inputs.iter().position(|&i| i == id).expect("a graph input");
        let feed = &mut self.feeds[index];
        feed.dims = dims.to_vec();
        feed.values = Some(values.to_vec());
    }

    /// A weight of `dtype` and `dims` with its little-endian bytes.
    pub fn initializer_bytes(&mut self, dtype: DataType, dims: &[usize], data: Vec<u8>) -> String {
        let name = self.value("constant", Some(value_type(dtype, dims)));
        let id = self.id(&name);
        let tensor = u32::try_from(self.weights.len()).expect("an index");
        self.weights.push(Weight {
            name: name.clone(),
            dtype,
            dims: dims.to_vec(),
            data: Cow::Owned(data),
        });
        self.graph.initializers.push(Initializer { value: id, tensor });
        name
    }

    pub fn intermediate(&mut self) -> String {
        self.value("node", None)
    }

    pub fn output(&mut self) -> String {
        let name = self.value("output", None);
        let id = self.id(&name);
        self.graph.outputs.push(id);
        name
    }

    /// A weight of `dtype` and `dims` with `values`.
    pub fn initializer(&mut self, dtype: DataType, dims: &[usize], values: &[f64]) -> String {
        self.initializer_bytes(dtype, dims, bytes(dtype, values))
    }

    pub fn scalar(&mut self, dtype: DataType, value: f64) -> String {
        self.initializer(dtype, &[], &[value])
    }

    /// A node of the standard domain.
    pub fn node(&mut self, op: &str, inputs: &[&str], outputs: &[&str]) -> usize {
        self.node_in("", op, inputs, outputs)
    }

    pub fn node_in(&mut self, domain: &str, op: &str, inputs: &[&str], outputs: &[&str]) -> usize {
        let ids = |names: &[&str], b: &GraphBuilder| -> Vec<Option<u32>> {
            names.iter().map(|n| (!n.is_empty()).then(|| b.id(n))).collect()
        };
        let node = Node {
            name: format!("{op}_{}", self.graph.nodes.len()),
            domain: domain.to_string(),
            op_type: op.to_string(),
            overload: String::new(),
            version: if domain.is_empty() { self.opset } else { 1 },
            inputs: ids(inputs, self),
            outputs: ids(outputs, self),
            attributes: Vec::new(),
        };
        self.graph.nodes.push(node);
        self.graph.nodes.len() - 1
    }

    /// Renames a node (the original's builder leaves its nodes nameless).
    pub fn name(&mut self, node: usize, name: &str) {
        self.graph.nodes[node].name = name.to_string();
    }

    pub fn attribute(&mut self, node: usize, name: &str, value: AttrValue) {
        self.graph.nodes[node].attributes.push(Attribute { name: name.to_string(), value });
    }

    /// A QuantizeLinear (`dq` false) or DequantizeLinear of a scalar scale and, when given, a scalar zero point.
    fn quantize_node(
        &mut self,
        op: &str,
        input: &str,
        scale: f64,
        zero_point: Option<(DataType, f64)>,
        output: &str,
        contrib: bool,
    ) -> usize {
        let scale = self.scalar(DataType::F32, scale);
        let mut inputs = vec![input.to_string(), scale];
        if let Some((dtype, zp)) = zero_point {
            inputs.push(self.scalar(dtype, zp));
        }
        let inputs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        self.node_in(if contrib { CONTRIB } else { "" }, op, &inputs, &[output])
    }

    /// A DequantizeLinear of the per-axis `scales` and `zero_points` of `dtype`.
    pub fn dq_per_axis(
        &mut self,
        input: &str,
        scales: &[f64],
        zero_points: (DataType, &[f64]),
        axis: i64,
        output: &str,
        contrib: bool,
    ) -> usize {
        let scale = self.initializer(DataType::F32, &[scales.len()], scales);
        let zp = self.initializer(zero_points.0, &[zero_points.1.len()], zero_points.1);
        let domain = if contrib { CONTRIB } else { "" };
        let dq = self.node_in(domain, DQ, &[input, &scale, &zp], &[output]);
        self.attribute(dq, "axis", AttrValue::Int(axis));
        dq
    }

    pub fn q(
        &mut self,
        input: &str,
        scale: f64,
        zero_point: Option<(DataType, f64)>,
        output: &str,
        contrib: bool,
    ) -> usize {
        self.quantize_node(Q, input, scale, zero_point, output, contrib)
    }

    pub fn dq(
        &mut self,
        input: &str,
        scale: f64,
        zero_point: Option<(DataType, f64)>,
        output: &str,
        contrib: bool,
    ) -> usize {
        self.quantize_node(DQ, input, scale, zero_point, output, contrib)
    }

    /// The tensors the inputs are fed: each from its low to its high value, in a fixed order.
    fn data(&self, memory: &mut JobMemory) -> Vec<Tensor<'static>> {
        self.feeds
            .iter()
            .map(|f| {
                let count: usize = f.dims.iter().product();
                let values = f.values.clone().unwrap_or_else(|| {
                    let mut values = sweep(count, f.low, f.high);
                    // Not sorted, so that a reduction or a softmax sees no monotonic input.
                    values.reverse();
                    values.rotate_left(count / 3);
                    values
                });
                tensor(f.dtype, &f.dims, &values, memory)
            })
            .collect()
    }
}

/// A tensor of `dtype` and `dims` with `values`, each rounded to the type.
fn tensor(
    dtype: DataType,
    dims: &[usize],
    values: &[f64],
    memory: &mut JobMemory,
) -> Tensor<'static> {
    let shape = TensorShape::new(dims).expect("a shape");
    macro_rules! typed {
        ($($dtype:ident => $ty:ty),*) => {
            match dtype {
                $(DataType::$dtype => {
                    Tensor::from_vec(shape, values.iter().map(|&v| v.round() as $ty).collect(), memory)
                })*
                DataType::F32 => Tensor::from_vec(shape, values.iter().map(|&v| v as f32).collect(), memory),
                DataType::F64 => Tensor::from_vec(shape, values.to_vec(), memory),
                DataType::Bool => Tensor::from_vec(shape, values.iter().map(|&v| v != 0.0).collect(), memory),
            }
        };
    }
    typed!(U8 => u8, I8 => i8, U16 => u16, I16 => i16, I32 => i32, U32 => u32, I64 => i64, U64 => u64)
        .expect("an input tensor")
}

/// The operator types of a graph in topological order, `domain.op` for another domain than the standard one when
/// `with_domain`, as the original's `GetNodeOpTypesInTopologicalOrder`.
pub fn op_types_in_order(graph: &Graph, with_domain: bool) -> Vec<String> {
    let mut ready: Vec<u32> = graph.inputs.clone();
    ready.extend(graph.initializers.iter().map(|i| i.value));
    let mut done = vec![false; graph.nodes.len()];
    let mut out = Vec::new();
    while out.len() < graph.nodes.len() {
        let next =
            graph.nodes.iter().enumerate().position(|(i, n)| {
                !done[i] && n.inputs.iter().flatten().all(|v| ready.contains(v))
            });
        let Some(i) = next else { panic!("a graph with a cycle or an input no node writes") };
        done[i] = true;
        let n = &graph.nodes[i];
        ready.extend(n.outputs.iter().flatten());
        out.push(if with_domain && !n.domain.is_empty() {
            format!("{}.{}", n.domain, n.op_type)
        } else {
            n.op_type.clone()
        });
    }
    out
}

/// The number of nodes of `op` in the standard domain, or in `domain`.
pub fn count(graph: &Graph, domain: &str, op: &str) -> usize {
    graph.nodes.iter().filter(|n| n.domain == domain && n.op_type == op).count()
}

/// A graph as the session's partition leaves it: each node of an operator that no kernel of `registry` takes and whose
/// schema has a body (CastLike, for one) expanded into that body, and the types of the values the bodies add inferred.
/// A graph with nothing to expand stays as it is.
fn inlined(
    registry: &KernelRegistry,
    model: &Model,
    graph: Graph,
    weights: &[Weight<'_>],
) -> Graph {
    let has_kernel = |n: &Node| {
        let domain = normalize_domain(&n.domain);
        registry.iter().any(|k| k.def().domain() == domain && k.def().op_name() == n.op_type)
    };
    let expanded = function::expand(&graph, &SchemaFunctions(|n: &Node| !has_kernel(n)))
        .expect("the bodies of the functions expand");
    if expanded.nodes.len() == graph.nodes.len()
        && expanded.nodes.iter().zip(&graph.nodes).all(|(a, b)| a.op_type == b.op_type)
    {
        return graph;
    }
    let model = Model { opsets: model.opsets.clone(), graph: expanded, functions: Vec::new() };
    infer_model(&model, weights).expect("the inlined graph infers").graph
}

/// The original's `TransformerTester`: the graph is run optimized by the pipeline's levels up to `baseline` (none for
/// the session's level 0) and up to `target`; the check sees the target's graph, and each output must match the
/// baseline's within `atol` and `rtol` (the original's per-sample tolerances, 0 by default).
pub struct Tester {
    pub opset: i64,
    pub baseline: Option<TransformerLevel>,
    pub target: TransformerLevel,
    pub atol: f64,
    pub rtol: f64,
    /// Whether the graphs run; a case of the original that only initializes its session does not.
    pub runs: bool,
}

impl Tester {
    /// The level 0 baseline and no tolerance, the original's defaults.
    pub fn new(opset: i64, target: TransformerLevel) -> Tester {
        Tester { opset, baseline: None, target, atol: 0.0, rtol: 0.0, runs: true }
    }

    /// Only the optimized graph, checked and prepared for the CPU, as a session the original initializes and does not
    /// run.
    pub fn initialize_only(self) -> Tester {
        Tester { runs: false, ..self }
    }

    pub fn baseline(self, level: TransformerLevel) -> Tester {
        Tester { baseline: Some(level), ..self }
    }

    pub fn tolerance(self, atol: f64, rtol: f64) -> Tester {
        Tester { atol, rtol, ..self }
    }

    pub fn run(&self, build: impl Fn(&mut GraphBuilder), check: impl Fn(&Graph)) {
        let mut b = GraphBuilder::new(self.opset);
        build(&mut b);
        self.run_built(&b, check);
    }

    /// The same with a graph already built.
    pub fn run_built(&self, b: &GraphBuilder, check: impl Fn(&Graph)) {
        let model = Model {
            opsets: vec![
                Opset { domain: String::new(), version: self.opset },
                Opset { domain: CONTRIB.to_string(), version: 1 },
            ],
            graph: b.graph.clone(),
            functions: Vec::new(),
        };
        self.run_model(b, &model, check);
    }

    /// The same with a pinned graph of the original (`path` under the folder of the optimizers), fed with values of
    /// `feeds`, the shape and range of values of each graph input that is not a weight, by name.
    pub fn run_file(
        &self,
        path: &str,
        feeds: &[(&str, &[usize], f64, f64)],
        check: impl Fn(&Graph),
    ) {
        let bytes = std::fs::read(Path::new(OPTIMIZE_DIR).join(path)).expect("a pinned graph");
        let loaded = model::load(&bytes, &Limits::default(), &NoExternalFiles).expect("it loads");
        // The session expands the calls of the model's functions before the optimizers (its inlining at load).
        let expanded = expand_model(&loaded.model).expect("its functions expand");
        let model = infer_model(&expanded, &loaded.weights).expect("it infers");
        let mut b = GraphBuilder::new(self.opset);
        b.weights = loaded.weights.iter().map(owned_weight).collect();
        let weights: Vec<u32> = model.graph.initializers.iter().map(|i| i.value).collect();
        let inputs = model.graph.inputs.iter().filter(|v| !weights.contains(v));
        for &id in inputs {
            let value = model.graph.value(id).expect("an input");
            let dtype = value.ty.as_ref().expect("a typed input").dtype;
            let &(_, dims, low, high) =
                feeds.iter().find(|f| f.0 == value.name).unwrap_or_else(|| {
                    panic!("no feed for input '{}' of type {:?}", value.name, value.ty)
                });
            b.feeds.push(Feed { dtype, dims: dims.to_vec(), low, high, values: None });
        }
        self.run_model(&b, &model, check);
    }

    fn run_model(&self, b: &GraphBuilder, model: &Model, check: impl Fn(&Graph)) {
        let registry = teseladb_infer_ops::cpu_kernels().expect("the registry");
        let model = infer_model(model, &b.weights).expect("the built graph infers");
        let mut memory = JobMemory::new(RUN_MEMORY_BYTES);
        let data = b.data(&mut memory);
        let standard_opset = model.opsets.iter().find(|o| o.domain.is_empty()).map(|o| o.version);
        let options = PipelineOptions { standard_opset, ..PipelineOptions::default() };
        let manager = manager(&options, &registry).expect("the pipeline");
        // As the session: level 1, then the partition, which inlines the functions no kernel takes, then the rest.
        let up_to = |level: Option<TransformerLevel>| {
            let (mut graph, mut weights) = (model.graph.clone(), b.weights.clone());
            let last = level.map_or(0, TransformerLevel::number);
            for level in TransformerLevel::ALL.into_iter().filter(|l| l.number() <= last) {
                if level == TransformerLevel::Level2 {
                    graph = inlined(&registry, &model, graph, &weights);
                }
                manager
                    .apply_transformers(level, &mut graph, &mut weights)
                    .expect("the level applies");
            }
            if last <= 1 {
                graph = inlined(&registry, &model, graph, &weights);
            }
            (Model { graph, ..model.clone() }, weights)
        };
        if !self.runs {
            let (target, weights) = up_to(Some(self.target));
            check(&target.graph);
            prepare(
                target,
                &weights,
                &registry,
                teseladb_infer_ops::cpu::detected_cpu(),
                usize::MAX,
            )
            .expect("the session initializes");
            return;
        }
        let (baseline, weights) = up_to(self.baseline);
        let expected = run(&registry, baseline, &weights, &data).expect("the baseline runs");
        let (target, weights) = up_to(Some(self.target));
        check(&target.graph);
        let got = run(&registry, target, &weights, &data).expect("the optimized graph runs");
        assert_eq!(got.len(), expected.len());
        for (i, (want, have)) in expected.iter().zip(&got).enumerate() {
            compare(want, have, self.rtol, self.atol).unwrap_or_else(|e| panic!("output {i}: {e}"));
        }
    }
}
