// Origin: 4a6e3a07afb6718a40c4775b945340cd5aae24f3b27eec96abe29574359e8e85
// Origin: 485e77d64fc52b548eb81e5e355d3d75a5bf65af9dec18236c33eeb2beba15f0
// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! Inference over a graph (026 FR-120), from the format's shape inference implementation and the runtime's
//! `Graph::InferAndVerifyTypeMatch`.
//!
//! [`infer_model`] walks the nodes of the main graph in their order. Each node gets its schema for its opset, and the
//! schema's inference function reads the types of its inputs, the data of those that are weights or `Constant`
//! outputs, the data of shapes propagated to them and its attributes, and writes the types of its outputs. What it
//! writes is checked against the type the file declares for the value (element type, rank and each fixed size must
//! agree) and merged into it: a fixed size fills a declared name or an unknown size, a name fills an unknown size.
//! A node whose operator has a data propagation function then propagates the data of shapes to its outputs.
//!
//! The element type of each output is the runtime's, which comes before what the operator's function writes: an
//! output whose type parameter an input bound (`T` of `Abs`, `T8` of `QLinearConcat`) takes that input's type; one
//! whose constraint allows a single type (`T` of `QEmbedLayerNormalization`, float) takes it; any other keeps the
//! type the function wrote. A node of an operator with no inference function gets its output types this way too,
//! after the inference through the newest body of its schema when it has one (`MeanVarianceNormalization`,
//! `LessOrEqual` 12): the body is inferred as a graph of its own, down to 16 bodies inside one another. A node of an
//! operator no schema has is inferred the same way through the model's function of its domain, operator and
//! overload. A body gets the data of the call's constant inputs and the shape data propagated to its inputs, and the
//! shape data of its outputs go back to the call's.
//!
//! The subgraphs of `If`, `Loop` and `Scan` are inferred when their node's function asks: their inputs take the
//! types the node gives, they read the values of the graphs around them by name, and their outputs go back to the
//! node. A failure names the node (`(op_type:Reshape, node name: n1): ...`) and stops the inference: a model whose
//! inference fails is refused.
//!
//! The original gives a fresh name (`unk__N`) to each unknown size of a subgraph input; here an unknown size stays
//! unknown, which the model file writes the same way. [`infer_model_with_symbols`] is the format's tool's inference of
//! a file, which names every unknown size of an inferred type and propagates no data of shapes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use super::bodies;
use super::data_propagation::{DataPropagationContext, ShapeData};
use super::function::{self, FunctionError, FunctionSource, MAX_FUNCTION_DEPTH, ModelFunctions};
use super::parser::proto::FunctionText;
use super::symbolic::{fail, fail_type};
use super::{
    ConstData, FailureKind, GraphInferencer, InferenceContext, InferenceFailure, TypeInfo,
};
use crate::model::{AttrValue, Attribute, Graph, Model, Node, TensorValue, ValueType, Weight};
use crate::schema::{self, OpSchema};
use crate::tensor::{DataType, Dim, SymbolicShape};

/// Operator of a constant node.
const CONSTANT: &str = "Constant";

/// A node whose inference failed, or a graph whose weights disagree with its declared types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferenceError {
    /// The node's operator; empty for a failure of the graph itself.
    pub op_type: String,
    /// The node's name; may be empty.
    pub node: String,
    /// The kind the original raises the failure with; `None` for a refusal that is not one of its inference
    /// (a node its schema does not take, a value the graph does not hold).
    pub kind: Option<FailureKind>,
    /// The original's message, without its kind.
    pub message: String,
}

impl fmt::Display for InferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.op_type.is_empty(), self.node.is_empty()) {
            (true, _) => {}
            (false, true) => write!(f, "(op_type:{}): ", self.op_type)?,
            (false, false) => write!(f, "(op_type:{}, node name: {}): ", self.op_type, self.node)?,
        }
        f.write_str(&self.reason())
    }
}

impl std::error::Error for InferenceError {}

impl InferenceError {
    /// The message with the kind the original puts before it (`[TypeInferenceError] ...`), as the original gives it
    /// after the node it names.
    #[must_use]
    pub fn reason(&self) -> String {
        match self.kind {
            Some(kind) => format!("[{}] {}", kind.label(), self.message),
            None => self.message.clone(),
        }
    }

    fn graph(message: impl Into<String>) -> InferenceError {
        InferenceError {
            op_type: String::new(),
            node: String::new(),
            kind: None,
            message: message.into(),
        }
    }

    fn graph_failure(failure: InferenceFailure) -> InferenceError {
        InferenceError { kind: Some(failure.kind), ..InferenceError::graph(failure.message) }
    }

    fn node(node: &Node, message: impl Into<String>) -> InferenceError {
        InferenceError {
            op_type: node.op_type.clone(),
            node: node.name.clone(),
            kind: None,
            message: message.into(),
        }
    }

    fn node_failure(node: &Node, failure: InferenceFailure) -> InferenceError {
        InferenceError { kind: Some(failure.kind), ..InferenceError::node(node, failure.message) }
    }
}

/// Infers the types and shapes of every value of a model, subgraphs included, and returns the model with them.
///
/// `weights` is the table of tensors the graph's weights and large tensor attributes refer to by index.
///
/// # Errors
///
/// [`InferenceError`] for the first node whose inference fails or whose inferred type disagrees with the declared one,
/// for an operator out of scope, and for a weight that disagrees with the type of its graph input.
pub fn infer_model(model: &Model, weights: &[Weight<'_>]) -> Result<Model, InferenceError> {
    let mut engine = Engine {
        weights,
        functions: &model.functions,
        symbolic: BTreeMap::new(),
        inferred: HashMap::new(),
        depth: 0,
        symbols: None,
        propagation: true,
    };
    engine.graph(&model.graph, &BTreeMap::new(), None)?;
    let mut out = model.clone();
    apply(&engine.inferred, &model.graph, &mut out.graph)?;
    add_default_attributes(&mut out.graph);
    Ok(out)
}

/// The format's inference of a file as its tool runs it (`infer_shapes_path`: a symbol table, no data propagation),
/// which the original's quantization tool runs on a model before it quantizes it: each size an inferred type leaves
/// unknown takes a fresh name `unk__N` before it merges into the value's type, the names the graph's declared sizes
/// use skipped; the data of shapes does not propagate. The names reach the quantized graph, whose optimizers compare
/// sizes by them.
///
/// # Errors
///
/// [`InferenceError`] as [`infer_model`].
pub fn infer_model_with_symbols(
    model: &Model,
    weights: &[Weight<'_>],
) -> Result<Model, InferenceError> {
    let mut symbols = SymbolTable::default();
    symbols.add_from_graph(&model.graph);
    let mut engine = Engine {
        weights,
        functions: &model.functions,
        symbolic: BTreeMap::new(),
        inferred: HashMap::new(),
        depth: 0,
        symbols: Some(symbols),
        propagation: false,
    };
    engine.graph(&model.graph, &BTreeMap::new(), None)?;
    let mut out = model.clone();
    apply(&engine.inferred, &model.graph, &mut out.graph)?;
    add_default_attributes(&mut out.graph);
    Ok(out)
}

/// The prefix of a fresh name.
const SYMBOL_PREFIX: &str = "unk__";

/// The format's `SymbolTableImpl`: the names of sizes in use, and the next number of a fresh one.
#[derive(Debug, Default)]
pub(crate) struct SymbolTable {
    index: u64,
    existing: BTreeSet<String>,
}

impl SymbolTable {
    /// Takes `name` as in use.
    pub(crate) fn add_existing(&mut self, name: &str) {
        self.existing.insert(name.to_string());
    }

    /// The names of the declared sizes of a graph and of its subgraphs (`TraverseGraphsToAddExistingSymbols`).
    fn add_from_graph(&mut self, graph: &Graph) {
        for value in &graph.values {
            let dims = value.ty.as_ref().and_then(|t| t.shape.as_ref()).map(SymbolicShape::dims);
            for dim in dims.unwrap_or_default() {
                if let Dim::Param(p) = dim {
                    self.add_existing(p);
                }
            }
        }
        for node in &graph.nodes {
            for sub in node.subgraphs() {
                self.add_from_graph(sub);
            }
        }
    }

    /// A name no size has yet (`createNew`).
    pub(crate) fn create_new(&mut self) -> String {
        loop {
            let name = format!("{SYMBOL_PREFIX}{}", self.index);
            self.index += 1;
            if self.existing.insert(name.clone()) {
                return name;
            }
        }
    }

    /// Each unknown size of a type takes a fresh name (`MaterializeSymbolicShape`).
    fn materialize(&mut self, ty: &mut TypeInfo) {
        for dim in ty.shape.iter_mut().flatten() {
            if *dim == Dim::Unknown {
                *dim = Dim::Param(self.create_new());
            }
        }
    }
}

/// Infers the types and shapes of the values of a graph of no model functions, and returns the graph with them; the
/// optimizers infer a node again this way, alone in a graph of its values and constant inputs.
///
/// # Errors
///
/// [`InferenceError`] as [`infer_model`].
pub(crate) fn infer_graph(graph: &Graph, weights: &[Weight<'_>]) -> Result<Graph, InferenceError> {
    let mut engine = Engine {
        weights,
        functions: &[],
        symbolic: BTreeMap::new(),
        inferred: HashMap::new(),
        depth: 0,
        symbols: None,
        propagation: true,
    };
    engine.graph(graph, &BTreeMap::new(), None)?;
    let mut out = graph.clone();
    apply(&engine.inferred, graph, &mut out)?;
    Ok(out)
}

/// Gives every node of a graph and of its subgraphs the attributes it leaves out that its schema gives a default, as
/// the original's graph does each time it resolves (`Graph::VerifyNodeAndOpMatch`), so that whatever reads the node
/// afterwards (an optimizer, a kernel) reads them as given. A node of an operator no schema has, a function of the
/// model, keeps its attributes; one the schema has without a default stays out.
pub fn add_default_attributes(graph: &mut Graph) {
    for node in &mut graph.nodes {
        if let Ok(registered) = schema::resolve(node) {
            for attr in registered.schema.attributes {
                // An attribute with a default is never required: `schema::with_default` is the one that gives one.
                let Some(default) = attr.default else { continue };
                if node.attribute(attr.name).is_some() {
                    continue;
                }
                node.attributes
                    .push(Attribute { name: attr.name.to_string(), value: default.value() });
            }
        }
        for attr in &mut node.attributes {
            match &mut attr.value {
                AttrValue::Graph(g) => add_default_attributes(g),
                AttrValue::Graphs(gs) => gs.iter_mut().for_each(add_default_attributes),
                _ => {}
            }
        }
    }
}

/// The types inferred for the values of each graph, by the graph's address in the model being inferred.
type Inferred = HashMap<*const Graph, BTreeMap<String, TypeInfo>>;

struct Engine<'a, 'd> {
    weights: &'a [Weight<'d>],
    /// The model's functions, whose calls are inferred through their bodies.
    functions: &'a [FunctionText],
    /// The data of shapes propagated to each value, by name, over every graph.
    symbolic: BTreeMap<String, ShapeData>,
    inferred: Inferred,
    /// Function bodies this inference runs inside of.
    depth: usize,
    /// The symbol table that names the unknown sizes of each inferred type, when the inference has one.
    symbols: Option<SymbolTable>,
    /// Whether the data of shapes propagates.
    propagation: bool,
}

/// The values a graph reads while it is inferred: their types, those of the graphs around it included, and the data
/// of its weights and constants.
struct Scope<'a> {
    types: BTreeMap<String, TypeInfo>,
    data: BTreeMap<String, ConstData<'a>>,
}

impl<'a, 'd> Engine<'a, 'd> {
    /// Infers a graph and returns the types of its outputs. `inputs` are the types a node gives a subgraph.
    fn graph(
        &mut self,
        graph: &'a Graph,
        outer: &BTreeMap<String, TypeInfo>,
        inputs: Option<&[Option<TypeInfo>]>,
    ) -> Result<Vec<Option<TypeInfo>>, InferenceError> {
        self.graph_with_data(graph, outer, inputs, BTreeMap::new())
    }

    /// [`Engine::graph`], with the data of some of its inputs (those of a call's constant inputs).
    fn graph_with_data(
        &mut self,
        graph: &'a Graph,
        outer: &BTreeMap<String, TypeInfo>,
        inputs: Option<&[Option<TypeInfo>]>,
        data: BTreeMap<String, ConstData<'a>>,
    ) -> Result<Vec<Option<TypeInfo>>, InferenceError> {
        let mut scope = Scope { types: outer.clone(), data };
        for v in &graph.values {
            if let Some(t) = &v.ty {
                scope.types.insert(v.name.clone(), TypeInfo::of(t));
            }
        }
        if let Some(inputs) = inputs {
            self.bind_inputs(graph, &mut scope, inputs)?;
        }
        for init in &graph.initializers {
            let name = value_name(graph, init.value)?;
            let w = self.weight(init.tensor)?;
            let ty = TypeInfo {
                elem: Some(w.dtype),
                shape: Some(w.dims.iter().map(|&d| Dim::Value(d)).collect()),
            };
            match scope.types.get(name) {
                Some(existing) => check(&ty, existing).map_err(InferenceError::graph_failure)?,
                None => {
                    scope.types.insert(name.to_string(), ty);
                }
            }
            let bytes = Cow::Borrowed(&w.data[..]);
            scope.data.insert(
                name.to_string(),
                ConstData { dtype: w.dtype, dims: w.dims.clone(), bytes },
            );
        }
        for node in &graph.nodes {
            self.node(graph, node, &mut scope)?;
        }
        let mut own = BTreeMap::new();
        for v in &graph.values {
            if let Some(t) = scope.types.get(&v.name) {
                own.insert(v.name.clone(), t.clone());
            }
        }
        self.inferred.insert(std::ptr::from_ref(graph), own);
        graph
            .outputs
            .iter()
            .map(|&id| Ok(scope.types.get(value_name(graph, id)?).cloned()))
            .collect()
    }

    /// Gives the inputs of a subgraph the types its node passes.
    fn bind_inputs(
        &mut self,
        graph: &Graph,
        scope: &mut Scope<'_>,
        inputs: &[Option<TypeInfo>],
    ) -> Result<(), InferenceError> {
        if graph.inputs.len() != inputs.len() {
            return Err(InferenceError::graph_failure(fail(format!(
                "Graph has {} inputs but {} were provided",
                graph.inputs.len(),
                inputs.len()
            ))));
        }
        for (&id, given) in graph.inputs.iter().zip(inputs) {
            let Some(given) = given else { continue };
            let mut given = given.clone();
            if let Some(symbols) = self.symbols.as_mut() {
                symbols.materialize(&mut given);
            }
            let given = &given;
            let name = value_name(graph, id)?;
            if graph.initializers.iter().any(|i| i.value == id) {
                return Err(InferenceError::graph_failure(fail(format!(
                    "Cannot use the same name as both a subgraph initializer and subgraph input: {name}"
                ))));
            }
            let slot = scope.types.entry(name.to_string()).or_default();
            check(given, slot).map_err(InferenceError::graph_failure)?;
            merge(given, slot);
        }
        Ok(())
    }

    fn weight(&self, index: u32) -> Result<&'a Weight<'d>, InferenceError> {
        let weights: &'a [Weight<'d>] = self.weights;
        weights.get(index as usize).ok_or_else(|| {
            InferenceError::graph(format!("tensor {index} is not in the table of tensors"))
        })
    }

    fn node(
        &mut self,
        graph: &'a Graph,
        node: &'a Node,
        scope: &mut Scope<'a>,
    ) -> Result<(), InferenceError> {
        let registered = match schema::resolve(node) {
            Ok(r) => r,
            Err(e) => {
                // An operator no schema has may be a function of the model (the format's
                // `model_local_functions_map`).
                return match ModelFunctions(self.functions).body(node, &[]) {
                    Some(body) => self.local_call(graph, node, &body, scope),
                    None => Err(InferenceError::node(node, e.to_string())),
                };
            }
        };
        // The numbers of inputs and outputs are checked against the schema first, as the original's graph does, so a
        // function never reads an input or writes an output the schema does not have; the rest of the node's check
        // against its schema is the checker's (`OpSchema::verify`).
        let label = &node.name;
        let schema = registered.schema;
        schema
            .verify_input_num(node.inputs.len(), label)
            .map_err(|e| InferenceError::node(node, e.to_string()))?;
        schema
            .verify_output_num(node.outputs.len(), label)
            .map_err(|e| InferenceError::node(node, e.to_string()))?;
        let inputs = names(graph, &node.inputs)?;
        let outputs = names(graph, &node.outputs)?;
        let input_types: Vec<Option<TypeInfo>> =
            inputs.iter().map(|n| n.and_then(|n| scope.types.get(n).cloned())).collect();
        let bound = bound_types(schema, &input_types);
        let written = match registered.inference {
            Some(infer) => {
                let data =
                    inputs.iter().map(|n| n.and_then(|n| scope.data.get(n).cloned())).collect();
                let symbolic =
                    inputs.iter().map(|n| n.and_then(|n| self.symbolic.get(n).cloned())).collect();
                let mut subgraphs = Subgraphs { engine: self, outer: &scope.types };
                let mut ctx =
                    InferenceContext::new(node, input_types, data, symbolic, &mut subgraphs)
                        .with_names(inputs.clone());
                infer(&mut ctx).map_err(|e| InferenceError::node_failure(node, e))?;
                ctx.into_outputs()
            }
            None if bodies::has_function(schema) => match bodies::function_body(schema, None) {
                Some(body) => self.infer_call(node, &body, &inputs, &outputs, scope)?,
                None => vec![TypeInfo::default(); outputs.len()],
            },
            None => vec![TypeInfo::default(); outputs.len()],
        };
        for (i, (name, mut inferred)) in outputs.iter().zip(written).enumerate() {
            let Some(name) = name else { continue };
            inferred.elem = output_elem(schema, &bound, i).or(inferred.elem);
            if inferred == TypeInfo::default() {
                continue;
            }
            if let Some(symbols) = self.symbols.as_mut() {
                symbols.materialize(&mut inferred);
            }
            let slot = scope.types.entry((*name).to_string()).or_default();
            check(&inferred, slot).map_err(|e| InferenceError::node_failure(node, e))?;
            merge(&inferred, slot);
        }
        if node.domain.is_empty()
            && node.op_type == CONSTANT
            && let (Some(Some(name)), Some(data)) = (outputs.first(), self.constant(node)?)
        {
            scope.data.insert((*name).to_string(), data);
        }
        if let Some(propagate) = registered.data_propagation.filter(|_| self.propagation) {
            self.propagate(node, &inputs, &outputs, scope, propagate)?;
        }
        Ok(())
    }

    /// The types of a call's outputs inferred through a body (the format's `ProcessCall`): the body is a graph of its
    /// own whose inputs take the call's types, the data of its constant inputs and the shape data propagated to them
    /// (`BindValuesOnCall`), and whose references to attributes take the call's values or the function's defaults.
    /// The shape data of the body's outputs go back to the call's (`BindValuesOnReturn`).
    fn infer_call(
        &mut self,
        node: &Node,
        body: &FunctionText,
        inputs: &[Option<&str>],
        outputs: &[Option<&str>],
        scope: &Scope<'_>,
    ) -> Result<Vec<TypeInfo>, InferenceError> {
        if self.depth >= MAX_FUNCTION_DEPTH {
            let e = FunctionError::TooDeep { op: node.op_type.clone() };
            return Err(InferenceError::node(node, e.to_string()));
        }
        let graph = function::body_graph(body, node)
            .map_err(|e| InferenceError::node(node, e.to_string()))?;
        let mut engine = Engine {
            weights: &[],
            functions: self.functions,
            symbolic: BTreeMap::new(),
            inferred: HashMap::new(),
            depth: self.depth + 1,
            symbols: None,
            propagation: self.propagation,
        };
        let mut types = Vec::with_capacity(graph.inputs.len());
        let mut data = BTreeMap::new();
        for (k, &id) in graph.inputs.iter().enumerate() {
            let formal = value_name(&graph, id)?;
            let actual = inputs.get(k).copied().flatten();
            types.push(actual.and_then(|n| scope.types.get(n).cloned()));
            if let Some(d) = actual.and_then(|n| scope.data.get(n)) {
                data.insert(formal.to_string(), d.clone());
            }
            if let Some(s) = actual.and_then(|n| self.symbolic.get(n)) {
                engine.symbolic.insert(formal.to_string(), s.clone());
            }
        }
        let written = engine
            .graph_with_data(&graph, &BTreeMap::new(), Some(&types), data)
            .map_err(|e| InferenceError::node(node, e.to_string()))?;
        for (&id, actual) in graph.outputs.iter().zip(outputs) {
            let formal = value_name(&graph, id)?;
            if let (Some(actual), Some(s)) = (actual, engine.symbolic.get(formal)) {
                self.symbolic.insert((*actual).to_string(), s.clone());
            }
        }
        let mut out: Vec<TypeInfo> = written.into_iter().map(Option::unwrap_or_default).collect();
        out.resize(outputs.len(), TypeInfo::default());
        Ok(out)
    }

    /// A call of a function of the model, inferred through its body; each output's type is checked against the
    /// declared one and merged into it.
    fn local_call(
        &mut self,
        graph: &'a Graph,
        node: &'a Node,
        body: &FunctionText,
        scope: &mut Scope<'a>,
    ) -> Result<(), InferenceError> {
        let inputs = names(graph, &node.inputs)?;
        let outputs = names(graph, &node.outputs)?;
        let written = self.infer_call(node, body, &inputs, &outputs, scope)?;
        for (name, mut inferred) in outputs.iter().zip(written) {
            let Some(name) = name else { continue };
            if inferred == TypeInfo::default() {
                continue;
            }
            if let Some(symbols) = self.symbols.as_mut() {
                symbols.materialize(&mut inferred);
            }
            let slot = scope.types.entry((*name).to_string()).or_default();
            check(&inferred, slot).map_err(|e| InferenceError::node_failure(node, e))?;
            merge(&inferred, slot);
        }
        Ok(())
    }

    /// The data of a `Constant` node's output: its tensor, or the number or numbers of its other attributes.
    fn constant(&self, node: &'a Node) -> Result<Option<ConstData<'a>>, InferenceError> {
        for a in &node.attributes {
            let data = match &a.value {
                AttrValue::Tensor(TensorValue::Inline { dtype, dims, data })
                    if a.name == "value" =>
                {
                    ConstData { dtype: *dtype, dims: dims.clone(), bytes: Cow::Borrowed(&data[..]) }
                }
                AttrValue::Tensor(TensorValue::Table(i)) if a.name == "value" => {
                    let w = self.weight(*i)?;
                    ConstData {
                        dtype: w.dtype,
                        dims: w.dims.clone(),
                        bytes: Cow::Borrowed(&w.data[..]),
                    }
                }
                AttrValue::Int(v) => owned(DataType::I64, vec![], v.to_le_bytes().to_vec()),
                AttrValue::Ints(v) => owned(
                    DataType::I64,
                    vec![v.len()],
                    v.iter().flat_map(|x| x.to_le_bytes()).collect(),
                ),
                AttrValue::Float(v) => owned(DataType::F32, vec![], v.to_le_bytes().to_vec()),
                AttrValue::Floats(v) => owned(
                    DataType::F32,
                    vec![v.len()],
                    v.iter().flat_map(|x| x.to_le_bytes()).collect(),
                ),
                _ => continue,
            };
            return Ok(Some(data));
        }
        Ok(None)
    }

    fn propagate(
        &mut self,
        node: &'a Node,
        inputs: &[Option<&str>],
        outputs: &[Option<&str>],
        scope: &Scope<'a>,
        propagate: super::DataPropagationFn,
    ) -> Result<(), InferenceError> {
        let types = inputs.iter().map(|n| n.and_then(|n| scope.types.get(n).cloned())).collect();
        let data = inputs
            .iter()
            .map(|n| {
                n.and_then(|n| {
                    self.symbolic
                        .get(n)
                        .cloned()
                        .or_else(|| scope.data.get(n).and_then(ShapeData::from_const))
                })
            })
            .collect();
        let mut ctx = DataPropagationContext::new(node, types, data);
        propagate(&mut ctx).map_err(|e| InferenceError::node_failure(node, e))?;
        for (name, written) in outputs.iter().zip(ctx.into_outputs()) {
            if let (Some(name), Some(d)) = (name, written) {
                self.symbolic.insert((*name).to_string(), d);
            }
        }
        Ok(())
    }
}

/// The element type each type parameter of a schema takes from the node's inputs, as the runtime binds them before
/// it infers a node (`Graph::InferAndVerifyTypeMatch`): an input whose formal parameter is homogeneous binds its
/// parameter to its type; the first binding stands. An input past the last formal one belongs to that one.
fn bound_types(schema: &OpSchema, inputs: &[Option<TypeInfo>]) -> BTreeMap<&'static str, DataType> {
    let mut bound = BTreeMap::new();
    let Some(last) = schema.inputs.len().checked_sub(1) else { return bound };
    for (k, input) in inputs.iter().enumerate() {
        let formal = &schema.inputs[k.min(last)];
        let Some(elem) = input.as_ref().and_then(|t| t.elem) else { continue };
        if formal.homogeneous {
            bound.entry(formal.type_str).or_insert(elem);
        }
    }
    bound
}

/// The element type the runtime gives output `i` of a node before what the operator's inference writes: the type an
/// input bound to the output's parameter when the output is homogeneous, or else the one type its constraint allows.
/// `None` leaves the type the inference wrote.
fn output_elem(
    schema: &OpSchema,
    bound: &BTreeMap<&'static str, DataType>,
    i: usize,
) -> Option<DataType> {
    let last = schema.outputs.len().checked_sub(1)?;
    let formal = &schema.outputs[i.min(last)];
    if formal.homogeneous
        && let Some(&elem) = bound.get(formal.type_str)
    {
        return Some(elem);
    }
    match schema.allowed_types(formal) {
        [only] => DataType::from_type_string(only),
        _ => None,
    }
}

fn owned(dtype: DataType, dims: Vec<usize>, bytes: Vec<u8>) -> ConstData<'static> {
    ConstData { dtype, dims, bytes: Cow::Owned(bytes) }
}

/// The inference of the subgraphs of one node, in the scope of the node's graph.
struct Subgraphs<'e, 'a, 'd> {
    engine: &'e mut Engine<'a, 'd>,
    outer: &'e BTreeMap<String, TypeInfo>,
}

impl<'a> GraphInferencer<'a> for Subgraphs<'_, 'a, '_> {
    fn infer(
        &mut self,
        graph: &'a Graph,
        inputs: &[Option<TypeInfo>],
    ) -> Result<Vec<Option<TypeInfo>>, InferenceFailure> {
        // As the format's `GraphInferencerImpl::doInferencing`: a failure of the subgraph itself goes out as it is,
        // and a node's goes out as the failure of shape its `InferShapesImpl` raises with every node's error.
        self.engine.graph(graph, self.outer, Some(inputs)).map_err(|e| {
            match (e.kind, e.op_type.is_empty()) {
                (Some(kind), true) => InferenceFailure { kind, message: e.message },
                _ => InferenceFailure {
                    kind: FailureKind::Shape,
                    message: format!("Inference error(s): {e}"),
                },
            }
        })
    }

    fn table_tensor(&self, index: u32) -> Option<(DataType, Vec<usize>)> {
        self.engine.weight(index).ok().map(|w| (w.dtype, w.dims.clone()))
    }
}

fn value_name(graph: &Graph, id: u32) -> Result<&str, InferenceError> {
    graph
        .value(id)
        .map(|v| v.name.as_str())
        .ok_or_else(|| InferenceError::graph(format!("value {id} is not in graph {}", graph.name)))
}

fn names<'g>(
    graph: &'g Graph,
    ids: &[Option<u32>],
) -> Result<Vec<Option<&'g str>>, InferenceError> {
    ids.iter().map(|id| id.map(|id| value_name(graph, id)).transpose()).collect()
}

/// Checks an inferred type against the type a value already has: element types, ranks and fixed sizes must agree.
///
/// # Errors
///
/// The first disagreement, with the original's message.
pub(crate) fn check(inferred: &TypeInfo, existing: &TypeInfo) -> Result<(), InferenceFailure> {
    if let (Some(i), Some(e)) = (inferred.elem, existing.elem)
        && i != e
    {
        return Err(fail_type(format!(
            "Inferred elem type differs from existing elem type: ({}) vs ({})",
            i.name(),
            e.name()
        )));
    }
    let (Some(i), Some(e)) = (&inferred.shape, &existing.shape) else { return Ok(()) };
    if i.len() != e.len() {
        return Err(fail(format!(
            "Inferred shape and existing shape differ in rank: ({}) vs ({})",
            i.len(),
            e.len()
        )));
    }
    for (index, (a, b)) in i.iter().zip(e).enumerate() {
        if let (Dim::Value(a), Dim::Value(b)) = (a, b)
            && a != b
        {
            return Err(fail(format!(
                "Inferred shape and existing shape differ in dimension {index}: ({a}) vs ({b})"
            )));
        }
    }
    Ok(())
}

/// Merges an inferred type into the type a value has, after [`check`]: an unknown element type or shape takes the
/// inferred one, and each dimension the inferred one fixes, or names where the existing one knows nothing, is taken.
pub(crate) fn merge(inferred: &TypeInfo, existing: &mut TypeInfo) {
    if existing.elem.is_none() {
        existing.elem = inferred.elem;
    }
    let Some(i) = &inferred.shape else { return };
    match &mut existing.shape {
        None => existing.shape = Some(i.clone()),
        Some(e) => {
            for (a, b) in i.iter().zip(e.iter_mut()) {
                if matches!(a, Dim::Value(_)) || matches!(b, Dim::Unknown) {
                    *b = a.clone();
                }
            }
        }
    }
}

/// Writes the inferred types into the values of the copy of the model, graph by graph.
fn apply(inferred: &Inferred, graph: &Graph, out: &mut Graph) -> Result<(), InferenceError> {
    if let Some(types) = inferred.get(&std::ptr::from_ref(graph)) {
        for v in &mut out.values {
            let Some(t) = types.get(&v.name) else { continue };
            let Some(dtype) = t.elem else { continue };
            let shape = match &t.shape {
                Some(dims) => Some(
                    SymbolicShape::new(dims.clone())
                        .map_err(|e| InferenceError::graph(format!("value {}: {e}", v.name)))?,
                ),
                None => v.ty.as_ref().and_then(|t| t.shape.clone()),
            };
            v.ty = Some(ValueType { dtype, shape });
        }
    }
    for (n, m) in graph.nodes.iter().zip(&mut out.nodes) {
        for (a, b) in n.attributes.iter().zip(&mut m.attributes) {
            apply_attribute(inferred, a, b)?;
        }
    }
    Ok(())
}

fn apply_attribute(
    inferred: &Inferred,
    a: &Attribute,
    b: &mut Attribute,
) -> Result<(), InferenceError> {
    // Inference enters only the subgraphs of the operators that have one (If, Loop, Scan); no schema declares a list of
    // graphs, so the graphs of such an attribute have nothing inferred to write.
    match (&a.value, &mut b.value) {
        (AttrValue::Graph(g), AttrValue::Graph(h)) => apply(inferred, g, h),
        _ => Ok(()),
    }
}
