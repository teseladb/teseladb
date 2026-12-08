//! Small graphs of one node between DQ and Q nodes, for the tests of the selectors of Q/DQ groups: each input of the
//! node is a DQ of a graph input, a float graph input or a weight, and each output goes to a Q, to a Relu and a
//! Q, or out of the graph.

use super::QdqBuilder;
use crate::model::{AttrValue, Weight};
use crate::optimize::graph_edit::Editor;
use crate::optimize::node_unit::{DQ_OP_NAME, NodeGroup, Q_OP_NAME};
use crate::optimize::qdq::{NodeGroupSelector, SelectorManager, get_qdq_selection};
use crate::tensor::DataType;

/// The scale of the Q and DQ nodes of a group.
pub(super) const SCALE: f32 = 0.5;

/// The scale or zero point of a custom Q or DQ node.
#[derive(Clone, Copy, Debug)]
pub(super) enum P<'a> {
    /// No such input.
    Absent,
    /// An input of empty name.
    Empty,
    /// A weight of these dimensions and values (the scale of type `f32`, the zero point of the type of the node).
    Const(&'a [usize], &'a [f64]),
    /// A graph input of these dimensions.
    Input(&'a [usize]),
}

/// An input of the node under test.
#[derive(Clone, Copy, Debug)]
pub(super) enum In<'a> {
    /// A DQ (scale [`SCALE`], zero point 0) of a graph input of this type and shape.
    Dq(DataType, &'a [usize]),
    /// A DQ of a graph input of this type and shape, of this scale, zero point and axis.
    DqWith(DataType, &'a [usize], P<'a>, P<'a>, Option<i64>),
    /// A float graph input of this shape.
    Float(&'a [usize]),
    /// A weight of this type, shape and values.
    Const(DataType, &'a [usize], &'a [f64]),
}

/// What reads an output of the node under test.
#[derive(Clone, Copy, Debug)]
pub(super) enum Out<'a> {
    /// A Q to this type, of scale [`SCALE`] and zero point 0.
    Q(DataType),
    /// A Q to this type of this scale.
    QScaled(DataType, f32),
    /// A Q to this type of this scale and zero point.
    QWith(DataType, P<'a>, P<'a>),
    /// A Relu, then a Q to this type of zero point 0.
    ReluQ(DataType),
    /// A Q to this type and a Relu.
    QAndRelu(DataType),
    /// A Q to this type, and the output is a graph output too.
    QAndGraph(DataType),
    /// Nothing: the output is a graph output.
    Graph,
}

/// The graph, its weights and the node under test.
pub(super) struct Group {
    pub(super) e: Editor,
    pub(super) w: Vec<Weight<'static>>,
    pub(super) node: usize,
}

impl Group {
    /// The group `selector` takes around the node.
    pub(super) fn by(&self, selector: &dyn NodeGroupSelector) -> Option<NodeGroup> {
        get_qdq_selection(selector, &self.e, &self.w, self.node)
    }

    /// Whether `selector` takes a group around the node.
    pub(super) fn takes(&self, selector: &dyn NodeGroupSelector) -> bool {
        self.by(selector).is_some()
    }

    /// The group the manager of selectors finds around the node.
    pub(super) fn managed(&self) -> Option<NodeGroup> {
        SelectorManager::default()
            .qdq_selections(&self.e, &self.w)
            .into_iter()
            .find(|g| g.target == self.node)
    }
}

/// A DQ of a new graph input of `dtype` and `dims`; its output.
pub(super) fn dq_of_input(t: &mut QdqBuilder, dtype: DataType, dims: &[usize]) -> String {
    let x = t.input(dtype, dims);
    let out = t.intermediate();
    t.dq(&x, SCALE, Some((dtype, 0.0)), &out);
    out
}

/// The name of a scale (of type `f32`) or zero point (of `dtype`), or `None` for an absent one.
fn param(t: &mut QdqBuilder, p: P<'_>, dtype: DataType) -> Option<String> {
    match p {
        P::Absent => None,
        P::Empty => Some(String::new()),
        P::Const(dims, values) => Some(t.initializer(dtype, dims, values)),
        P::Input(dims) => Some(t.input(dtype, dims)),
    }
}

/// A Q or DQ node `op` of `input`, of `scale`, `zp` (of `dtype`) and `axis`, written to `output`.
fn custom_q_or_dq(
    t: &mut QdqBuilder,
    op: &str,
    (input, output): (&str, &str),
    (scale, zp, dtype): (P<'_>, P<'_>, DataType),
    axis: Option<i64>,
) {
    let scale = param(t, scale, DataType::F32);
    let zp = param(t, zp, dtype);
    let mut names = vec![input.to_string()];
    names.extend(scale);
    names.extend(zp);
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let node = t.node(op, &refs, &[output]);
    if let Some(axis) = axis {
        t.attribute(node, "axis", AttrValue::Int(axis));
    }
}

/// The inputs of the node, built.
fn inputs(t: &mut QdqBuilder, ins: &[In<'_>]) -> Vec<String> {
    ins.iter()
        .map(|i| match *i {
            In::Dq(dtype, dims) => dq_of_input(t, dtype, dims),
            In::DqWith(dtype, dims, scale, zp, axis) => {
                let x = t.input(dtype, dims);
                let out = t.intermediate();
                custom_q_or_dq(t, DQ_OP_NAME, (&x, &out), (scale, zp, dtype), axis);
                out
            }
            In::Float(dims) => t.input(DataType::F32, dims),
            In::Const(dtype, dims, values) => t.initializer(dtype, dims, values),
        })
        .collect()
}

/// A Q of `input` to `dtype`, of scale `scale` and zero point 0, to a graph output.
fn q_out(t: &mut QdqBuilder, input: &str, dtype: DataType, scale: f32) {
    let y = t.output();
    t.q(input, scale, Some((dtype, 0.0)), &y);
}

/// What reads output `output` of the node, built.
fn reader(t: &mut QdqBuilder, out: Out<'_>, output: &str) {
    match out {
        Out::Q(dtype) | Out::QAndGraph(dtype) => q_out(t, output, dtype, SCALE),
        Out::QScaled(dtype, scale) => q_out(t, output, dtype, scale),
        Out::QWith(dtype, scale, zp) => {
            let y = t.output();
            custom_q_or_dq(t, Q_OP_NAME, (output, &y), (scale, zp, dtype), None);
        }
        Out::ReluQ(dtype) => {
            let relu = t.intermediate();
            t.node("Relu", &[output], &[&relu]);
            q_out(t, &relu, dtype, SCALE);
        }
        Out::QAndRelu(dtype) => {
            q_out(t, output, dtype, SCALE);
            let relu = t.output();
            t.node("Relu", &[output], &[&relu]);
        }
        Out::Graph => {}
    }
}

/// A node `op` of opset `opset` and `attrs`, with inputs `ins` and outputs read as `outs` say.
pub(super) fn group(
    opset: i64,
    op: &str,
    ins: &[In<'_>],
    outs: &[Out<'_>],
    attrs: &[(&str, AttrValue)],
) -> Group {
    let mut t = QdqBuilder::new(opset, false);
    let names = inputs(&mut t, ins);
    let outputs: Vec<String> = outs
        .iter()
        .map(|o| match o {
            Out::Graph | Out::QAndGraph(_) => t.output(),
            _ => t.intermediate(),
        })
        .collect();
    let in_refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let out_refs: Vec<&str> = outputs.iter().map(String::as_str).collect();
    let node = t.node(op, &in_refs, &out_refs);
    for (name, value) in attrs {
        t.attribute(node, name, value.clone());
    }
    for (out, name) in outs.iter().zip(&outputs) {
        reader(&mut t, *out, name);
    }
    let (g, w) = t.build();
    Group { e: Editor::new(g), w, node }
}

/// [`group`] at opset 21.
pub(super) fn group21(op: &str, ins: &[In<'_>], outs: &[Out<'_>]) -> Group {
    group(21, op, ins, outs, &[])
}
