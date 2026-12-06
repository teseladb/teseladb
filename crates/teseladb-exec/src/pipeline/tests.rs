//! `$rerank` (026 T324, FR-086, FR-088, `contracts/rerank.md`): the fields of the documentation's syntax, each error,
//! its place in the pipeline, the score in `{$meta: "score"}`, the documents it scores at most, the time budget and
//! the errors of the environment that scores (a model that is not a cross encoder, the tenant's token cap).

use std::cell::{Cell, RefCell};

use teseladb_bson::{Document, RawValue, Value, extjson};
use teseladb_mql::{ErrorCode, Extensions, MqlError, NoExtensions};

use super::rerank::{MAX_DOCS, RerankAsk, SCORE_BATCH};
use super::{Env, Pipeline, meta};
use crate::expr::Ctx;

/// What a scorer was asked: the model, the query and the texts of each call.
type Asked = Vec<(String, String, Vec<String>)>;

/// An environment that scores each text by how many words of the query it holds, records what it was asked, and
/// can stop the pipeline or refuse the call.
#[derive(Default)]
struct Scorer {
    asked: RefCell<Asked>,
    /// The calls after which `interrupted` answers `MaxTimeMSExpired`.
    time_after: Option<usize>,
    /// The error every call answers.
    refuse: Option<MqlError>,
    calls: Cell<usize>,
}

const MAX_TIME_MS_EXPIRED: ErrorCode = ErrorCode { code: 50, name: "MaxTimeMSExpired" };
const KIND_MISMATCH: ErrorCode =
    ErrorCode { code: 1_000_000_005, name: "EmbeddingModelKindMismatch" };
const QUOTA_EXCEEDED: ErrorCode = ErrorCode { code: 1_000_000_008, name: "EmbeddingQuotaExceeded" };

impl Env for Scorer {
    fn ext(&self) -> &dyn Extensions {
        &NoExtensions
    }

    fn interrupted(&self) -> Result<(), MqlError> {
        match self.time_after {
            Some(n) if self.calls.get() >= n => {
                Err(MqlError::new(MAX_TIME_MS_EXPIRED, "operation exceeded time limit"))
            }
            _ => Ok(()),
        }
    }

    fn vars(&self) -> Option<&Document> {
        None
    }

    fn collection(&self, _: &str) -> Result<Vec<Document>, MqlError> {
        Ok(Vec::new())
    }

    fn random(&self) -> f64 {
        0.5
    }

    fn rerank(&self, ask: &RerankAsk<'_>) -> Result<Vec<f64>, MqlError> {
        self.calls.set(self.calls.get() + 1);
        let texts = ask.texts.iter().map(|t| (*t).to_owned()).collect();
        self.asked.borrow_mut().push((ask.model.to_owned(), ask.query.to_owned(), texts));
        if let Some(e) = &self.refuse {
            return Err(e.clone());
        }
        let words: Vec<&str> = ask.query.split_whitespace().collect();
        Ok(ask
            .texts
            .iter()
            .map(|t| t.split_whitespace().filter(|w| words.contains(w)).count() as f64)
            .collect())
    }
}

/// An environment that does not override [`Env::rerank`].
struct NoScorer;

impl Env for NoScorer {
    fn ext(&self) -> &dyn Extensions {
        &NoExtensions
    }

    fn vars(&self) -> Option<&Document> {
        None
    }

    fn collection(&self, _: &str) -> Result<Vec<Document>, MqlError> {
        Ok(Vec::new())
    }

    fn random(&self) -> f64 {
        0.5
    }
}

const MODEL: &str = teseladb_names::MODEL_CROSS_ENCODER_EN_1;

fn parse(text: &str) -> Result<Pipeline, MqlError> {
    let holder = extjson::parse(&format!(r#"{{"p":{text}}}"#)).expect("JSON");
    let bytes = holder.to_bytes().expect("small");
    let raw = teseladb_bson::RawDoc::from_bytes(&bytes).expect("a document");
    let Some(RawValue::Array(stages)) = raw.get("p") else { panic!("not a pipeline") };
    let stages: Vec<RawValue<'_>> = stages.iter().collect();
    Pipeline::parse_command(&stages, &Ctx::default(), true)
}

/// A `$rerank` with `fields` after `query`, `path` and `model`.
fn stage(fields: &str) -> String {
    format!(
        r#"[{{"$rerank":{{"query":{{"text":"red apple"}},"path":"t","model":"{MODEL}"{fields}}}}}]"#
    )
}

fn code_of(text: &str) -> (i32, String) {
    match parse(text) {
        Ok(_) => (0, String::new()),
        Err(e) => (e.code.code, e.message),
    }
}

fn docs(texts: &[Option<&str>]) -> Vec<Document> {
    texts
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let d = Document::new().with("_id", i as i32);
            match t {
                Some(t) => d.with("t", *t),
                None => d,
            }
        })
        .collect()
}

fn ids(docs: &[Document]) -> Vec<i32> {
    docs.iter()
        .map(|d| match d.get("_id") {
            Some(Value::Int32(n)) => *n,
            other => panic!("no _id: {other:?}"),
        })
        .collect()
}

fn run(
    p: &Pipeline,
    input: Vec<Document>,
    env: &dyn Env,
) -> Result<(Vec<Document>, Vec<meta::Meta>), MqlError> {
    let (out, metas) = p.run_with_meta(input, None, env, false)?;
    Ok((out, metas.unwrap_or_default()))
}

#[test]
fn the_fields_of_the_documentation_parse() {
    // `path` is a field or a list of fields; `numDocsToRerank` is a whole number in any numeric type.
    for fields in [
        r#","numDocsToRerank":10"#,
        r#","numDocsToRerank":{"$numberLong":"10"}"#,
        r#","numDocsToRerank":10.0"#,
        r#","numDocsToRerank":1000"#,
        r#","numDocsToRerank":1"#,
    ] {
        assert_eq!(code_of(&stage(fields)), (0, String::new()), "{fields}");
    }
    let listed = format!(
        r#"[{{"$rerank":{{"model":"{MODEL}","query":{{"text":"q"}},"numDocsToRerank":5,"path":["title","plot"]}}}}]"#
    );
    assert_eq!(code_of(&listed), (0, String::new()));
}

#[test]
fn each_field_has_its_error() {
    let n = r#","numDocsToRerank":10"#;
    let cases: Vec<(String, i32, &str)> = vec![
        (
            r#"[{"$rerank":1}]"#.to_owned(),
            9,
            "The $rerank stage specification must be an object, found int",
        ),
        (stage(&format!(r#"{n},"top":1"#)), 40415, "BSON field '$rerank.top' is an unknown field."),
        (
            format!(r#"[{{"$rerank":{{"path":"t","model":"{MODEL}","numDocsToRerank":1}}}}]"#),
            40414,
            "BSON field '$rerank.query' is missing but a required field",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":"q"}},"model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            40414,
            "BSON field '$rerank.path' is missing but a required field",
        ),
        (stage(""), 40414, "BSON field '$rerank.numDocsToRerank' is missing but a required field"),
        (
            r#"[{"$rerank":{"query":{"text":"q"},"path":"t","numDocsToRerank":1}}]"#.to_owned(),
            40414,
            "BSON field '$rerank.model' is missing but a required field",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":"q","path":"t","model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            14,
            "BSON field '$rerank.query' is the wrong type 'string', expected type 'object'",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{}},"path":"t","model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            40414,
            "BSON field '$rerank.query.text' is missing but a required field",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":"q","lang":"en"}},"path":"t","model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            40415,
            "BSON field '$rerank.query.lang' is an unknown field.",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":3}},"path":"t","model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            14,
            "BSON field '$rerank.query.text' is the wrong type 'int', expected type 'string'",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":""}},"path":"t","model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            2,
            "$rerank.query.text must not be empty",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":"q"}},"path":3,"model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            14,
            "BSON field '$rerank.path' is the wrong type 'int', expected types '[string, array]'",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":"q"}},"path":[],"model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            2,
            "$rerank.path must name at least one field",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":"q"}},"path":"","model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            2,
            "$rerank.path must name at least one field",
        ),
        (
            format!(
                r#"[{{"$rerank":{{"query":{{"text":"q"}},"path":["t",1],"model":"{MODEL}","numDocsToRerank":1}}}}]"#
            ),
            14,
            "BSON field '$rerank.path' is the wrong type 'int', expected type 'string'",
        ),
        (
            stage(r#","numDocsToRerank":"5""#),
            14,
            "BSON field '$rerank.numDocsToRerank' is the wrong type 'string', expected types '[int, long, double]'",
        ),
        (
            stage(r#","numDocsToRerank":0"#),
            2,
            "BSON field 'numDocsToRerank' value must be >= 1, actual value '0'",
        ),
        (
            stage(r#","numDocsToRerank":2.5"#),
            2,
            "BSON field 'numDocsToRerank' must be a whole number, actual value '2.5'",
        ),
        (
            stage(r#","numDocsToRerank":1001"#),
            2,
            "BSON field 'numDocsToRerank' value must be <= 1000, actual value '1001'",
        ),
        (
            r#"[{"$rerank":{"query":{"text":"q"},"path":"t","model":7,"numDocsToRerank":1}}]"#
                .to_owned(),
            14,
            "BSON field '$rerank.model' is the wrong type 'int', expected type 'string'",
        ),
        (
            r#"[{"$rerank":{"query":{"text":"q"},"path":"t","model":"","numDocsToRerank":1}}]"#
                .to_owned(),
            2,
            "$rerank.model must name a model",
        ),
    ];
    for (text, code, message) in cases {
        assert_eq!(code_of(&text), (code, message.to_owned()), "{text}");
    }
    assert_eq!(MAX_DOCS, 1_000);
}

#[test]
fn it_reorders_by_score_and_leaves_the_score_in_meta() {
    let p = parse(&stage(r#","numDocsToRerank":10"#)).expect("valid");
    let env = Scorer::default();
    let input =
        docs(&[Some("green pear"), Some("red apple pie"), Some("a red car"), Some("apple")]);
    let (out, metas) = run(&p, input, &env).expect("runs");
    // 2 words, then the two of 1 word in the order they came, then none.
    assert_eq!(ids(&out), vec![1, 2, 3, 0]);
    let scores: Vec<Option<&Value>> = metas.iter().map(|m| m.get(meta::SCORE)).collect();
    assert_eq!(
        scores,
        vec![
            Some(&Value::Double(2.0)),
            Some(&Value::Double(1.0)),
            Some(&Value::Double(1.0)),
            Some(&Value::Double(0.0))
        ]
    );
    let asked = env.asked.borrow();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, MODEL);
    assert_eq!(asked[0].1, "red apple");
    assert_eq!(asked[0].2, vec!["green pear", "red apple pie", "a red car", "apple"]);
}

#[test]
fn the_score_is_readable_after_it_and_the_stage_goes_anywhere() {
    let text = format!(
        r#"[{{"$match":{{"t":{{"$exists":true}}}}}},{{"$sort":{{"_id":-1}}}},{{"$rerank":{{"query":{{"text":"red apple"}},"path":"t","numDocsToRerank":10,"model":"{MODEL}"}}}},{{"$addFields":{{"s":{{"$meta":"score"}}}}}},{{"$limit":2}}]"#
    );
    let p = parse(&text).expect("valid");
    let env = Scorer::default();
    let input = docs(&[Some("red"), None, Some("red apple"), Some("pear")]);
    let (out, _) = run(&p, input, &env).expect("runs");
    assert_eq!(ids(&out), vec![2, 0]);
    assert_eq!(out[0].get("s"), Some(&Value::Double(2.0)));
    assert_eq!(out[1].get("s"), Some(&Value::Double(1.0)));
    // Without a stage that gives it, the score is missing metadata.
    assert_eq!(code_of(r#"[{"$addFields":{"s":{"$meta":"score"}}}]"#).0, 40218);
}

#[test]
fn a_list_of_fields_reads_each_text() {
    let text = format!(
        r#"[{{"$rerank":{{"query":{{"text":"red apple"}},"path":["title","body.text"],"numDocsToRerank":5,"model":"{MODEL}"}}}}]"#
    );
    let p = parse(&text).expect("valid");
    let env = Scorer::default();
    let input = vec![
        Document::new().with("_id", 0).with("title", "pear"),
        Document::new()
            .with("_id", 1)
            .with("title", "red")
            .with("body", Document::new().with("text", "apple")),
        Document::new().with("_id", 2).with("body", Document::new().with("text", 5)),
    ];
    let (out, _) = run(&p, input, &env).expect("runs");
    assert_eq!(ids(&out), vec![1, 0, 2]);
    assert_eq!(env.asked.borrow()[0].2, vec!["pear", "red\napple"]);
}

#[test]
fn only_the_first_documents_with_text_are_scored() {
    // The documents past `numDocsToRerank` and those without text in `path` keep their order after the scored
    // ones, without a score.
    let p = parse(&stage(r#","numDocsToRerank":2"#)).expect("valid");
    let env = Scorer::default();
    let input =
        docs(&[Some("pear"), None, Some("red apple"), Some("red apple red"), Some("apple")]);
    let (out, metas) = run(&p, input, &env).expect("runs");
    assert_eq!(ids(&out), vec![2, 0, 1, 3, 4]);
    assert!(metas[2].get(meta::SCORE).is_none());
    assert!(metas[4].get(meta::SCORE).is_none());
    assert_eq!(env.asked.borrow()[0].2, vec!["pear", "red apple"]);
}

#[test]
fn it_scores_in_batches_and_stops_when_the_time_runs_out() {
    let p = parse(&stage(r#","numDocsToRerank":1000"#)).expect("valid");
    let many: Vec<Option<&str>> = vec![Some("red"); SCORE_BATCH * 3];
    let env = Scorer::default();
    let (out, _) = run(&p, docs(&many), &env).expect("runs");
    assert_eq!(out.len(), SCORE_BATCH * 3);
    let sizes: Vec<usize> = env.asked.borrow().iter().map(|a| a.2.len()).collect();
    assert_eq!(sizes, vec![SCORE_BATCH; 3]);

    let late = Scorer { time_after: Some(1), ..Scorer::default() };
    let e = run(&p, docs(&many), &late).expect_err("the time runs out");
    assert_eq!(e.code, MAX_TIME_MS_EXPIRED);
    assert_eq!(late.asked.borrow().len(), 1);
}

#[test]
fn the_errors_of_the_scorer_stop_the_pipeline() {
    let p = parse(&stage(r#","numDocsToRerank":5"#)).expect("valid");
    for code in [KIND_MISMATCH, QUOTA_EXCEEDED] {
        let env = Scorer { refuse: Some(MqlError::new(code, "refused")), ..Scorer::default() };
        let e = run(&p, docs(&[Some("red")]), &env).expect_err("refused");
        assert_eq!(e.code, code);
    }
    // No document with text: the scorer is not asked.
    let env =
        Scorer { refuse: Some(MqlError::new(QUOTA_EXCEEDED, "refused")), ..Scorer::default() };
    let (out, _) = run(&p, docs(&[None, None]), &env).expect("nothing to score");
    assert_eq!(ids(&out), vec![0, 1]);
    assert!(env.asked.borrow().is_empty());
}

#[test]
fn an_environment_without_inference_threads_refuses() {
    let p = parse(&stage(r#","numDocsToRerank":5"#)).expect("valid");
    let e = run(&p, docs(&[Some("red")]), &NoScorer).expect_err("no inference threads");
    assert_eq!(e.code.code, 1_000_000_006);
    assert_eq!(e.code.name, "EmbeddingInferenceUnavailable");
}
