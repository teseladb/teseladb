//! The kernel registry: emptiness, the text of a registered kernel, the choice between two kernels a node admits
//! and the refusals of a node whose values the registry cannot type (026 T374).

use super::create_relu;
use crate::exec::registry::{KernelDef, KernelLookupError, KernelRegistry};
use crate::model::{Graph, Node, Value, ValueType};
use crate::tensor::DataType;

fn relu(start: i64, types: &[DataType]) -> KernelDef {
    KernelDef::builder("Relu").since_versions(start, 20).type_constraint("T", types).build()
}

#[test]
fn a_registry_tells_whether_it_is_empty_and_shows_its_kernels() {
    let mut registry = KernelRegistry::new();
    assert!(registry.is_empty());
    registry.register(relu(6, &[DataType::F32]), create_relu).expect("registers");
    assert!(!registry.is_empty());
    let shown = format!("{:?}", registry.iter().next().expect("a kernel"));
    assert!(shown.starts_with("KernelCreateInfo") && shown.contains("Relu"), "{shown}");
}

#[test]
fn of_two_kernels_that_admit_a_node_the_later_first_version_wins() {
    for later_first in [false, true] {
        let mut registry = KernelRegistry::new();
        let (early, late) = (relu(6, &[DataType::F32]), relu(14, &[DataType::I64]));
        let order = if later_first { [late, early] } else { [early, late] };
        for def in order {
            registry.register(def, create_relu).expect("types apart");
        }
        let found = registry.find_by_types("Relu", "", 14, &[]).expect("found");
        assert_eq!(found.def().since_version(), (14, 20), "later registered first: {later_first}");
    }
}

fn one_relu(x: Option<ValueType>, input: u32) -> (Graph, Node) {
    let node = Node {
        name: "r".into(),
        domain: String::new(),
        op_type: "Relu".into(),
        overload: String::new(),
        version: 14,
        inputs: vec![Some(input)],
        outputs: vec![Some(1)],
        attributes: Vec::new(),
    };
    let graph = Graph {
        name: "g".into(),
        values: vec![Value { name: "x".into(), ty: x }, Value { name: "y".into(), ty: None }],
        inputs: vec![0],
        outputs: vec![1],
        initializers: Vec::new(),
        nodes: vec![node.clone()],
    };
    (graph, node)
}

fn reasons(registry: &KernelRegistry, graph: &Graph, node: &Node) -> Vec<String> {
    match registry.find(graph, node) {
        Err(KernelLookupError::NotFound { reasons, .. }) => reasons,
        other => panic!("not refused for its types: {other:?}"),
    }
}

#[test]
fn a_node_whose_values_cannot_be_typed_finds_no_kernel() {
    let mut registry = KernelRegistry::new();
    registry.register(relu(14, &[DataType::F32]), create_relu).expect("registers");
    let (g, n) = one_relu(None, 0);
    assert_eq!(reasons(&registry, &g, &n), ["value 'x' has no type"]);
    let (g, n) = one_relu(None, 7);
    assert_eq!(reasons(&registry, &g, &n), ["value 7 is not in the graph"]);
    let mut other = KernelRegistry::new();
    let def = KernelDef::builder("Relu").since_version(14).type_constraint("Q", &[DataType::F32]);
    other.register(def.build(), create_relu).expect("registers");
    let typed = ValueType { dtype: DataType::F32, shape: None };
    let (g, n) = one_relu(Some(typed), 0);
    assert_eq!(
        reasons(&other, &g, &n),
        ["type constraint Q of the kernel is not in the schema of Relu version 14"]
    );
}
