//! RotaryEmbedding of the standard domain against a plain reference (026 T258): the translated tests of the original
//! compare with an absolute tolerance of 0.002, so each layout of the kernel (3D and 4D input, positions or one cache
//! row per token, interleaved or not, part of the head rotated) is run on random data and compared with the rows
//! turned one by one by the element-by-element rotation of `teseladb-infer-math`.

use teseladb_infer_math::func;

use crate::tests::support::{OpTester, uniform};

/// The tolerance: the vector rotation and the element-by-element one differ only in the rounding of a fused
/// multiply-add.
const TOLERANCE: f32 = 1e-6;

struct Case {
    rank4: bool,
    interleaved: bool,
    positions: bool,
    rotary_dim: usize,
}

const BATCH: usize = 2;
const SEQUENCE: usize = 3;
const HEADS: usize = 2;
const HEAD: usize = 8;
const MAX_SEQUENCE: usize = 5;

/// The expected output: each head of each token turned by its cache row, the rest of the head copied.
fn reference(c: &Case, input: &[f32], positions: &[i64], cos: &[f32], sin: &[f32]) -> Vec<f32> {
    let rot = if c.rotary_dim > 0 { c.rotary_dim } else { HEAD };
    let half = rot / 2;
    let mut output = input.to_vec();
    for b in 0..BATCH {
        for s in 0..SEQUENCE {
            for n in 0..HEADS {
                let at = if c.rank4 {
                    ((b * HEADS + n) * SEQUENCE + s) * HEAD
                } else {
                    ((b * SEQUENCE + s) * HEADS + n) * HEAD
                };
                let token = b * SEQUENCE + s;
                let row = if c.positions { positions[token] as usize } else { token };
                let (cos, sin) =
                    (&cos[row * half..(row + 1) * half], &sin[row * half..(row + 1) * half]);
                func::rotary_one_row_reference(
                    &input[at..at + rot],
                    sin,
                    cos,
                    c.interleaved,
                    &mut output[at..at + rot],
                )
                .expect("a row of the rotation");
            }
        }
    }
    output
}

fn check(c: &Case, seed: u64) {
    let rot = if c.rotary_dim > 0 { c.rotary_dim } else { HEAD };
    let half = rot / 2;
    let input = uniform(seed, BATCH * SEQUENCE * HEADS * HEAD, -2.0, 2.0);
    let rows = if c.positions { MAX_SEQUENCE } else { BATCH * SEQUENCE };
    let cos = uniform(seed + 1, rows * half, -1.0, 1.0);
    let sin = uniform(seed + 2, rows * half, -1.0, 1.0);
    let positions: Vec<i64> =
        (0..BATCH * SEQUENCE).map(|i| ((i * 3 + 1) % MAX_SEQUENCE) as i64).collect();
    let want = reference(c, &input, &positions, &cos, &sin);
    let mut test = OpTester::with_opset("RotaryEmbedding", 23);
    test.add_attribute_int("interleaved", i64::from(c.interleaved));
    test.add_attribute_int("num_heads", HEADS as i64);
    if c.rotary_dim > 0 {
        test.add_attribute_int("rotary_embedding_dim", c.rotary_dim as i64);
    }
    let dims = if c.rank4 {
        vec![BATCH, HEADS, SEQUENCE, HEAD]
    } else {
        vec![BATCH, SEQUENCE, HEADS * HEAD]
    };
    let cache_dims =
        if c.positions { vec![MAX_SEQUENCE, half] } else { vec![BATCH, SEQUENCE, half] };
    test.add_input::<f32>(&dims, &input);
    test.add_input::<f32>(&cache_dims, &cos);
    test.add_input::<f32>(&cache_dims, &sin);
    if c.positions {
        test.add_input::<i64>(&[BATCH, SEQUENCE], &positions);
    } else {
        test.add_optional_input_edge::<i64>();
    }
    test.add_output::<f32>(&dims, &want);
    let have = test.outputs().expect("the kernel runs")[0].to_vec::<f32>().expect("float output");
    for (i, (h, w)) in have.iter().zip(&want).enumerate() {
        assert!((h - w).abs() <= TOLERANCE, "rank4={} element {i} is {h}, expected {w}", c.rank4);
    }
}

#[test]
fn every_layout_matches_the_rows_turned_one_by_one() {
    let mut seed = 1;
    for rank4 in [false, true] {
        for interleaved in [false, true] {
            for positions in [false, true] {
                for rotary_dim in [0, 4] {
                    check(&Case { rank4, interleaved, positions, rotary_dim }, seed);
                    seed += 3;
                }
            }
        }
    }
}
