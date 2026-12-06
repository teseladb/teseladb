//! The conversion of the default model's table gives the bytes of the compatibility repository's tool (026 T058,
//! FR-005, FR-025). The fixed small tables are in `src/convert/tests.rs`; this one, 105,879 × 1,024 in float32, is too
//! large for the repository and is read from the pinned original. `embed/tools/quantize_static.py --dims 256` wrote
//! for it the int8 rows whose SHA-256 is pinned here, the scale below and no saturated value.

use super as pinned;
use teseladb_embed::convert::static_table::{FloatTable, find_table, quantize};
use teseladb_embed::listed::hex;
use teseladb_embed::weights::safetensors::SafeTensors;

/// The SHA-256 of the table of the default model's original, by which its line of the pinned list is found (the
/// origin is named only in the list, D-218).
const DEFAULT_TABLE_SHA256: &str =
    "8245ab78ee71dded845a82d2270fcb9e785b29dad0e1619f69d5390c47d9ba00";
/// The dimensions the default model keeps.
const DEFAULT_DIMENSIONS: usize = 256;
/// The rows of the table.
const DEFAULT_ROWS: usize = 105_879;
/// The SHA-256 of the int8 rows the tool wrote.
const DEFAULT_ROWS_SHA256: &str =
    "36c7f4344df356580a24c1bd27ecb38fc30ffbc76e30fbbbced20c8e4e908617";
/// The bytes of the float32 scale the tool wrote.
const DEFAULT_SCALE_BYTES: [u8; 4] = [0x11, 0x2c, 0x52, 0x3f];

#[test]
fn the_default_model_converts_to_the_bytes_of_the_tool() {
    let list = pinned::list();
    let relative = list
        .lines()
        .find_map(|line| line.strip_prefix(DEFAULT_TABLE_SHA256))
        .map(str::trim)
        .expect("the default model's table in the list");
    let original = pinned::read(relative);
    let file = SafeTensors::parse(&original).expect("the original parses");
    let table = FloatTable::from_safetensor(find_table(&file, None).expect("a table"))
        .expect("a float table");
    let ours = quantize(&table, DEFAULT_DIMENSIONS, None).expect("the conversion");
    assert_eq!((ours.vocabulary_rows(), ours.dimensions()), (DEFAULT_ROWS, DEFAULT_DIMENSIONS));
    let bytes: Vec<u8> = ours.rows().iter().map(|&v| v.to_le_bytes()[0]).collect();
    assert_eq!(hex(&teseladb_hash::sha256(&bytes)), DEFAULT_ROWS_SHA256, "the rows");
    assert_eq!(ours.scale().to_le_bytes(), DEFAULT_SCALE_BYTES, "the scale");
    assert_eq!(ours.saturated(), 0);
}
