// Origin: 5b40b892a86fb2d4abec30f4aac7bd4a46f30db8ddaa2ed31eea0b8652725b27
// Origin: 588f26a57629d7054eb2fd9151d6389b3c9a0561dd6ecde17f986bf260e640b3
// Origin: 04500c74a876c0f159c9709e402cf53b357371f40f79a7d6817e242c45079383
//! The graph the transpose optimizer edits (026 FR-126), from the original's optimizer interface and its
//! implementation over the original's graph.
//!
//! The original's core works through an interface of graph, node, value and tensor references; here [`Api`] is that
//! interface over the [`Editor`]: a node is its index in the editor, a value its index in the graph, and a missing
//! optional input `None`. A shape is a list of dimensions with -1 for one that is not known, as the original reads it.
//! A new node is written for the opset of its domain in the model, the version every node of the graph has.

use std::borrow::Cow;

use crate::model::{AttrValue, Attribute, Node, Value, ValueType, Weight};
use crate::onnx::normalize_domain;
use crate::optimize::graph_edit::{Editor, since_version};
use crate::tensor::{DataType, Dim, SymbolicShape};

/// A constant weight: its element type, dimensions and elements, as the original's tensor reference.
#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    /// Element type.
    pub dtype: DataType,
    /// Dimensions.
    pub shape: Vec<i64>,
    /// Elements, little-endian.
    pub data: Vec<u8>,
}

impl Tensor {
    /// How many elements it has.
    #[must_use]
    pub fn num_elements(&self) -> usize {
        self.data.len() / self.dtype.size()
    }

    /// The elements of a tensor of 64-bit integers; `None` for another element type, as the original's `DataInt64`.
    #[must_use]
    pub fn data_i64(&self) -> Option<Vec<i64>> {
        (self.dtype == DataType::I64)
            .then(|| self.data.as_chunks::<8>().0.iter().map(|c| i64::from_le_bytes(*c)).collect())
    }

    /// The elements of a tensor of 32-bit integers; `None` for another element type, as the original's `DataInt32`.
    #[must_use]
    pub fn data_i32(&self) -> Option<Vec<i32>> {
        (self.dtype == DataType::I32)
            .then(|| self.data.as_chunks::<4>().0.iter().map(|c| i32::from_le_bytes(*c)).collect())
    }
}

/// The nodes that read a value, as the original's `ValueConsumers`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValueConsumers {
    /// The nodes of this graph that read it as an input.
    pub nodes: Vec<usize>,
    /// Whether they are all its readers: false when it is a graph output or a subgraph reads it.
    pub comprehensive: bool,
}

/// The graph being optimized and its table of weights, with the opset of the model.
pub struct Api<'e, 'w, 'a> {
    /// The graph.
    pub editor: &'e mut Editor,
    /// The table of weights.
    pub weights: &'w mut Vec<Weight<'a>>,
    opset: i64,
}

fn shape_of(ty: Option<&ValueType>) -> Option<Vec<i64>> {
    let shape = ty?.shape.as_ref()?;
    Some(
        shape
            .dims()
            .iter()
            .map(|d| match d {
                Dim::Value(v) => i64::try_from(*v).unwrap_or(-1),
                Dim::Param(_) | Dim::Unknown => -1,
            })
            .collect(),
    )
}

fn index(i: i64) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}

/// The elements of `data` of `dims` with element size `size`, transposed by `perm`.
#[must_use]
pub fn transpose_bytes(data: &[u8], dims: &[usize], size: usize, perm: &[usize]) -> Vec<u8> {
    let rank = dims.len();
    let total: usize = dims.iter().product();
    let mut strides = vec![1usize; rank];
    for i in (0..rank.saturating_sub(1)).rev() {
        strides[i] = strides[i + 1] * dims[i + 1];
    }
    let out_dims: Vec<usize> = perm.iter().map(|&p| dims[p]).collect();
    let mut out = Vec::with_capacity(total * size);
    let mut counter = vec![0usize; rank];
    for _ in 0..total {
        let offset: usize = (0..rank).map(|k| counter[k] * strides[perm[k]]).sum();
        out.extend_from_slice(&data[offset * size..(offset + 1) * size]);
        for k in (0..rank).rev() {
            counter[k] += 1;
            if counter[k] < out_dims[k] {
                break;
            }
            counter[k] = 0;
        }
    }
    out
}

impl<'e, 'w, 'a> Api<'e, 'w, 'a> {
    /// The interface over a graph of a model of standard opset `opset`.
    pub fn new(editor: &'e mut Editor, weights: &'w mut Vec<Weight<'a>>, opset: i64) -> Self {
        Api { editor, weights, opset }
    }

    /// The opset of a domain in the model: the standard one, or 1 for the original's own domain.
    #[must_use]
    pub fn opset(&self, domain: &str) -> Option<i64> {
        let domain = normalize_domain(domain);
        if domain == normalize_domain("") {
            Some(self.opset)
        } else if domain == normalize_domain(teseladb_names::ONNX_DOMAIN_CONTRIB) {
            Some(1)
        } else {
            None
        }
    }

    /// The nodes in topological order.
    #[must_use]
    pub fn nodes(&self) -> Vec<usize> {
        self.editor.topological_order()
    }

    /// A node; it panics on a removed one, which the core never asks for.
    #[must_use]
    pub fn node(&self, n: usize) -> &Node {
        self.editor.node(n).expect("a node of the graph")
    }

    fn node_mut(&mut self, n: usize) -> &mut Node {
        self.editor.node_mut(n).expect("a node of the graph")
    }

    /// The operator of a node.
    #[must_use]
    pub fn op_type(&self, n: usize) -> &str {
        &self.node(n).op_type
    }

    /// The domain of a node.
    #[must_use]
    pub fn domain(&self, n: usize) -> &str {
        &self.node(n).domain
    }

    /// Whether a node is operator `op` of `domain`.
    #[must_use]
    pub fn is_op(&self, n: usize, op: &str, domain: &str) -> bool {
        let node = self.node(n);
        node.op_type == op && normalize_domain(&node.domain) == normalize_domain(domain)
    }

    /// The inputs of a node.
    #[must_use]
    pub fn inputs(&self, n: usize) -> Vec<Option<u32>> {
        self.node(n).inputs.clone()
    }

    /// Input `k` of a node; `None` for one it does not read, as a malformed node of fewer inputs than its operator.
    #[must_use]
    pub fn input(&self, n: usize, k: usize) -> Option<u32> {
        self.node(n).inputs.get(k).copied().flatten()
    }

    /// The outputs of a node; `None` for one it does not write.
    #[must_use]
    pub fn outputs(&self, n: usize) -> Vec<Option<u32>> {
        self.node(n).outputs.clone()
    }

    /// The first output of a node the optimizer added, which always writes it.
    #[must_use]
    pub fn first_output(&self, n: usize) -> u32 {
        self.node(n).outputs.first().copied().flatten().unwrap_or(u32::MAX)
    }

    /// The version of the schema of a node; -1 when it has none.
    #[must_use]
    pub fn since_version(&self, n: usize) -> i64 {
        since_version(self.node(n)).unwrap_or(-1)
    }

    /// An integer attribute of a node.
    #[must_use]
    pub fn attr_int(&self, n: usize, name: &str) -> Option<i64> {
        self.node(n).attribute(name).and_then(Attribute::as_int)
    }

    /// An integer attribute of a node, or `default`.
    #[must_use]
    pub fn attr_int_or(&self, n: usize, name: &str, default: i64) -> i64 {
        self.attr_int(n, name).unwrap_or(default)
    }

    /// A string attribute of a node.
    #[must_use]
    pub fn attr_string(&self, n: usize, name: &str) -> Option<String> {
        self.node(n)
            .attribute(name)
            .and_then(Attribute::as_string)
            .map(|s| String::from_utf8_lossy(s).into_owned())
    }

    /// An attribute of integers of a node.
    #[must_use]
    pub fn attr_ints(&self, n: usize, name: &str) -> Option<Vec<i64>> {
        self.node(n).attribute(name).and_then(Attribute::as_ints).map(<[i64]>::to_vec)
    }

    fn set_attr(&mut self, n: usize, name: &str, value: AttrValue) {
        let node = self.node_mut(n);
        if let Some(a) = node.attributes.iter_mut().find(|a| a.name == name) {
            a.value = value;
        } else {
            node.attributes.push(Attribute { name: name.to_string(), value });
        }
    }

    /// Sets an integer attribute of a node.
    pub fn set_attr_int(&mut self, n: usize, name: &str, value: i64) {
        self.set_attr(n, name, AttrValue::Int(value));
    }

    /// Sets an attribute of integers of a node.
    pub fn set_attr_ints(&mut self, n: usize, name: &str, value: &[i64]) {
        self.set_attr(n, name, AttrValue::Ints(value.to_vec()));
    }

    /// Removes an attribute of a node.
    pub fn clear_attr(&mut self, n: usize, name: &str) {
        self.node_mut(n).attributes.retain(|a| a.name != name);
    }

    /// Input `i` of a node reads `value`; missing optional inputs fill the inputs before it.
    pub fn set_input(&mut self, n: usize, i: usize, value: Option<u32>) {
        let node = self.node_mut(n);
        if node.inputs.len() <= i {
            node.inputs.resize(i + 1, None);
        }
        node.inputs[i] = value;
    }

    /// The constant weight a value is, in this graph or one around it.
    #[must_use]
    pub fn get_constant(&self, value: Option<u32>) -> Option<Tensor> {
        self.tensor(self.editor.constant_value(value))
    }

    /// The constant weight a value is in this graph, which [`Api::transpose_initializer`] can change.
    #[must_use]
    pub fn get_local_constant(&self, value: Option<u32>) -> Option<Tensor> {
        let name = self.editor.value_name(value?).to_string();
        self.tensor(self.editor.constant_initializer(&name, false))
    }

    fn tensor(&self, t: Option<u32>) -> Option<Tensor> {
        let w = self.weights.get(t? as usize)?;
        let shape = w.dims.iter().map(|&d| i64::try_from(d).unwrap_or(i64::MAX)).collect();
        Some(Tensor { dtype: w.dtype, shape, data: w.data.to_vec() })
    }

    fn value_ref(&self, value: u32) -> Option<&Value> {
        self.editor.value(value)
    }

    /// The shape of a value; `None` when its rank is not known.
    #[must_use]
    pub fn shape(&self, value: u32) -> Option<Vec<i64>> {
        shape_of(self.value_ref(value).and_then(|v| v.ty.as_ref()))
    }

    /// The rank of a value, when known.
    #[must_use]
    pub fn shape_rank(&self, value: u32) -> Option<usize> {
        self.shape(value).map(|s| s.len())
    }

    /// The element type of a value, when known.
    #[must_use]
    pub fn dtype(&self, value: u32) -> Option<DataType> {
        self.value_ref(value).and_then(|v| v.ty.as_ref()).map(|t| t.dtype)
    }

    fn set_dims(&mut self, value: u32, dims: Option<Vec<Dim>>) {
        if let Some(Some(ty)) = self.editor.values.get_mut(value as usize).map(|v| v.ty.as_mut()) {
            ty.shape = dims.and_then(|d| SymbolicShape::new(d).ok());
        }
    }

    fn dims(&self, value: u32) -> Option<Vec<Dim>> {
        let ty = self.value_ref(value)?.ty.as_ref()?;
        Some(ty.shape.as_ref()?.dims().to_vec())
    }

    /// Sets the shape of a value: `None` clears it, a dimension of 0 or less is not known.
    pub fn set_shape(&mut self, value: u32, shape: Option<&[i64]>) {
        let dims = shape.map(|s| {
            s.iter().map(|&d| if d > 0 { Dim::Value(index(d)) } else { Dim::Unknown }).collect()
        });
        self.set_dims(value, dims);
    }

    /// The shape of a value becomes its dimensions in the order of `perm`. A shape of another rank than `perm` is stale
    /// (its node changed after the types were inferred): the shape becomes unknown.
    pub fn permute_dims(&mut self, value: u32, perm: &[i64]) {
        let Some(dims) = self.dims(value) else { return };
        let new = (dims.len() == perm.len())
            .then(|| perm.iter().map(|&p| dims.get(index(p)).cloned()).collect::<Option<Vec<_>>>())
            .flatten();
        self.set_dims(value, new);
    }

    /// The shape of a value gets a dimension of 1 at each of `axes`, positive and of the new rank.
    pub fn unsqueeze_dims(&mut self, value: u32, axes: &[i64]) {
        let Some(dims) = self.dims(value) else { return };
        let mut new = Vec::new();
        let mut j = 0;
        let mut i = 0i64;
        loop {
            if axes.contains(&i) {
                new.push(Dim::Value(1));
            } else if j < dims.len() {
                new.push(dims[j].clone());
                j += 1;
            } else {
                break;
            }
            i += 1;
        }
        self.set_dims(value, Some(new));
    }

    /// The nodes that read a value as an input, and whether they are all its readers.
    #[must_use]
    pub fn value_consumers(&self, value: u32) -> ValueConsumers {
        let mut consumers = ValueConsumers { nodes: Vec::new(), comprehensive: true };
        for n in self.editor.node_indices() {
            if self.editor.implicit_inputs(n).contains(&value) {
                consumers.comprehensive = false;
            }
            if self.node(n).inputs.contains(&Some(value)) {
                consumers.nodes.push(n);
            }
        }
        if self.is_graph_output(value) {
            consumers.comprehensive = false;
        }
        consumers
    }

    /// Whether a node, a subgraph or the graph's outputs read a value.
    #[must_use]
    pub fn has_value_consumers(&self, value: u32) -> bool {
        !self.editor.consumers(value).is_empty() || self.is_graph_output(value)
    }

    /// The node that writes a value, if a node does.
    #[must_use]
    pub fn producer(&self, value: Option<u32>) -> Option<usize> {
        self.editor.producer(value?).map(|(n, _)| n)
    }

    /// Whether a value is an output of the graph.
    #[must_use]
    pub fn is_graph_output(&self, value: u32) -> bool {
        self.editor.is_graph_output(value)
    }

    fn weight_index(&self, value: u32) -> usize {
        self.editor.initializer_tensor(value).expect("a weight of the graph") as usize
    }

    /// Transposes a weight of this graph in place by `perm`; its value takes the new shape.
    pub fn transpose_initializer(&mut self, value: u32, perm: &[i64]) {
        let t = self.weight_index(value);
        let w = &self.weights[t];
        let perm: Vec<usize> = perm.iter().map(|&p| index(p)).collect();
        let dims: Vec<usize> = perm.iter().map(|&p| w.dims[p]).collect();
        let data = transpose_bytes(&w.data, &w.dims, w.dtype.size(), &perm);
        let new = Weight {
            name: w.name.clone(),
            dtype: w.dtype,
            dims: dims.clone(),
            data: Cow::Owned(data),
        };
        self.weights[t] = new;
        self.set_dims(value, Some(dims.into_iter().map(Dim::Value).collect()));
    }

    /// Gives a weight of this graph a new shape of as many elements; its value takes the shape.
    pub fn reshape_initializer(&mut self, value: u32, shape: &[i64]) {
        let t = self.weight_index(value);
        let dims: Vec<usize> = shape.iter().map(|&d| index(d)).collect();
        self.weights[t].dims.clone_from(&dims);
        self.set_dims(value, Some(dims.into_iter().map(Dim::Value).collect()));
    }

    fn domain_version(&self, domain: &str) -> i64 {
        self.opset(domain).unwrap_or(1)
    }

    fn create_node(
        &mut self,
        name: &str,
        op: &str,
        inputs: &[Option<u32>],
        outputs: usize,
        domain: &str,
    ) -> usize {
        let name = self.editor.generate_node_name(name);
        let outs = (0..outputs)
            .map(|i| Some(self.editor.add_value(&format!("{name}_out{i}"), None)))
            .collect();
        let node = Node {
            name,
            domain: domain.to_string(),
            op_type: op.to_string(),
            overload: String::new(),
            version: self.domain_version(domain),
            inputs: inputs.to_vec(),
            outputs: outs,
            attributes: Vec::new(),
        };
        self.editor.add_node(node)
    }

    /// Adds a node with `outputs` new outputs whose types are not set; its index.
    pub fn add_node(
        &mut self,
        name: &str,
        op: &str,
        inputs: &[Option<u32>],
        outputs: usize,
        domain: &str,
    ) -> usize {
        self.create_node(name, op, inputs, outputs, domain)
    }

    /// Adds a copy of a node, of operator `op` of `domain`, reading its inputs and with its attributes; its index.
    pub fn copy_node(&mut self, source: usize, op: &str, domain: &str) -> usize {
        let src = self.node(source).clone();
        let n = self.create_node(&src.name, op, &src.inputs, src.outputs.len(), domain);
        let node = self.node_mut(n);
        node.attributes = src.attributes;
        if normalize_domain(domain) == normalize_domain(&src.domain) {
            node.version = src.version;
        }
        n
    }

    /// Removes a node nothing reads.
    pub fn remove_node(&mut self, n: usize) {
        self.editor.remove_node(n);
    }

    /// Removes a weight nothing reads.
    pub fn remove_initializer(&mut self, value: u32) {
        self.editor.initializers.retain(|i| i.value != value);
    }

    /// Adds a weight; its value.
    pub fn add_initializer(&mut self, dtype: DataType, shape: &[i64], data: Vec<u8>) -> u32 {
        let dims = shape.iter().map(|&d| index(d)).collect();
        self.editor.add_initializer(self.weights, "const_transpose_optimizer", dtype, dims, data)
    }

    /// Adds a weight of 64-bit integers; its value.
    pub fn add_initializer_i64(&mut self, shape: &[i64], values: &[i64]) -> u32 {
        self.add_initializer(
            DataType::I64,
            shape,
            values.iter().flat_map(|v| v.to_le_bytes()).collect(),
        )
    }

    /// Adds a weight of 32-bit integers; its value.
    pub fn add_initializer_i32(&mut self, shape: &[i64], values: &[i32]) -> u32 {
        self.add_initializer(
            DataType::I32,
            shape,
            values.iter().flat_map(|v| v.to_le_bytes()).collect(),
        )
    }

    /// Output `src_idx` of `src` becomes output `dst_idx` of `dst`, with its readers; `src` gets a new value there.
    pub fn move_output(&mut self, src: usize, src_idx: usize, dst: usize, dst_idx: usize) {
        let value = self.node(src).outputs[src_idx];
        self.node_mut(dst).outputs[dst_idx] = value;
        let base = self.node(src).name.clone();
        let fresh = self.editor.add_value(&base, None);
        self.node_mut(src).outputs[src_idx] = Some(fresh);
    }

    /// `dst` takes the type and shape of `src`, when `src` has one.
    pub fn copy_value_info(&mut self, src: u32, dst: u32) {
        let Some(ty) = self.value_ref(src).and_then(|v| v.ty.clone()) else { return };
        if let Some(v) = self.editor.values.get_mut(dst as usize) {
            v.ty = Some(ty);
        }
    }
}
