//! The checks of EmbedLayerNormalization (026 T374): its creation refuses a negative epsilon, and each shape check
//! of the original's `embed_layer_norm::CheckInputs` refuses with its message.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::{OpTester, uniform};

/// The shapes of a node's inputs, `None` for one left out: batch 1 of 2 tokens, a hidden size of 4.
#[derive(Clone)]
struct Shapes {
    ids: Vec<usize>,
    segment_ids: Option<Vec<usize>>,
    word: Vec<usize>,
    position: Vec<usize>,
    segment: Option<Vec<usize>>,
    gamma: Vec<usize>,
    beta: Vec<usize>,
    mask: Option<Vec<usize>>,
    position_ids: Option<Vec<usize>>,
}

fn base() -> Shapes {
    Shapes {
        ids: vec![1, 2],
        segment_ids: Some(vec![1, 2]),
        word: vec![3, 4],
        position: vec![2, 4],
        segment: Some(vec![2, 4]),
        gamma: vec![4],
        beta: vec![4],
        mask: Some(vec![1, 2]),
        position_ids: None,
    }
}

fn ids(t: &mut OpTester, dims: Option<&[usize]>) {
    match dims {
        Some(dims) => {
            let n: usize = dims.iter().product();
            t.add_input::<i32>(dims, &vec![0; n]);
        }
        None => {
            t.add_optional_input_edge::<i32>();
        }
    }
}

fn floats(t: &mut OpTester, dims: Option<&[usize]>) {
    match dims {
        Some(dims) => {
            let n = dims.iter().product();
            t.add_input::<f32>(dims, &uniform(3, n, -1.0, 1.0));
        }
        None => {
            t.add_optional_input_edge::<f32>();
        }
    }
}

fn tester(s: &Shapes, epsilon: f32) -> OpTester {
    let mut t = OpTester::with_domain("EmbedLayerNormalization", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_float("epsilon", epsilon);
    ids(&mut t, Some(&s.ids));
    ids(&mut t, s.segment_ids.as_deref());
    floats(&mut t, Some(&s.word));
    floats(&mut t, Some(&s.position));
    floats(&mut t, s.segment.as_deref());
    floats(&mut t, Some(&s.gamma));
    floats(&mut t, Some(&s.beta));
    ids(&mut t, s.mask.as_deref());
    if let Some(dims) = &s.position_ids {
        ids(&mut t, Some(dims));
    }
    t.add_output::<f32>(&[1], &[0.0]);
    t.add_output::<i32>(&[1], &[0]);
    t
}

fn refused(s: &Shapes, epsilon: f32, message: &str) {
    match tester(s, epsilon).outputs() {
        Err(e) => assert!(e.contains(message), "expected {message:?}, got {e}"),
        Ok(_) => panic!("ran, expected {message}"),
    }
}

#[test]
fn a_node_that_fits_runs() {
    tester(&base(), 1e-5).outputs().unwrap();
}

#[test]
fn its_creation_refuses_a_negative_epsilon() {
    refused(&base(), -1.0, "epsilon -1 is negative");
}

#[test]
fn each_shape_check_refuses_with_its_message() {
    let b = base;
    let cases: Vec<(Shapes, &str)> = vec![
        (
            Shapes { position_ids: Some(vec![2]), ..b() },
            "input_ids and position_ids shall have same sequence_length",
        ),
        (
            Shapes {
                ids: vec![2],
                segment_ids: None,
                mask: None,
                position_ids: Some(vec![1, 2]),
                ..b()
            },
            "input_ids and position_ids shall have same sequence_length",
        ),
        (
            Shapes { position_ids: Some(vec![1, 3]), ..b() },
            "input_ids and position_ids shall have same sequence_length",
        ),
        (
            Shapes {
                ids: vec![3, 2],
                segment_ids: None,
                mask: None,
                position_ids: Some(vec![2, 2]),
                ..b()
            },
            "position_ids's first dimension shall be 1 or batch_size",
        ),
        (Shapes { segment_ids: Some(vec![1, 3]), ..b() }, "Input 0 and 1 shall have same shape"),
        (Shapes { mask: Some(vec![1, 3]), ..b() }, "Input 0 and 7 (mask) shall have same shape"),
        (
            Shapes { ids: vec![2], segment_ids: None, mask: None, ..b() },
            "input_ids is expected to have 2 dimensions, got 1",
        ),
        (
            Shapes { word: vec![12], ..b() },
            "word_embedding is expected to have 2 dimensions, got 1",
        ),
        (
            Shapes { position: vec![8], ..b() },
            "position_embedding is expected to have 2 dimensions, got 1",
        ),
        (
            Shapes { segment: Some(vec![8]), ..b() },
            "segment_embedding is expected to have 2 dimensions, got 1",
        ),
        (
            Shapes { segment: Some(vec![2, 3]), ..b() },
            "word_embedding and segment_embedding shall have same dimension 1",
        ),
        (
            Shapes { position: vec![2, 3], ..b() },
            "word_embedding and position_embedding shall have same dimension 1",
        ),
        (Shapes { gamma: vec![1, 4], ..b() }, "gamma is expected to have 1 dimensions, got 2"),
        (Shapes { beta: vec![1, 4], ..b() }, "beta is expected to have 1 dimensions, got 2"),
        (Shapes { gamma: vec![3], ..b() }, "gamma is expected to have size of 4, got 3"),
        (Shapes { beta: vec![5], ..b() }, "beta is expected to have size of 4, got 5"),
    ];
    for (shapes, message) in &cases {
        refused(shapes, 1e-5, message);
    }
}
