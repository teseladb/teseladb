//! RotaryEmbedding of the original's own domain refuses a rotary dimension without the number of heads when it is
//! built (026 T374).

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

#[test]
fn a_rotary_dimension_without_heads_is_refused() {
    let mut t = OpTester::with_domain("RotaryEmbedding", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_int("rotary_embedding_dim", 2);
    t.add_input::<f32>(&[1, 1, 4], &[1.0; 4]);
    t.add_input::<i64>(&[1, 1], &[0]);
    t.add_input::<f32>(&[1, 1], &[1.0]);
    t.add_input::<f32>(&[1, 1], &[0.0]);
    t.add_output::<f32>(&[1, 1, 4], &[0.0; 4]);
    let err = t.outputs().expect_err("no heads");
    assert!(
        err.contains("num_heads must be provided if rotary_embedding_dim is specified"),
        "{err}"
    );
}
