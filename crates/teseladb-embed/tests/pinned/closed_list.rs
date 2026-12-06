//! The static models of the closed list from their pinned originals (026 T060, FR-002, FR-013, FR-014): each converts
//! to the SHA-256 of its row, with the row's name, version, licence and dimensions in the descriptor, and another
//! original is refused with both digests.

use teseladb_embed::builtin_list::CLOSED_LIST;
use teseladb_embed::listed::{ListedModel, ListedSource, convert, convert_checked, hex};
use teseladb_embed::weights::descriptor::{Kind, Level, Pooling};
use teseladb_embed::weights::model_file::ModelFile;

use super::{reader, with_flipped_byte};

fn static_rows() -> Vec<&'static ListedModel> {
    CLOSED_LIST.iter().filter(|r| matches!(r.source, ListedSource::Static { .. })).collect()
}

#[test]
fn each_static_model_converts_from_its_originals_to_the_sha256_of_the_list() {
    assert!(!static_rows().is_empty());
    for row in static_rows() {
        let imported = convert_checked(row, &mut reader(row)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(imported.sha256, row.sha256, "{}", row.name);
        let file = ModelFile::parse(&imported.file).expect(row.name);
        let d = file.descriptor();
        assert_eq!((d.name, d.version, d.license), (row.name, row.version, row.license));
        assert_eq!((d.level, d.kind, d.pooling), (Level::Static, Kind::Embedding, Pooling::Mean));
        assert_eq!(d.matryoshka_dimensions, row.matryoshka_dimensions, "{}", row.name);
        if let Some(dimensions) = row.dimensions {
            assert_eq!(d.dimensions, dimensions, "{}", row.name);
        }
    }
}

#[test]
fn another_static_original_is_refused_with_both_digests() {
    let row = static_rows()[0];
    let main = row.source.main();
    let err = convert(row, &mut with_flipped_byte(reader(row), main)).expect_err("another table");
    assert!(err.contains(&hex(&row.original_sha256)) && err.contains(main), "{err}");
    // The right originals with another SHA-256 in the row: refused by the model file's digest.
    let other = ListedModel { sha256: [7; 32], ..*row };
    let err = convert_checked(&other, &mut reader(row)).expect_err("another model file");
    assert!(err.contains(&hex(&row.sha256)) && err.contains(&hex(&[7; 32])), "{err}");
}
