//! The check of a model file at load (026 FR-120, T269): every case of `contracts/graph-runtime.md` («Carga y
//! preparación en el nodo») that refuses a file, each with its reason, and a file that passes.
//!
//! The model of the tests is the smallest of the `graph` executor: two token inputs, `input_ids` and `attention_mask`
//! (`i64`, batch by tokens), each cast to `f32`, and their product as the output, with the types the inference gives.

use super::validate::{LoadError, ModelInterface, validate_model};
use crate::model::check::GraphLimits;
use crate::model::section::write_section;
use crate::model::{
    AttrValue, Attribute, Graph, GraphError, Initializer, Model, Node, Opset, Value, ValueType,
    Weight,
};
use crate::schema::SchemaError;
use crate::schema::operator_set::OPERATOR_SET_VERSION;
use crate::tensor::{DataType, Dim, SymbolicShape};

/// The standard opset of the test model.
const OPSET: i64 = 17;
/// The format's code of `f32`, the `to` of the casts.
const FLOAT_CODE: i64 = 1;

const INPUT_IDS: &str = "input_ids";
const ATTENTION_MASK: &str = "attention_mask";
const OUTPUT: &str = "out";

/// Indices of the values of the test model.
const IDS: u32 = 0;
const MASK: u32 = 1;
const IDS_F: u32 = 2;
const MASK_F: u32 = 3;
const OUT: u32 = 4;

const INTERFACE: ModelInterface<'static> = ModelInterface {
    inputs: &[INPUT_IDS, ATTENTION_MASK],
    output: OUTPUT,
    output_ranks: &[2],
    operator_set: OPERATOR_SET_VERSION,
};

fn batch_by_tokens() -> Vec<Dim> {
    vec![Dim::Param("batch".into()), Dim::Param("tokens".into())]
}

fn typed(name: &str, dtype: DataType, dims: Vec<Dim>) -> Value {
    let shape = SymbolicShape::new(dims).expect("a shape");
    Value { name: name.into(), ty: Some(ValueType { dtype, shape: Some(shape) }) }
}

fn node(name: &str, op: &str, inputs: &[u32], outputs: &[u32], attributes: Vec<Attribute>) -> Node {
    Node {
        name: name.into(),
        domain: String::new(),
        op_type: op.into(),
        overload: String::new(),
        version: OPSET,
        inputs: inputs.iter().map(|&i| Some(i)).collect(),
        outputs: outputs.iter().map(|&o| Some(o)).collect(),
        attributes,
    }
}

fn attr(name: &str, value: AttrValue) -> Attribute {
    Attribute { name: name.into(), value }
}

fn cast(name: &str, input: u32, output: u32) -> Node {
    node(name, "Cast", &[input], &[output], vec![attr("to", AttrValue::Int(FLOAT_CODE))])
}

fn model() -> Model {
    let graph = Graph {
        name: "main".into(),
        values: vec![
            typed(INPUT_IDS, DataType::I64, batch_by_tokens()),
            typed(ATTENTION_MASK, DataType::I64, batch_by_tokens()),
            typed("ids_f", DataType::F32, batch_by_tokens()),
            typed("mask_f", DataType::F32, batch_by_tokens()),
            typed(OUTPUT, DataType::F32, batch_by_tokens()),
        ],
        inputs: vec![IDS, MASK],
        outputs: vec![OUT],
        initializers: Vec::new(),
        nodes: vec![
            cast("cast_ids", IDS, IDS_F),
            cast("cast_mask", MASK, MASK_F),
            node("product", "Mul", &[IDS_F, MASK_F], &[OUT], Vec::new()),
        ],
    };
    Model {
        opsets: vec![Opset { domain: String::new(), version: OPSET }],
        graph,
        functions: Vec::new(),
    }
}

fn load(model: &Model, interface: &ModelInterface<'_>) -> Result<Model, LoadError> {
    let section = write_section(model).expect("a section");
    validate_model(&section, &[], interface, &GraphLimits::default())
}

fn refused(model: &Model) -> LoadError {
    load(model, &INTERFACE).expect_err("the file is refused")
}

/// The reason of a refusal names what it refuses.
fn names(e: &LoadError, what: &str) {
    assert!(e.to_string().contains(what), "«{e}» does not name {what}");
}

#[test]
fn a_file_that_passes_every_check_gives_its_model() {
    let m = model();
    assert_eq!(load(&m, &INTERFACE).expect("the file passes"), m);
}

#[test]
fn a_node_with_another_number_of_inputs_than_its_schema_is_refused() {
    let mut m = model();
    m.graph.nodes[2].inputs.push(Some(MASK_F));
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::Schema { node, error: SchemaError::Count { count: 3, .. } } if node == "product"),
        "{e:?}"
    );
    names(&e, "input size 3");
}

/// Found by the fuzzing of the executor (026 T332): a node of a variadic operator with an absent input passed the load
/// check, and every run of the model then failed in the kernel, which reads each input of the list.
#[test]
fn a_node_with_an_absent_input_in_its_variadic_list_is_refused() {
    for absent in [1, 2] {
        let mut m = model();
        let product = &mut m.graph.nodes[2];
        product.op_type = "Min".into();
        product.inputs = vec![Some(IDS_F), Some(MASK_F), Some(IDS_F)];
        product.inputs[absent] = None;
        let e = refused(&m);
        assert!(
            matches!(&e, LoadError::AbsentVariadicInput { node, index } if node == "product" && *index == absent),
            "{e:?}"
        );
        names(&e, &format!("input {absent}"));
    }
}

/// The types of a node's values are checked where the file keeps them: an absent optional input passes, and a value of
/// the main graph without a type passes that check and is refused by the comparison with the inference.
#[test]
fn absent_inputs_and_values_without_a_kept_type_are_not_checked() {
    let mut m = model();
    let product = &mut m.graph.nodes[2];
    product.op_type = "Clip".into();
    product.inputs = vec![Some(IDS_F), None, None];
    load(&m, &INTERFACE).expect("the file passes");
    m.graph.values[MASK_F as usize].ty = None;
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::StoredType { value, stored, .. }
            if value == "mask_f" && stored == "a value without a type"),
        "{e:?}"
    );
}

#[test]
fn a_node_reading_a_type_its_schema_does_not_allow_is_refused() {
    let mut m = model();
    m.graph.nodes[1] = node("root", "Sqrt", &[MASK], &[MASK_F], Vec::new());
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::ValueType { node, value, actual: DataType::I64, .. }
            if node == "root" && value == ATTENTION_MASK),
        "{e:?}"
    );
    names(&e, "tensor(int64)");
}

#[test]
fn a_type_parameter_bound_to_two_types_is_refused() {
    let mut m = model();
    m.graph.nodes[2] = node("product", "Mul", &[IDS_F, MASK], &[OUT], Vec::new());
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::TypeParameter { node, param, first: DataType::F32, second: DataType::I64, .. }
            if node == "product" && param == "T"),
        "{e:?}"
    );
}

#[test]
fn a_node_with_an_attribute_its_schema_does_not_have_is_refused() {
    let mut m = model();
    m.graph.nodes[0].attributes.push(attr("alpha", AttrValue::Float(1.0)));
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::Schema { error: SchemaError::UnknownAttribute { name, .. }, .. } if name == "alpha"),
        "{e:?}"
    );
    names(&e, "alpha");
}

#[test]
fn a_node_with_an_attribute_of_another_type_is_refused() {
    let mut m = model();
    m.graph.nodes[0].attributes = vec![attr("to", AttrValue::Float(1.0))];
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::Schema { error: SchemaError::AttributeType { .. }, .. }),
        "{e:?}"
    );
    names(&e, "cast_ids");
}

#[test]
fn a_kept_shape_the_inference_contradicts_is_refused() {
    let mut m = model();
    let mut dims = batch_by_tokens();
    dims.push(Dim::Value(1));
    m.graph.values[OUT as usize] = typed(OUTPUT, DataType::F32, dims);
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::Inference(i) if i.op_type == "Mul" && i.message.contains("differ in rank")),
        "{e:?}"
    );
    names(&e, "[ShapeInferenceError]");
}

/// Found by the 24-hour fuzzing of the executor (026 T376, seed 14429336851498781420): a kept shape may fix a dimension
/// the inference names, and the inference keeps the fixed one. A fixed size whose bytes pass the address space then
/// passed the load check, and every run of the model failed in its plan of memory.
#[test]
fn a_kept_shape_whose_fixed_dimensions_pass_the_address_space_is_refused() {
    let past = usize::MAX / 2;
    for (v, name) in [(IDS_F, "ids_f"), (OUT, OUTPUT)] {
        let mut m = model();
        let dims = vec![Dim::Param("batch".into()), Dim::Value(past)];
        m.graph.values[v as usize] = typed(name, DataType::F32, dims);
        if v == IDS_F {
            m.graph.values[OUT as usize] =
                typed(OUTPUT, DataType::F32, vec![Dim::Param("batch".into()), Dim::Value(past)]);
        }
        let e = refused(&m);
        assert!(matches!(&e, LoadError::ValueBytes { value } if value == name), "{e:?}");
        names(&e, name);
    }
}

/// The largest fixed size that fits passes: the batch's dimensions are bounded at run time by the memory of the job.
#[test]
fn a_kept_shape_whose_fixed_dimensions_fit_the_address_space_passes() {
    let mut m = model();
    let dims = vec![Dim::Param("batch".into()), Dim::Value(isize::MAX as usize / 4)];
    m.graph.values[OUT as usize] = typed(OUTPUT, DataType::F32, dims);
    assert_eq!(load(&m, &INTERFACE).expect("the file passes"), m);
}

#[test]
fn a_kept_type_less_than_the_inference_gives_is_refused() {
    let mut m = model();
    m.graph.values[IDS_F as usize].ty = Some(ValueType { dtype: DataType::F32, shape: None });
    let e = refused(&m);
    assert!(matches!(&e, LoadError::StoredType { value, .. } if value == "ids_f"), "{e:?}");
    names(&e, "[batch, tokens]");
}

#[test]
fn an_input_the_descriptor_does_not_name_is_refused() {
    let mut m = model();
    m.graph.values.push(typed("token_type_ids", DataType::I64, batch_by_tokens()));
    m.graph.inputs.push(5);
    let e = refused(&m);
    assert!(matches!(&e, LoadError::UnnamedInput { name } if name == "token_type_ids"), "{e:?}");
    names(&e, "token_type_ids");
}

#[test]
fn an_input_the_descriptor_names_and_the_graph_lacks_is_refused() {
    let interface =
        ModelInterface { inputs: &[INPUT_IDS, ATTENTION_MASK, "token_type_ids"], ..INTERFACE };
    let e = load(&model(), &interface).expect_err("refused");
    assert!(matches!(&e, LoadError::MissingInput { name } if name == "token_type_ids"), "{e:?}");
    names(&e, "token_type_ids");
}

#[test]
fn an_input_of_another_type_than_a_token_tensor_is_refused() {
    let mut m = model();
    m.graph.values[IDS as usize] = typed(INPUT_IDS, DataType::F32, batch_by_tokens());
    let e = refused(&m);
    assert!(matches!(&e, LoadError::InputType { name, .. } if name == INPUT_IDS), "{e:?}");
    names(&e, "tensor(float)");
}

#[test]
fn an_input_of_another_rank_than_a_token_tensor_is_refused() {
    let mut m = model();
    m.graph.values[IDS as usize] =
        typed(INPUT_IDS, DataType::I64, vec![Dim::Param("tokens".into())]);
    m.graph.values[IDS_F as usize] =
        typed("ids_f", DataType::F32, vec![Dim::Param("tokens".into())]);
    let e = refused(&m);
    assert!(matches!(&e, LoadError::InputType { name, .. } if name == INPUT_IDS), "{e:?}");
    names(&e, "[tokens]");
}

#[test]
fn an_output_the_descriptor_does_not_name_is_refused() {
    let mut m = model();
    m.graph.outputs.push(MASK_F);
    let e = refused(&m);
    assert!(matches!(&e, LoadError::UnnamedOutput { name } if name == "mask_f"), "{e:?}");
    names(&e, "mask_f");
}

#[test]
fn an_output_the_descriptor_names_and_the_graph_lacks_is_refused() {
    let interface = ModelInterface { output: "pooled", ..INTERFACE };
    let e = load(&model(), &interface).expect_err("refused");
    assert!(matches!(&e, LoadError::MissingOutput { name } if name == "pooled"), "{e:?}");
}

#[test]
fn an_output_of_another_rank_than_its_kind_of_output_is_refused() {
    let interface = ModelInterface { output_ranks: &[3], ..INTERFACE };
    let e = load(&model(), &interface).expect_err("refused");
    assert!(matches!(&e, LoadError::OutputType { name, .. } if name == OUTPUT), "{e:?}");
    names(&e, "[batch, tokens]");
}

#[test]
fn an_output_of_another_type_than_f32_is_refused() {
    let mut m = model();
    m.graph.nodes[0].attributes = vec![attr("to", AttrValue::Int(11))];
    m.graph.nodes[1].attributes = vec![attr("to", AttrValue::Int(11))];
    for v in [IDS_F, MASK_F, OUT] {
        let name = m.graph.values[v as usize].name.clone();
        m.graph.values[v as usize] = typed(&name, DataType::F64, batch_by_tokens());
    }
    let e = refused(&m);
    assert!(matches!(&e, LoadError::OutputType { name, .. } if name == OUTPUT), "{e:?}");
    names(&e, "tensor(double)");
}

#[test]
fn an_operator_outside_the_binary_is_refused_with_its_domain_name_and_version() {
    let mut m = model();
    m.graph.nodes[2].op_type = "Frobnicate".into();
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::Schema { error: SchemaError::NotFound { name, version: OPSET, .. }, .. }
            if name == "Frobnicate"),
        "{e:?}"
    );
    names(&e, "Frobnicate");
}

#[test]
fn an_opset_outside_the_binary_is_refused() {
    let mut m = model();
    m.opsets[0].version = 27;
    for n in &mut m.graph.nodes {
        n.version = 27;
    }
    let e = refused(&m);
    assert!(matches!(&e, LoadError::Opset { version: 27, .. }), "{e:?}");
    names(&e, "27");
}

#[test]
fn a_node_of_another_opset_than_its_domain_is_refused() {
    let mut m = model();
    m.graph.nodes[2].version = 13;
    let e = refused(&m);
    assert!(
        matches!(&e, LoadError::NodeVersion { node, version: 13, opset: OPSET } if node == "product"),
        "{e:?}"
    );
}

#[test]
fn a_set_of_operators_newer_than_the_binary_is_refused() {
    let interface = ModelInterface { operator_set: OPERATOR_SET_VERSION + 1, ..INTERFACE };
    let e = load(&model(), &interface).expect_err("refused");
    assert!(
        matches!(e, LoadError::OperatorSetTooNew { model, binary: OPERATOR_SET_VERSION }
            if model == OPERATOR_SET_VERSION + 1),
        "{e:?}"
    );
}

#[test]
fn a_set_of_operators_below_the_one_the_graph_needs_is_refused() {
    let interface = ModelInterface { operator_set: 0, ..INTERFACE };
    let e = load(&model(), &interface).expect_err("refused");
    assert!(matches!(e, LoadError::OperatorSetBelowGraph { declared: 0, needed: 1 }), "{e:?}");
}

#[test]
fn a_section_cut_short_is_refused() {
    let section = write_section(&model()).expect("a section");
    let cut = &section[..section.len() - 3];
    let e = validate_model(cut, &[], &INTERFACE, &GraphLimits::default()).expect_err("refused");
    assert_eq!(e, LoadError::Graph(GraphError::SectionTruncated));
}

#[test]
fn counts_the_section_does_not_hold_are_refused_without_reserving_for_them() {
    // Opsets, then values of the main graph, counted as `u32::MAX` with no bytes after the count: reserving for
    // either would ask for gigabytes.
    let mut opsets = 1u32.to_le_bytes().to_vec();
    opsets.extend(u32::MAX.to_le_bytes());
    let mut values = 1u32.to_le_bytes().to_vec();
    values.extend(0u32.to_le_bytes());
    values.extend(0u32.to_le_bytes());
    values.extend(u32::MAX.to_le_bytes());
    for section in [opsets, values] {
        let e = validate_model(&section, &[], &INTERFACE, &GraphLimits::default())
            .expect_err("refused");
        assert_eq!(e, LoadError::Graph(GraphError::SectionTruncated));
    }
}

/// The test model with a weight `w` of `f32` and dimensions `dims`, which no node reads.
fn with_weight() -> Model {
    let mut m = model();
    m.graph.values.push(typed("w", DataType::F32, vec![Dim::Value(4)]));
    m.graph.initializers.push(Initializer { value: 5, tensor: 0 });
    m
}

fn weight(dims: Vec<usize>, bytes: usize) -> Weight<'static> {
    Weight { name: "w".into(), dtype: DataType::F32, dims, data: vec![0u8; bytes].into() }
}

#[test]
fn a_weight_with_the_bytes_of_its_type_and_dimensions_passes() {
    let section = write_section(&with_weight()).expect("a section");
    let weights = [weight(vec![4], 16)];
    assert!(validate_model(&section, &weights, &INTERFACE, &GraphLimits::default()).is_ok());
}

#[test]
fn a_weight_declaring_more_elements_than_its_bytes_is_refused() {
    let section = write_section(&with_weight()).expect("a section");
    let weights = [weight(vec![4], 8)];
    let e = validate_model(&section, &weights, &INTERFACE, &GraphLimits::default())
        .expect_err("refused");
    assert_eq!(e, LoadError::WeightLength { index: 0, expected: Some(16), actual: 8 });
    // Dimensions whose product passes the address space are refused without reserving anything.
    let weights = [weight(vec![1 << 40, 1 << 40], 8)];
    let e = validate_model(&section, &weights, &INTERFACE, &GraphLimits::default())
        .expect_err("refused");
    assert_eq!(e, LoadError::WeightLength { index: 0, expected: None, actual: 8 });
}

#[test]
fn a_weight_outside_the_table_of_tensors_is_refused() {
    let section = write_section(&with_weight()).expect("a section");
    let e =
        validate_model(&section, &[], &INTERFACE, &GraphLimits::default()).expect_err("refused");
    assert!(
        matches!(e, LoadError::Graph(GraphError::WeightOutOfTable { index: 0, count: 0, .. })),
        "{e:?}"
    );
}
