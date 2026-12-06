//! Tests of the default model inside the binary (026 T061, FR-002, FR-013, SC-016): the file is a read-only `static`
//! aligned to 64 bytes, one copy per process, whose descriptor is the one of `contracts/model-catalog.md` for
//! `teseladb/static-multilingual-1` and whose SHA-256 is its row's in the closed list; the crate carries the `NOTICE`
//! and the licence of its original and depends on nothing but `teseladb-embed`.

use teseladb_embed::builtin_list::CLOSED_LIST;
use teseladb_embed::executor::STATIC_NAME;
use teseladb_embed::listed::{find, hex};
use teseladb_embed::static_model::file::StaticModelFile;
use teseladb_embed::weights::descriptor::{Kind, Level, Pooling, TokenizerKind};
use teseladb_embed::weights::model_file::ModelFile;
use teseladb_embed_default::default_model;
use teseladb_names::{MODEL_DEFAULT, MODEL_STATIC_MULTILINGUAL_1};

/// The alignment of the tensors of a model file.
const ALIGNMENT: usize = 64;
/// The crate's folder.
const CRATE: &str = env!("CARGO_MANIFEST_DIR");

#[test]
fn the_file_is_a_static_aligned_to_64_bytes_and_one_copy_per_process() {
    let file = default_model();
    assert!(!file.is_empty());
    assert_eq!(file.as_ptr() as usize % ALIGNMENT, 0, "aligned to {ALIGNMENT} bytes");
    let again = default_model();
    assert!(std::ptr::eq(file, again), "the same bytes every time: one copy per process");
    let from_thread = std::thread::spawn(|| default_model().as_ptr() as usize).join().unwrap();
    assert_eq!(from_thread, file.as_ptr() as usize, "and in every thread");
}

#[test]
fn the_descriptor_is_the_catalogs_and_the_sha256_its_rows() {
    let file = default_model();
    let model = ModelFile::parse(file).expect("the default model's file reads");
    let d = model.descriptor();
    let row = find(MODEL_DEFAULT, CLOSED_LIST).expect("the default row");
    assert_eq!((d.name, d.version, d.license), (row.name, row.version, row.license));
    assert_eq!(d.name, MODEL_STATIC_MULTILINGUAL_1);
    assert_eq!((d.level, d.kind, d.executor), (Level::Static, Kind::Embedding, STATIC_NAME));
    assert_eq!((d.pooling, d.tokenizer), (Pooling::Mean, TokenizerKind::WordPiece));
    assert_eq!(Some(d.dimensions), row.dimensions);
    assert_eq!(d.matryoshka_dimensions, row.matryoshka_dimensions);
    assert_eq!(d.origin, format!("sha256:{}", hex(&row.original_sha256)));
    assert_eq!(model.digest(), &row.sha256);
    // The node reads it as any static model, the tokenizer included.
    let read = StaticModelFile::read(file).expect("a static model file");
    read.tokenizer(file).expect("its tokenizer");
    read.table(file).expect("its table");
}

#[test]
fn the_crate_carries_the_notice_and_licence_of_its_original() {
    let notice = std::fs::read_to_string(format!("{CRATE}/NOTICE")).expect("NOTICE");
    let row = find(MODEL_DEFAULT, CLOSED_LIST).unwrap();
    assert!(notice.contains(&hex(&row.original_sha256)), "NOTICE gives the pinned original");
    assert!(notice.contains(row.license), "NOTICE gives its licence");
    let licence =
        std::fs::read_to_string(format!("{CRATE}/LICENSE-APACHE")).expect("LICENSE-APACHE");
    assert!(licence.contains("Apache License") && licence.contains("Version 2.0"));
}

#[test]
fn the_crate_depends_on_nothing_but_the_embeddings_crate() {
    let manifest = std::fs::read_to_string(format!("{CRATE}/Cargo.toml")).unwrap();
    let mut section = "";
    let mut dependencies = Vec::new();
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
            continue;
        }
        // What the binary links: the dependencies of every target, not those of the tests.
        let linked = section.ends_with("dependencies]") && !section.contains("dev-dependencies");
        if linked && !line.is_empty() && !line.starts_with('#') {
            dependencies.push((section, line.split('=').next().unwrap_or("").trim()));
        }
    }
    assert_eq!(dependencies, [("[dependencies]", "teseladb-embed")]);
}
