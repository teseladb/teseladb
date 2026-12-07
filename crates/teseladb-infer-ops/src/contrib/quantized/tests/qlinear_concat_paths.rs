//! QLinearConcat (026 T263, T374) with every parameter a weight (its mappings built with the kernel) and with none:
//! inputs of Y's scale and another zero point, of another scale, and an empty input, against their requantization by
//! definition; and the refusals of a wrong count of inputs, of a scale that is not float and of a zero point of another
//! type.

use teseladb_names::ONNX_DOMAIN_CONTRIB;

use crate::tests::support::OpTester;

const Y_SCALE: f32 = 0.25;
const Y_ZERO: u8 = 10;

/// An input: its values of `(2, len)`, its scale and its zero point.
type Part<'a> = (&'a [u8], f32, u8);

/// `x` requantized to Y: `(x - zero) · scale / Y_SCALE + Y_ZERO`, exact for the scales of the tests.
fn requantized((x, scale, zero): Part<'_>) -> Vec<i32> {
    x.iter()
        .map(|&v| {
            let real = (f32::from(v) - f32::from(zero)) * scale / Y_SCALE;
            (real.round_ties_even() as i32 + i32::from(Y_ZERO)).clamp(0, 255)
        })
        .collect()
}

fn concat(parts: &[Part<'_>], constant: bool) -> Vec<u8> {
    let mut t = OpTester::with_domain("QLinearConcat", 1, ONNX_DOMAIN_CONTRIB);
    t.add_attribute_int("axis", 1);
    t.add_input_initializer::<f32>(&[], &[Y_SCALE], constant);
    t.add_input_initializer::<u8>(&[], &[Y_ZERO], constant);
    for &(x, scale, zero) in parts {
        t.add_input::<u8>(&[2, x.len() / 2], x);
        t.add_input_initializer::<f32>(&[], &[scale], constant);
        t.add_input_initializer::<u8>(&[], &[zero], constant);
    }
    let width: usize = parts.iter().map(|p| p.0.len() / 2).sum();
    t.add_output::<u8>(&[2, width], &vec![0; 2 * width]);
    t.outputs().unwrap()[0].as_slice::<u8>().unwrap().to_vec()
}

#[test]
fn inputs_of_every_mapping_are_requantized_as_the_definition() {
    let a = [10u8, 20, 30, 40];
    let b = [0u8, 50, 100, 255];
    let parts: [Part<'_>; 4] =
        [(&a, Y_SCALE, Y_ZERO), (&b, Y_SCALE, 4), (&a, 0.5, 12), (&[], Y_SCALE, Y_ZERO)];
    let rows: Vec<Vec<i32>> = parts.iter().map(|&p| requantized(p)).collect();
    let mut want = Vec::new();
    for row in 0..2 {
        for r in &rows {
            let half = r.len() / 2;
            want.extend(r[row * half..(row + 1) * half].iter().map(|&v| v as u8));
        }
    }
    for constant in [true, false] {
        assert_eq!(concat(&parts, constant), want, "constant: {constant}");
    }
}

#[test]
fn refuses_a_wrong_count_a_scale_not_float_and_a_zero_point_of_another_type() {
    for extra in [0, 1] {
        let mut t = OpTester::with_domain("QLinearConcat", 1, ONNX_DOMAIN_CONTRIB);
        t.add_attribute_int("axis", 0);
        for _ in 0..2 + 3 * extra + 1 {
            t.add_input::<f32>(&[], &[1.0]);
        }
        let refusal = t.create_kernel().unwrap_err();
        assert!(
            refusal.contains("Each input must be (tensor, scale, zero_point) tuple!"),
            "{refusal}"
        );
    }
    let node = |scale_is_float: bool, zero_is_byte: bool, constant: bool| {
        let mut t = OpTester::with_domain("QLinearConcat", 1, ONNX_DOMAIN_CONTRIB);
        t.add_attribute_int("axis", 0);
        t.add_input_initializer::<f32>(&[], &[Y_SCALE], true);
        t.add_input_initializer::<u8>(&[], &[Y_ZERO], true);
        t.add_input::<u8>(&[2], &[1, 2]);
        if scale_is_float {
            t.add_input_initializer::<f32>(&[], &[Y_SCALE], constant);
        } else {
            t.add_input_initializer::<f64>(&[], &[0.25], constant);
        }
        if zero_is_byte {
            t.add_input_initializer::<u8>(&[], &[Y_ZERO], constant);
        } else {
            t.add_input_initializer::<i8>(&[], &[10], constant);
        }
        t.add_output::<u8>(&[2], &[0; 2]);
        t
    };
    let refusal = node(false, true, true).create_kernel().unwrap_err();
    assert!(refusal.contains("Input scale is not float for input def @3"), "{refusal}");
    let refusal = node(true, false, true).create_kernel().unwrap_err();
    assert!(
        refusal.contains("Wrong input type encountered for zero point input def @4"),
        "{refusal}"
    );
    node(false, true, false).run_expect_failure("Input scale is not float for quantized input @3");
    node(true, false, false)
        .run_expect_failure("Wrong input type encountered for zero point of quantized input @4");
}
