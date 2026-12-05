//! 026 T077: a short run of the `embed` scenario on a node of one core, with a small static model written by the model
//! file's writer and a corpus of a few texts. Its report has the speed, the memory and the latencies of
//! `$vectorSearch`, and its measure file the fields `teseladb-runs/embed_record.py` reads. With
//! `TESELADB_EMBED_MEASURE_COPY` the measure file is copied there, for the publisher's own check.

#![cfg(target_os = "linux")]

#[path = "common/small_model.rs"]
mod small_model;

use std::process::Command;

use small_model::{MODEL, WORDS, static_file};

const TEXTS: usize = 60;

/// The words of text `i`: from one to nine of the model's words.
fn words_of(i: usize) -> usize {
    i % 9 + 1
}

/// A corpus of [`TEXTS`] lines, each text of the model's words.
fn corpus() -> String {
    (0..TEXTS)
        .map(|i| {
            let words: Vec<&str> = (0..words_of(i)).map(|j| WORDS[(i + j) % WORDS.len()]).collect();
            format!("{{\"id\": \"{i}\", \"text\": \"{}\"}}\n", words.join(" "))
        })
        .collect()
}

#[test]
fn a_short_run_measures_the_model_and_writes_its_measure_file() {
    let dir = std::env::temp_dir().join(format!("teseladb-bench-embed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (model, corpus_path, measure) =
        (dir.join("model.bin"), dir.join("speed-sample.jsonl"), dir.join("measure.json"));
    std::fs::write(&model, static_file()).unwrap();
    std::fs::write(&corpus_path, corpus()).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_teseladb-bench"))
        .args(["--scenario", "embed", "--model", MODEL, "--warmup", "0s", "--duration", "0s"])
        .arg("--model-file")
        .arg(&model)
        .arg("--corpus")
        .arg(&corpus_path)
        .arg("--measure")
        .arg(&measure)
        .env("TESELADB_COMMIT", "test")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
    for metric in ["docs_per_s_core", "tokens_per_s", "peak_rss", "query.cold", "queryVector.warm"]
    {
        assert!(stdout.contains(metric), "{metric}: {stdout}");
    }
    let text = std::fs::read_to_string(&measure).unwrap();
    let file = teseladb_json::parse(text.as_bytes()).unwrap();
    let field = |k: &str| file.get(k).cloned().unwrap_or(teseladb_json::Value::Null);
    assert_eq!(field("kind").as_str(), Some("embed-speed"), "{text}");
    assert_eq!(field("model").as_str(), Some(MODEL), "{text}");
    assert_eq!(field("model_revision").as_str(), Some("r1"), "{text}");
    assert_eq!(field("corpus").as_str(), Some("speed-sample"), "{text}");
    assert_eq!(field("texts").as_u64(), Some(TEXTS as u64), "{text}");
    // Each word of the corpus is one token of the model.
    let tokens: usize = (0..TEXTS).map(words_of).sum();
    assert_eq!(field("tokens").as_u64(), Some(tokens as u64), "{text}");
    assert!(field("binary").as_str().is_some_and(|b| b.ends_with(" test")), "{text}");
    let reps = field("repetitions");
    let reps = reps.as_array().unwrap();
    assert_eq!(reps.len(), 3, "{text}");
    for r in reps {
        assert!(r.get("seconds").and_then(teseladb_json::Value::as_f64).is_some_and(|s| s > 0.0));
        assert!(
            r.get("peak_rss_bytes").and_then(teseladb_json::Value::as_u64).is_some_and(|b| b > 0)
        );
    }
    if let Ok(copy) = std::env::var("TESELADB_EMBED_MEASURE_COPY") {
        std::fs::write(copy, &text).unwrap();
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
