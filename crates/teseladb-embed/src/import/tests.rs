//! Tests of the importer's pipeline (026 T299, FR-089, FR-125; `contracts/onnx-import.md`): its ten steps in order,
//! the same bytes in two runs, the 16-bit floats converted, the inputs and the output against each kind of output,
//! the inference that replaces a declared shape it contradicts, the expansion of functions, the quantization and the
//! memory bound the descriptor declares. The rejections of the contract's table are in [`rejections`].

mod graph_tokenizer;
mod listed_convert;
pub(crate) mod onnx;
mod rejections;
pub(crate) mod sparse_tables;
mod static_import;
mod tokenizer_config;

use std::borrow::Cow;

use teseladb_infer::exec::KernelRegistry;
use teseladb_infer::model::check::GraphLimits;
use teseladb_infer::model::section::read_section;
use teseladb_infer::model::{Model, Weight};
use teseladb_infer::onnx::NoExternalFiles;
use teseladb_infer::plan::memory_bound::memory_bound;
use teseladb_infer::plan::validate::{ModelInterface, validate_model};
use teseladb_infer::tensor::DataType;

use self::onnx::{D, FLOAT, INT64, attr_int, attr_ints, floats, ints, node, value};
use super::halfs::{bf16_to_f32, f16_to_f32};
use super::{
    ImportError, ImportOptions, ImportTokenizer, Imported, Quantize, Step, import_onnx,
    read_query_weights,
};
use crate::executor::{
    GRAPH_NAME, GRAPH_OPERATOR_SET, GRAPH_WEIGHT_PREFIX, PADDING_RIGHT, PARAM_ATTENTION_MASK,
    PARAM_INPUT_IDS, PARAM_MEMORY_BYTES, PARAM_OPERATOR_SET, PARAM_OUTPUT, PARAM_PADDING_TOKEN,
    PARAM_SCORE_ACTIVATION, PARAM_TOKEN_TYPE_IDS, TENSOR_ADDED_TOKENS, TENSOR_VOCABULARY,
};
use crate::tokenizer::graph_settings::{GraphTokenizerSettings, ModelSettings, PostSettings};
use crate::tokenizer::normalize::BertNormalizer;
use crate::tokenizer::settings::{Common, TokenizerSettings};
use crate::weights::descriptor::{Kind, Level, ParamValue, Pooling, TokenizerKind};
use crate::weights::format::DType;
use crate::weights::model_file::ModelFile;
use crate::weights::model_writer::TensorData;

/// Tokens of the vocabulary of the test tokenizer.
pub(crate) const VOCABULARY: i64 = 100;
/// Width of the test table.
pub(crate) const WIDTH: i64 = 4;
/// The standard opset of the test graphs.
pub(crate) const OPSET: i64 = 17;

/// A tokenizer for the tests: a start token, one token per byte of the text and an end token.
pub(crate) struct TestTokenizer {
    pub(crate) size: usize,
}

impl ImportTokenizer for TestTokenizer {
    fn kind(&self) -> TokenizerKind {
        TokenizerKind::WordPiece
    }

    fn version(&self) -> u32 {
        1
    }

    fn vocabulary(&self) -> &[u8] {
        b"test vocabulary"
    }

    fn vocabulary_size(&self) -> usize {
        self.size
    }

    fn padding_token(&self) -> u32 {
        0
    }

    fn encode(&self, text: &str, max_tokens: usize) -> Vec<u32> {
        let mut ids = vec![1];
        ids.extend(text.bytes().map(|b| 4 + u32::from(b) % 90));
        ids.push(2);
        ids.truncate(max_tokens);
        ids
    }

    fn settings(&self) -> GraphTokenizerSettings<'_> {
        test_settings()
    }

    fn tensors(&self) -> Vec<TensorData<'_>> {
        vec![TensorData {
            name: TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &NO_ADDED_SHAPE,
            bytes: &NO_ADDED,
        }]
    }
}

/// An empty list of added tokens: its count, 0.
const NO_ADDED: [u8; 4] = [0; 4];
const NO_ADDED_SHAPE: [u64; 1] = [NO_ADDED.len() as u64];

/// The settings of the test tokenizer: a WordPiece one between a start and an end token.
pub(super) fn test_settings() -> GraphTokenizerSettings<'static> {
    GraphTokenizerSettings {
        model: ModelSettings::Static(TokenizerSettings::WordPiece {
            common: Common { unknown_id: 3, chars_per_token: 0, drop_unknown: false },
            normalizer: BertNormalizer::BERT,
            continuation_prefix: "##",
            max_word_chars: 100,
        }),
        post: PostSettings {
            cls_id: Some(1),
            sep_id: Some(2),
            pad_id: 0,
            pair_template: "CLS A SEP B:1 SEP:1",
            max_tokens: 0,
            padding_side: PADDING_RIGHT,
        },
    }
}

pub(crate) fn registry() -> KernelRegistry {
    teseladb_infer_ops::cpu_kernels().expect("the kernels of the binary")
}

pub(crate) fn options(kind: Kind) -> ImportOptions {
    ImportOptions::new("acme/test-model", "Apache-2.0", kind)
}

pub(crate) fn run(bytes: &[u8], options: &ImportOptions) -> Result<Imported, ImportError> {
    import_onnx(bytes, &NoExternalFiles, &TestTokenizer { size: 100 }, options, &registry())
}

pub(crate) fn token_input(name: &str) -> Vec<u8> {
    value(name, INT64, &[D::P("batch"), D::P("tokens")])
}

/// The table of the tests, `[VOCABULARY, WIDTH]`.
pub(crate) fn table_values() -> Vec<f32> {
    (0..VOCABULARY * WIDTH).map(|i| ((i % 17) as f32 - 8.0) / 16.0).collect()
}

/// A token embedding: the rows of the table masked by the attention mask, then a product by a square weight.
pub(crate) fn embedding_graph() -> onnx::Graph {
    let square: Vec<f32> = (0..WIDTH * WIDTH).map(|i| (i % 5) as f32 / 4.0 - 0.5).collect();
    onnx::Graph {
        nodes: vec![
            node("Gather", "", "gather", &["table", "input_ids"], &["rows"], &[]),
            node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", "", "unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", "", "mul", &["rows", "mask3"], &["masked"], &[]),
            node("MatMul", "", "mm", &["masked", "square"], &["last_hidden_state"], &[]),
        ],
        initializers: vec![
            floats("table", &[VOCABULARY, WIDTH], &table_values()),
            ints("axes", &[1], &[-1]),
            floats("square", &[WIDTH, WIDTH], &square),
        ],
        inputs: vec![token_input("input_ids"), token_input("attention_mask")],
        outputs: vec![value(
            "last_hidden_state",
            FLOAT,
            &[D::P("batch"), D::P("tokens"), D::V(WIDTH)],
        )],
    }
}

pub(crate) fn model_of(graph: &onnx::Graph) -> Vec<u8> {
    onnx::model(&[("", OPSET)], graph, &[])
}

/// The weights of a model file as the graph refers to them, and its section read back.
fn read_back(file: &ModelFile<'_>) -> (Model, Vec<Weight<'static>>) {
    let weights: Vec<Weight<'static>> = file
        .tensors()
        .iter()
        .filter(|t| t.name().starts_with(GRAPH_WEIGHT_PREFIX))
        .map(|t| Weight {
            name: t.name().to_string(),
            dtype: data_type(t.dtype()),
            dims: t.shape().dims().iter().map(|&d| d as usize).collect(),
            data: Cow::Owned(t.bytes().to_vec()),
        })
        .collect();
    let model = read_section(file.graph(), weights.len()).expect("the graph section");
    (model, weights)
}

fn data_type(t: DType) -> DataType {
    match t {
        DType::Bool => DataType::Bool,
        DType::I8 => DataType::I8,
        DType::U8 => DataType::U8,
        DType::I16 => DataType::I16,
        DType::U16 => DataType::U16,
        DType::I32 => DataType::I32,
        DType::U32 => DataType::U32,
        DType::I64 => DataType::I64,
        DType::U64 => DataType::U64,
        DType::F32 => DataType::F32,
        DType::F64 => DataType::F64,
    }
}

fn uint(file: &ModelFile<'_>, key: &str) -> Option<u64> {
    file.descriptor().parameter(key).and_then(ParamValue::as_uint)
}

fn text<'f>(file: &'f ModelFile<'_>, key: &str) -> Option<&'f str> {
    file.descriptor().parameter(key).and_then(ParamValue::as_text)
}

#[test]
fn runs_the_ten_steps_of_the_contract_in_order() {
    let mut options = options(Kind::Embedding);
    options.quantize = Quantize::Dynamic;
    let imported = run(&model_of(&embedding_graph()), &options).unwrap();
    assert_eq!(
        imported.steps,
        [
            Step::Read,
            Step::Scope,
            Step::ConvertTypes,
            Step::ExpandFunctions,
            Step::InferTypes,
            // The original quantizes the graph as read and optimizes the quantized one when a session loads it.
            Step::Quantize,
            Step::Optimize,
            Step::Descriptor,
            Step::SelfTest,
            Step::Write,
        ]
    );
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(file.digest(), &imported.sha256);
    let d = file.descriptor();
    assert_eq!((d.level, d.kind, d.executor), (Level::Encoder, Kind::Embedding, GRAPH_NAME));
    assert_eq!(d.dimensions, WIDTH as u32);
    assert_eq!(d.name, "acme/test-model");
    assert_eq!(d.license, "Apache-2.0");
    assert!(d.origin.starts_with("sha256:"));
    // The weights of 8 bits are in the file: the dynamic quantization ran.
    assert!(file.tensors().iter().any(|t| t.dtype() == DType::I8 || t.dtype() == DType::U8));
    assert_eq!(file.tensors().last().map(|t| t.name()), Some(TENSOR_VOCABULARY));
}

#[test]
fn without_quantization_the_graph_keeps_its_types_and_skips_step_six() {
    let imported = run(&model_of(&embedding_graph()), &options(Kind::Embedding)).unwrap();
    assert!(!imported.steps.contains(&Step::Quantize));
    assert_eq!(imported.steps.len(), 9);
    let file = ModelFile::parse(&imported.file).unwrap();
    let graph: Vec<DType> = file
        .tensors()
        .iter()
        .filter(|t| t.name().starts_with(GRAPH_WEIGHT_PREFIX))
        .map(|t| t.dtype())
        .collect();
    assert!(graph.contains(&DType::F32));
    assert!(!graph.contains(&DType::I8) && !graph.contains(&DType::U8));
}

#[test]
fn the_same_model_and_options_give_the_same_bytes() {
    for quantize in [Quantize::None, Quantize::Dynamic] {
        let mut options = options(Kind::Embedding);
        options.quantize = quantize;
        let bytes = model_of(&embedding_graph());
        let first = run(&bytes, &options).unwrap();
        let second = run(&bytes.clone(), &options.clone()).unwrap();
        assert_eq!(first.file, second.file);
        assert_eq!(first.sha256, second.sha256);
        assert_eq!(first.memory_bytes, second.memory_bytes);
    }
}

#[test]
fn the_descriptor_carries_the_architecture_of_the_graph_executor() {
    let imported = run(&model_of(&embedding_graph()), &options(Kind::Embedding)).unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(text(&file, PARAM_INPUT_IDS), Some("input_ids"));
    assert_eq!(text(&file, PARAM_ATTENTION_MASK), Some("attention_mask"));
    assert_eq!(text(&file, PARAM_OUTPUT), Some("last_hidden_state"));
    assert_eq!(text(&file, PARAM_TOKEN_TYPE_IDS), None);
    assert_eq!(text(&file, PARAM_SCORE_ACTIVATION), None);
    assert_eq!(uint(&file, PARAM_PADDING_TOKEN), Some(0));
    assert_eq!(uint(&file, PARAM_OPERATOR_SET), Some(u64::from(GRAPH_OPERATOR_SET)));
    assert_eq!(file.descriptor().tokenizer, TokenizerKind::WordPiece);
    assert_eq!(file.descriptor().pooling, Pooling::Mean);
}

#[test]
fn declares_the_memory_bound_of_the_prepared_model_and_passes_the_load_check() {
    for quantize in [Quantize::None, Quantize::Dynamic] {
        let mut options = options(Kind::Embedding);
        options.quantize = quantize;
        let imported = run(&model_of(&embedding_graph()), &options).unwrap();
        let file = ModelFile::parse(&imported.file).unwrap();
        assert_eq!(uint(&file, PARAM_MEMORY_BYTES), Some(imported.memory_bytes));
        let (model, weights) = read_back(&file);
        let bound = memory_bound(&model, &weights, &registry()).unwrap();
        assert_eq!(bound as u64, imported.memory_bytes);
        assert!(imported.memory_bytes > 0);
        let inputs = ["input_ids", "attention_mask"];
        let interface = ModelInterface {
            inputs: &inputs,
            output: "last_hidden_state",
            output_ranks: &[3],
            operator_set: GRAPH_OPERATOR_SET,
        };
        validate_model(file.graph(), &weights, &interface, &GraphLimits::default()).unwrap();
    }
}

#[test]
fn converts_the_16_bit_floats_to_float32() {
    assert_eq!(f16_to_f32(0x3c00), 1.0);
    assert_eq!(f16_to_f32(0xc000), -2.0);
    assert_eq!(f16_to_f32(0x7bff), 65504.0);
    assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
    assert_eq!(f16_to_f32(0x8000).to_bits(), 0x8000_0000);
    assert!(f16_to_f32(0x7c00).is_infinite());
    assert!(f16_to_f32(0x7e00).is_nan());
    assert_eq!(bf16_to_f32(0x3f80), 1.0);
    assert_eq!(bf16_to_f32(0xbf00), -0.5);

    // A table of binary16, a weight of bfloat16 and Cast nodes to binary16: the file has only float32.
    let halfs: [u16; 5] = [0x3c00, 0xc000, 0x7bff, 0x0001, 0x3555];
    let table: Vec<u8> =
        (0..VOCABULARY * WIDTH).flat_map(|i| halfs[(i % 5) as usize].to_le_bytes()).collect();
    let brains: [u16; 3] = [0x3f80, 0xbf00, 0x4040];
    let square: Vec<u8> =
        (0..WIDTH * WIDTH).flat_map(|i| brains[(i % 3) as usize].to_le_bytes()).collect();
    let mut g = embedding_graph();
    g.initializers[0] = onnx::tensor("table", onnx::FLOAT16, &[VOCABULARY, WIDTH], &table);
    g.initializers[2] = onnx::tensor("square", onnx::BFLOAT16, &[WIDTH, WIDTH], &square);
    g.nodes[1] =
        node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", onnx::FLOAT16)]);
    // The product of binary16 rows and a bfloat16 weight is only well typed once both are float32.
    g.nodes[4] = node("MatMul", "", "mm", &["masked", "square"], &["product"], &[]);
    g.nodes.push(node(
        "Cast",
        "",
        "back",
        &["product"],
        &["last_hidden_state"],
        &[attr_int("to", FLOAT)],
    ));
    let imported = run(&model_of(&g), &options(Kind::Embedding)).unwrap();
    assert!(imported.warnings.iter().any(|w| w.contains("16-bit")));
    let file = ModelFile::parse(&imported.file).unwrap();
    let rows = file
        .tensors()
        .iter()
        .find(|t| t.shape().dims() == [VOCABULARY as u64, WIDTH as u64])
        .expect("the table");
    assert_eq!(rows.dtype(), DType::F32);
    let (elements, rest) = rows.bytes().as_chunks::<4>();
    assert!(rest.is_empty());
    let got: Vec<f32> = elements.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let want: Vec<f32> =
        (0..VOCABULARY * WIDTH).map(|i| f16_to_f32(halfs[(i % 5) as usize])).collect();
    assert_eq!(got, want);
    assert!(file.tensors().iter().all(|t| t.dtype() != DType::U16 && t.dtype() != DType::I16));
}

#[test]
fn a_declared_shape_the_inference_contradicts_is_replaced_with_a_warning() {
    let mut g = embedding_graph();
    g.outputs = vec![value("last_hidden_state", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(7)])];
    let imported = run(&model_of(&g), &options(Kind::Embedding)).unwrap();
    assert!(
        imported
            .warnings
            .iter()
            .any(|w| w.contains("last_hidden_state") && w.contains('7') && w.contains("replaced")),
        "{:?}",
        imported.warnings
    );
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(file.descriptor().dimensions, WIDTH as u32);
}

#[test]
fn expands_the_functions_of_the_model() {
    let mut g = embedding_graph();
    g.nodes[3] = node("Twice", "local.functions", "twice", &["rows"], &["masked"], &[]);
    let twice = onnx::function(
        "Twice",
        "local.functions",
        &["x"],
        &["y"],
        &[node("Add", "", "add", &["x", "x"], &["y"], &[])],
        &[("", OPSET)],
    );
    let bytes = onnx::model(&[("", OPSET), ("local.functions", 1)], &g, &[twice]);
    let imported = run(&bytes, &options(Kind::Embedding)).unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    let (model, _) = read_back(&file);
    assert!(model.graph.nodes.iter().all(|n| n.op_type != "Twice"));
    assert!(model.functions.is_empty());
}

/// The Constant nodes of a function's body become weights when the body is expanded, as the original's inlining makes
/// them initializers: the executor has no Constant kernel.
#[test]
fn the_constants_of_an_expanded_function_become_weights() {
    let mut g = embedding_graph();
    g.nodes[2] = node("Unsq", "local.functions", "unsq", &["maskf"], &["mask3"], &[]);
    let unsq = onnx::function(
        "Unsq",
        "local.functions",
        &["x"],
        &["y"],
        &[
            node("Constant", "", "k", &[], &["axes_k"], &[attr_ints("value_ints", &[-1])]),
            node("Unsqueeze", "", "u", &["x", "axes_k"], &["y"], &[]),
        ],
        &[("", OPSET)],
    );
    let bytes = onnx::model(&[("", OPSET), ("local.functions", 1)], &g, &[unsq]);
    let imported = run(&bytes, &options(Kind::Embedding)).unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    let (model, _) = read_back(&file);
    let ops: Vec<&str> = model.graph.nodes.iter().map(|n| n.op_type.as_str()).collect();
    assert!(!ops.contains(&"Constant") && ops.contains(&"Unsqueeze"), "{ops:?}");
}

/// A cross encoder: the mean of the masked rows, then a product to one score.
pub(crate) fn cross_encoder_graph(scores: i64) -> onnx::Graph {
    let mut g = embedding_graph();
    g.nodes[4] = node(
        "ReduceMean",
        "",
        "mean",
        &["masked"],
        &["pooled"],
        &[attr_ints("axes", &[1]), attr_int("keepdims", 0)],
    );
    g.nodes.push(node("MatMul", "", "score", &["pooled", "head"], &["logits"], &[]));
    g.initializers[2] = floats("head", &[WIDTH, scores], &vec![0.25; (WIDTH * scores) as usize]);
    g.outputs = vec![value("logits", FLOAT, &[D::P("batch"), D::V(scores)])];
    g
}

#[test]
fn checks_the_inputs_and_the_output_against_each_kind_of_output() {
    // A cross encoder gives one score per pair.
    let mut cross = options(Kind::CrossEncoder);
    cross.score_activation = super::ScoreActivation::Sigmoid;
    let imported = run(&model_of(&cross_encoder_graph(1)), &cross).unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(text(&file, PARAM_OUTPUT), Some("logits"));
    assert_eq!(text(&file, PARAM_SCORE_ACTIVATION), Some("sigmoid"));
    assert_eq!(file.descriptor().dimensions, 1);
    assert!(matches!(
        run(&model_of(&cross_encoder_graph(2)), &cross),
        Err(ImportError::OutputShape { name, .. }) if name == "logits"
    ));

    // A sparse model gives a weight per token and term of the vocabulary.
    let mut g = embedding_graph();
    g.nodes[4] = node("MatMul", "", "terms", &["masked", "head"], &["logits"], &[]);
    g.initializers[2] = floats("head", &[WIDTH, 8], &[0.5; 32]);
    g.outputs = vec![value("logits", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(8)])];
    let sparse = ImportOptions {
        query_weights: Some(read_query_weights(&sparse_tables::query_table(8)).unwrap()),
        ..options_with_pooling(Kind::Sparse, Pooling::None)
    };
    let imported = run(&model_of(&g), &sparse).unwrap();
    assert_eq!(ModelFile::parse(&imported.file).unwrap().descriptor().dimensions, 8);

    // An embedding without pooling gives one vector per text; with a pooling it needs one per token.
    let mut g = embedding_graph();
    g.nodes.push(node(
        "ReduceMean",
        "",
        "mean",
        &["last_hidden_state"],
        &["sentence_embedding"],
        &[attr_ints("axes", &[1]), attr_int("keepdims", 0)],
    ));
    g.outputs = vec![value("sentence_embedding", FLOAT, &[D::P("batch"), D::V(WIDTH)])];
    let imported =
        run(&model_of(&g), &options_with_pooling(Kind::Embedding, Pooling::None)).unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(text(&file, PARAM_OUTPUT), Some("sentence_embedding"));
    assert!(matches!(
        run(&model_of(&g), &options(Kind::Embedding)),
        Err(ImportError::OutputShape { name, .. }) if name == "sentence_embedding"
    ));

    // The token types go in the descriptor when the graph takes them.
    let mut g = embedding_graph();
    g.inputs.push(token_input("token_type_ids"));
    g.nodes[0] = node("Gather", "", "gather", &["table", "input_ids"], &["words"], &[]);
    g.nodes.insert(1, node("Gather", "", "types", &["table", "token_type_ids"], &["kinds"], &[]));
    g.nodes.insert(2, node("Add", "", "sum", &["words", "kinds"], &["rows"], &[]));
    let imported = run(&model_of(&g), &options(Kind::Embedding)).unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(text(&file, PARAM_TOKEN_TYPE_IDS), Some("token_type_ids"));
}

/// A sparse model over a vocabulary of `terms`: the masked rows times a head of one column per term.
pub(crate) fn sparse_graph(terms: i64) -> onnx::Graph {
    let mut g = embedding_graph();
    g.nodes[4] = node("MatMul", "", "terms", &["masked", "head"], &["logits"], &[]);
    let head: Vec<f32> = (0..WIDTH * terms).map(|i| (i % 7) as f32 / 8.0).collect();
    g.initializers[2] = floats("head", &[WIDTH, terms], &head);
    g.outputs = vec![value("logits", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(terms)])];
    g
}

#[test]
fn a_sparse_model_takes_the_vocabulary_limit_and_a_dense_one_the_dimension_limit() {
    // A sparse model's dimensions are its vocabulary, over the dimension limit and under the vocabulary limit.
    let terms = 30_522;
    let table = sparse_tables::query_table(terms as usize);
    let sparse = ImportOptions {
        query_weights: Some(read_query_weights(&table).unwrap()),
        ..options_with_pooling(Kind::Sparse, Pooling::None)
    };
    let imported = import_onnx(
        &model_of(&sparse_graph(terms)),
        &NoExternalFiles,
        &TestTokenizer { size: terms as usize },
        &sparse,
        &registry(),
    )
    .unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(file.descriptor().kind, Kind::Sparse);
    assert_eq!(file.descriptor().dimensions, terms as u32);

    // A dense model of 4,097 dimensions is still refused with the dimension limit.
    let mut g = embedding_graph();
    g.nodes[4] = node("MatMul", "", "mm", &["masked", "wide"], &["last_hidden_state"], &[]);
    g.initializers[2] = floats("wide", &[WIDTH, 4097], &vec![0.25; (WIDTH * 4097) as usize]);
    g.outputs =
        vec![value("last_hidden_state", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(4097)])];
    let error = run(&model_of(&g), &options(Kind::Embedding)).unwrap_err();
    assert!(matches!(error, ImportError::Limit { value: 4097, limit: 4096, .. }), "{error}");
}

pub(crate) fn options_with_pooling(kind: Kind, pooling: Pooling) -> ImportOptions {
    ImportOptions { pooling, ..options(kind) }
}

/// A product by a scalar after a matrix product is fused into an operator of the original's own domain, as the
/// original's optimizer does on the attention of an exported transformer (the importer's test list, 026 T306): the file
/// imports that domain, so the load check and the node take the fused node. Without the quantization, whose step adds
/// the domain for its own nodes, the file used to import only the standard domain and failed its load check.
#[test]
fn a_node_fused_into_the_original_domain_brings_its_domain_into_the_file() {
    let mut g = embedding_graph();
    g.nodes[4] = node("MatMul", "", "mm", &["masked", "square"], &["product"], &[]);
    g.nodes.push(node("Mul", "", "scale", &["product", "half"], &["last_hidden_state"], &[]));
    g.initializers.push(floats("half", &[], &[0.5]));
    let imported = run(&model_of(&g), &options(Kind::Embedding)).unwrap();
    let (model, _) = read_back(&ModelFile::parse(&imported.file).unwrap());
    let contrib = teseladb_names::ONNX_DOMAIN_CONTRIB;
    assert!(model.graph.nodes.iter().any(|n| n.domain == contrib), "{:?}", model.graph.nodes);
    assert!(model.opsets.iter().any(|o| o.domain == contrib), "{:?}", model.opsets);
}

#[test]
fn keeps_only_the_output_the_descriptor_reads() {
    let mut g = embedding_graph();
    g.outputs.push(value("pooler_output", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(WIDTH)]));
    g.nodes.push(node("Relu", "", "pooler", &["masked"], &["pooler_output"], &[]));
    let imported = run(&model_of(&g), &options(Kind::Embedding)).unwrap();
    let (model, _) = read_back(&ModelFile::parse(&imported.file).unwrap());
    assert_eq!(model.graph.outputs.len(), 1);
    assert!(model.graph.nodes.iter().all(|n| n.op_type != "Relu"));
}

#[test]
fn a_graph_keeps_its_output_and_warns_when_asked_for_fewer_dimensions() {
    let plain = run(&model_of(&embedding_graph()), &options(Kind::Embedding)).unwrap();
    assert!(plain.warnings.iter().all(|w| !w.contains("dimensions")), "{:?}", plain.warnings);
    let cut = ImportOptions { dimensions: Some(2), ..options(Kind::Embedding) };
    let imported = run(&model_of(&embedding_graph()), &cut).unwrap();
    assert!(imported.warnings.iter().any(|w| w.contains("dimensions")), "{:?}", imported.warnings);
    let file = ModelFile::parse(&imported.file).unwrap();
    assert_eq!(i64::from(file.descriptor().dimensions), WIDTH);
}

#[test]
fn a_maximum_length_of_no_tokens_is_refused_with_the_limit() {
    let none = ImportOptions { max_tokens: 0, ..options(Kind::Embedding) };
    let error = run(&model_of(&embedding_graph()), &none).unwrap_err();
    assert!(matches!(error, ImportError::Limit { value: 0, .. }), "{error}");
}
