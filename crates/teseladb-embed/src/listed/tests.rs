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

#[test]
fn a_digest_is_read_from_its_hexadecimal_text() {
    let text = "00ff10ab".repeat(8);
    let bytes = digest(&text);
    assert_eq!(hex(&bytes), text);
}
