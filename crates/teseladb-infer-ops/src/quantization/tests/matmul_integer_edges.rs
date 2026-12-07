//! MatMulInteger with constants the kernel does not pack and a zero point of B it refuses (026 T374).

use crate::tests::support::OpTester;

/// The product of A of `a_dims` by B of `b_dims`, each constant or not, with B's zero point of `zp_dims`.
fn run(
    a_dims: &[usize],
    b_dims: &[usize],
    constants: (bool, bool),
    zp_dims: &[usize],
) -> Result<Vec<i32>, String> {
    let count = |d: &[usize]| d.iter().product::<usize>();
    let mut t = OpTester::with_opset("MatMulInteger", 10);
    let a: Vec<u8> = (0..count(a_dims)).map(|i| (i * 7 % 251) as u8).collect();
    let b: Vec<u8> = (0..count(b_dims)).map(|i| (i * 11 % 251) as u8).collect();
    t.add_input_initializer::<u8>(a_dims, &a, constants.0);
    t.add_input_initializer::<u8>(b_dims, &b, constants.1);
    t.add_input::<u8>(&[], &[3]);
    t.add_input::<u8>(zp_dims, &vec![5; count(zp_dims)]);
    t.add_output::<i32>(&[1], &[0]);
    Ok(t.outputs()?[0].to_vec::<i32>().expect("i32"))
}

#[test]
fn constants_the_kernel_does_not_pack_give_the_values_of_inputs() {
    for (a_dims, b_dims, constants) in
        [(&[2, 3][..], &[3, 4][..], (true, false)), (&[2, 2, 3], &[2, 3, 4], (false, true))]
    {
        let want = run(a_dims, b_dims, (false, false), &[]).expect("inputs");
        assert_eq!(run(a_dims, b_dims, constants, &[]).expect("constants"), want, "{b_dims:?}");
    }
}

#[test]
fn a_zero_point_of_b_of_another_shape_is_refused() {
    let err = run(&[2, 3], &[3, 4], (false, false), &[3]).expect_err("zero point");
    assert!(!err.is_empty());
}
