// Origin: d8e913e1a95d54c9b3e8e190dbec23b17458709d95aa61e0831c3bfada5bbaa2
// Origin: 7fc0cc10fe750c0666d4064621827f8808a41c0dc82de88e2926ca5440f11727
// Origin: 332412d484f1b159f9e2019083e447f6348f344ac11b0129785e019699b8b24c
//! Function expansion (026 FR-090, FR-117), from the original's `function_utils` (`Specialize` and its `Inliner`) and
//! `Graph::InlineFunction`.
//!
//! A node whose operator a [`FunctionSource`] gives a body for is replaced by the body's nodes. The body is first
//! specialized for the call: its formal inputs and outputs take the names of the node's values (a missing output
//! takes `<prefix>_<formal>`), every other value it defines and every node label take the prefix (`<prefix>_<name>`),
//! a subgraph's own values too, and a value it reads from outside stays as it is. The prefix is `_inlfunc_<Op>`, or
//! `_inlfunc_<Op>_token_<n>` when a node already has that name. An attribute that refers to one of the function's
//! (`@alpha`) takes the node's value under its own name, or the function's default when the node does not give it,
//! or is left out when there is neither. Each body node is written for the opset its function imports for its domain.
//!
//! The functions of a model ([`ModelFunctions`]) are found by domain, operator and overload; [`expand_model`] expands
//! every call of them.
//!
//! The nodes of a body are expanded in turn, down to [`MAX_FUNCTION_DEPTH`] functions inside one another; deeper,
//! or a function that calls itself through any chain, is refused.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use teseladb_names::{ONNX_DOMAIN_DEFAULT, ONNX_DOMAIN_STANDARD};

use super::parser::model::tensor_bytes;
use super::parser::proto::{
    AttrText, AttrTextValue, FunctionText, GraphText, NodeText, TensorText,
};
use crate::model::{AttrValue, Attribute, Graph, Model, Node, TensorValue, Value, ValueType};
use crate::tensor::DataType;

/// Most functions inside one another when expanding (`contracts/graph-runtime.md`, «Límites»).
pub const MAX_FUNCTION_DEPTH: usize = 16;

/// A function the expansion refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FunctionError {
    /// Functions inside one another deeper than [`MAX_FUNCTION_DEPTH`].
    TooDeep {
        /// The operator whose body would go past the limit.
        op: String,
    },
    /// A function that calls itself, directly or through others.
    Recursive {
        /// The operator.
        op: String,
    },
    /// A call with more inputs or outputs than its function has.
    TooManyParameters {
        /// The operator.
        op: String,
    },
    /// A body node of a domain its function does not import.
    NoOpsetImport {
        /// The domain.
        domain: String,
        /// The operator.
        op: String,
    },
    /// An attribute or tensor the executor cannot hold.
    Unsupported(String),
    /// An expansion that would add more than [`MAX_EXPANDED_NODES`] nodes in all.
    ExpansionLimit {
        /// The operator whose body would go past the limit.
        op: String,
    },
}

/// Most nodes the expansion of one graph adds from bodies, its subgraphs included: the original's default cumulative
/// limit of 1.31.1 (`session.function_expansion_node_limit`, 1,000,000).
pub const MAX_EXPANDED_NODES: usize = 1_000_000;

impl fmt::Display for FunctionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FunctionError::TooDeep { op } => {
                write!(f, "functions nested deeper than {MAX_FUNCTION_DEPTH} when expanding '{op}'")
            }
            FunctionError::Recursive { op } => write!(
                f,
                "Cycle detected in function references: function '{op}' is already being expanded in the current \
                 call chain."
            ),
            FunctionError::TooManyParameters { op } => write!(
                f,
                "Number of actual parameters cannot exceed number of formal parameters in a call of '{op}'"
            ),
            FunctionError::NoOpsetImport { domain, op } => write!(
                f,
                "No opset import registered for domain '{domain}' in function proto (node {op})"
            ),
            FunctionError::Unsupported(what) => f.write_str(what),
            FunctionError::ExpansionLimit { op } => write!(
                f,
                "Function inlining exceeded the configured cumulative node expansion limit while expanding '{op}'."
            ),
        }
    }
}

impl std::error::Error for FunctionError {}

/// The bodies to expand.
pub trait FunctionSource {
    /// The body of a node whose inputs have these types (`None` for a missing input or one of unknown type), or
    /// `None` to keep the node.
    fn body(&self, node: &Node, input_types: &[Option<ValueType>]) -> Option<FunctionText>;
}

/// The bodies of the schemas, for the nodes whose operator a filter takes ([`super::bodies::schema_body`]).
pub struct SchemaFunctions<F: Fn(&Node) -> bool>(pub F);

impl<F: Fn(&Node) -> bool> FunctionSource for SchemaFunctions<F> {
    fn body(&self, node: &Node, input_types: &[Option<ValueType>]) -> Option<FunctionText> {
        (self.0)(node).then(|| super::bodies::schema_body(node, input_types)).flatten()
    }
}

/// A function being expanded, for the check of recursion: its domain, operator and overload.
type FunctionKey = (String, String, String);

/// The functions of a model as a source of bodies: the one of the node's domain, operator and overload
/// (`Model::model_local_functions_`, keyed by `function_utils::GetFunctionIdentifier`).
pub struct ModelFunctions<'m>(pub &'m [FunctionText]);

impl FunctionSource for ModelFunctions<'_> {
    fn body(&self, node: &Node, _input_types: &[Option<ValueType>]) -> Option<FunctionText> {
        let domain = normalized(&node.domain);
        self.0
            .iter()
            .find(|f| {
                normalized(&f.domain) == domain
                    && f.name == node.op_type
                    && f.overload == node.overload
            })
            .cloned()
    }
}

fn normalized(domain: &str) -> &str {
    if domain == ONNX_DOMAIN_STANDARD { ONNX_DOMAIN_DEFAULT } else { domain }
}

/// The renaming of a body for one call (`function_utils::Inliner`).
struct Inliner<'p> {
    prefix: &'p str,
    scopes: Vec<HashMap<String, String>>,
}

impl Inliner<'_> {
    fn make_unique(&mut self, name: &mut String) {
        let new_name = format!("{}_{name}", self.prefix);
        // The inliner starts with the scope of the call, and each subgraph pops only the scope it pushed.
        self.scopes.last_mut().into_iter().for_each(|scope| {
            scope.insert(name.clone(), new_name.clone());
        });
        *name = new_name;
    }

    fn rename(&mut self, name: &mut String, is_new_def: bool) {
        if name.is_empty() {
            return;
        }
        if let Some(found) = self.scopes.iter().rev().find_map(|s| s.get(name.as_str())) {
            name.clone_from(found);
            return;
        }
        if is_new_def {
            self.make_unique(name);
        }
    }

    fn bind(&mut self, formals: &mut [String], actuals: &[String], is_output: bool) {
        let prefix = self.prefix;
        let scope = self.scopes.last_mut().expect("the top scope");
        for (i, formal) in formals.iter_mut().enumerate() {
            let mut rename_as = actuals.get(i).cloned().unwrap_or_default();
            if is_output && rename_as.is_empty() {
                rename_as = format!("{prefix}_{formal}");
            }
            scope.insert(formal.clone(), rename_as.clone());
            if !rename_as.is_empty() {
                *formal = rename_as;
            }
        }
    }

    fn transform_node(&mut self, n: &mut NodeText) {
        if let Some(name) = n.name.as_mut().filter(|s| !s.is_empty()) {
            *name = format!("{}_{name}", self.prefix);
        }
        for x in &mut n.inputs {
            self.rename(x, false);
        }
        for y in &mut n.outputs {
            self.rename(y, true);
        }
        for a in &mut n.attributes {
            if let AttrTextValue::Graph(g) = &mut a.value {
                self.transform_graph(g);
            }
        }
    }

    fn transform_graph(&mut self, g: &mut GraphText) {
        self.scopes.push(HashMap::new());
        for x in &mut g.inputs {
            self.make_unique(&mut x.name);
        }
        for t in &mut g.initializers {
            self.make_unique(&mut t.name);
        }
        for y in &mut g.outputs {
            self.make_unique(&mut y.name);
        }
        for n in &mut g.nodes {
            self.transform_node(n);
        }
        self.scopes.pop();
    }
}

/// Specializes a function for one call (`function_utils::Specialize`): its inputs and outputs take the call's names,
/// and every other name the prefix.
///
/// # Errors
///
/// [`FunctionError::TooManyParameters`] for a call with more inputs or outputs than the function.
pub fn specialize(
    callee: &mut FunctionText,
    inputs: &[String],
    outputs: &[String],
    prefix: &str,
) -> Result<(), FunctionError> {
    if inputs.len() > callee.inputs.len() || outputs.len() > callee.outputs.len() {
        return Err(FunctionError::TooManyParameters { op: callee.name.clone() });
    }
    let mut inliner = Inliner { prefix, scopes: vec![HashMap::new()] };
    inliner.bind(&mut callee.inputs, inputs, false);
    inliner.bind(&mut callee.outputs, outputs, true);
    for n in &mut callee.nodes {
        inliner.transform_node(n);
    }
    Ok(())
}

/// The version a function imports for a domain, the standard one under either of its names.
fn import_version(f_imports: &BTreeMap<String, i64>, domain: &str) -> Option<i64> {
    let standard = domain == ONNX_DOMAIN_DEFAULT || domain == ONNX_DOMAIN_STANDARD;
    f_imports.get(domain).copied().or_else(|| {
        standard
            .then(|| {
                f_imports
                    .get(ONNX_DOMAIN_DEFAULT)
                    .or_else(|| f_imports.get(ONNX_DOMAIN_STANDARD))
                    .copied()
            })
            .flatten()
    })
}

/// A graph being built from nodes written with names: the index of each value by name.
pub(crate) struct Builder {
    graph: Graph,
    index: HashMap<String, u32>,
    used_names: BTreeSet<String>,
    token: usize,
}

impl Builder {
    /// A builder over the values of a graph, keeping its inputs, outputs and weights and none of its nodes.
    pub(crate) fn over(graph: &Graph) -> Builder {
        let index = graph
            .values
            .iter()
            .enumerate()
            .map(|(i, v)| (v.name.clone(), u32::try_from(i).unwrap_or(u32::MAX)))
            .collect();
        let used_names = graph.nodes.iter().map(|n| n.name.clone()).collect();
        let empty = Graph { nodes: Vec::new(), ..graph.clone() };
        Builder { graph: empty, index, used_names, token: 0 }
    }

    /// The graph built.
    pub(crate) fn finish(self) -> Graph {
        self.graph
    }

    /// The index of a value by name, added untyped when new; `None` for an empty name.
    pub(crate) fn value(&mut self, name: &str) -> Option<u32> {
        if name.is_empty() {
            return None;
        }
        if let Some(&i) = self.index.get(name) {
            return Some(i);
        }
        let i = u32::try_from(self.graph.values.len()).unwrap_or(u32::MAX);
        self.graph.values.push(Value { name: name.to_string(), ty: None });
        self.index.insert(name.to_string(), i);
        Some(i)
    }

    fn name_of(&self, id: Option<u32>) -> String {
        id.and_then(|i| self.graph.value(i)).map(|v| v.name.clone()).unwrap_or_default()
    }

    /// `Graph::GenerateNodeName`: `base`, or `base_token_<n>` while the name is taken.
    fn generate_node_name(&mut self, base: &str) -> String {
        let mut name = base.to_string();
        while self.used_names.contains(&name) {
            name = format!("{base}_token_{}", self.token);
            self.token += 1;
        }
        self.used_names.insert(name.clone());
        name
    }

    /// Adds a node, expanding it when the source gives a body for it.
    fn add(
        &mut self,
        node: Node,
        source: &dyn FunctionSource,
        active: &mut Expansion,
    ) -> Result<(), FunctionError> {
        let input_types: Vec<Option<ValueType>> = node
            .inputs
            .iter()
            .map(|&i| i.and_then(|i| self.graph.value(i)).and_then(|v| v.ty.clone()))
            .collect();
        let Some(mut body) = source.body(&node, &input_types) else {
            let node = expand_subgraphs(node, source, active)?;
            self.graph.nodes.push(node);
            return Ok(());
        };
        let key = (node.domain.clone(), node.op_type.clone(), node.overload.clone());
        if active.chain.contains(&key) {
            return Err(FunctionError::Recursive { op: node.op_type });
        }
        if active.chain.len() >= MAX_FUNCTION_DEPTH {
            return Err(FunctionError::TooDeep { op: node.op_type });
        }
        // The original's cumulative charge of 1.31.1, before the body is added.
        active.nodes = active.nodes.saturating_add(body.nodes.len());
        if active.nodes > active.limit {
            return Err(FunctionError::ExpansionLimit { op: node.op_type });
        }
        let prefix = self.generate_node_name(&format!("_inlfunc_{}", node.op_type));
        let inputs: Vec<String> = node.inputs.iter().map(|&i| self.name_of(i)).collect();
        let outputs: Vec<String> = node.outputs.iter().map(|&o| self.name_of(o)).collect();
        specialize(&mut body, &inputs, &outputs, &prefix)?;
        let imports: BTreeMap<String, i64> =
            body.opset_import.iter().map(|o| (o.domain.clone(), o.version)).collect();
        // The call's attributes, then the function's defaults for those it does not give
        // (`function_utils::Specialize`).
        let defaults = defaults(&body, &node, &imports)?;
        let mut attrs: BTreeMap<&str, &AttrValue> =
            node.attributes.iter().map(|a| (a.name.as_str(), &a.value)).collect();
        attrs.extend(defaults.iter().map(|(name, value)| (*name, value)));
        active.chain.push(key);
        for n in &body.nodes {
            let converted = self.node(n, &imports, &attrs)?;
            self.add(converted, source, active)?;
        }
        active.chain.pop();
        Ok(())
    }

    /// A node of a body as a node of the graph.
    pub(crate) fn node(
        &mut self,
        n: &NodeText,
        imports: &BTreeMap<String, i64>,
        attrs: &BTreeMap<&str, &AttrValue>,
    ) -> Result<Node, FunctionError> {
        let version = import_version(imports, &n.domain).ok_or_else(|| {
            FunctionError::NoOpsetImport { domain: n.domain.clone(), op: n.op_type.clone() }
        })?;
        let domain =
            if n.domain == ONNX_DOMAIN_STANDARD { ONNX_DOMAIN_DEFAULT } else { n.domain.as_str() };
        Ok(Node {
            name: n.name.clone().unwrap_or_default(),
            domain: domain.to_string(),
            op_type: n.op_type.clone(),
            overload: n.overload.clone(),
            version,
            inputs: n.inputs.iter().map(|i| self.value(i)).collect(),
            outputs: n.outputs.iter().map(|o| self.value(o)).collect(),
            attributes: attributes(&n.attributes, imports, attrs)?,
        })
    }
}

/// The function's defaults of the attributes a call does not give.
fn defaults<'f>(
    f: &'f FunctionText,
    call: &Node,
    imports: &BTreeMap<String, i64>,
) -> Result<Vec<(&'f str, AttrValue)>, FunctionError> {
    f.attribute_proto
        .iter()
        .filter(|a| call.attribute(&a.name).is_none())
        .map(|a| Ok((a.name.as_str(), attr_value(&a.name, &a.value, imports, &BTreeMap::new())?)))
        .collect()
}

/// A function's body as a graph of its own for a call (the format's inference through a body): its inputs and
/// outputs are the function's, and each reference to an attribute takes the call node's value or is left out.
///
/// # Errors
///
/// [`FunctionError`] for a body node of a domain the function does not import, or a value the executor cannot hold.
pub fn body_graph(f: &FunctionText, call: &Node) -> Result<Graph, FunctionError> {
    let mut b = Builder::over(&Graph { name: f.name.clone(), ..Graph::default() });
    b.graph.inputs = f.inputs.iter().filter_map(|n| b.value(n)).collect();
    let imports: BTreeMap<String, i64> =
        f.opset_import.iter().map(|o| (o.domain.clone(), o.version)).collect();
    let defaults = defaults(f, call, &imports)?;
    let mut attrs: BTreeMap<&str, &AttrValue> =
        call.attributes.iter().map(|a| (a.name.as_str(), &a.value)).collect();
    attrs.extend(defaults.iter().map(|(name, value)| (*name, value)));
    for n in &f.nodes {
        let node = b.node(n, &imports, &attrs)?;
        b.graph.nodes.push(node);
    }
    b.graph.outputs = f.outputs.iter().filter_map(|n| b.value(n)).collect();
    Ok(b.finish())
}

/// Expands the bodies a source gives in a graph and in its subgraphs.
///
/// # Errors
///
/// [`FunctionError`] for a body nested too deep, a recursive one, or one the executor cannot hold.
pub fn expand(graph: &Graph, source: &dyn FunctionSource) -> Result<Graph, FunctionError> {
    expand_up_to(graph, source, MAX_EXPANDED_NODES)
}

/// [`expand`] with a limit of `limit` nodes added from bodies in place of [`MAX_EXPANDED_NODES`]: the tests check the
/// limit with a smaller one under Miri, where expanding a million nodes takes hours.
pub(crate) fn expand_up_to(
    graph: &Graph,
    source: &dyn FunctionSource,
    limit: usize,
) -> Result<Graph, FunctionError> {
    let mut b = Builder::over(graph);
    let mut active = Expansion { chain: Vec::new(), nodes: 0, limit };
    for n in &graph.nodes {
        b.add(n.clone(), source, &mut active)?;
    }
    Ok(b.finish())
}

/// Expands every call of a model's functions, in its graph and its subgraphs, as the original inlines a model's
/// functions when it loads one (`Graph::InlineFunctionProto`); the model that comes out has no functions left.
///
/// # Errors
///
/// [`FunctionError`] for a body nested too deep, a recursive one, or one the executor cannot hold.
pub fn expand_model(model: &Model) -> Result<Model, FunctionError> {
    let graph = expand(&model.graph, &ModelFunctions(&model.functions))?;
    Ok(Model { opsets: model.opsets.clone(), graph, functions: Vec::new() })
}

/// The state of one expansion: the calls being expanded, innermost last, and the nodes added from bodies so far, its
/// subgraphs included, and the most it may add.
struct Expansion {
    chain: Vec<FunctionKey>,
    nodes: usize,
    limit: usize,
}

fn expand_subgraphs(
    mut node: Node,
    source: &dyn FunctionSource,
    active: &mut Expansion,
) -> Result<Node, FunctionError> {
    for a in &mut node.attributes {
        match &mut a.value {
            AttrValue::Graph(g) => *g = expand_nested(g, source, active)?,
            AttrValue::Graphs(gs) => {
                for g in gs {
                    *g = expand_nested(g, source, active)?;
                }
            }
            _ => {}
        }
    }
    Ok(node)
}

fn expand_nested(
    g: &Graph,
    source: &dyn FunctionSource,
    active: &mut Expansion,
) -> Result<Graph, FunctionError> {
    let mut b = Builder::over(g);
    for n in &g.nodes {
        b.add(n.clone(), source, active)?;
    }
    Ok(b.finish())
}

/// The attributes of a body node: each value as it is, each reference replaced by the call's value under the
/// attribute's own name or left out.
fn attributes(
    list: &[AttrText],
    imports: &BTreeMap<String, i64>,
    call: &BTreeMap<&str, &AttrValue>,
) -> Result<Vec<Attribute>, FunctionError> {
    let mut out = Vec::new();
    for a in list {
        let value = match &a.value {
            AttrTextValue::Ref { name, .. } => match call.get(name.as_str()) {
                Some(v) => (*v).clone(),
                None => continue,
            },
            value => attr_value(&a.name, value, imports, call)?,
        };
        out.push(Attribute { name: a.name.clone(), value });
    }
    Ok(out)
}

/// The value of a body attribute that is not a reference.
fn attr_value(
    name: &str,
    value: &AttrTextValue,
    imports: &BTreeMap<String, i64>,
    call: &BTreeMap<&str, &AttrValue>,
) -> Result<AttrValue, FunctionError> {
    Ok(match value {
        AttrTextValue::Float(f) => AttrValue::Float(*f),
        AttrTextValue::Int(i) => AttrValue::Int(*i),
        AttrTextValue::String(s) => AttrValue::String(s.clone().into_bytes()),
        AttrTextValue::Floats(v) => AttrValue::Floats(v.clone()),
        AttrTextValue::Ints(v) => AttrValue::Ints(v.clone()),
        AttrTextValue::Strings(v) => {
            AttrValue::Strings(v.iter().map(|s| s.clone().into_bytes()).collect())
        }
        AttrTextValue::Tensor(t) => AttrValue::Tensor(tensor(t)?),
        AttrTextValue::Graph(g) => AttrValue::Graph(graph(g, imports, call)?),
        AttrTextValue::TypeProto(_) | AttrTextValue::Ref { .. } | AttrTextValue::Unkept(_) => {
            return Err(FunctionError::Unsupported(format!(
                "attribute '{name}' of a function body is not supported"
            )));
        }
    })
}

/// A tensor of the text as a tensor kept in the node.
fn tensor(t: &TensorText) -> Result<TensorValue, FunctionError> {
    let dtype = DataType::from_format_code(t.data_type)
        .map_err(|e| FunctionError::Unsupported(e.to_string()))?;
    let dims = t
        .dims
        .iter()
        .map(|&d| usize::try_from(d))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| FunctionError::Unsupported("a negative dimension".into()))?;
    Ok(TensorValue::Inline { dtype, dims, data: tensor_bytes(t) })
}

/// A subgraph of a body as a graph with its own values.
fn graph(
    g: &GraphText,
    imports: &BTreeMap<String, i64>,
    call: &BTreeMap<&str, &AttrValue>,
) -> Result<Graph, FunctionError> {
    if !g.initializers.is_empty() {
        return Err(FunctionError::Unsupported(format!(
            "graph '{}' of a function body has initializers",
            g.name
        )));
    }
    let mut b = Builder::over(&Graph { name: g.name.clone(), ..Graph::default() });
    b.graph.inputs = g.inputs.iter().filter_map(|v| b.value(&v.name)).collect();
    for n in &g.nodes {
        let node = b.node(n, imports, call)?;
        b.graph.nodes.push(node);
    }
    b.graph.outputs = g.outputs.iter().filter_map(|v| b.value(&v.name)).collect();
    Ok(b.finish())
}
