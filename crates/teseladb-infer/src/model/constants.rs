//! The Constant nodes an expansion of functions brings, made weights (026 T295, FR-119): the load turns the Constant
//! nodes of a file into weights, as the original's graph constructor does, but the bodies of the functions are
//! expanded after the load. The original's inlining of a function makes the Constant nodes of the body initializers
//! (`Graph::InlineFunctionProto`) and its graph constructor those of a subgraph the body holds, so neither the
//! optimizers nor the executor, which has no Constant kernel, ever see one; [`lift_constants`] does the same here.

use std::borrow::Cow;

use super::{AttrValue, Graph, GraphError, Initializer, Node, TensorValue, ValueType, Weight};
use crate::onnx::normalize_domain;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// The graph with each Constant node of the standard domain, in it and in its subgraphs, made a weight of the graph
/// it is in, named after its output, as the load makes the Constant nodes of a file; the weights are added to
/// `weights`. The names of the weights made, in order.
///
/// # Errors
///
/// [`GraphError`] for a Constant node with no value, with more than one output or with a value the executor does not
/// take (strings, a sparse tensor).
pub fn lift_constants(
    graph: &Graph,
    weights: &mut Vec<Weight<'_>>,
) -> Result<(Graph, Vec<String>), GraphError> {
    let mut lifted = Vec::new();
    let graph = lift(graph, weights, &mut lifted)?;
    Ok((graph, lifted))
}

fn lift(
    graph: &Graph,
    weights: &mut Vec<Weight<'_>>,
    lifted: &mut Vec<String>,
) -> Result<Graph, GraphError> {
    let mut out = Graph { nodes: Vec::new(), ..graph.clone() };
    for node in &graph.nodes {
        if node.op_type == "Constant" && normalize_domain(&node.domain).is_empty() {
            let (output, weight) = constant_weight(node, graph)?;
            let tensor = match weight {
                Lifted::Table(index) => index,
                Lifted::New(weight) => {
                    weights.push(weight);
                    u32::try_from(weights.len() - 1).expect("an index of a weight")
                }
            };
            let (dtype, dims) = shape_of(&weights[tensor as usize]);
            let value = &mut out.values[output as usize];
            value.ty = Some(ValueType {
                dtype,
                shape: Some(SymbolicShape::new(dims).expect("a shape of fixed sizes")),
            });
            lifted.push(value.name.clone());
            out.initializers.push(Initializer { value: output, tensor });
            continue;
        }
        out.nodes.push(lift_subgraphs(node, weights, lifted)?);
    }
    Ok(out)
}

fn lift_subgraphs(
    node: &Node,
    weights: &mut Vec<Weight<'_>>,
    lifted: &mut Vec<String>,
) -> Result<Node, GraphError> {
    let mut node = node.clone();
    for a in &mut node.attributes {
        match &mut a.value {
            AttrValue::Graph(g) => *g = lift(g, weights, lifted)?,
            AttrValue::Graphs(gs) => {
                for g in gs {
                    *g = lift(g, weights, lifted)?;
                }
            }
            _ => {}
        }
    }
    Ok(node)
}

fn shape_of(w: &Weight<'_>) -> (DataType, Vec<Dim>) {
    (w.dtype, w.dims.iter().map(|&d| Dim::Value(d)).collect())
}

/// A Constant node's value: a tensor of the table, or a weight to add.
enum Lifted<'w> {
    Table(u32),
    New(Weight<'w>),
}

/// The output of a Constant node and its value, as the load converts one: its first attribute is its value.
fn constant_weight<'w>(node: &Node, graph: &Graph) -> Result<(u32, Lifted<'w>), GraphError> {
    let label = || if node.name.is_empty() { node.op_type.clone() } else { node.name.clone() };
    let output = match node.outputs.as_slice() {
        [Some(v)] => *v,
        outputs => {
            return Err(GraphError::ConstantOutputs { node: label(), outputs: outputs.len() });
        }
    };
    let name = graph.values[output as usize].name.clone();
    let attribute = node
        .attributes
        .first()
        .ok_or_else(|| GraphError::ConstantWithoutValue { node: label() })?;
    let weight = |dtype, dims, data: Vec<u8>| {
        Lifted::New(Weight { name: name.clone(), dtype, dims, data: Cow::Owned(data) })
    };
    let lifted = match &attribute.value {
        AttrValue::Tensor(TensorValue::Inline { dtype, dims, data }) => {
            weight(*dtype, dims.clone(), data.clone())
        }
        AttrValue::Tensor(TensorValue::Table(index)) => Lifted::Table(*index),
        AttrValue::Float(f) => weight(DataType::F32, vec![], f.to_le_bytes().to_vec()),
        AttrValue::Floats(v) => {
            weight(DataType::F32, vec![v.len()], v.iter().flat_map(|f| f.to_le_bytes()).collect())
        }
        AttrValue::Int(i) => weight(DataType::I64, vec![], i.to_le_bytes().to_vec()),
        AttrValue::Ints(v) => {
            weight(DataType::I64, vec![v.len()], v.iter().flat_map(|i| i.to_le_bytes()).collect())
        }
        AttrValue::String(_) | AttrValue::Strings(_) => {
            return Err(GraphError::UnsupportedConstant { node: label(), kind: "strings" });
        }
        _ => return Err(GraphError::UnsupportedConstant { node: label(), kind: "this kind" }),
    };
    Ok((output, lifted))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::lift_constants;
    use crate::model::{AttrValue, Attribute, Graph, Node, TensorValue, Value};
    use crate::tensor::{DataType, Dim};

    fn node(op: &str, inputs: &[u32], outputs: &[u32], attributes: Vec<Attribute>) -> Node {
        Node {
            name: format!("{op}_node"),
            domain: String::new(),
            op_type: op.to_string(),
            overload: String::new(),
            version: 13,
            inputs: inputs.iter().map(|&v| Some(v)).collect(),
            outputs: outputs.iter().map(|&v| Some(v)).collect(),
            attributes,
        }
    }

    fn values(names: &[&str]) -> Vec<Value> {
        names.iter().map(|n| Value { name: (*n).to_string(), ty: None }).collect()
    }

    fn attribute(name: &str, value: AttrValue) -> Attribute {
        Attribute { name: name.to_string(), value }
    }

    /// A Constant of a tensor in the main graph and one of integers in the branch of an If.
    fn graph() -> Graph {
        let branch = Graph {
            name: "branch".to_string(),
            values: values(&["k", "x", "r"]),
            nodes: vec![
                node(
                    "Constant",
                    &[],
                    &[0],
                    vec![attribute("value_ints", AttrValue::Ints(vec![4, 5]))],
                ),
                node("Add", &[1, 0], &[2], Vec::new()),
            ],
            outputs: vec![2],
            ..Graph::default()
        };
        let tensor = TensorValue::Inline {
            dtype: DataType::F32,
            dims: vec![1],
            data: 2f32.to_le_bytes().to_vec(),
        };
        Graph {
            name: "main".to_string(),
            values: values(&["c", "x", "y"]),
            nodes: vec![
                node("Constant", &[], &[1], vec![attribute("value", AttrValue::Tensor(tensor))]),
                node(
                    "If",
                    &[0],
                    &[2],
                    vec![
                        attribute("then_branch", AttrValue::Graph(branch.clone())),
                        attribute("else_branch", AttrValue::Graph(branch)),
                    ],
                ),
            ],
            inputs: vec![0],
            outputs: vec![2],
            ..Graph::default()
        }
    }

    #[test]
    fn constant_nodes_of_a_graph_and_of_its_subgraphs_become_weights_of_the_graph_they_are_in() {
        let mut weights = Vec::new();
        let (lifted, names) = lift_constants(&graph(), &mut weights).expect("the constants lift");

        assert_eq!(names, ["x", "k", "k"]);
        assert_eq!(weights.len(), 3);
        assert_eq!((weights[0].dtype, weights[0].dims.clone()), (DataType::F32, vec![1]));
        assert_eq!(
            weights[1].data.as_ref(),
            [4i64, 5].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>()
        );
        let ops: Vec<&str> = lifted.nodes.iter().map(|n| n.op_type.as_str()).collect();
        assert_eq!(ops, ["If"]);
        assert_eq!(lifted.initializers.len(), 1);
        assert_eq!((lifted.initializers[0].value, lifted.initializers[0].tensor), (1, 0));
        let ty = lifted.values[1].ty.as_ref().expect("a type");
        assert_eq!(ty.shape.as_ref().map(|s| s.dims().to_vec()), Some(vec![Dim::Value(1)]));
        for sub in lifted.nodes[0].subgraphs() {
            assert_eq!(sub.nodes.len(), 1);
            assert_eq!(sub.initializers.len(), 1);
            let k = sub.values[0].ty.as_ref().expect("a type");
            assert_eq!(k.dtype, DataType::I64);
        }
    }

    #[test]
    fn a_constant_of_strings_is_refused() {
        let mut g = graph();
        g.nodes[0].attributes =
            vec![attribute("value_strings", AttrValue::Strings(vec![b"a".to_vec()]))];
        assert!(lift_constants(&g, &mut Vec::new()).is_err());
    }

    /// A Constant of floats lifts as a vector; one of another domain stays a node; one without a value is refused
    /// with its operator when it has no name.
    #[test]
    fn constants_of_floats_lift_and_others_stay_or_are_refused() {
        use crate::model::GraphError;
        let mut g = graph();
        g.nodes[0].attributes = vec![attribute("value_floats", AttrValue::Floats(vec![1.0, 2.0]))];
        let mut weights = Vec::new();
        lift_constants(&g, &mut weights).expect("lifts");
        assert_eq!((weights[0].dtype, weights[0].dims.clone()), (DataType::F32, vec![2]));

        let mut g = graph();
        g.nodes[0].domain = "com.example".into();
        let (lifted, _) = lift_constants(&g, &mut Vec::new()).expect("lifts");
        assert_eq!(lifted.nodes[0].op_type, "Constant");

        let mut g = graph();
        g.nodes[0].attributes.clear();
        g.nodes[0].name.clear();
        assert_eq!(
            lift_constants(&g, &mut Vec::new()).err(),
            Some(GraphError::ConstantWithoutValue { node: "Constant".into() })
        );
    }
}
