//! ConvTranspose with constant filters the kernel does not pack (026 T374): filters of two dimensions, groups of zero,
//! filters of no columns and filters of one column; each runs (or is refused) as the same filters given as an input.

use crate::tests::support::{OpTester, uniform};

/// The outputs of ConvTranspose over `x_dims` with filters of `w_dims`, constant when `constant`, or the refusal.
fn run(x_dims: &[usize], w_dims: &[usize], group: i64, constant: bool) -> Result<Vec<f32>, String> {
    let count = |d: &[usize]| d.iter().product::<usize>();
    let mut t = OpTester::with_opset("ConvTranspose", 11);
    t.add_attribute_int("group", group);
    t.add_input::<f32>(x_dims, &uniform(1, count(x_dims), -1.0, 1.0));
    t.add_input_initializer::<f32>(w_dims, &uniform(2, count(w_dims), -1.0, 1.0), constant);
    t.add_output::<f32>(&[1], &[0.0]);
    Ok(t.outputs()?[0].as_slice::<f32>().expect("floats").to_vec())
}

#[test]
fn constant_filters_the_kernel_does_not_pack_run_as_input_filters() {
    for (x_dims, w_dims, group) in [
        (&[1, 2, 2, 2][..], &[2, 1, 1, 1][..], 1),
        (&[1, 2, 2, 2], &[2, 3, 1, 1], 2),
        (&[1, 2, 2, 2], &[2, 0, 1, 1], 1),
        (&[1, 2, 2], &[2, 3], 1),
        (&[1, 2, 2, 2], &[2, 1, 2, 2], 0),
    ] {
        let input = run(x_dims, w_dims, group, false);
        let constant = run(x_dims, w_dims, group, true);
        match (input, constant) {
            (Ok(a), Ok(b)) => assert_eq!(a, b, "{w_dims:?}"),
            (Err(a), Err(b)) => assert_eq!(a, b, "{w_dims:?}"),
            (a, b) => panic!("{w_dims:?}: {a:?} against {b:?}"),
        }
    }
}
