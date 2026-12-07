//! Pow of an integer base by exponents its exact products do not take (026 T374): a fraction, a negative exponent,
//! one above 64 and a power past the integers a double holds exactly all take the double `pow`, cast back.

use crate::tests::support::OpTester;

#[test]
fn integer_powers_outside_the_exact_products() {
    let mut t = OpTester::with_opset("Pow", 15);
    t.add_input::<i64>(&[5], &[2, 2, 1, 3, 3]);
    t.add_input::<f32>(&[5], &[0.5, -1.0, 70.0, 40.0, 3.0]);
    // 3^40 is past i64: the cast saturates.
    t.add_output::<i64>(&[5], &[1, 0, 1, i64::MAX, 27]);
    t.run();
}
