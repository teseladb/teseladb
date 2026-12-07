//! The helpers of the inference context refuse what an inference function cannot read: a null input, an input
//! without shape or element type, and an attribute of another type (026 T374).

use crate::model::{AttrValue, Attribute, Graph, Node};
use crate::shape::{GraphInferencer, InferenceContext, InferenceFailure, TypeInfo};
use crate::tensor::DataType;

struct NoGraphs;

impl<'a> GraphInferencer<'a> for NoGraphs {
    fn infer(
        &mut self,
        _graph: &'a Graph,
        _inputs: &[Option<TypeInfo>],
    ) -> Result<Vec<Option<TypeInfo>>, InferenceFailure> {
        Ok(Vec::new())
    }

    fn table_tensor(&self, _index: u32) -> Option<(DataType, Vec<usize>)> {
        None
    }
}

fn node() -> Node {
    Node {
        name: "n1".into(),
        domain: "dom".into(),
        op_type: "Op".into(),
        overload: String::new(),
        version: 1,
        inputs: vec![Some(0), Some(1), None],
        outputs: vec![Some(3)],
        attributes: vec![Attribute { name: "f".into(), value: AttrValue::Float(1.5) }],
    }
}

fn message(r: Result<impl std::fmt::Debug, InferenceFailure>) -> String {
    r.expect_err("refused").message
}

#[test]
fn the_context_refuses_inputs_it_cannot_read() {
    let node = node();
    let mut graphs = NoGraphs;
    let inputs = vec![None, Some(TypeInfo { elem: None, shape: None }), None];
    let mut ctx = InferenceContext::new(&node, inputs, Vec::new(), Vec::new(), &mut graphs);
    assert_eq!(message(ctx.input_shape(0)), "Input 0 is null in node Op[dom] (n1).");
    assert_eq!(
        message(ctx.input_shape(1)),
        "Input 1 must have a non null shape in node Op[dom] (n1)."
    );
    assert_eq!(message(ctx.input_elem(1)), "Element type of input 1 unknown");
    assert_eq!(ctx.table_tensor(0), None);
    assert_eq!(message(ctx.required_int("f")), "Required attribute 'f' must be an integer");
    assert_eq!(
        message(ctx.elem_from_attribute("f", 0, None)),
        "Attribute f should be of integer type and specify a type in node Op[dom] (n1)."
    );
    assert!(ctx.elem_from_attribute("to", 0, Some(DataType::F32)).is_ok());
    let shown = format!("{ctx:?}");
    assert!(shown.starts_with("InferenceContext"), "{shown}");
    assert_eq!(ctx.into_outputs()[0].elem, Some(DataType::F32));
}

/// An output past the node's is not written, whatever the function sets on it; the first `n` inputs have shapes only
/// when the node has `n` inputs.
#[test]
fn the_context_writes_no_output_past_the_node_and_counts_its_inputs() {
    use crate::tensor::Dim;
    let node = node();
    let mut graphs = NoGraphs;
    let shaped = Some(TypeInfo { elem: Some(DataType::F32), shape: Some(vec![Dim::Value(2)]) });
    let inputs = vec![shaped.clone(), shaped, None];
    let mut ctx = InferenceContext::new(&node, inputs, Vec::new(), Vec::new(), &mut graphs);
    assert!(ctx.has_n_input_shapes(2));
    assert!(!ctx.has_n_input_shapes(4));
    assert!(ctx.set_elem(5, DataType::I64).is_ok());
    ctx.propagate_shape(0, 5);
    ctx.set_shape(5, vec![Dim::Value(3)]);
    let outputs = ctx.into_outputs();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0], TypeInfo::default());
}
