//! The embedding job of level 2 (026 T311, FR-049, FR-069, FR-080, FR-122): native input, the graph within its budget
//! and native output, in batches, with the memory of its thread, cancelled between two nodes of the graph, and a text
//! whose output has a value that is not a finite number left without a vector with its reason. The references are the
//! test graphs computed in `f64`.

use std::cell::Cell;

use teseladb_infer::exec::{
    Budget, BudgetExceeded, Cancellation, NoDeadline, NotCancelled, Sequential,
};
use teseladb_infer::onnx::NoExternalFiles;

use super::{EmbedRequest, Embedding, Encoder, JobError, TextOutput, ThreadMemory};
use crate::encoder::graph_model::tests::typed_graph;
use crate::encoder::graph_model::{GraphModel, graph_weights};
use crate::encoder::input::{Role, TextTokenizer, WithSpecialTokens};
use crate::import::tests::onnx::{self, floats};
use crate::import::tests::sparse_tables::{TERMS as SPARSE_TERMS, sparse_options};
use crate::import::tests::{
    TestTokenizer, VOCABULARY, WIDTH, embedding_graph, model_of, options, registry, sparse_graph,
    table_values,
};
use crate::import::{ImportOptions, SparseActivation, import_onnx};
use crate::tokenizer::stream::Scratch;
use crate::weights::descriptor::Kind;
use crate::weights::model_file::ModelFile;

/// The start and end tokens of the template of the tests.
const CLS: u32 = 1;
const SEP: u32 = 2;
/// The token whose row of the table is not a finite number in [`non_finite_graph`].
const POISON: u32 = 3;
/// Memory of a thread that holds every batch of the tests.
const THREAD_BYTES: usize = 64 << 20;
/// Largest relative error against the reference in `f64`.
const TOLERANCE: f64 = 1e-5;
/// Terms of the sparse test model.
const TERMS: i64 = 20;

/// One token per byte, `4 + byte % 90` as the importer's test tokenizer, and `~` as [`POISON`].
struct Bytes;

impl TextTokenizer for Bytes {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        let id = |b: u8| if b == b'~' { POISON } else { 4 + u32::from(b) % 90 };
        out.extend(text.bytes().take(max_tokens).map(id));
        text.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[], &[])
    }
}

fn tokenizer() -> WithSpecialTokens<Bytes> {
    WithSpecialTokens { tokenizer: Bytes, before: vec![CLS], after: vec![SEP] }
}

fn ids(prefix: &str, text: &str) -> Vec<u32> {
    let mut out = vec![CLS];
    Bytes.encode(&format!("{prefix}{text}"), usize::MAX, &mut Scratch::new(), &mut out);
    out.push(SEP);
    out
}

fn import(graph: &onnx::Graph, options: &ImportOptions, vocabulary: usize) -> Vec<u8> {
    import_onnx(
        &model_of(graph),
        &NoExternalFiles,
        &TestTokenizer { size: vocabulary },
        options,
        &registry(),
    )
    .expect("the import")
    .file
}

/// Runs `request` on the model of the file `bytes`, with a thread of `thread_bytes` and `budget`.
fn embed(
    bytes: &[u8],
    request: &EmbedRequest<'_>,
    thread: &mut ThreadMemory,
    budget: &mut Budget<'_>,
) -> Result<Vec<TextOutput>, JobError> {
    let file = ModelFile::parse(bytes).unwrap();
    let weights = graph_weights(&file).unwrap();
    let model =
        GraphModel::load(&file, &weights, &registry(), teseladb_infer_ops::cpu::detected_cpu())
            .unwrap();
    let tokenizer = tokenizer();
    Encoder::new(&model, &tokenizer, &Sequential, 0).run(thread, request, budget)
}

fn run_all(bytes: &[u8], request: &EmbedRequest<'_>) -> Vec<TextOutput> {
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    let out =
        embed(bytes, request, &mut thread, &mut Budget::new(&NoDeadline, &NotCancelled)).unwrap();
    assert!(thread.arena().is_idle(), "the job gives the memory of its thread back");
    out
}

/// The square weight of [`embedding_graph`].
fn square() -> Vec<f64> {
    (0..WIDTH * WIDTH).map(|i| f64::from((i % 5) as u8) / 4.0 - 0.5).collect()
}

fn table() -> Vec<f64> {
    table_values().into_iter().map(f64::from).collect()
}

/// The vector of the embedding graph for `ids`: the mean of the rows times the square weight, cut and normalized.
fn reference_dense(ids: &[u32], dimensions: usize, normalize: bool) -> Vec<f64> {
    let (table, square, w) = (table(), square(), WIDTH as usize);
    let mut mean = vec![0.0f64; w];
    for &id in ids {
        for (d, m) in mean.iter_mut().enumerate() {
            *m += (0..w).map(|k| table[id as usize * w + k] * square[k * w + d]).sum::<f64>();
        }
    }
    let mut v: Vec<f64> = mean.iter().map(|m| m / ids.len() as f64).take(dimensions).collect();
    if normalize {
        let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-12);
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

fn assert_close(actual: &[f32], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len());
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        let error = (f64::from(*a) - e).abs() / e.abs().max(1.0);
        assert!(error <= TOLERANCE, "element {i}: {a} against {e}");
    }
}

fn dense(out: &TextOutput) -> &[f32] {
    match &out.result {
        Ok(Embedding::Dense(v)) => v,
        other => panic!("{other:?}"),
    }
}

fn embedding_options() -> ImportOptions {
    let mut options = options(Kind::Embedding);
    options.query_prefix = "q: ".to_string();
    options.document_prefix = "d: ".to_string();
    options.matryoshka_dimensions = vec![2, 4];
    options.normalize = true;
    options.max_tokens = 40;
    options
}

#[test]
fn embeds_the_texts_of_a_job_in_batches_as_the_reference() {
    let bytes = import(&embedding_graph(), &embedding_options(), VOCABULARY as usize);
    // 300 texts of several lengths: more than the 256 of one batch, in batches of several padded lengths, and one
    // over the maximum of 40 tokens.
    let texts: Vec<String> = (0..300).map(|i| "word ".repeat(i % 7 + 1) + &i.to_string()).collect();
    let mut texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let long = "x".repeat(100);
    texts.push(&long);
    for role in [Role::Query, Role::Document] {
        let prefix = if role == Role::Query { "q: " } else { "d: " };
        let request = EmbedRequest { texts: &texts, role, dimensions: None };
        let out = run_all(&bytes, &request);
        assert_eq!(out.len(), texts.len());
        for (text, got) in texts.iter().zip(&out) {
            let mut want = ids(prefix, text);
            if want.len() > 40 {
                want.truncate(39);
                want.push(SEP);
            }
            assert_eq!((got.tokens, got.truncated), (want.len(), text.len() + 5 > 40), "{text}");
            assert_close(dense(got), &reference_dense(&want, WIDTH as usize, true));
        }
    }
    // A Matryoshka dimension: the vector is cut and then normalized.
    let request = EmbedRequest { texts: &texts[..3], role: Role::Query, dimensions: Some(2) };
    for (text, got) in texts.iter().zip(run_all(&bytes, &request)) {
        assert_close(dense(&got), &reference_dense(&ids("q: ", text), 2, true));
    }
}

/// A graph that pools its tokens itself gives one vector per text: the job takes it as it is.
#[test]
fn a_graph_that_pools_gives_its_output_as_the_vector() {
    use crate::import::tests::onnx::{D, FLOAT, attr_int, attr_ints, node, value};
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
    let options = crate::import::tests::options_with_pooling(
        Kind::Embedding,
        crate::weights::descriptor::Pooling::None,
    );
    let bytes = import(&g, &options, VOCABULARY as usize);
    // Sixteen tokens with its two special ones: the batch pads to that length, so the graph's mean is over the text's
    // tokens alone.
    let text = "word word word";
    assert_eq!(ids("", text).len(), 16);
    let request = EmbedRequest { texts: &[text], role: Role::Query, dimensions: None };
    let out = run_all(&bytes, &request);
    let want = reference_dense(&ids("", text), WIDTH as usize, options.normalize);
    assert_close(dense(&out[0]), &want);
}

#[test]
fn refuses_dimensions_that_are_not_the_models() {
    let bytes = import(&embedding_graph(), &embedding_options(), VOCABULARY as usize);
    let request = EmbedRequest { texts: &["a"], role: Role::Query, dimensions: Some(3) };
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    let e = embed(&bytes, &request, &mut thread, &mut Budget::new(&NoDeadline, &NotCancelled));
    assert_eq!(e.unwrap_err(), JobError::Dimensions { requested: 3 });
    // The model's own dimensions are the vector the model gives without asking for any.
    let own = EmbedRequest { texts: &["a"], role: Role::Query, dimensions: Some(WIDTH as u32) };
    let own = run_all(&bytes, &own);
    let plain =
        run_all(&bytes, &EmbedRequest { texts: &["a"], role: Role::Query, dimensions: None });
    assert_eq!(dense(&own[0]), dense(&plain[0]));
}

#[test]
fn runs_a_graph_of_int32_inputs_with_token_types() {
    let bytes = import(&typed_graph(), &options(Kind::Embedding), VOCABULARY as usize);
    let request =
        EmbedRequest { texts: &["abc", "a longer text"], role: Role::Query, dimensions: None };
    let out = run_all(&bytes, &request);
    assert_eq!(out.len(), request.texts.len());
    let (table, w) = (table(), WIDTH as usize);
    for (text, got) in request.texts.iter().zip(&out) {
        let ids = ids("", text);
        // The rows plus the row of token type 0, `i / 8` of the type table, averaged.
        let want: Vec<f64> = (0..w)
            .map(|d| {
                let rows: f64 = ids.iter().map(|&id| table[id as usize * w + d]).sum();
                rows / ids.len() as f64 + d as f64 / 8.0
            })
            .collect();
        assert_close(dense(got), &want);
    }
}

#[test]
fn a_sparse_model_gives_the_weight_of_each_term() {
    for activation in SparseActivation::ALL {
        a_sparse_model_gives_the_weight_of_each_term_with(activation);
    }
}

fn a_sparse_model_gives_the_weight_of_each_term_with(activation: SparseActivation) {
    assert_eq!(TERMS as usize, SPARSE_TERMS);
    let bytes = import(&sparse_graph(TERMS), &sparse_options(Some(activation)), TERMS as usize);
    let twice = activation == SparseActivation::Log1pRelu;
    let request =
        EmbedRequest { texts: &["sparse terms", "x"], role: Role::Document, dimensions: None };
    let out = run_all(&bytes, &request);
    assert_eq!(out.len(), request.texts.len());
    let (table, w, terms) = (table(), WIDTH as usize, TERMS as usize);
    let head: Vec<f64> = (0..w * terms).map(|i| f64::from((i % 7) as u8) / 8.0).collect();
    for (text, got) in request.texts.iter().zip(&out) {
        let ids = ids("", text);
        let want: Vec<(u32, f64)> = (0..terms)
            .filter_map(|v| {
                let weight = ids
                    .iter()
                    .map(|&id| {
                        (0..w)
                            .map(|k| table[id as usize * w + k] * head[k * terms + v])
                            .sum::<f64>()
                    })
                    .map(|x| {
                        let once = (1.0 + x.max(0.0)).ln();
                        if twice { (1.0 + once).ln() } else { once }
                    })
                    .fold(0.0, f64::max);
                (weight > 0.0).then_some((v as u32, weight))
            })
            .collect();
        let Ok(Embedding::Sparse(terms)) = &got.result else { panic!("{got:?}") };
        assert_eq!(
            terms.iter().map(|t| t.0).collect::<Vec<_>>(),
            want.iter().map(|t| t.0).collect::<Vec<_>>()
        );
        let weights: Vec<f32> = terms.iter().map(|t| t.1).collect();
        assert_close(&weights, &want.iter().map(|t| t.1).collect::<Vec<_>>());
    }
}

#[test]
fn a_batch_over_the_memory_of_the_thread_fails_its_texts_and_the_job_goes_on() {
    let bytes = import(&embedding_graph(), &embedding_options(), VOCABULARY as usize);
    let request = EmbedRequest { texts: &["one", "two"], role: Role::Query, dimensions: None };
    // Room for the token tensors and not for the values of the graph.
    let mut thread = ThreadMemory::new(1024);
    let out =
        embed(&bytes, &request, &mut thread, &mut Budget::new(&NoDeadline, &NotCancelled)).unwrap();
    for got in &out {
        let reason = got.result.as_ref().unwrap_err();
        assert!(reason.contains("bytes"), "{reason}");
    }
    assert!(thread.arena().is_idle());
    // With room the same thread's memory stays within its limit.
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    embed(&bytes, &request, &mut thread, &mut Budget::new(&NoDeadline, &NotCancelled)).unwrap();
    let stats = thread.arena().stats();
    assert!(stats.max_bytes_in_use > 0 && stats.max_bytes_in_use <= THREAD_BYTES);
    assert_eq!(thread.plans().len(), 1, "one shape of input, one plan kept");
}

/// A cancellation that comes after `after` questions.
struct CancelAfter {
    after: u64,
    asked: Cell<u64>,
}

impl Cancellation for CancelAfter {
    fn cancelled(&self) -> bool {
        self.asked.set(self.asked.get() + 1);
        self.asked.get() > self.after
    }
}

#[test]
fn a_job_is_cancelled_between_two_nodes_of_the_graph_and_gives_its_memory_back() {
    let bytes = import(&embedding_graph(), &embedding_options(), VOCABULARY as usize);
    let request =
        EmbedRequest { texts: &["one", "two", "three"], role: Role::Query, dimensions: None };
    let cancel = CancelAfter { after: 2, asked: Cell::new(0) };
    let mut budget = Budget::new(&NoDeadline, &cancel);
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    let e = embed(&bytes, &request, &mut thread, &mut budget).unwrap_err();
    assert_eq!(e, JobError::Budget(BudgetExceeded::Cancelled));
    assert_eq!(budget.nodes_run(), 2, "two nodes ran, the third did not start");
    assert!(thread.arena().is_idle());
    // The budget of nodes stops it the same way.
    let mut budget = Budget::new(&NoDeadline, &NotCancelled).with_node_budget(2);
    let e = embed(&bytes, &request, &mut thread, &mut budget).unwrap_err();
    assert_eq!(e, JobError::Budget(BudgetExceeded::Nodes { budget: 2 }));
    assert!(thread.arena().is_idle());
}

/// The embedding graph with the row of [`POISON`] at infinity.
fn non_finite_graph() -> onnx::Graph {
    let mut g = embedding_graph();
    let mut values = table_values();
    for d in 0..WIDTH as usize {
        values[POISON as usize * WIDTH as usize + d] = f32::INFINITY;
    }
    g.initializers[0] = floats("table", &[VOCABULARY, WIDTH], &values);
    g
}

#[test]
fn a_text_whose_output_is_not_finite_fails_with_its_reason_and_the_others_get_their_vector() {
    let bytes = import(&non_finite_graph(), &embedding_options(), VOCABULARY as usize);
    let texts = ["fine", "poisoned ~ text", "also fine"];
    let request = EmbedRequest { texts: &texts, role: Role::Document, dimensions: None };
    let out = run_all(&bytes, &request);
    let reason = out[1].result.as_ref().unwrap_err();
    assert!(reason.contains("not a finite number"), "{reason}");
    for i in [0, 2] {
        assert_close(dense(&out[i]), &reference_dense(&ids("d: ", texts[i]), WIDTH as usize, true));
    }
}
