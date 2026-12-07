//! The shapes of the quantization parameters of `B` the products take (026 T374): `is_b_quant_param_supported` and
//! `quant_param_offsets` called directly with each shape the original takes or refuses.

use teseladb_infer::tensor::TensorShape;

use crate::quantization::common::{is_b_quant_param_supported, quant_param_offsets};

fn shape(dims: &[usize]) -> TensorShape {
    TensorShape::new(dims).expect("shape")
}

#[test]
fn the_parameters_of_b_the_products_take() {
    let b = shape(&[2, 3, 4]);
    for (param, taken) in [
        (&[][..], true),
        (&[1], true),
        (&[4], false),
        (&[2, 1, 4], true),
        (&[2, 2, 4], false),
        (&[1, 4], false),
        (&[3, 1, 4], false),
    ] {
        assert_eq!(is_b_quant_param_supported(&shape(param), &b), taken, "{param:?}");
    }
    let matrix = shape(&[3, 4]);
    assert!(is_b_quant_param_supported(&shape(&[4]), &matrix));
    assert!(!is_b_quant_param_supported(&shape(&[3]), &matrix));
    assert!(!is_b_quant_param_supported(&shape(&[4, 1]), &matrix));
}

#[test]
fn the_offsets_of_a_parameter_per_column_of_a_batch() {
    let b = shape(&[2, 3, 4]);
    assert_eq!(quant_param_offsets(&shape(&[4]), &b, &[0, 12], 3).unwrap(), [0, 0]);
    assert_eq!(quant_param_offsets(&shape(&[2, 1, 4]), &b, &[0, 12], 0).unwrap(), [0, 0]);
    assert_eq!(quant_param_offsets(&shape(&[2, 1, 4]), &b, &[0, 12], 3).unwrap(), [0, 4]);
    for param in [&[8, 1][..], &[2, 2, 4]] {
        let err = quant_param_offsets(&shape(param), &b, &[0, 12], 3).unwrap_err().to_string();
        assert!(err.contains("Per-column quantization parameter of batched matrix"), "{param:?}");
    }
}
