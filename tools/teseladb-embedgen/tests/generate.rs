//! Tests of the generator of the closed list (026 T060, FR-002, FR-013, FR-014): the committed list and default model
//! file are what the pinned originals give, the list the binary carries is the generator's rendering of its recipes,
//! and a file whose SHA-256 is not the pinned list's, or a model whose original is not in it, stops the generation.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use teseladb_embed::builtin_list::CLOSED_LIST;
use teseladb_embed::listed::{ListedModel, ListedSource, hex};
use teseladb_embedgen::{
    DEFAULT_MODEL, DEFAULT_TMODEL, EXPORTED_LIST, LIST_RS, RECIPES, WEIGHTS_DIR, WEIGHTS_LIST,
    generate, pinned_digests, read_pinned, render, run,
};

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("teseladb-embedgen-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_committed_files_are_what_the_pinned_originals_give() {
    let message = run(&["--check".to_owned()], root()).unwrap_or_else(|e| panic!("{e}"));
    assert!(message.starts_with(&format!("{} rows", RECIPES.len())), "{message}");
}

#[test]
fn the_list_the_binary_carries_is_the_rendering_of_the_recipes() {
    let committed = std::fs::read_to_string(root().join(LIST_RS)).unwrap();
    assert_eq!(render(CLOSED_LIST), committed);
    assert_eq!(CLOSED_LIST.len(), RECIPES.len());
    for (row, recipe) in CLOSED_LIST.iter().zip(&RECIPES) {
        assert_eq!(ListedModel { sha256: recipe.sha256, ..*row }, *recipe, "{}", row.name);
    }
    let default = std::fs::read(root().join(DEFAULT_TMODEL)).unwrap();
    let row = CLOSED_LIST.iter().find(|r| r.name == DEFAULT_MODEL).unwrap();
    // A model file's SHA-256 is the one of the bytes before its closing 32, which it carries there.
    let (body, closing) = default.split_at(default.len() - 32);
    assert_eq!(closing, row.sha256, "the default model's file is its row's");
    assert_eq!(teseladb_hash::sha256(body), row.sha256);
}

#[test]
fn a_file_with_another_sha256_than_the_list_is_refused() {
    let dir = scratch("digest");
    let path = "acme/model/resolve/0/table.bin";
    std::fs::create_dir_all(dir.join(WEIGHTS_DIR).join("acme/model/resolve/0")).unwrap();
    std::fs::write(dir.join(WEIGHTS_DIR).join(path), b"other bytes").unwrap();
    let pinned = hex(&teseladb_hash::sha256(b"pinned bytes"));
    let digests: BTreeMap<String, String> = [(path.to_owned(), pinned.clone())].into();
    let err = read_pinned(&dir, &digests, path).unwrap_err();
    assert!(err.contains(&pinned) && err.contains(path), "{err}");
    let err = read_pinned(&dir, &digests, "acme/model/resolve/0/missing.bin").unwrap_err();
    assert!(err.contains("not in"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_model_whose_original_is_not_in_the_list_is_refused() {
    let unknown = ListedModel { original_sha256: [9; 32], ..RECIPES[0] };
    let err = generate(root(), &[unknown]).unwrap_err();
    assert!(err.contains(&hex(&[9; 32])) && err.contains(WEIGHTS_LIST), "{err}");
}

#[test]
fn the_pinned_list_is_read_line_by_line() {
    let list = std::fs::read_to_string(root().join(WEIGHTS_LIST)).unwrap();
    let digests = pinned_digests(&list).unwrap();
    let exported = std::fs::read_to_string(root().join(EXPORTED_LIST)).unwrap();
    let exported = pinned_digests(&exported).unwrap();
    let pinned = |list: &BTreeMap<String, String>, digest: &[u8; 32]| {
        list.values().any(|d| *d == hex(digest))
    };
    for recipe in &RECIPES {
        // A sparse model's graph is the exporter's (D-234); its query weight table is the author's.
        let (graphs, original) = match recipe.source {
            ListedSource::Sparse { query_weights_sha256, .. } => {
                assert!(pinned(&digests, &query_weights_sha256), "{}", recipe.name);
                (&exported, &recipe.original_sha256)
            }
            ListedSource::Static { .. } | ListedSource::Onnx { .. } => {
                (&digests, &recipe.original_sha256)
            }
        };
        assert!(pinned(graphs, original), "{}", recipe.name);
    }
    assert!(pinned_digests("short  a/b").is_err());
}
