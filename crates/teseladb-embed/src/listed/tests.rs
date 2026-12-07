//! Tests of the closed list the binary carries (026 T060, FR-002, FR-013, FR-014): one row per model of
//! `contracts/model-catalog.md` it converts, each with its version, licence and SHA-256, the alias of the default model
//! and the reading of the pinned list. The conversions from the pinned originals are in `tests/pinned/`.

use super::{ListedModel, ListedSource, digest, find, folder_in_list, hex};
use crate::builtin_list::CLOSED_LIST;

/// The licences a model of the list may carry (D-218).
const LICENSES: [&str; 3] = ["MIT", "Apache-2.0", "BSD-3-Clause"];

#[test]
fn the_list_has_one_row_per_static_model_of_the_catalog() {
    let names: Vec<&str> = CLOSED_LIST
        .iter()
        .filter(|r| matches!(r.source, ListedSource::Static { .. }))
        .map(|r| r.name)
        .collect();
    assert_eq!(
        names,
        [teseladb_names::MODEL_STATIC_MULTILINGUAL_1, teseladb_names::MODEL_STATIC_EN_1]
    );
    for row in CLOSED_LIST {
        assert!(row.name.starts_with(teseladb_names::MODEL_PREFIX), "{}", row.name);
        assert!(row.version >= 1, "{}", row.name);
        assert!(LICENSES.contains(&row.license), "{}: {}", row.name, row.license);
        assert_ne!(row.sha256, [0; 32], "{}: no SHA-256", row.name);
        let same = CLOSED_LIST.iter().filter(|other| other.name == row.name).count();
        assert_eq!(same, 1, "{} twice", row.name);
    }
}

#[test]
fn the_default_alias_names_the_multilingual_static_model() {
    let row = find(teseladb_names::MODEL_DEFAULT, CLOSED_LIST).expect("the default model");
    assert_eq!(row.name, teseladb_names::MODEL_STATIC_MULTILINGUAL_1);
    assert!(find("acme/none", CLOSED_LIST).is_none());
}

#[test]
fn a_row_finds_its_folder_in_the_pinned_list_by_its_digest() {
    let row = ListedModel { original_sha256: [0xab; 32], ..CLOSED_LIST[0] };
    let line = format!("{}  acme/model/resolve/1/{}\n", hex(&[0xab; 32]), row.source.main());
    let list = format!("# a comment\n{}  other/x\n{line}", hex(&[1; 32]));
    assert_eq!(folder_in_list(&list, &row).as_deref(), Some("acme/model/resolve/1"));
    let unknown = ListedModel { original_sha256: [2; 32], ..row };
    assert_eq!(folder_in_list(&list, &unknown), None);
}

/// A byte-level BPE `tokenizer.json` the graph import reads.
const BPE_JSON: &str = r#"{"version": "1.0", "truncation": null,
    "padding": {"strategy": "BatchLongest", "direction": "Right", "pad_to_multiple_of": null, "pad_id": 3,
        "pad_type_id": 0, "pad_token": "Ġ"},
    "added_tokens": [{"id": 4, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false,
        "normalized": false, "special": true}],
    "normalizer": null,
    "pre_tokenizer": {"type": "ByteLevel", "add_prefix_space": false, "trim_offsets": true, "use_regex": false},
    "post_processor": null, "decoder": null,
    "model": {"type": "BPE", "dropout": null, "unk_token": null, "continuing_subword_prefix": null,
        "end_of_word_suffix": null, "fuse_unk": false, "byte_fallback": false,
        "vocab": {"a": 0, "b": 1, "ab": 2, "Ġ": 3}, "merges": [["a", "b"]]}}"#;

/// The first row of the list whose source is of the kind `is_kind` says.
fn row_of(is_kind: fn(&ListedSource) -> bool) -> ListedModel {
    *CLOSED_LIST.iter().find(|r| is_kind(&r.source)).expect("a row of that kind")
}

/// The conversion of `row` pinned to `main`, the bytes of its table or graph, from files of which `others` gives each
/// one but the main file.
fn convert_from(row: ListedModel, main: &[u8], others: &dyn Fn(&str) -> Vec<u8>) -> String {
    let row = ListedModel { original_sha256: teseladb_hash::sha256(main), ..row };
    let main_path = row.source.main();
    let mut read = |path: &str| Ok(if path == main_path { main.to_vec() } else { others(path) });
    super::convert(&row, &mut read).map(|_| ()).expect_err("the conversion is refused")
}

#[test]
fn a_conversion_refused_by_the_importer_names_the_row() {
    let row = row_of(|s| matches!(s, ListedSource::Static { .. }));
    let message = convert_from(row, b"not a table", &|_| b"{}".to_vec());
    assert!(
        message.starts_with(&format!("the conversion of {} is refused: ", row.name)),
        "{message}"
    );
}

#[test]
fn a_graph_conversion_names_the_tokenizer_or_the_graph_it_refuses() {
    let row = row_of(|s| matches!(s, ListedSource::Onnx { .. }));
    let ListedSource::Onnx { tokenizer, .. } = row.source else { unreachable!() };
    let message = convert_from(row, b"not a graph", &|_| b"{".to_vec());
    assert!(message.starts_with(&format!("{tokenizer}: ")), "{message}");
    let message = convert_from(row, b"not a graph", &|_| BPE_JSON.as_bytes().to_vec());
    assert!(
        message.starts_with(&format!("the conversion of {} is refused: ", row.name)),
        "{message}"
    );
}

#[test]
fn a_sparse_conversion_checks_the_digest_and_the_bytes_of_its_query_weights() {
    let row = row_of(|s| matches!(s, ListedSource::Sparse { .. }));
    let ListedSource::Sparse { graph, tokenizer, query_weights, query_weights_sha256, activation } =
        row.source
    else {
        unreachable!()
    };
    let other = |path: &str| {
        if path == query_weights { b"other".to_vec() } else { BPE_JSON.as_bytes().to_vec() }
    };
    let message = convert_from(row, b"not a graph", &other);
    assert!(message.contains("is not the pinned original"), "{message}");
    assert!(message.contains(&hex(&query_weights_sha256)), "{message}");
    // The pinned digest of a table that is not one: the importer refuses it, naming the row.
    let table = b"not a table".to_vec();
    let pinned = ListedSource::Sparse {
        graph,
        tokenizer,
        query_weights,
        query_weights_sha256: teseladb_hash::sha256(&table),
        activation,
    };
    let row = ListedModel { source: pinned, ..row };
    let other = |path: &str| {
        if path == query_weights { table.clone() } else { BPE_JSON.as_bytes().to_vec() }
    };
    let message = convert_from(row, b"not a graph", &other);
    assert!(
        message.starts_with(&format!("the conversion of {} is refused: ", row.name)),
        "{message}"
    );
}

#[test]
fn only_a_sparse_row_has_a_folder_of_query_weights() {
    let row = row_of(|s| matches!(s, ListedSource::Static { .. }));
    let list = format!("{}  acme/model/table.bin\n", hex(&row.original_sha256));
    assert_eq!(super::sparse_originals_in_list(&list, &row), None);
}

#[test]
fn a_digest_is_read_from_its_hexadecimal_text() {
    let text = "00ff10ab".repeat(8);
    let bytes = digest(&text);
    assert_eq!(hex(&bytes), text);
}
