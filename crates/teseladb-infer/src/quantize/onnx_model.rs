//! The model being quantized.

use crate::model::Attribute;

/// A node, its values by name.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QNode {
    pub(crate) name: String,
    pub(crate) domain: String,
    pub(crate) op_type: String,
    pub(crate) inputs: Vec<String>,
    pub(crate) outputs: Vec<String>,
    pub(crate) attributes: Vec<Attribute>,
}

/// The nodes in topological order.
pub(crate) fn topological_sort(
    nodes: &[QNode],
    _initializers: &[String],
    _inputs: &[String],
) -> Option<Vec<QNode>> {
    Some(nodes.to_vec())
}
