//! Tests of the conversion of a static model's table (026 T058, FR-005, FR-025).
//!
//! The fixed tables of `tests/data/static/` were converted once by the conversion tool of the compatibility
//! repository (`embed/tools/quantize_static.py`, with `generate.py` of the same folder): `<case>.in.safetensors` is the
//! original table, `<case>.out.safetensors` what the tool wrote. The conversion here has to give the same bytes. The
//! tests pin the SHA-256 of each file so that the data cannot change without the tests saying so. The default model's
//! table, too large for the repository, is read from the pinned original and checked against the SHA-256 of the rows
//! the tool wrote for it.

use super::static_table::{
    ConvertError, FloatTable, StaticTable, find_table, quantize, token_weights, vocabulary_in_order,
};
use crate::weights::safetensors::{SafeDType, SafeTensors};

/// One table converted by the tool: its files, the dimensions and scale it was given, and what the tool printed.
struct ToolCase {
    input: &'static [u8],
    input_sha256: &'static str,
    output: &'static [u8],
    output_sha256: &'static str,
    dims: usize,
    scale: Option<f64>,
    saturated: u64,
}

const CASES: [ToolCase; 4] = [
    // A: the hand case of the tool's own tests, float32 and the default scale (127).
    ToolCase {
        input: include_bytes!("../../tests/data/static/table_a.in.safetensors"),
        input_sha256: "b9675899df74eb5d8a5aa2ac3be9ec1fba85d98096fe5f1e3881797720b2766f",
        output: include_bytes!("../../tests/data/static/table_a.out.safetensors"),
        output_sha256: "99c33a4c0a2f06826fc6ea62c071e479463c4997d43312775b4f641fdd3b75af",
        dims: 2,
        scale: None,
        saturated: 0,
    },
    // B: float32 with scale 3: the exact product float32(1/6) * 3, halves to even and saturation on both sides.
    ToolCase {
        input: include_bytes!("../../tests/data/static/table_b.in.safetensors"),
        input_sha256: "ea2f20941974b008b43218610364109ea9677e9f0c9c4f1936572718b0982265",
        output: include_bytes!("../../tests/data/static/table_b.out.safetensors"),
        output_sha256: "443e965826690c45576e269b62ec5526aea5f65c09835052f603fae5ff61c98a",
        dims: 8,
        scale: Some(3.0),
        saturated: 4,
    },
    // C: float16, 50 x 24 cut to 16 dimensions, default scale.
    ToolCase {
        input: include_bytes!("../../tests/data/static/table_c.in.safetensors"),
        input_sha256: "2e40b99050d360ab2464e6f455e0cd88e1e08e4b2e8eaaf7ca1a0cdbab0a002c",
        output: include_bytes!("../../tests/data/static/table_c.out.safetensors"),
        output_sha256: "e7ecf7c33553ba01c184a06b4065c379912fcb5d451e3e1753db9914df0c3742",
        dims: 16,
        scale: None,
        saturated: 0,
    },
    // D: float64, 33 x 20 kept whole, scale 64 that saturates its largest values.
    ToolCase {
        input: include_bytes!("../../tests/data/static/table_d.in.safetensors"),
        input_sha256: "4b66b2e50c3016ed2d0e363bcd16c47eed50f10185b6b5dce65d0ea56e57096f",
        output: include_bytes!("../../tests/data/static/table_d.out.safetensors"),
        output_sha256: "d946843dfe3a126b3559eddffefeb8d76583982f1476a39e92edacdecb17fb2c",
        dims: 20,
        scale: Some(64.0),
        saturated: 26,
    },
];

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn convert(case: &ToolCase) -> StaticTable {
    let file = SafeTensors::parse(case.input).expect("the input parses");
    let table = FloatTable::from_safetensor(find_table(&file, None).expect("a table"))
        .expect("a float table");
    quantize(&table, case.dims, case.scale).expect("the conversion")
}

#[test]
fn the_test_data_is_the_one_the_tool_wrote() {
    for case in &CASES {
        assert_eq!(hex(&teseladb_hash::sha256(case.input)), case.input_sha256);
        assert_eq!(hex(&teseladb_hash::sha256(case.output)), case.output_sha256);
    }
}

#[test]
fn each_fixed_table_converts_to_the_bytes_of_the_tool() {
    for (i, case) in CASES.iter().enumerate() {
        let ours = convert(case);
        let tool = SafeTensors::parse(case.output).expect("the output parses");
        let rows = tool.tensor("embeddings").expect("the tool's table");
        assert_eq!(rows.dtype(), SafeDType::I8, "case {i}");
        assert_eq!(
            rows.shape().dims(),
            [ours.vocabulary_rows() as u64, ours.dimensions() as u64],
            "case {i}"
        );
        let our_bytes: Vec<u8> = ours.rows().iter().map(|&v| v.to_le_bytes()[0]).collect();
        assert_eq!(our_bytes, rows.bytes(), "case {i}: the rows");
        let scale = tool.tensor("scale").expect("the tool's scale");
        assert_eq!(scale.bytes(), ours.scale().to_le_bytes(), "case {i}: the scale");
        assert_eq!(ours.saturated(), case.saturated, "case {i}: the saturated values");
    }
}

#[test]
fn the_hand_case_truncates_scales_and_rounds_half_to_even() {
    // 127 / max(|0.5|, |-1|, |1|, |0|) = 127; 0.5 * 127 = 63.5 rounds to the even 64.
    let table = FloatTable::new(vec![0.5, -1.0, 9.0, 1.0, 0.0, -9.0], 2, 3).unwrap();
    let ours = quantize(&table, 2, None).unwrap();
    assert_eq!(ours.scale(), 127.0);
    assert_eq!(ours.rows(), [64, -127, 127, 0]);
}

#[test]
fn rounds_half_to_even_and_saturates_symmetrically() {
    let table = FloatTable::new(vec![0.5, 1.5, 2.5, -0.5, -1.5, -2.5, 0.49, 2.51], 1, 8).unwrap();
    assert_eq!(quantize(&table, 8, Some(1.0)).unwrap().rows(), [0, 2, 2, 0, -2, -2, 0, 3]);
    let table = FloatTable::new(vec![2.0, -3.0, 1.0, -1.27, -1.28], 1, 5).unwrap();
    let ours = quantize(&table, 5, Some(100.0)).unwrap();
    // -128 is never written: the range is symmetric.
    assert_eq!(ours.rows(), [127, -127, 100, -127, -127]);
    assert_eq!(ours.saturated(), 3);
}

#[test]
fn multiplies_in_f64_before_rounding() {
    // float32(1/6) * 3 is 0.50000001490116119384765625 exactly, which rounds to 1; the product rounded to float32
    // first would be 0.5, which rounds to the even 0.
    let sixth = 1.0f32 / 6.0;
    assert_eq!(f64::from(sixth) * 3.0, 0.500_000_014_901_161_2);
    assert_eq!(sixth * 3.0, 0.5);
    let table = FloatTable::new(vec![sixth], 1, 1).unwrap();
    assert_eq!(quantize(&table, 1, Some(3.0)).unwrap().rows(), [1]);
}

#[test]
fn the_default_scale_is_127_over_the_largest_magnitude_in_float32() {
    let table = FloatTable::new(vec![0.3], 1, 1).unwrap();
    let expected = (127.0 / f64::from(0.3f32)) as f32;
    assert_eq!(quantize(&table, 1, None).unwrap().scale().to_bits(), expected.to_bits());
}

#[test]
fn rejects_dimensions_outside_the_table() {
    let table = FloatTable::new(vec![1.0; 6], 2, 3).unwrap();
    for dims in [0, 4] {
        assert_eq!(
            quantize(&table, dims, None),
            Err(ConvertError::DimensionsOutOfRange { dimensions: dims, columns: 3 })
        );
    }
}

#[test]
fn rejects_values_that_are_not_finite_in_the_kept_columns_only() {
    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let table = FloatTable::new(vec![1.0, value], 1, 2).unwrap();
        assert_eq!(quantize(&table, 2, None), Err(ConvertError::NotFinite { row: 0, column: 1 }));
        assert!(quantize(&table, 1, None).is_ok());
    }
}

#[test]
fn rejects_a_table_of_zeros_without_a_scale_and_a_scale_that_is_not_a_positive_float32() {
    let zeros = FloatTable::new(vec![0.0; 4], 2, 2).unwrap();
    assert_eq!(quantize(&zeros, 2, None), Err(ConvertError::ZeroTable));
    let ones = FloatTable::new(vec![1.0; 4], 2, 2).unwrap();
    for scale in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e300] {
        assert!(matches!(quantize(&ones, 2, Some(scale)), Err(ConvertError::BadScale(_))));
    }
}

#[test]
fn a_float_table_needs_as_many_values_as_rows_times_columns() {
    assert_eq!(
        FloatTable::new(vec![1.0; 5], 2, 3),
        Err(ConvertError::TableShape { values: 5, rows: 2, columns: 3 })
    );
}

#[test]
fn reads_float16_float32_and_float64_tables_as_numpy_casts_them() {
    // float16: 1, -2, the smallest subnormal (2^-24), the largest one (-1023 × 2^-24), the largest finite (65504)
    // and -0. The expected values are written as bits: `powi` is not correctly rounded, and Miri makes its last bit
    // vary on purpose.
    let mut bytes = Vec::new();
    for h in [0x3c00u16, 0xc000, 0x0001, 0x83ff, 0x7bff, 0x8000] {
        bytes.extend_from_slice(&h.to_le_bytes());
    }
    let file = safetensors_file("embeddings", "F16", &[1, 6], &bytes);
    let parsed = SafeTensors::parse(&file).unwrap();
    let table = FloatTable::from_safetensor(find_table(&parsed, None).unwrap()).unwrap();
    let bits: Vec<u32> = table.values().iter().map(|v| v.to_bits()).collect();
    // 2^-24 is 0x3380_0000; -1023 × 2^-24 = -(1 + 1022/1024) × 2^-15 is 0xb87f_c000.
    assert_eq!(
        bits,
        [0x3f80_0000, 0xc000_0000, 0x3380_0000, 0xb87f_c000, 0x477f_e000, 0x8000_0000]
    );
    // float64 is rounded to the nearest float32, ties to even: 1 + 2^-24 lies halfway between 1 and the next float32.
    let x = f64::from_bits(0x3ff0_0000_1000_0000);
    let file = safetensors_file("embedding.weight", "F64", &[1, 1], &x.to_le_bytes());
    let parsed = SafeTensors::parse(&file).unwrap();
    let table = FloatTable::from_safetensor(find_table(&parsed, None).unwrap()).unwrap();
    assert_eq!(table.values(), [1.0]);
}

#[test]
fn rejects_a_table_of_another_type_or_rank() {
    let file = safetensors_file("embeddings", "I8", &[1, 2], &[1, 2]);
    let parsed = SafeTensors::parse(&file).unwrap();
    assert_eq!(
        FloatTable::from_safetensor(find_table(&parsed, None).unwrap()),
        Err(ConvertError::TableType(SafeDType::I8))
    );
    let file = safetensors_file("embeddings", "F32", &[2], &[0; 8]);
    let parsed = SafeTensors::parse(&file).unwrap();
    assert_eq!(
        FloatTable::from_safetensor(find_table(&parsed, None).unwrap()),
        Err(ConvertError::TableRank(1))
    );
}

#[test]
fn the_table_is_found_under_either_authors_name_or_the_one_asked() {
    let file = safetensors_file("other", "F32", &[1, 1], &[0; 4]);
    let parsed = SafeTensors::parse(&file).unwrap();
    assert_eq!(find_table(&parsed, Some("other")).unwrap().name(), "other");
    assert_eq!(find_table(&parsed, None), Err(ConvertError::TableNotFound));
}

#[test]
fn token_weights_are_one_without_a_source_and_whole_bytes_with_one() {
    assert_eq!(token_weights(None, 3), Ok(vec![1, 1, 1]));
    assert_eq!(token_weights(Some(&[0.0, 2.0, 255.0]), 3), Ok(vec![0, 2, 255]));
    assert_eq!(
        token_weights(Some(&[1.0, 2.0]), 3),
        Err(ConvertError::WeightCount { weights: 2, rows: 3 })
    );
    for bad in [0.5, -1.0, 256.0, f32::NAN] {
        assert_eq!(
            token_weights(Some(&[1.0, bad]), 2),
            Err(ConvertError::WeightNotByte { row: 1 })
        );
    }
}

#[test]
fn the_vocabulary_keeps_the_order_of_the_original() {
    let tokens = vec!["[PAD]".to_owned(), "hola".to_owned(), "##s".to_owned()];
    assert_eq!(vocabulary_in_order(&tokens, 3), Ok(tokens.clone()));
    assert_eq!(
        vocabulary_in_order(&tokens, 4),
        Err(ConvertError::VocabularyCount { tokens: 3, rows: 4 })
    );
    let repeated = vec!["a".to_owned(), "b".to_owned(), "a".to_owned()];
    assert_eq!(vocabulary_in_order(&repeated, 3), Err(ConvertError::RepeatedToken { row: 2 }));
}

/// The repository, from the crate's folder.
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The pinned list of the weights, whose files `scripts/fetch-pinned.sh` brings under `.tools/embed/`.
const WEIGHTS_LIST: &str = "scripts/embed-weights.sha256";
/// The SHA-256 of the table of the default model's original, by which its line of [`WEIGHTS_LIST`] is found (the
/// origin is named only in the list, D-218).
const DEFAULT_TABLE_SHA256: &str =
    "8245ab78ee71dded845a82d2270fcb9e785b29dad0e1619f69d5390c47d9ba00";
/// The dimensions the default model keeps.
const DEFAULT_DIMENSIONS: usize = 256;
/// What the tool wrote for the default model with `--dims 256` and the default scale: the SHA-256 of its int8 rows
/// (105,879 × 256) and the bytes of its float32 scale. Its run printed `"saturated": 0`.
const DEFAULT_ROWS_SHA256: &str =
    "36c7f4344df356580a24c1bd27ecb38fc30ffbc76e30fbbbced20c8e4e908617";
const DEFAULT_SCALE_BYTES: [u8; 4] = [0x11, 0x2c, 0x52, 0x3f];
const DEFAULT_ROWS: usize = 105_879;

#[test]
fn the_default_model_converts_to_the_bytes_of_the_tool() {
    let list = std::fs::read_to_string(format!("{REPOSITORY}/{WEIGHTS_LIST}")).expect("the list");
    let relative = list
        .lines()
        .find_map(|line| line.strip_prefix(DEFAULT_TABLE_SHA256))
        .map(str::trim)
        .expect("the default model's table in the list");
    let path = format!("{REPOSITORY}/.tools/embed/{relative}");
    let original = std::fs::read(&path).unwrap_or_else(|e| {
        panic!("cannot open {path} ({e}); fetch it with scripts/fetch-pinned.sh {WEIGHTS_LIST}")
    });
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

/// A safetensors file with one tensor, as the format lays it out.
fn safetensors_file(name: &str, dtype: &str, shape: &[u64], data: &[u8]) -> Vec<u8> {
    let dims: Vec<String> = shape.iter().map(u64::to_string).collect();
    let mut header = format!(
        "{{\"{name}\":{{\"dtype\":\"{dtype}\",\"shape\":[{}],\"data_offsets\":[0,{}]}}}}",
        dims.join(","),
        data.len()
    )
    .into_bytes();
    while header.len() % 8 != 0 {
        header.push(b' ');
    }
    let mut file = (header.len() as u64).to_le_bytes().to_vec();
    file.extend_from_slice(&header);
    file.extend_from_slice(data);
    file
}
