// Origin: d7b555e8100fce9649416b5152e6e21d55321b19547e541cd495906fd3378eab
//! The tests of MRotaryEmbedding (026 T261), translated from the original's
//! `test/contrib_ops/mrotary_embedding_op_test.cc`: its data tests in float on the CPU and its CPU checks. The
//! original runs its tests of empty inputs and of a negative `rotary_embedding_dim` on GPU providers only; they run
//! here on the CPU, whose kernel takes the same path (its constructor refuses the attribute with the same message).
//! Its test of positions outside the caches that GPU providers copy through stays out: the CPU refuses them, as
//! `rejects_position_ids_out_of_range` checks. The 16-bit float runs stay out with the 16-bit kernel.

use teseladb_infer::model::AttrValue;
use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const MROTARY_EMBEDDING: &str = "MRotaryEmbedding";

const INPUT_DATA: [f32; 24] = [
    1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0,
    18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0,
];
/// T, H and W positions of the two tokens.
const POSITION_IDS: [i64; 6] = [0, 1, 1, 2, 2, 3];
const COS_CACHE: [f32; 12] =
    [1.00, 1.01, 1.02, 1.10, 1.11, 1.12, 1.20, 1.21, 1.22, 1.30, 1.31, 1.32];
const SIN_CACHE: [f32; 12] =
    [0.10, 0.11, 0.12, 0.15, 0.16, 0.17, 0.20, 0.21, 0.22, 0.25, 0.26, 0.27];

/// The attributes of a node of the operator.
struct Attributes<'a> {
    num_heads: i64,
    rotary_embedding_dim: Option<i64>,
    mrope_layout: i64,
    interleaved: i64,
    scale: Option<f32>,
    mrope_section: &'a [i64],
}

fn tester(a: &Attributes<'_>) -> OpTester {
    let mut test = OpTester::with_domain(MROTARY_EMBEDDING, 1, ONNX_DOMAIN_CONTRIB);
    test.add_attribute_int("num_heads", a.num_heads);
    if let Some(dim) = a.rotary_embedding_dim {
        test.add_attribute_int("rotary_embedding_dim", dim);
    }
    test.add_attribute_int("mrope_layout", a.mrope_layout);
    test.add_attribute_int("interleaved", a.interleaved);
    if let Some(scale) = a.scale {
        test.add_attribute_float("scale", scale);
    }
    test.add_attribute("mrope_section", AttrValue::Ints(a.mrope_section.to_vec()));
    test
}

/// The data of a run.
struct Data<'a> {
    input_shape: &'a [usize],
    input_data: &'a [f32],
    position_ids: &'a [i64],
    cos_cache: &'a [f32],
    sin_cache: &'a [f32],
    expected_output: &'a [f32],
}

/// The original's `RunMRotaryEmbeddingTest` in float on the CPU: caches of 4 rows.
fn run_test(d: &Data<'_>, attributes: &Attributes<'_>) {
    let rank = d.input_shape.len();
    let position_ids_shape = [3, d.input_shape[0], d.input_shape[rank - 2]];
    let rotary = attributes.rotary_embedding_dim.unwrap_or(0) as usize;
    let cache_shape = [4, rotary / 2];
    let mut test = tester(attributes);
    test.add_input::<f32>(d.input_shape, d.input_data);
    test.add_input::<i64>(&position_ids_shape, d.position_ids);
    test.add_input::<f32>(&cache_shape, d.cos_cache);
    test.add_input::<f32>(&cache_shape, d.sin_cache);
    test.add_output::<f32>(d.input_shape, d.expected_output);
    test.run();
}

/// The original's `RunMRotaryEmbeddingTests`: two heads and a rotary dimension of 6.
fn run_tests(
    input_shape: &[usize],
    expected: &[f32],
    section: &[i64],
    layout: i64,
    interleaved: i64,
    scale: f32,
) {
    let attributes = Attributes {
        num_heads: 2,
        rotary_embedding_dim: Some(6),
        mrope_layout: layout,
        interleaved,
        scale: Some(scale),
        mrope_section: section,
    };
    let data = Data {
        input_shape,
        input_data: &INPUT_DATA,
        position_ids: &POSITION_IDS,
        cos_cache: &COS_CACHE,
        sin_cache: &SIN_CACHE,
        expected_output: expected,
    };
    run_test(&data, &attributes);
}

#[test]
fn sectioned_rank3() {
    let expected = [
        0.60, 1.42, 2.34, 4.10, 5.87, 7.98, 6.00, 7.12, 8.34, 10.70, 13.49, 16.62, 11.90, 13.37,
        14.94, 19.55, 23.51, 27.81, 17.60, 19.37, 21.24, 27.05, 32.03, 37.35,
    ];
    run_tests(&[1, 2, 12], &expected, &[1, 1, 1], 0, 0, 1.0);
}

#[test]
fn interleaved_rank4() {
    let expected = [
        0.40, 1.05, 1.345, 2.46, 2.39, 4.21, 3.25, 4.925, 4.395, 6.995, 5.64, 9.405, 5.80, 7.65,
        7.045, 10.08, 8.39, 12.85, 8.95, 12.425, 10.395, 15.515, 11.94, 18.945,
    ];
    run_tests(&[1, 2, 2, 6], &expected, &[1, 1, 1], 1, 1, 0.5);
}

#[test]
fn partial_rotary_dimension_copies_tail() {
    let attributes = Attributes {
        num_heads: 1,
        rotary_embedding_dim: Some(6),
        mrope_layout: 0,
        interleaved: 0,
        scale: Some(1.0),
        mrope_section: &[1, 1, 1],
    };
    let data = Data {
        input_shape: &[1, 1, 8],
        input_data: &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
        position_ids: &[0, 0, 0],
        cos_cache: &[0.0; 12],
        sin_cache: &[1.0; 12],
        expected_output: &[-4.0, -5.0, -6.0, 1.0, 2.0, 3.0, 7.0, 8.0],
    };
    run_test(&data, &attributes);
}

/// A node of `input` (`dims`), positions of shape (3, 1, 1) at 0, caches of shape `cache` (cos ones, sin zeros) and
/// `attributes`, and its expected failure.
fn rejects(
    dims: &[usize],
    cache: &[usize],
    positions: &[i64],
    attributes: &Attributes<'_>,
    expected: &str,
) {
    let len: usize = dims.iter().product();
    let cache_len: usize = cache.iter().product();
    let mut test = tester(attributes);
    test.add_input::<f32>(dims, &(1..=len).map(|v| v as f32).collect::<Vec<_>>());
    test.add_input::<i64>(&[3, 1, 1], positions);
    test.add_input::<f32>(cache, &vec![1.0; cache_len]);
    test.add_input::<f32>(cache, &vec![0.0; cache_len]);
    test.add_output::<f32>(dims, &vec![0.0; len]);
    test.run_expect_failure(expected);
}

#[test]
fn rejects_odd_rotary_embedding_dim() {
    let attributes = Attributes {
        num_heads: 1,
        rotary_embedding_dim: Some(3),
        mrope_layout: 0,
        interleaved: 1,
        scale: None,
        mrope_section: &[1, 0, 0],
    };
    rejects(
        &[1, 1, 3],
        &[1, 1],
        &[0, 0, 0],
        &attributes,
        "effective rotary_embedding_dim must be positive and even for non-empty inputs",
    );
}

#[test]
fn rejects_mrope_section_sum_overflow() {
    let max = i64::from(i32::MAX);
    let attributes = Attributes {
        num_heads: 1,
        rotary_embedding_dim: Some(2),
        mrope_layout: 1,
        interleaved: 0,
        scale: None,
        mrope_section: &[max, max, 3],
    };
    rejects(&[1, 1, 2], &[1, 1], &[0, 0, 0], &attributes, "sum of 'mrope_section'");
}

#[test]
fn rejects_negative_rotary_embedding_dim_attribute() {
    let attributes = Attributes {
        num_heads: 1,
        rotary_embedding_dim: Some(-1),
        mrope_layout: 0,
        interleaved: 0,
        scale: None,
        mrope_section: &[1, 0, 0],
    };
    rejects(&[1, 1, 2], &[1, 1], &[0, 0, 0], &attributes, "rotary_embedding_dim must be in range");
}

/// The CPU refuses a position outside the caches in each of the three streams.
#[test]
fn rejects_position_ids_out_of_range() {
    let attributes = Attributes {
        num_heads: 1,
        rotary_embedding_dim: Some(6),
        mrope_layout: 0,
        interleaved: 0,
        scale: None,
        mrope_section: &[1, 1, 1],
    };
    for stream in 0..3 {
        for invalid in [i64::MIN, -(1 << 32), -1, 2, 1 << 32] {
            let mut positions = [0; 3];
            positions[stream] = invalid;
            rejects(
                &[1, 1, 1, 6],
                &[2, 3],
                &positions,
                &attributes,
                &format!(
                    "MRotaryEmbedding: position_ids value {invalid} at stream {stream}, index 0"
                ),
            );
        }
    }
}

#[test]
fn empty_rank3_input() {
    let attributes = Attributes {
        num_heads: 1,
        rotary_embedding_dim: None,
        mrope_layout: 0,
        interleaved: 0,
        scale: None,
        mrope_section: &[0, 0, 0],
    };
    let mut test = tester(&attributes);
    test.add_input::<f32>(&[1, 1, 0], &[]);
    test.add_input::<i64>(&[3, 1, 1], &[0, 0, 0]);
    test.add_input::<f32>(&[1, 0], &[]);
    test.add_input::<f32>(&[1, 0], &[]);
    test.add_output::<f32>(&[1, 1, 0], &[]);
    test.run();
}

#[test]
fn empty_rank4_input() {
    let attributes = Attributes {
        num_heads: 2,
        rotary_embedding_dim: Some(6),
        mrope_layout: 0,
        interleaved: 0,
        scale: None,
        mrope_section: &[1, 1, 1],
    };
    let mut test = tester(&attributes);
    test.add_input::<f32>(&[1, 2, 0, 6], &[]);
    test.add_input::<i64>(&[3, 1, 0], &[]);
    test.add_input::<f32>(&[1, 3], &[1.0, 1.0, 1.0]);
    test.add_input::<f32>(&[1, 3], &[0.0, 0.0, 0.0]);
    test.add_output::<f32>(&[1, 2, 0, 6], &[]);
    test.run();
}
