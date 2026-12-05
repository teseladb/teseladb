//! The parts of the `embed` scenario that need no node: the corpus, the queries, the model of an origin, the counters
//! of the metrics, the peak memory of a process and the measure file of `contracts/embed-measures.md`.

use super::*;

#[test]
fn the_corpus_is_a_text_a_line_up_to_the_limit() {
    let content =
        "{\"id\": \"a\", \"text\": \"uno dos\"}\n\n{\"text\": \"tres\"}\n{\"text\": \"cuatro\"}\n";
    assert_eq!(corpus_texts(content, 10).unwrap(), ["uno dos", "tres", "cuatro"]);
    assert_eq!(corpus_texts(content, 2).unwrap(), ["uno dos", "tres"]);
    assert!(corpus_texts("{\"title\": \"x\"}", 10).unwrap_err().contains("line 1 has no text"));
    assert!(corpus_texts("no json", 10).unwrap_err().starts_with("line 1"));
}

#[test]
fn the_queries_are_the_first_words_of_each_text_once() {
    let long = "a b c d e f g h i j k";
    let texts = vec![long.to_owned(), "   ".to_owned(), "x y".to_owned(), long.to_owned()];
    assert_eq!(queries_of(&texts), ["a b c d e f g h", "x y"]);
    let many: Vec<String> = (0..QUERIES + 10).map(|i| format!("q{i}")).collect();
    assert_eq!(queries_of(&many).len(), QUERIES);
}

#[test]
fn the_model_and_its_revision_come_from_the_origin() {
    assert_eq!(
        model_of_origin("org/model at revision 73908c"),
        ("org/model".to_owned(), "73908c".to_owned())
    );
    assert_eq!(model_of_origin("somewhere"), ("somewhere".to_owned(), String::new()));
}

#[test]
fn a_counter_sums_the_lines_of_its_label() {
    let page = "# HELP teseladb_embed_tokens_total x\n\
                teseladb_embed_tokens_total{tenant=\"0\",index=\"embed\",level=\"1\"} 120\n\
                teseladb_embed_tokens_total{tenant=\"0\",index=\"other\",level=\"1\"} 7\n\
                teseladb_embed_tokens_total_other{index=\"embed\"} 9\n\
                teseladb_embed_tokens_total{tenant=\"1\",index=\"embed\",level=\"1\"} 30\n";
    assert_eq!(counter_sum(page, TOKENS, "index=\"embed\""), 150);
    assert_eq!(counter_sum(page, TOKENS, "index=\"none\""), 0);
}

#[test]
fn a_bson_vector_becomes_an_array_of_doubles() {
    let mut bytes = vec![0x27, 0];
    for x in [0.5f32, -2.0] {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    let v = Value::Binary { subtype: 9, bytes: bytes.clone() };
    assert_eq!(
        components_of(&v).unwrap(),
        Value::Array(vec![Value::Double(0.5), Value::Double(-2.0)])
    );
    bytes.push(0);
    assert!(components_of(&Value::Binary { subtype: 9, bytes }).is_err());
    assert!(components_of(&Value::Binary { subtype: 9, bytes: vec![0x03, 0, 1] }).is_err());
    assert!(components_of(&Value::Int32(1)).is_err());
}

/// The tokens of the texts are those the tokenizer of the model file gives; a file that is not a model is an error.
#[test]
fn the_tokens_are_those_of_the_model_files_tokenizer() {
    let file = crate::scenarios::embed::tests_model::static_file();
    let texts = vec!["gato negro".to_owned(), "perro".to_owned(), "xyz gato".to_owned()];
    assert_eq!(tokens_of(&file, &texts).unwrap(), 5);
    assert!(tokens_of(b"not a model", &texts).is_err());
}

#[test]
fn the_peak_memory_is_vmhwm() {
    let status = "Name:\tteseladb\nVmPeak:\t  900 kB\nVmHWM:\t    2048 kB\nVmRSS:\t 1024 kB\n";
    assert_eq!(peak_rss(status), Some(2048 * 1024));
    assert_eq!(peak_rss("Name:\tx\n"), None);
}

#[test]
fn the_corpus_is_named_by_its_file_and_the_binary_by_its_version_and_commit() {
    assert_eq!(
        corpus_name(Path::new("/data/miracl-es-speed-100000.jsonl")),
        "miracl-es-speed-100000"
    );
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    assert_eq!(binary_of("0.2.3", Some("abc123")), format!("0.2.3 {profile} abc123"));
    assert_eq!(binary_of("0.2.3", Some("")), format!("0.2.3 {profile}"));
    assert_eq!(binary_of("0.2.3", None), format!("0.2.3 {profile}"));
}

#[test]
fn the_recipe_is_a_node_of_one_core_with_memory_of_models() {
    let a = NodeArgs {
        recipe: RECIPE.to_owned(),
        params: vec![format!("models={MODEL_MEMORY}")],
        ..NodeArgs::default()
    };
    let cfg = node_config(&a).unwrap();
    assert_eq!(cfg.cores, Some(1));
    assert!(cfg.admin_listen.is_some());
    assert_eq!(cfg.inference.model_memory_free, MODEL_MEMORY);
    let bad = NodeArgs { params: vec!["models=lots".to_owned()], ..a.clone() };
    assert!(node_config(&bad).unwrap_err().contains("number of bytes"));
    let none = NodeArgs { params: Vec::new(), ..a };
    assert!(node_config(&none).unwrap_err().contains("--param models="));
}

/// The fields of the measure file are those `embed_record.py` reads for an `embed-speed` measure, with their types.
#[test]
fn the_measure_file_has_the_fields_of_the_contract() {
    let mut h = Histogram::new();
    for v in [1_000_000u64, 2_000_000, 3_000_000] {
        h.record(v);
    }
    let latencies = || Latencies { cold: h.clone(), warm: h.clone() };
    let m = Measured {
        model: ("org/model".to_owned(), "rev".to_owned()),
        corpus: "miracl-es-speed-100000".to_owned(),
        texts: 100,
        tokens: 2_500,
        repetitions: vec![
            Repetition { seconds: 1.5, peak_rss_bytes: 1 << 20 },
            Repetition { seconds: 1.25, peak_rss_bytes: 2 << 20 },
        ],
        query: latencies(),
        query_vector: latencies(),
        version: "0.2.3".to_owned(),
    };
    let file = measure_file(&m, "2026-12-05T10:00:00.000+00:00", "0.2.3 release abc");
    let text = |k: &str| file.get(k).and_then(teseladb_json::Value::as_str).map(str::to_owned);
    assert_eq!(text("kind").as_deref(), Some("embed-speed"));
    assert_eq!(text("side").as_deref(), Some("teseladb"));
    assert_eq!(text("tool").as_deref(), Some("teseladb-bench"));
    assert_eq!(text("model").as_deref(), Some("org/model"));
    assert_eq!(text("model_revision").as_deref(), Some("rev"));
    assert_eq!(text("corpus").as_deref(), Some("miracl-es-speed-100000"));
    assert_eq!(text("binary").as_deref(), Some("0.2.3 release abc"));
    assert!(text("tool_version").is_some_and(|v| !v.is_empty()));
    for (k, want) in [("cores", 1), ("texts", 100), ("tokens", 2_500)] {
        assert_eq!(file.get(k).and_then(teseladb_json::Value::as_u64), Some(want), "{k}");
    }
    let reps = file.get("repetitions").and_then(teseladb_json::Value::as_array).unwrap();
    assert_eq!(reps.len(), 2);
    assert_eq!(reps[1].get("seconds").and_then(teseladb_json::Value::as_f64), Some(1.25));
    assert_eq!(reps[1].get("peak_rss_bytes").and_then(teseladb_json::Value::as_u64), Some(2 << 20));
    let search = file.get("vector_search").unwrap();
    for mode in ["query", "queryVector"] {
        for cache in ["cold", "warm"] {
            for p in ["p50_ms", "p99_ms", "p999_ms"] {
                let v = search.get(mode).and_then(|m| m.get(cache)).and_then(|c| c.get(p));
                let v = v.and_then(teseladb_json::Value::as_f64).unwrap_or(0.0);
                assert!(v > 0.0, "{mode}.{cache}.{p}");
            }
        }
    }
    // The text written is JSON the dashboard reads back.
    let written = teseladb_json::to_string_pretty(&file).unwrap();
    assert_eq!(teseladb_json::parse(written.as_bytes()).unwrap(), file);
}
