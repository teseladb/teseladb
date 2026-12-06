//! The `graph` executor (026 T309, FR-016, FR-118, FR-120): the model file read, checked against its descriptor,
//! prepared for the node's CPU and lent to the jobs, and a descriptor of a later operator set refused with what the
//! node is missing.

use teseladb_infer::exec::{Arena, Budget, Job, NoDeadline, NotCancelled, Sequential};
use teseladb_infer::model::section::{read_section, write_section};
use teseladb_infer::plan::cpu_adjust::CpuTarget;
use teseladb_infer::plan::memory_plan::PlanCache;
use teseladb_infer::plan::prepare::PrepareError;
use teseladb_infer::plan::validate::LoadError;
use teseladb_infer::schema::OPERATOR_SET_VERSION;
use teseladb_infer::tensor::DataType;

use super::{GraphModel, GraphModelError, graph_weights};
use crate::encoder::input::{GraphInput, Role, TokenInput, batch_tensors};
use crate::executor::{
    GRAPH_OPERATOR_SET, PARAM_INPUT_IDS, PARAM_MEMORY_BYTES, PARAM_OPERATOR_SET,
};
use crate::import::ImportOptions;
use crate::import::tests::onnx::{self, D, FLOAT, INT32, attr_int, floats, ints, node, value};
use crate::import::tests::{
    OPSET, VOCABULARY, WIDTH, embedding_graph, model_of, options, registry, run, table_values,
};
use crate::weights::descriptor::{Descriptor, Kind, ParamValue, Pooling};
use crate::weights::model_file::{ModelFile, ModelFileError};
use crate::weights::model_writer::{TensorData, WriteError, write_model};

fn cpu() -> CpuTarget {
    teseladb_infer_ops::cpu::detected_cpu()
}

fn imported(graph: &onnx::Graph, options: &ImportOptions) -> Vec<u8> {
    run(&model_of(graph), options).expect("the import").file
}

/// The model file `file` written again with descriptor `d`, graph section `section` and its tensors renamed by
/// `rename`.
fn rewrite(
    file: &ModelFile<'_>,
    d: &Descriptor<'_>,
    section: &[u8],
    rename: &[(&str, &str)],
) -> Result<Vec<u8>, WriteError> {
    let names: Vec<&str> = file
        .tensors()
        .iter()
        .map(|t| rename.iter().find(|(from, _)| *from == t.name()).map_or(t.name(), |(_, to)| *to))
        .collect();
    let tensors: Vec<TensorData<'_>> = file
        .tensors()
        .iter()
        .zip(&names)
        .map(|(t, name)| TensorData {
            name,
            dtype: t.dtype(),
            shape: t.shape().dims(),
            bytes: t.bytes(),
        })
        .collect();
    write_model(d, section, &tensors)
}

fn set(d: &mut Descriptor<'_>, key: &str, value: ParamValue<'static>) {
    let p = d.architecture.iter_mut().find(|p| p.key == key).expect("the parameter");
    p.value = value;
}

fn load_bytes(bytes: &[u8]) -> Result<(), GraphModelError> {
    let file = ModelFile::parse(bytes).expect("the model file");
    let weights = graph_weights(&file)?;
    GraphModel::load(&file, &weights, &registry(), cpu()).map(|_| ())
}

#[test]
fn the_binary_announces_the_operator_set_of_its_executor_of_graphs() {
    assert_eq!(GRAPH_OPERATOR_SET, OPERATOR_SET_VERSION);
}

#[test]
fn loads_prepares_and_runs_an_embedding_model() {
    let mut options = options(Kind::Embedding);
    options.query_prefix = "query: ".to_string();
    options.document_prefix = "passage: ".to_string();
    options.matryoshka_dimensions = vec![2, 4];
    options.normalize = true;
    let bytes = imported(&embedding_graph(), &options);
    let file = ModelFile::parse(&bytes).unwrap();
    let weights = graph_weights(&file).unwrap();
    for (i, w) in weights.iter().enumerate() {
        let t = file.tensor(&format!("graph/{i}")).unwrap();
        assert_eq!(w.data.as_ref(), t.bytes(), "weight {i} is borrowed from the file");
    }
    let model = GraphModel::load(&file, &weights, &registry(), cpu()).unwrap();
    let i64_input = |role| GraphInput { role, dtype: DataType::I64 };
    assert_eq!(model.inputs(), [i64_input(TokenInput::Ids), i64_input(TokenInput::Mask)]);
    assert_eq!(
        (model.kind(), model.pooling(), model.normalize()),
        (Kind::Embedding, Pooling::Mean, true)
    );
    assert_eq!(model.dimensions(), WIDTH as u32);
    assert_eq!(model.matryoshka_dimensions(), [2, 4]);
    assert_eq!(model.padding_token(), 0);
    assert_eq!(model.prefixes().of(Role::Query), "query: ");
    assert_eq!(model.prefixes().of(Role::Document), "passage: ");
    let bound =
        file.descriptor().parameter(PARAM_MEMORY_BYTES).and_then(ParamValue::as_uint).unwrap();
    assert!(model.prepared().memory_bytes() as u64 <= bound);
    assert_eq!(model.prepared().cpu(), cpu());

    // The jobs get the prepared model: a batch of two texts runs through it.
    let mut arena = Arena::new(1 << 24);
    let texts: [&[u32]; 2] = [&[1, 7, 8, 2], &[1, 9, 2]];
    let inputs =
        batch_tensors(model.inputs(), &texts, 16, model.padding_token(), arena.memory()).unwrap();
    let executor = model.executor();
    let mut plans = PlanCache::new();
    let mut budget = Budget::new(&NoDeadline, &NotCancelled);
    let outputs = executor
        .execute(Job {
            inputs: &inputs,
            arena: &mut arena,
            plans: &mut plans,
            budget: &mut budget,
            parallel: &Sequential,
            l2_cache_size: 0,
        })
        .unwrap();
    assert_eq!(outputs[model.output()].shape().dims(), [2, 16, WIDTH as usize]);
    for t in outputs.into_iter().chain(inputs) {
        t.release(arena.memory());
    }
    assert!(arena.is_idle());
}

/// A graph with `int32` token inputs and token types: the rows of the table plus those of a table of token types,
/// masked.
pub(crate) fn typed_graph() -> onnx::Graph {
    let types: Vec<f32> = (0..2 * WIDTH).map(|i| i as f32 / 8.0).collect();
    let int32 = |name| value(name, INT32, &[D::P("batch"), D::P("tokens")]);
    onnx::Graph {
        nodes: vec![
            node("Gather", "", "rows", &["table", "input_ids"], &["rows"], &[]),
            node("Gather", "", "types", &["type_table", "token_type_ids"], &["type_rows"], &[]),
            node("Add", "", "add", &["rows", "type_rows"], &["summed"], &[]),
            node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", "", "unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", "", "mul", &["summed", "mask3"], &["last_hidden_state"], &[]),
        ],
        initializers: vec![
            floats("table", &[VOCABULARY, WIDTH], &table_values()),
            floats("type_table", &[2, WIDTH], &types),
            ints("axes", &[1], &[-1]),
        ],
        inputs: vec![int32("input_ids"), int32("token_type_ids"), int32("attention_mask")],
        outputs: vec![value(
            "last_hidden_state",
            FLOAT,
            &[D::P("batch"), D::P("tokens"), D::V(WIDTH)],
        )],
    }
}

#[test]
fn reads_int32_inputs_and_the_token_types_in_the_order_of_the_graph() {
    let bytes = imported(&typed_graph(), &options(Kind::Embedding));
    let file = ModelFile::parse(&bytes).unwrap();
    let weights = graph_weights(&file).unwrap();
    let model = GraphModel::load(&file, &weights, &registry(), cpu()).unwrap();
    let i32_input = |role| GraphInput { role, dtype: DataType::I32 };
    assert_eq!(
        model.inputs(),
        [
            i32_input(TokenInput::Ids),
            i32_input(TokenInput::TokenTypes),
            i32_input(TokenInput::Mask)
        ]
    );
}

#[test]
fn refuses_inputs_and_outputs_that_do_not_match_the_descriptor() {
    let bytes = imported(&embedding_graph(), &options(Kind::Embedding));
    let file = ModelFile::parse(&bytes).unwrap();

    // An input the descriptor names that the graph does not have, and the graph's that it does not name.
    let mut d = file.descriptor().clone();
    set(&mut d, PARAM_INPUT_IDS, ParamValue::Text("ids"));
    let e = load_bytes(&rewrite(&file, &d, file.graph(), &[]).unwrap()).unwrap_err();
    assert!(
        matches!(&e, GraphModelError::Load(LoadError::UnnamedInput { name } | LoadError::MissingInput { name })
            if name == "ids" || name == "input_ids"),
        "{e}"
    );

    // An output of rank 3 where the kind of output, without pooling, takes rank 2.
    let mut d = file.descriptor().clone();
    d.pooling = Pooling::None;
    let e = load_bytes(&rewrite(&file, &d, file.graph(), &[]).unwrap()).unwrap_err();
    assert!(matches!(&e, GraphModelError::Load(LoadError::OutputType { .. })), "{e}");

    // A last dimension other than the descriptor's.
    let mut d = file.descriptor().clone();
    d.dimensions = 3;
    let e = load_bytes(&rewrite(&file, &d, file.graph(), &[]).unwrap()).unwrap_err();
    assert_eq!(
        e,
        GraphModelError::OutputDimension {
            output: "last_hidden_state".to_string(),
            actual: WIDTH as usize,
            expected: 3,
        }
    );
}

#[test]
fn refuses_a_model_that_takes_more_than_its_bound_once_prepared() {
    let bytes = imported(&embedding_graph(), &options(Kind::Embedding));
    let file = ModelFile::parse(&bytes).unwrap();
    let mut d = file.descriptor().clone();
    set(&mut d, PARAM_MEMORY_BYTES, ParamValue::UInt(1));
    let e = load_bytes(&rewrite(&file, &d, file.graph(), &[]).unwrap()).unwrap_err();
    assert!(
        matches!(e, GraphModelError::Prepare(PrepareError::OverBound { bound: 1, needed }) if needed > 1),
        "{e}"
    );
}

#[test]
fn the_weights_of_the_graph_go_by_their_index() {
    let bytes = imported(&embedding_graph(), &options(Kind::Embedding));
    let file = ModelFile::parse(&bytes).unwrap();
    let renamed =
        rewrite(&file, file.descriptor(), file.graph(), &[("graph/0", "graph/9")]).unwrap();
    let file = ModelFile::parse(&renamed).unwrap();
    assert_eq!(graph_weights(&file).unwrap_err(), GraphModelError::MissingWeight { index: 0 });
}

#[test]
fn a_descriptor_of_a_later_operator_set_is_refused_with_what_the_node_is_missing() {
    let bytes = imported(&embedding_graph(), &options(Kind::Embedding));
    let file = ModelFile::parse(&bytes).unwrap();
    let later = u64::from(GRAPH_OPERATOR_SET) + 1;
    let mut d = file.descriptor().clone();
    set(&mut d, PARAM_OPERATOR_SET, ParamValue::UInt(later));

    // Every operator of the graph is one this node runs: the sets are named.
    let e = rewrite(&file, &d, file.graph(), &[]).unwrap_err();
    assert_eq!(
        e,
        WriteError::Invalid(ModelFileError::OperatorSetTooNew {
            file: later,
            node: GRAPH_OPERATOR_SET,
            missing: Vec::new(),
        })
    );

    // A graph with an operator of a later set: the reason names it with its domain and opset.
    let tensors = file.tensors().iter().filter(|t| t.name().starts_with("graph/")).count();
    let mut model = read_section(file.graph(), tensors).unwrap();
    let product = model.graph.nodes.iter_mut().find(|n| n.op_type == "MatMul").unwrap();
    product.op_type = "FutureProduct".to_string();
    let section = write_section(&model).unwrap();
    let e = rewrite(&file, &d, &section, &[]).unwrap_err();
    let WriteError::Invalid(ModelFileError::OperatorSetTooNew { missing, .. }) = &e else {
        panic!("{e}");
    };
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("FutureProduct") && missing[0].contains(&OPSET.to_string()), "{e}");
    assert!(e.to_string().contains("FutureProduct"), "{e}");
}
