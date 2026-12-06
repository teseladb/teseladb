//! Each rejection of the table of `contracts/onnx-import.md`, with what its message names.

use teseladb_infer::onnx::{ExternalFiles, ExternalRefusal};
use teseladb_infer::quantize::QuantizeError;

use super::onnx::{self, D, FLOAT, INT64, attr_int, attr_ints, floats, node, value};
use super::{
    OPSET, TestTokenizer, VOCABULARY, WIDTH, embedding_graph, model_of, options,
    options_with_pooling, registry, run, table_values, token_input,
};
use crate::import::selftest::SELF_TEST_TEXTS;
use crate::import::{ImportError, Quantize, import_onnx};
use crate::weights::descriptor::{Kind, Pooling};

/// The message of a refusal, which has to name each of `names`.
fn refused_naming(result: Result<super::Imported, ImportError>, names: &[&str]) -> ImportError {
    let error = result.expect_err("the import is refused");
    let message = error.to_string();
    for name in names {
        assert!(message.contains(name), "{message:?} does not name {name:?}");
    }
    error
}

#[test]
fn an_operator_out_of_scope_is_refused_with_its_domain_name_version_and_node() {
    let mut g = embedding_graph();
    g.nodes.push(node(
        "DepthToSpace",
        "",
        "image_op",
        &["masked"],
        &["pixels"],
        &[attr_int("blocksize", 2)],
    ));
    g.outputs.push(value("pixels", FLOAT, &[]));
    let error = refused_naming(
        run(&model_of(&g), &options(Kind::Embedding)),
        &["ai.onnx", "DepthToSpace", "17", "image_op"],
    );
    assert!(matches!(error, ImportError::OutOfScope { version: 17, .. }));
}

#[test]
fn a_graph_with_text_operators_is_refused() {
    let mut g = embedding_graph();
    g.nodes.push(node(
        "TfIdfVectorizer",
        "",
        "ngrams",
        &["input_ids"],
        &["counts"],
        &[
            attr_int("min_gram_length", 1),
            attr_int("max_gram_length", 1),
            attr_int("max_skip_count", 0),
            attr_ints("ngram_counts", &[0]),
            attr_ints("ngram_indexes", &[0]),
            attr_ints("pool_int64s", &[5]),
        ],
    ));
    g.outputs.push(value("counts", FLOAT, &[D::P("batch"), D::V(1)]));
    let error = refused_naming(
        run(&model_of(&g), &options(Kind::Embedding)),
        &["TfIdfVectorizer", "ngrams"],
    );
    assert!(matches!(error, ImportError::OutOfScope { .. }));
}

#[test]
fn an_opset_out_of_scope_is_refused_with_its_version() {
    let bytes = onnx::model(&[("", 6)], &embedding_graph(), &[]);
    let error = refused_naming(run(&bytes, &options(Kind::Embedding)), &["opset 6"]);
    assert!(matches!(error, ImportError::Read(_)));
}

#[test]
fn an_operator_of_another_domain_is_refused_with_the_domain() {
    let mut g = embedding_graph();
    g.nodes.push(node("Normalizer", "ai.onnx.ml", "classic", &["masked"], &["normal"], &[]));
    g.outputs.push(value("normal", FLOAT, &[]));
    let bytes = onnx::model(&[("", OPSET), ("ai.onnx.ml", 3)], &g, &[]);
    let error = refused_naming(run(&bytes, &options(Kind::Embedding)), &["ai.onnx.ml", "classic"]);
    assert!(matches!(error, ImportError::UnsupportedDomain { .. }));

    let mut g = embedding_graph();
    g.nodes.push(node("Mystery", "example.custom", "custom", &["masked"], &["odd"], &[]));
    g.outputs.push(value("odd", FLOAT, &[]));
    let bytes = onnx::model(&[("", OPSET), ("example.custom", 1)], &g, &[]);
    refused_naming(run(&bytes, &options(Kind::Embedding)), &["example.custom"]);
}

/// One file of external data beside the model.
struct OneFile<'a>(&'a [u8]);

impl<'a> ExternalFiles<'a> for OneFile<'a> {
    fn file(&self, name: &str) -> Result<&'a [u8], ExternalRefusal> {
        if name == "weights.bin" { Ok(self.0) } else { Err(ExternalRefusal::Missing) }
    }
}

fn with_external_table(location: &str, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut g = embedding_graph();
    let mut entries = vec![("location", location)];
    entries.extend_from_slice(extra);
    g.initializers[0] = onnx::external_tensor("table", FLOAT, &[VOCABULARY, WIDTH], &entries);
    model_of(&g)
}

#[test]
fn external_data_outside_the_directory_or_its_file_is_refused_with_its_name() {
    let data: Vec<u8> = table_values().iter().flat_map(|v| v.to_le_bytes()).collect();
    let tokenizer = TestTokenizer { size: 100 };
    let import = |bytes: &[u8]| {
        import_onnx(bytes, &OneFile(&data), &tokenizer, &options(Kind::Embedding), &registry())
    };
    // The same table beside the model imports.
    assert!(import(&with_external_table("weights.bin", &[])).is_ok());
    for location in ["../weights.bin", "dir/weights.bin", "/weights.bin"] {
        let error = refused_naming(import(&with_external_table(location, &[])), &[location]);
        assert!(matches!(error, ImportError::Read(_)));
    }
    let length = (data.len() + 4).to_string();
    refused_naming(
        import(&with_external_table("weights.bin", &[("length", &length)])),
        &["table", "out of bounds"],
    );
    refused_naming(import(&with_external_table("missing.bin", &[])), &["missing.bin"]);
}

#[test]
fn an_input_the_options_do_not_name_is_refused_with_its_name() {
    let mut g = embedding_graph();
    g.inputs.push(token_input("position_ids"));
    let error = refused_naming(run(&model_of(&g), &options(Kind::Embedding)), &["position_ids"]);
    assert!(matches!(error, ImportError::UnnamedInput { .. }));

    let mut named = options(Kind::Embedding);
    named.token_type_ids = Some("token_type_ids".to_string());
    let error = refused_naming(run(&model_of(&embedding_graph()), &named), &["token_type_ids"]);
    assert!(matches!(error, ImportError::MissingInput { .. }));

    let mut g = embedding_graph();
    g.inputs[1] = value("attention_mask", FLOAT, &[D::P("batch"), D::P("tokens")]);
    g.nodes[1] = node("Identity", "", "cast", &["attention_mask"], &["maskf"], &[]);
    let error = refused_naming(run(&model_of(&g), &options(Kind::Embedding)), &["attention_mask"]);
    assert!(matches!(error, ImportError::InputType { .. }));
}

#[test]
fn an_output_of_another_shape_than_its_kind_is_refused_with_its_name() {
    let error = refused_naming(
        run(&model_of(&embedding_graph()), &options_with_pooling(Kind::Embedding, Pooling::None)),
        &["last_hidden_state"],
    );
    assert!(matches!(error, ImportError::OutputShape { .. }));

    let mut named = options(Kind::Embedding);
    named.output = Some("embeddings".to_string());
    let error = refused_naming(run(&model_of(&embedding_graph()), &named), &["embeddings"]);
    assert!(matches!(error, ImportError::MissingOutput { .. }));

    let mut g = embedding_graph();
    g.nodes.push(node(
        "Cast",
        "",
        "to_int",
        &["last_hidden_state"],
        &["ints"],
        &[attr_int("to", INT64)],
    ));
    g.outputs = vec![value("ints", INT64, &[D::P("batch"), D::P("tokens"), D::V(WIDTH)])];
    let mut named = options(Kind::Embedding);
    named.output = Some("ints".to_string());
    refused_naming(run(&model_of(&g), &named), &["ints", "float"]);
}

#[test]
fn a_shape_the_inference_cannot_square_is_refused_with_the_node() {
    let mut g = embedding_graph();
    g.initializers[2] = floats("square", &[WIDTH + 1, WIDTH], &[0.5; 20]);
    let error = refused_naming(run(&model_of(&g), &options(Kind::Embedding)), &["mm"]);
    assert!(matches!(error, ImportError::Inference(_)));
}

#[test]
fn sizes_over_the_limits_are_refused_with_the_limit() {
    let mut long = options(Kind::Embedding);
    long.max_tokens = 8193;
    refused_naming(run(&model_of(&embedding_graph()), &long), &["8193", "8192"]);
    let large = TestTokenizer { size: 300_001 };
    let result = import_onnx(
        &model_of(&embedding_graph()),
        &teseladb_infer::onnx::NoExternalFiles,
        &large,
        &options(Kind::Embedding),
        &registry(),
    );
    let error = refused_naming(result, &["vocabulary", "300001", "300000"]);
    assert!(matches!(error, ImportError::Limit { .. }));
}

#[test]
fn the_test_run_with_a_value_that_is_not_finite_is_refused_with_its_text() {
    // One divided by the mask minus one: infinite on every token.
    let mut g = embedding_graph();
    g.initializers.push(floats("one", &[], &[1.0]));
    g.nodes[3] = node("Sub", "", "less", &["mask3", "one"], &["zero"], &[]);
    g.nodes.insert(4, node("Div", "", "inverse", &["one", "zero"], &["inverse"], &[]));
    g.nodes.insert(5, node("Mul", "", "mul", &["rows", "inverse"], &["masked"], &[]));
    let error = run(&model_of(&g), &options(Kind::Embedding)).unwrap_err();
    assert!(
        matches!(&error, ImportError::SelfTest { text, .. } if *text == SELF_TEST_TEXTS[0]),
        "{error}"
    );
    assert!(error.to_string().contains("finite"), "{error}");
}

#[test]
fn the_test_run_with_another_dimension_is_refused_with_its_text() {
    // The mask itself as the vector of a text: its length follows the text.
    let mut g = embedding_graph();
    g.nodes.truncate(2);
    g.initializers.truncate(1);
    g.nodes[1] = node(
        "Cast",
        "",
        "cast",
        &["attention_mask"],
        &["sentence_embedding"],
        &[attr_int("to", FLOAT)],
    );
    g.nodes[0] = node("Gather", "", "gather", &["table", "input_ids"], &["unused"], &[]);
    g.outputs = vec![value("sentence_embedding", FLOAT, &[D::P("batch"), D::P("tokens")])];
    let error =
        run(&model_of(&g), &options_with_pooling(Kind::Embedding, Pooling::None)).unwrap_err();
    assert!(
        matches!(&error, ImportError::SelfTest { text, .. } if *text == SELF_TEST_TEXTS[1]),
        "{error}"
    );
}

#[test]
fn dynamic_quantization_refuses_an_opset_of_nine_or_older() {
    let mut g = embedding_graph();
    g.initializers.remove(1);
    g.nodes[2] =
        node("Unsqueeze", "", "unsqueeze", &["maskf"], &["mask3"], &[attr_ints("axes", &[2])]);
    let bytes = onnx::model(&[("", 9)], &g, &[]);
    // Without quantization the model imports.
    assert!(run(&bytes, &options(Kind::Embedding)).is_ok());
    let mut dynamic = options(Kind::Embedding);
    dynamic.quantize = Quantize::Dynamic;
    let error = run(&bytes, &dynamic).unwrap_err();
    // The contract's reason (`contracts/onnx-import.md`, «Cuantización») and what to do: export at opset 10 or later.
    let message = error.to_string();
    assert!(message.contains("OpsetTooOld") && message.contains("opset 9"), "{message}");
    assert!(message.contains("export the model again at opset 10 or later"), "{message}");
    assert!(
        matches!(error, ImportError::Quantize(QuantizeError::OpsetTooOld { version: 9 })),
        "{error}"
    );
}
