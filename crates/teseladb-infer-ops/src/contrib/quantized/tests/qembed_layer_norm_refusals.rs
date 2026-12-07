//! QEmbedLayerNormalization's own refusals run past the schema (026 T374): a negative epsilon, scales and zero points
//! of more than one value, ids outside the tables; and a run without the mask's output.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const HIDDEN: usize = 4;

/// What a node changes from the plain one: the epsilon, the shape of one parameter (index 0 to 9: the five scales,
/// then the five zero points), the word ids and whether the mask's output is asked for.
#[derive(Clone, Copy)]
struct Case {
    epsilon: f32,
    wide_param: Option<usize>,
    ids: [i32; 2],
    mask_output: bool,
}

const PLAIN: Case = Case { epsilon: 1e-5, wide_param: None, ids: [0, 2], mask_output: true };

/// One batch of two tokens with segments, tables of 3 rows of `HIDDEN` `u8` values.
fn node(c: Case) -> OpTester {
    let mut t = OpTester::with_domain("QEmbedLayerNormalization", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_float("epsilon", c.epsilon);
    let table: Vec<u8> = (0..3 * HIDDEN).map(|i| (100 + i * 7) as u8).collect();
    let vector: Vec<u8> = (0..HIDDEN).map(|i| (120 + i) as u8).collect();
    t.add_input::<i32>(&[1, 2], &c.ids);
    t.add_input::<i32>(&[1, 2], &[0, 1]);
    for _ in 0..3 {
        t.add_input::<u8>(&[3, HIDDEN], &table);
    }
    t.add_input::<u8>(&[HIDDEN], &vector);
    t.add_input::<u8>(&[HIDDEN], &vector);
    t.add_input::<i32>(&[1, 2], &[1, 1]);
    for i in 0..5 {
        let dims: &[usize] = if c.wide_param == Some(i) { &[2] } else { &[] };
        t.add_input::<f32>(dims, &vec![0.02; dims.iter().product()]);
    }
    for i in 5..10 {
        let dims: &[usize] = if c.wide_param == Some(i) { &[2] } else { &[] };
        t.add_input::<u8>(dims, &vec![128; dims.iter().product()]);
    }
    t.add_output::<f32>(&[1, 2, HIDDEN], &[0.0; 2 * HIDDEN]);
    if c.mask_output {
        t.add_output::<i32>(&[1], &[2]);
    } else {
        t.add_optional_output_edge::<i32>();
    }
    t
}

fn refusal(c: Case) -> String {
    node(c).outputs().expect_err("a refusal")
}

#[test]
fn a_negative_epsilon_is_refused() {
    assert!(refusal(Case { epsilon: -1.0, ..PLAIN }).contains("epsilon -1 is negative"));
}

#[test]
fn parameters_of_two_values_are_refused() {
    assert!(
        refusal(Case { wide_param: Some(0), ..PLAIN })
            .contains("Word embedding scale must be a scalar")
    );
    for (i, what) in
        [(1, "Position embedding scale"), (3, "Gamma scale"), (6, "Position embedding zero point")]
    {
        let err = refusal(Case { wide_param: Some(i), ..PLAIN });
        assert!(err.contains(what), "{what}: {err}");
    }
}

#[test]
fn word_ids_outside_the_table_are_refused() {
    for ids in [[0, 3], [-1, 0]] {
        assert!(refusal(Case { ids, ..PLAIN }).contains("input index out of range"), "{ids:?}");
    }
}

/// Without the mask's output the embeddings are the same.
#[test]
fn a_run_without_the_mask_output_gives_the_same_embeddings() {
    let with = node(PLAIN).outputs().expect("with the mask");
    let without = node(Case { mask_output: false, ..PLAIN }).outputs().expect("without the mask");
    assert_eq!(without.len(), 1);
    assert_eq!(with[0].as_slice::<f32>().unwrap(), without[0].as_slice::<f32>().unwrap());
}
