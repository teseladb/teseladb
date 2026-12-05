// Origin: 708b9bfa9d4a7d65a6297745d28fcfc982bcdf93b5bf5ddfd0e813498271b82a
// Origin: 8eccea48e8fbd508498717cb927236315863e0264b489c0055cb311ebe2592fc
// Origin: 3998ba34b0ab65a6bc556be6fbbed2e0db5874da05220a5f4d5cb64a4e9f0a4f
//! A node of a graph (026 FR-119), from the original's node, its arguments and its edges.
//!
//! A node names its operator by domain, name and the opset version of its domain in the model, and reads and writes
//! values of its graph by their index. A missing optional input or an output the node does not produce is `None`,
//! where the original keeps an argument with an empty name. The edges between nodes are the values: the node that
//! writes a value is the one before, and those that read it the ones after.

use super::attribute::{AttrValue, Attribute};
use super::graph::Graph;

/// A node of a graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Name; may be empty.
    pub name: String,
    /// Domain of the operator; empty for the standard one.
    pub domain: String,
    /// Operator.
    pub op_type: String,
    /// Overload of a function of the model the node calls; empty for none. The model file does not hold it: a
    /// model's functions are expanded before it is written.
    pub overload: String,
    /// Opset version of the domain the node was written for.
    pub version: i64,
    /// Values it reads, by index in its graph; `None` for a missing optional input.
    pub inputs: Vec<Option<u32>>,
    /// Values it writes; `None` for an output it does not produce.
    pub outputs: Vec<Option<u32>>,
    /// Attributes.
    pub attributes: Vec<Attribute>,
}

impl Node {
    /// The attribute of a name.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }

    /// The subgraphs of its attributes.
    pub fn subgraphs(&self) -> impl Iterator<Item = &Graph> {
        self.attributes.iter().flat_map(|a| match &a.value {
            AttrValue::Graph(g) => std::slice::from_ref(g),
            AttrValue::Graphs(gs) => gs.as_slice(),
            _ => &[],
        })
    }

    /// The name of the node for a message, or its operator when it has none.
    #[must_use]
    pub fn label(&self) -> &str {
        if self.name.is_empty() { &self.op_type } else { &self.name }
    }
}
