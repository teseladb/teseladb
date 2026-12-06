//! The cross encoder of level 2 (026 T322, FR-086, `contracts/encoder.md`, «Tipos de salida», and
//! `contracts/rerank.md`): the pair of query and text with the separators of the model's template and its token types,
//! the cut to `maxTokens` with the reference tokenizer's two strategies for a pair (`longest_first`, the one the
//! reference cross encoder uses, and `only_second`), the output of shape (batch, 1) with each `scoreActivation`, and the
//! scores of a small cross-encoder graph of known weights against its computation in `f64` on fixed pairs.

use teseladb_infer::exec::{Budget, NoDeadline, NotCancelled, Sequential};
use teseladb_infer::onnx::NoExternalFiles;
use teseladb_infer::tensor::{DataType, JobMemory};

use super::cross::{
    PairError, PairIds, PairInput, PairTruncation, activate, encode_pair, pair_lengths, read_scores,
};
use super::graph_model::{GraphModel, graph_weights};
use super::input::{
    GraphInput, Prefixes, TextTokenizer, TokenInput, WithSpecialTokens, pair_batch_tensors,
};
use super::job::{
    EmbedRequest, Embedding, Encoder, JobError, ScoreRequest, TextOutput, ThreadMemory,
};
use super::tests::ByteTokenizer;
use crate::import::tests::onnx::{self, D, FLOAT, attr_int, floats, ints, node, value};
use crate::import::tests::{
    TestTokenizer, VOCABULARY, WIDTH, embedding_graph, model_of, options, registry, table_values,
    token_input,
};
use crate::import::{ImportOptions, ScoreActivation, import_onnx};
use crate::tokenizer::stream::Scratch;
use crate::weights::descriptor::Kind;
use crate::weights::model_file::ModelFile;

/// The start token and the separator of the test template, as a template of one start token and one separator.
const CLS: u32 = 1;
const SEP: u32 = 2;
/// Largest relative error of a score against its reference in `f64`.
const TOLERANCE: f64 = 1e-5;
/// Memory of a thread that holds every batch of the tests.
const THREAD_BYTES: usize = 64 << 20;
/// The most tokens of a pair in the job's tests.
const MAX_TOKENS: u32 = 24;
/// The weights of the score head of the test graph, one per column of the table, and its bias.
const HEAD: [f32; 4] = [0.75, -0.5, 0.25, 1.0];
const BIAS: f32 = -0.125;

fn ids_of(text: &str) -> Vec<u32> {
    text.bytes().map(|b| 4 + u32::from(b)).collect()
}

/// The template of one start token and one separator: `[CLS] A [SEP] B [SEP]`.
fn single_separator() -> WithSpecialTokens<ByteTokenizer> {
    WithSpecialTokens { tokenizer: ByteTokenizer, before: vec![CLS], after: vec![SEP] }
}

/// A template whose separator between the two texts is two tokens, `<s> A </s></s> B </s>`.
struct DoubleSeparator;

impl TextTokenizer for DoubleSeparator {
    fn encode(
        &self,
        text: &str,
        max_tokens: usize,
        scratch: &mut Scratch,
        out: &mut Vec<u32>,
    ) -> bool {
        ByteTokenizer.encode(text, max_tokens, scratch, out)
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[CLS], &[SEP])
    }

    fn pair_separator(&self) -> &[u32] {
        &[SEP, SEP]
    }
}

const NO_PREFIXES: Prefixes<'static> = Prefixes { query: "", document: "" };

/// The ids of the pair `query`, `text` in `out`, as the input step writes them for a model of `max_tokens`.
fn encode(
    tokenizer: &dyn TextTokenizer,
    prefixes: Prefixes<'_>,
    query: &str,
    text: &str,
    max_tokens: usize,
    truncation: PairTruncation,
    out: &mut Vec<u32>,
) -> Result<PairIds, PairError> {
    let input = PairInput { tokenizer, prefixes, max_tokens, truncation };
    encode_pair(&input, query, text, &mut Scratch::new(), out)
}

#[test]
fn the_pair_takes_the_separators_of_the_template_and_the_text_starts_the_second_segment() {
    let mut out = Vec::new();
    let pair = encode(
        &single_separator(),
        NO_PREFIXES,
        "fox",
        "a dog",
        64,
        PairTruncation::LongestFirst,
        &mut out,
    )
    .unwrap();
    assert_eq!(out, [vec![CLS], ids_of("fox"), vec![SEP], ids_of("a dog"), vec![SEP]].concat());
    // The token types are 0 up to the first separator, included, and 1 from the text on.
    assert_eq!(pair.second, 5);
    assert!(!pair.truncated);

    let pair = encode(
        &DoubleSeparator,
        NO_PREFIXES,
        "fox",
        "a dog",
        64,
        PairTruncation::LongestFirst,
        &mut out,
    )
    .unwrap();
    assert_eq!(
        out,
        [vec![CLS], ids_of("fox"), vec![SEP, SEP], ids_of("a dog"), vec![SEP]].concat()
    );
    assert_eq!(pair.second, 6);

    // The prefixes of the model go before the query and before the text, and are tokenized with them.
    let prefixes = Prefixes { query: "q: ", document: "d: " };
    encode(&single_separator(), prefixes, "fox", "dog", 64, PairTruncation::LongestFirst, &mut out)
        .unwrap();
    assert_eq!(out, [vec![CLS], ids_of("q: fox"), vec![SEP], ids_of("d: dog"), vec![SEP]].concat());
}

#[test]
fn longest_first_cuts_the_pair_as_the_reference_tokenizer() {
    // Room for 13 tokens of the two texts. The cases follow the reference's `truncate_encodings`: the shorter text
    // keeps what it has when the longer one can take the rest, and two long texts split the room in halves, the
    // extra token of an odd room to the longer one (to the second when they are as long).
    let room = 13;
    for (lengths, kept) in [
        ((5, 8), (5, 8)),
        ((5, 9), (5, 8)),
        ((3, 20), (3, 10)),
        ((20, 3), (10, 3)),
        ((8, 8), (6, 7)),
        ((9, 7), (7, 6)),
        ((20, 20), (6, 7)),
        ((30, 20), (7, 6)),
        ((0, 40), (0, 13)),
    ] {
        assert_eq!(
            pair_lengths(lengths.0, lengths.1, room, PairTruncation::LongestFirst),
            Ok(kept),
            "{lengths:?}"
        );
    }

    // Through the template: 16 tokens with the three special ones leave the 13 of room.
    let mut out = Vec::new();
    let query = "abcdefghij";
    let text = "klmnopqrstuvwxyz";
    let pair = encode(
        &single_separator(),
        NO_PREFIXES,
        query,
        text,
        16,
        PairTruncation::LongestFirst,
        &mut out,
    )
    .unwrap();
    assert_eq!(
        out,
        [vec![CLS], ids_of("abcdef"), vec![SEP], ids_of("klmnopq"), vec![SEP]].concat()
    );
    assert_eq!(out.len(), 16);
    assert_eq!(pair.second, 8);
    assert!(pair.truncated);
}

#[test]
fn only_second_cuts_the_text_and_refuses_a_query_that_leaves_it_no_room() {
    let room = 13;
    assert_eq!(pair_lengths(3, 20, room, PairTruncation::OnlySecond), Ok((3, 10)));
    assert_eq!(pair_lengths(12, 5, room, PairTruncation::OnlySecond), Ok((12, 1)));
    assert_eq!(pair_lengths(4, 9, room, PairTruncation::OnlySecond), Ok((4, 9)));
    // As the reference, the text must keep at least one token.
    assert_eq!(
        pair_lengths(13, 5, room, PairTruncation::OnlySecond),
        Err(PairError::SecondTooShort { second: 5, remove: 5 })
    );
    assert_eq!(
        pair_lengths(30, 2, room, PairTruncation::OnlySecond),
        Err(PairError::SecondTooShort { second: 2, remove: 19 })
    );

    let mut out = Vec::new();
    let pair = encode(
        &single_separator(),
        NO_PREFIXES,
        "abc",
        "klmnopqrstuvwxyz",
        16,
        PairTruncation::OnlySecond,
        &mut out,
    )
    .unwrap();
    assert_eq!(
        out,
        [vec![CLS], ids_of("abc"), vec![SEP], ids_of("klmnopqrst"), vec![SEP]].concat()
    );
    assert!(pair.truncated);
    let e = encode(
        &single_separator(),
        NO_PREFIXES,
        "abcdefghijklmnopq",
        "xy",
        16,
        PairTruncation::OnlySecond,
        &mut out,
    );
    assert_eq!(e, Err(PairError::SecondTooShort { second: 2, remove: 6 }));
}

#[test]
fn the_token_types_of_a_pair_are_1_from_the_text_on_and_0_on_the_padding() {
    let a = [CLS, 7, SEP, 9, 10, SEP];
    let b = [CLS, 7, 8, SEP, 9, SEP];
    let texts: [&[u32]; 2] = [&a, &b];
    let seconds = [3, 4];
    let inputs = [
        GraphInput { role: TokenInput::Ids, dtype: DataType::I64 },
        GraphInput { role: TokenInput::Mask, dtype: DataType::I32 },
        GraphInput { role: TokenInput::TokenTypes, dtype: DataType::I64 },
    ];
    let mut memory = JobMemory::new(1 << 20);
    let tensors = pair_batch_tensors(&inputs, &texts, &seconds, 16, 0, &mut memory).unwrap();
    let types = tensors[2].to_vec::<i64>().unwrap();
    let mut want = vec![0i64; 32];
    for (row, (&second, text)) in seconds.iter().zip(texts).enumerate() {
        for i in second..text.len() {
            want[row * 16 + i] = 1;
        }
    }
    assert_eq!(types, want);
    let mask = tensors[1].to_vec::<i32>().unwrap();
    assert_eq!(mask.iter().filter(|&&m| m == 1).count(), 12);
    for t in tensors {
        t.release(&mut memory);
    }
    assert_eq!(memory.used(), 0);
}

#[test]
fn the_score_of_each_pair_is_read_from_an_output_of_shape_batch_by_1_after_its_activation() {
    let logits = [-2.5f32, 0.0, 3.25, -100.0, 40.0];
    let mut out = Vec::new();
    read_scores(&logits, &[5, 1], 5, ScoreActivation::Identity, &mut out).unwrap();
    assert_eq!(out, logits);
    read_scores(&logits, &[5, 1], 5, ScoreActivation::Sigmoid, &mut out).unwrap();
    for (got, &x) in out.iter().zip(&logits) {
        let want = 1.0 / (1.0 + (-f64::from(x)).exp());
        // Absolute: the score of -100 is under the smallest normal float.
        assert!((f64::from(*got) - want).abs() <= TOLERANCE, "{x}: {got} against {want}");
    }
    assert_eq!(activate(ScoreActivation::Sigmoid, 0.0), 0.5);
    assert_eq!(activate(ScoreActivation::Identity, -7.5), -7.5);
    // Any other shape is refused with the shape it had.
    for dims in [&[5, 2][..], &[5][..], &[4, 1][..], &[5, 1, 1][..]] {
        let e = read_scores(
            &[0.0; 10][..dims.iter().product()],
            dims,
            5,
            ScoreActivation::Identity,
            &mut out,
        );
        assert!(e.unwrap_err().contains("shape"), "{dims:?}");
    }
}

/// A cross encoder of known weights: the masked sum over the tokens of the row of each token plus the row of its token
/// type, times a head of one column, plus a bias.
fn cross_graph() -> onnx::Graph {
    let types: Vec<f32> = (0..2 * WIDTH).map(|i| (i as f32 - 3.0) / 8.0).collect();
    onnx::Graph {
        nodes: vec![
            node("Gather", "", "rows", &["table", "input_ids"], &["rows"], &[]),
            node("Gather", "", "types", &["type_table", "token_type_ids"], &["type_rows"], &[]),
            node("Add", "", "add", &["rows", "type_rows"], &["summed"], &[]),
            node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", "", "unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", "", "mul", &["summed", "mask3"], &["masked"], &[]),
            node(
                "ReduceSum",
                "",
                "sum",
                &["masked", "sum_axes"],
                &["pooled"],
                &[attr_int("keepdims", 0)],
            ),
            node("MatMul", "", "head", &["pooled", "head"], &["raw"], &[]),
            node("Add", "", "bias", &["raw", "bias"], &["logits"], &[]),
        ],
        initializers: vec![
            floats("table", &[VOCABULARY, WIDTH], &table_values()),
            floats("type_table", &[2, WIDTH], &types),
            ints("axes", &[1], &[-1]),
            ints("sum_axes", &[1], &[1]),
            floats("head", &[WIDTH, 1], &HEAD),
            floats("bias", &[1], &[BIAS]),
        ],
        inputs: vec![
            token_input("input_ids"),
            token_input("attention_mask"),
            token_input("token_type_ids"),
        ],
        outputs: vec![value("logits", FLOAT, &[D::P("batch"), D::V(1)])],
    }
}

/// The ids of the test tokenizer of the job: one token per byte, `4 + byte % 90`, as the importer's.
struct Bytes;

impl TextTokenizer for Bytes {
    fn encode(&self, text: &str, max_tokens: usize, _: &mut Scratch, out: &mut Vec<u32>) -> bool {
        out.extend(text.bytes().take(max_tokens).map(|b| 4 + u32::from(b) % 90));
        text.len() > max_tokens
    }

    fn special_tokens(&self) -> (&[u32], &[u32]) {
        (&[CLS], &[SEP])
    }
}

fn job_bytes(text: &str) -> Vec<u32> {
    text.bytes().map(|b| 4 + u32::from(b) % 90).collect()
}

fn cross_options(activation: ScoreActivation) -> ImportOptions {
    let mut options = options(Kind::CrossEncoder);
    options.score_activation = activation;
    options.max_tokens = MAX_TOKENS;
    options.query_prefix = "q: ".to_string();
    options
}

fn import(graph: &onnx::Graph, options: &ImportOptions) -> Vec<u8> {
    import_onnx(
        &model_of(graph),
        &NoExternalFiles,
        &TestTokenizer { size: VOCABULARY as usize },
        options,
        &registry(),
    )
    .expect("the import")
    .file
}

/// The score of the test graph for the pair `query`, `text` in `f64`, cut as the reference with `longest_first`.
fn reference_score(query: &str, text: &str, activation: ScoreActivation) -> f64 {
    let first = job_bytes(&format!("q: {query}"));
    let second = job_bytes(text);
    let room = MAX_TOKENS as usize - 3;
    let (n1, n2) =
        pair_lengths(first.len(), second.len(), room, PairTruncation::LongestFirst).unwrap();
    let mut tokens: Vec<(u32, usize)> = vec![(CLS, 0)];
    tokens.extend(first[..n1].iter().map(|&id| (id, 0)));
    tokens.push((SEP, 0));
    tokens.extend(second[..n2].iter().map(|&id| (id, 1)));
    tokens.push((SEP, 1));
    let table: Vec<f64> = table_values().into_iter().map(f64::from).collect();
    let w = WIDTH as usize;
    let mut logit = f64::from(BIAS);
    for (id, kind) in tokens {
        for (k, &h) in HEAD.iter().enumerate() {
            let row = table[id as usize * w + k] + (kind * w + k) as f64 / 8.0 - 3.0 / 8.0;
            logit += row * f64::from(h);
        }
    }
    match activation {
        ScoreActivation::Identity => logit,
        ScoreActivation::Sigmoid => 1.0 / (1.0 + (-logit).exp()),
    }
}

fn run_score(bytes: &[u8], request: &ScoreRequest<'_>) -> Result<Vec<TextOutput>, JobError> {
    let file = ModelFile::parse(bytes).unwrap();
    let weights = graph_weights(&file).unwrap();
    let model =
        GraphModel::load(&file, &weights, &registry(), teseladb_infer_ops::cpu::detected_cpu())
            .unwrap();
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    let out = Encoder::new(&model, &Bytes, &Sequential, 0).score(
        &mut thread,
        request,
        &mut Budget::new(&NoDeadline, &NotCancelled),
    );
    assert!(thread.arena().is_idle(), "the job gives the memory of its thread back");
    out
}

/// Fixed pairs: a short text, texts that the cut reaches on one side or on both, an empty text and a long query.
const QUERY: &str = "what eats mice";
const TEXTS: [&str; 6] = [
    "cats",
    "the owl hunts mice at night in the barn",
    "",
    "foxes eat mice, voles and rabbits when they can catch them",
    "a snake",
    "dogs",
];

#[test]
fn scores_fixed_pairs_within_the_tolerance_of_the_reference_with_each_activation() {
    for activation in [ScoreActivation::Identity, ScoreActivation::Sigmoid] {
        let bytes = import(&cross_graph(), &cross_options(activation));
        let request = ScoreRequest { query: QUERY, texts: &TEXTS };
        let out = run_score(&bytes, &request).unwrap();
        assert_eq!(out.len(), TEXTS.len());
        for (text, got) in TEXTS.iter().zip(&out) {
            let Ok(Embedding::Score(score)) = got.result else { panic!("{text}: {got:?}") };
            let want = reference_score(QUERY, text, activation);
            let error = (f64::from(score) - want).abs() / want.abs().max(1.0);
            assert!(error <= TOLERANCE, "{activation:?} {text}: {score} against {want}");
            let whole = 3 + format!("q: {QUERY}").len() + text.len();
            assert_eq!(got.tokens, whole.min(MAX_TOKENS as usize), "{text}");
            assert_eq!(got.truncated, whole > MAX_TOKENS as usize, "{text}");
        }
        if activation == ScoreActivation::Sigmoid {
            assert!(
                out.iter()
                    .all(|o| matches!(o.result, Ok(Embedding::Score(s)) if s > 0.0 && s < 1.0))
            );
        }
    }
    // A long query: the cut takes from both sides.
    let bytes = import(&cross_graph(), &cross_options(ScoreActivation::Identity));
    let query = "which animals of the farm hunt the small rodents";
    let out = run_score(&bytes, &ScoreRequest { query, texts: &TEXTS[1..2] }).unwrap();
    let Ok(Embedding::Score(score)) = out[0].result else { panic!("{out:?}") };
    let want = reference_score(query, TEXTS[1], ScoreActivation::Identity);
    assert!((f64::from(score) - want).abs() / want.abs().max(1.0) <= TOLERANCE);
}

#[test]
fn the_score_job_takes_only_cross_encoders_and_the_embedding_job_refuses_them() {
    let cross = import(&cross_graph(), &cross_options(ScoreActivation::Sigmoid));
    let file = ModelFile::parse(&cross).unwrap();
    let weights = graph_weights(&file).unwrap();
    let model =
        GraphModel::load(&file, &weights, &registry(), teseladb_infer_ops::cpu::detected_cpu())
            .unwrap();
    assert_eq!(model.score_activation(), ScoreActivation::Sigmoid);
    let mut thread = ThreadMemory::new(THREAD_BYTES);
    let request = EmbedRequest { texts: &["a"], role: super::input::Role::Query, dimensions: None };
    let e = Encoder::new(&model, &Bytes, &Sequential, 0).run(
        &mut thread,
        &request,
        &mut Budget::new(&NoDeadline, &NotCancelled),
    );
    assert_eq!(e.unwrap_err(), JobError::Kind(Kind::CrossEncoder));

    let embedding = import(&embedding_graph(), &options(Kind::Embedding));
    let e = run_score(&embedding, &ScoreRequest { query: "q", texts: &["a"] });
    assert_eq!(e.unwrap_err(), JobError::Kind(Kind::Embedding));
}
