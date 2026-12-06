// Origin: 02348f62dc57b360912cba70e17d28cf7540d23a124514eb256775de679937f0
// Origin: 83d95eb6b62e4f491b94673839a7aa2437f2150c4ed7ab69a1b40f4440794eb8
//! The tests of the original for Concat and Split (026 T243, FR-117, FR-128), translated from its tests on the CPU
//! (`concat_op_test.cc`, `split_op_test.cc`): those of 16-bit floats, of strings and of other providers stay out with
//! their types and providers. Where the original's message comes from the format's shape inference, which the tester
//! here does not run, the kernel refuses the input with its own. After them, one test runs every kernel of
//! `import/runtime-ops.tsv` of these operators, each version range at its first and last opset and each element type.

use teseladb_infer::tensor::{DataType, Element};

use crate::tests::miri_sample::Sample;
use crate::tests::support::{LATEST_OPSET, ORIGINAL_DEFAULT_OPSET, OpTester};

/// The opset of the original's tests that name none.
const D: i64 = ORIGINAL_DEFAULT_OPSET;

// Concat.

/// An input or an output: its shape and its elements.
type Operand<'a, T> = (&'a [usize], &'a [T]);

/// Concat at `opset` of `inputs` along `axis`, against `out`.
fn concat<T: Element>(
    opset: i64,
    axis: i64,
    inputs: &[Operand<'_, T>],
    out: Operand<'_, T>,
) -> OpTester {
    let mut test = OpTester::with_opset("Concat", opset);
    test.add_attribute_int("axis", axis);
    for (dims, values) in inputs {
        test.add_input::<T>(dims, values);
    }
    test.add_output::<T>(out.0, out.1);
    test
}

fn floats(values: impl IntoIterator<Item = u32>) -> Vec<f32> {
    values.into_iter().map(|v| v as f32).collect()
}

#[test]
fn concat_1d() {
    let ins: [Operand<'_, i32>; 3] = [(&[1], &[1]), (&[2], &[2, 3]), (&[4], &[4, 5, 6, 7])];
    concat(D, 0, &ins, (&[7], &[1, 2, 3, 4, 5, 6, 7])).run();
    concat(D, -1, &ins, (&[7], &[1, 2, 3, 4, 5, 6, 7])).run();
    let ins: [Operand<'_, f32>; 3] =
        [(&[1], &[1.0]), (&[2], &[2.0, 3.0]), (&[4], &[4.0, 5.0, 6.0, 7.0])];
    concat(D, 0, &ins, (&[7], &floats(1..=7))).run();
    let ins: [Operand<'_, f32>; 3] = [(&[1], &[1.0]), (&[2], &[2.0, 3.0]), (&[0], &[])];
    concat(D, 0, &ins, (&[3], &[1.0, 2.0, 3.0])).run();
}

#[test]
fn concat_2d() {
    let (a, b, c) = (floats(11..=14), floats(21..=24), floats(31..=34));
    let ins: [Operand<'_, f32>; 3] = [(&[1, 4], &a), (&[1, 4], &b), (&[1, 4], &c)];
    let out: Vec<f32> = [&a[..], &b, &c].concat();
    concat(D, 0, &ins, (&[3, 4], &out)).run();
    let out = floats((1..=4).flat_map(|r| (1..=4).map(move |c| 10 * r + c)));
    let (x, y, z) = (
        floats([11, 21, 31, 41]),
        floats([12, 13, 22, 23, 32, 33, 42, 43]),
        floats([14, 24, 34, 44]),
    );
    let ins: [Operand<'_, f32>; 3] = [(&[4, 1], &x), (&[4, 2], &y), (&[4, 1], &z)];
    concat(D, 1, &ins, (&[4, 4], &out)).run();
    let ins: [Operand<'_, f32>; 3] = [(&[1, 0], &[]), (&[1, 0], &[]), (&[1, 0], &[])];
    concat(D, 1, &ins, (&[1, 0], &[])).run();
    let ins: [Operand<'_, f64>; 2] =
        [(&[2, 2], &[111.0, 112.0, 121.0, 122.0]), (&[2, 2], &[211.0, 212.0, 221.0, 222.0])];
    concat(D, 0, &ins, (&[4, 2], &[111.0, 112.0, 121.0, 122.0, 211.0, 212.0, 221.0, 222.0])).run();
}

/// `100 * a + 10 * b + c` for `a` in `first`, `b` in `second` and `c` in `third`, in that order.
fn coded(
    first: impl Iterator<Item = u32> + Clone,
    second: impl Iterator<Item = u32> + Clone,
    third: u32,
) -> Vec<f32> {
    let out: Vec<u32> = first
        .flat_map(|a| {
            second.clone().flat_map(move |b| (1..=third).map(move |c| 100 * a + 10 * b + c))
        })
        .collect();
    floats(out)
}

#[test]
fn concat_3d_and_4d_of_three_cubes() {
    // Input k of Concat3D_1 and Concat4D_1 holds 1xx, 2xx and 3xx; that of Concat3D_2 and Concat4D_2 holds x1x, x2x
    // and x3x. Each output is 111 to 333 in order.
    let out = coded(1..=3, 1..=3, 3);
    let first: Vec<Vec<f32>> = (1..=3).map(|k| coded(k..=k, 1..=3, 3)).collect();
    let second: Vec<Vec<f32>> = (1..=3).map(|k| coded(1..=3, k..=k, 3)).collect();
    for (opset_axis, dims, inputs, out_dims) in [
        (0, &[1, 3, 3][..], &first, &[3, 3, 3][..]),
        (-3, &[1, 3, 3], &first, &[3, 3, 3]),
        (1, &[3, 1, 3], &second, &[3, 3, 3]),
        (1, &[1, 1, 3, 3], &first, &[1, 3, 3, 3]),
        (-3, &[1, 1, 3, 3], &first, &[1, 3, 3, 3]),
        (2, &[1, 3, 1, 3], &second, &[1, 3, 3, 3]),
    ] {
        let ins: Vec<Operand<'_, f32>> = inputs.iter().map(|v| (dims, v.as_slice())).collect();
        concat(D, opset_axis, &ins, (out_dims, &out)).run();
    }
}

#[test]
fn concat_3d_3_4_and_5() {
    let ins: [Operand<'_, f32>; 2] = [(&[2, 2, 2], &floats(1..=8)), (&[2, 2, 2], &floats(9..=16))];
    let out = floats([1, 2, 3, 4, 9, 10, 11, 12, 5, 6, 7, 8, 13, 14, 15, 16]);
    concat(D, 1, &ins, (&[2, 4, 2], &out)).run();
    let (a, b, c) = (coded(1..=1, 1..=3, 3), coded(2..=2, 1..=3, 4), coded(3..=3, 1..=3, 5));
    let ins: [Operand<'_, f32>; 3] = [(&[1, 3, 3], &a), (&[1, 3, 4], &b), (&[1, 3, 5], &c)];
    let out: Vec<f32> = (0..3)
        .flat_map(|r| [&a[r * 3..r * 3 + 3], &b[r * 4..r * 4 + 4], &c[r * 5..r * 5 + 5]].concat())
        .collect();
    concat(D, 2, &ins, (&[1, 3, 12], &out)).run();
    let (a, b, c) = (coded(1..=1, 1..=3, 2), coded(2..=2, 1..=2, 2), coded(3..=3, 1..=4, 2));
    let ins: [Operand<'_, f32>; 3] = [(&[1, 3, 2], &a), (&[1, 2, 2], &b), (&[1, 4, 2], &c)];
    concat(D, 1, &ins, (&[1, 9, 2], &[&a[..], &b, &c].concat())).run();
}

#[test]
fn concat_of_many_inputs() {
    let ins: [Operand<'_, i32>; 4] =
        [(&[1], &[1]), (&[2], &[2, 3]), (&[4], &[4, 5, 6, 7]), (&[2], &[8, 9])];
    concat(D, 0, &ins, (&[9], &[1, 2, 3, 4, 5, 6, 7, 8, 9])).run();
    let ones: Vec<[i32; 1]> = (1..=9).map(|i| [i]).collect();
    let ins: Vec<Operand<'_, i32>> = ones.iter().map(|v| (&[1][..], &v[..])).collect();
    concat(D, 0, &ins, (&[9], &(1..=9).collect::<Vec<_>>())).run();
    let pairs: Vec<[i32; 2]> = (0..9).map(|i| [2 * i + 1, 2 * i + 2]).collect();
    let all: Vec<i32> = (1..=18).collect();
    let ins: Vec<Operand<'_, i32>> = pairs.iter().map(|v| (&[1, 2][..], &v[..])).collect();
    concat(D, 0, &ins, (&[9, 2], &all)).run();
    concat(D, 1, &ins, (&[1, 18], &all)).run();
    let ins: Vec<Operand<'_, i32>> = pairs.iter().map(|v| (&[2, 1, 1][..], &v[..])).collect();
    let out: Vec<i32> = (1..=18).step_by(2).chain((2..=18).step_by(2)).collect();
    concat(D, 1, &ins, (&[2, 9, 1], &out)).run();
    let ins: [Operand<'_, i32>; 4] = [
        (&[2, 1, 1], &[1, 2]),
        (&[2, 3, 1], &[3, 4, 5, 6, 7, 8]),
        (&[2, 2, 1], &[9, 10, 11, 12]),
        (&[2, 1, 1], &[13, 14]),
    ];
    concat(D, 1, &ins, (&[2, 7, 1], &[1, 3, 4, 5, 9, 10, 13, 2, 6, 7, 8, 11, 12, 14])).run();
}

// Not in the original's kernel tests: the checks of its preparation, through the kernel.
#[test]
fn concat_refuses_scalars_other_ranks_and_other_dimensions() {
    let ins: [Operand<'_, f32>; 2] = [(&[], &[1.0]), (&[], &[2.0])];
    concat(D, 0, &ins, (&[2], &[1.0, 2.0])).run_expect_failure("Cannot concatenate scalars");
    let ins: [Operand<'_, f32>; 2] = [(&[2], &[1.0, 2.0]), (&[1, 2], &[3.0, 4.0])];
    concat(D, 0, &ins, (&[4], &[0.0; 4])).run_expect_failure("Ranks of input data are different");
    let ins: [Operand<'_, f32>; 2] = [(&[1, 2], &[1.0, 2.0]), (&[1, 3], &[3.0, 4.0, 5.0])];
    concat(D, 0, &ins, (&[2, 2], &[0.0; 4])).run_expect_failure(
        "Non concat axis dimensions must match: Axis 1 has mismatched dimensions of 3 and 2",
    );
}

// Split.

/// The original's `RunTest`: Split of `input` along `axis` into `outputs`, with `split` as an attribute (opset 7) or
/// as an input (opset 13, a weight when `initializer` holds), or `num_outputs` (opset 18).
struct SplitCase<'a, T> {
    axis: i64,
    split: &'a [i64],
    input: Operand<'a, T>,
    outputs: &'a [Operand<'a, T>],
}

fn split<T: Element>(
    case: &SplitCase<'_, T>,
    split_as_input: bool,
    num_outputs: Option<i64>,
    initializer: bool,
) -> OpTester {
    let opset = if num_outputs.is_some() {
        18
    } else if split_as_input {
        13
    } else {
        D
    };
    let mut test = OpTester::with_opset("Split", opset);
    test.add_attribute_int("axis", case.axis);
    if let Some(n) = num_outputs {
        test.add_attribute_int("num_outputs", n);
    }
    test.add_input::<T>(case.input.0, case.input.1);
    if !case.split.is_empty() {
        if split_as_input {
            test.add_input_initializer::<i64>(&[case.split.len()], case.split, initializer);
        } else {
            test.add_attribute_ints("split", case.split);
        }
    }
    for (dims, values) in case.outputs {
        test.add_output::<T>(dims, values);
    }
    test
}

/// The case run with `split` as an attribute and as an input.
fn split_both_ways<T: Element>(case: &SplitCase<'_, T>) {
    split(case, false, None, true).run();
    split(case, true, None, true).run();
}

/// `1..=count` as elements of `T`, the original's `CreateInput`.
fn create_input<T: Element + TryFrom<u8>>(count: u8) -> Vec<T> {
    (1..=count)
        .map(|v| T::try_from(v).ok().expect("a small value fits every numeric type"))
        .collect()
}

/// The slices of `x` of `dims` along `axis` of `sizes`, each with its shape.
fn slices<T: Element>(
    x: &[T],
    dims: &[usize],
    axis: usize,
    sizes: &[usize],
) -> Vec<(Vec<usize>, Vec<T>)> {
    let outer: usize = dims[..axis].iter().product();
    let inner: usize = dims[axis + 1..].iter().product();
    let mut start = 0;
    sizes
        .iter()
        .map(|&size| {
            let values = (0..outer)
                .flat_map(|o| {
                    let begin = (o * dims[axis] + start) * inner;
                    x[begin..begin + size * inner].iter().copied()
                })
                .collect();
            start += size;
            let mut shape = dims.to_vec();
            shape[axis] = size;
            (shape, values)
        })
        .collect()
}

fn axis0_equal_split<T: Element + TryFrom<u8>>() {
    let x = create_input::<T>(8);
    let outputs: [Operand<'_, T>; 2] = [(&[2, 2], &x[..4]), (&[2, 2], &x[4..])];
    split_both_ways(&SplitCase { axis: 0, split: &[], input: (&[4, 2], &x), outputs: &outputs });
}

#[test]
fn axis0_equal_split_of_each_type() {
    axis0_equal_split::<f32>();
    axis0_equal_split::<f64>();
    axis0_equal_split::<i8>();
    axis0_equal_split::<i16>();
    axis0_equal_split::<i32>();
    axis0_equal_split::<i64>();
    axis0_equal_split::<u8>();
    axis0_equal_split::<u16>();
    axis0_equal_split::<u32>();
    axis0_equal_split::<u64>();
    let x: Vec<bool> = (1..=8).map(|i| i % 2 == 1).collect();
    let outputs: [Operand<'_, bool>; 2] = [(&[2, 2], &x[..4]), (&[2, 2], &x[4..])];
    split_both_ways(&SplitCase { axis: 0, split: &[], input: (&[4, 2], &x), outputs: &outputs });
}

const X8: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];

#[test]
fn axis0_and_axis1_split() {
    let outputs: [Operand<'_, f32>; 2] = [(&[1, 2], &X8[..2]), (&[3, 2], &X8[2..])];
    let case = SplitCase { axis: 0, split: &[1, 3], input: (&[4, 2], &X8), outputs: &outputs };
    split_both_ways(&case);
    split(&case, true, None, false).run();
    for axis in [1, -1] {
        let outputs: [Operand<'_, f32>; 2] =
            [(&[2, 2], &[1.0, 2.0, 5.0, 6.0]), (&[2, 2], &[3.0, 4.0, 7.0, 8.0])];
        split_both_ways(&SplitCase { axis, split: &[], input: (&[2, 4], &X8), outputs: &outputs });
    }
    let outputs: [Operand<'_, f32>; 2] =
        [(&[2, 3], &[1.0, 2.0, 3.0, 5.0, 6.0, 7.0]), (&[2, 1], &[4.0, 8.0])];
    split_both_ways(&SplitCase {
        axis: 1,
        split: &[3, 1],
        input: (&[2, 4], &X8),
        outputs: &outputs,
    });
    let x: Vec<u8> = create_input(8);
    let outputs: [Operand<'_, u8>; 2] = [(&[2, 2], &[1, 2, 5, 6]), (&[2, 2], &[3, 4, 7, 8])];
    split(
        &SplitCase { axis: -1, split: &[], input: (&[2, 4], &x), outputs: &outputs },
        false,
        None,
        true,
    )
    .run();
}

/// The case of `x` of `dims` split along `axis` into `sizes` (`split` given when `named`), against the slices.
fn split_slices<T: Element>(
    x: &[T],
    dims: &[usize],
    axis: usize,
    sizes: &[usize],
    named: bool,
) -> Vec<OpTester> {
    let expected = slices(x, dims, axis, sizes);
    let outputs: Vec<Operand<'_, T>> =
        expected.iter().map(|(d, v)| (d.as_slice(), v.as_slice())).collect();
    let split_sizes: Vec<i64> =
        if named { sizes.iter().map(|&s| s as i64).collect() } else { Vec::new() };
    let case =
        SplitCase { axis: axis as i64, split: &split_sizes, input: (dims, x), outputs: &outputs };
    vec![split(&case, true, None, true), split(&case, false, None, true)]
}

#[test]
fn axis2_and_middle_dimension_split() {
    let x: Vec<f32> = create_input(24);
    for named in [false, true] {
        let sizes: &[usize] = if named { &[1, 2, 3] } else { &[2, 2, 2] };
        split_slices(&x, &[2, 2, 6], 2, sizes, named).iter_mut().for_each(OpTester::run);
    }
    let x: Vec<f32> = create_input(32);
    split_slices(&x, &[2, 4, 4], 1, &[2, 2], false).iter_mut().for_each(OpTester::run);
    split_slices(&x, &[2, 4, 4], 1, &[1, 3], true).iter_mut().for_each(OpTester::run);
    let x: Vec<u8> = create_input(32);
    split_slices(&x, &[2, 4, 4], 1, &[1, 3], true)[1].run();
}

#[test]
fn zero_size_input_and_output() {
    let outputs: [Operand<'_, f32>; 2] = [(&[0, 1], &[]), (&[0, 1], &[])];
    split(
        &SplitCase { axis: -1, split: &[], input: (&[0, 2], &[]), outputs: &outputs },
        false,
        None,
        true,
    )
    .run();
    let x = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0];
    let outputs: [Operand<'_, f32>; 3] =
        [(&[2, 0], &[]), (&[2, 2], &[1.0, 2.0, 4.0, 5.0]), (&[2, 1], &[3.0, 6.0])];
    split(
        &SplitCase { axis: 1, split: &[0, 2, 1], input: (&[2, 3], &x), outputs: &outputs },
        true,
        None,
        true,
    )
    .run();
}

#[test]
fn split_refuses_an_invalid_axis_and_split() {
    let outputs: [Operand<'_, f32>; 1] = [(&[1], &[0.0])];
    let case = SplitCase { axis: 2, split: &[], input: (&[4, 2], &X8), outputs: &outputs };
    split(&case, true, None, true).run_expect_failure("axis 2 is not in valid range [-2,1]");
    split(&case, false, None, true).run_expect_failure("axis 2 is not in valid range [-2,1]");
    let outputs: [Operand<'_, f32>; 2] = [(&[1, 2], &[1.0, 2.0]), (&[2, 2], &[3.0, 4.0, 5.0, 6.0])];
    let case = SplitCase { axis: 0, split: &[1, 2], input: (&[4, 2], &X8), outputs: &outputs };
    split(&case, true, None, true)
        .run_expect_failure("Cannot split using values in 'split' attribute");
    split(&case, false, None, true)
        .run_expect_failure("Cannot split using values in 'split' attribute");
    let outputs: [Operand<'_, f32>; 2] = [(&[1, 2], &[1.0, 2.0]), (&[3, 2], &X8[2..])];
    // Sizes past the axis: since the original's fix between 1.29.0 and 1.31.1 the walk over the sizes refuses them
    // before the count is compared (026 T338).
    let case = SplitCase { axis: -1, split: &[1, 0, 3], input: (&[4, 2], &X8), outputs: &outputs };
    split(&case, true, None, true)
        .run_expect_failure("Split size 3 exceeds the remaining size of the selected axis, 1.");
    split(&case, false, None, true)
        .run_expect_failure("Split size 3 exceeds the remaining size of the selected axis, 1.");
}

#[test]
fn missing_optional_input_added() {
    let mut test = OpTester::with_opset("Split", 13);
    test.add_attribute_int("axis", 1);
    test.add_input::<f32>(&[2, 4], &X8).add_optional_input_edge::<i64>();
    test.add_output::<f32>(&[2, 2], &[1.0, 2.0, 5.0, 6.0])
        .add_output::<f32>(&[2, 2], &[3.0, 4.0, 7.0, 8.0]);
    test.run();
}

#[test]
fn split18_num_outputs() {
    for initializer in [true, false] {
        let outputs: [Operand<'_, f32>; 2] = [(&[2, 2], &X8[..4]), (&[2, 2], &X8[4..])];
        split(
            &SplitCase { axis: 0, split: &[], input: (&[4, 2], &X8), outputs: &outputs },
            true,
            Some(2),
            initializer,
        )
        .run();
        let x: Vec<f32> = create_input(10);
        let outputs: [Operand<'_, f32>; 3] =
            [(&[2, 2], &x[..4]), (&[2, 2], &x[4..8]), (&[1, 2], &x[8..])];
        split(
            &SplitCase { axis: 0, split: &[], input: (&[5, 2], &x), outputs: &outputs },
            true,
            Some(3),
            initializer,
        )
        .run();
        let x = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0];
        let outputs: [Operand<'_, f32>; 3] =
            [(&[2, 1], &[1.0, 4.0]), (&[2, 1], &[2.0, 5.0]), (&[2, 1], &[3.0, 6.0])];
        split(
            &SplitCase { axis: 1, split: &[], input: (&[2, 3], &x), outputs: &outputs },
            true,
            Some(3),
            initializer,
        )
        .run();
        let outputs: [Operand<'_, f32>; 2] =
            [(&[2, 2], &[1.0, 2.0, 4.0, 5.0]), (&[2, 1], &[3.0, 6.0])];
        split(
            &SplitCase { axis: 1, split: &[], input: (&[2, 3], &x), outputs: &outputs },
            true,
            Some(2),
            initializer,
        )
        .run();
    }
}

#[test]
fn split18_invalid_num_outputs() {
    let x = [1.0f32, 2.0, 3.0, 4.0];
    for initializer in [false, true] {
        let outputs: [Operand<'_, f32>; 1] = [(&[2, 2], &x)];
        split(
            &SplitCase { axis: 0, split: &[], input: (&[2, 2], &x), outputs: &outputs },
            true,
            Some(0),
            initializer,
        )
        .run_expect_failure("Attribute `num_outputs` value cannot be lower than 1");
        let outputs: [Operand<'_, f32>; 2] = [(&[1, 2], &[0.0; 2]), (&[1, 2], &[0.0; 2])];
        split(
            &SplitCase { axis: 0, split: &[], input: (&[2, 2], &x), outputs: &outputs },
            true,
            Some(3),
            initializer,
        )
        .run_expect_failure("Invalid num_outputs value of 3. Size of dimension being split is 2");
    }
}

#[test]
fn split3_inner() {
    let (batch, len) = (16, 96);
    let x: Vec<u8> = (0..batch * len).map(|i| (i + 1) as u8).collect();
    let mut cuts = [len / 3, len / 3 * 2];
    for step in [0, 8, 4, 2, 1] {
        cuts = [cuts[0] + step, cuts[1] + step];
        let sizes = [cuts[0], cuts[1] - cuts[0], len - cuts[1]];
        split_slices(&x, &[batch, len], 1, &sizes, true)[0].run();
    }
}

#[test]
fn invalid_value_in_split_input_negative_entry() {
    for (axis, dims, split_sizes, out) in
        [(0, [6, 2], [8, -2], [1, 2]), (-1, [2, 4], [-1, 5], [2, 1])]
    {
        let x: Vec<f32> = create_input(12);
        let count = dims.iter().product();
        let mut test = OpTester::with_opset("Split", 13);
        test.add_attribute_int("axis", axis);
        test.add_input::<f32>(&dims, &x[..count]).add_input::<i64>(&[2], &split_sizes);
        test.add_output::<f32>(&out, &[0.0; 2]).add_output::<f32>(&out, &[0.0; 2]);
        test.run_expect_failure("Invalid value in 'split' input. All values must be >= 0.");
    }
}

// SplitOperatorTest.InvalidValueInSplitInput_Overflow (fix between 1.29.0 and 1.31.1, 026 T338)
#[test]
fn invalid_value_in_split_input_overflow() {
    let x: Vec<f32> = create_input(8);
    let mut test = OpTester::with_opset("Split", 13);
    test.add_attribute_int("axis", 0);
    test.add_input::<f32>(&[4, 2], &x).add_input::<i64>(&[3], &[6, i64::MAX, i64::MAX]);
    for _ in 0..3 {
        test.add_output::<f32>(&[1, 2], &[0.0; 2]);
    }
    test.run_expect_failure("exceeds the remaining size of the selected axis");
}

// Every kernel of these operators in import/runtime-ops.tsv, each version range at its first and last opset (7 at
// least, the first the executor loads) and each element type of contracts/graph-runtime.md.

const CONCAT: &[(i64, Option<i64>)] = &[(4, Some(10)), (11, Some(12)), (13, None)];
const SPLIT: &[(i64, Option<i64>)] = &[(2, Some(10)), (11, Some(12)), (13, Some(17)), (18, None)];

fn sweep<T: Element>(op: &str, opset: i64, x: &[T]) {
    let outputs: [Operand<'_, T>; 2] = [(&[1, 3], &x[..3]), (&[1, 3], &x[3..])];
    if op == "Concat" {
        concat(opset, 0, &outputs, (&[2, 3], x)).run();
    } else {
        let case = SplitCase { axis: 0, split: &[], input: (&[2, 3], x), outputs: &outputs };
        let mut test = split(&case, false, None, true);
        if opset >= 18 {
            test = split(&case, true, Some(2), true);
        }
        test.run();
    }
}

fn small<T: Element + TryFrom<u8>>() -> Vec<T> {
    (0..6u8).map(|v| T::try_from(v).ok().expect("a small value fits every numeric type")).collect()
}

#[test]
fn every_kernel_runs_at_the_first_and_last_opset_of_its_range_for_each_type() {
    let mut cases = Sample::new(SWEEP_MIRI_STRIDE);
    for (op, ranges) in [("Concat", CONCAT), ("Split", SPLIT)] {
        for &(since, until) in ranges {
            for opset in [since.max(7), until.unwrap_or(LATEST_OPSET)] {
                for dtype in DataType::ALL.into_iter().filter(|_| cases.next()) {
                    match dtype {
                        DataType::F32 => sweep::<f32>(op, opset, &small::<f32>()),
                        DataType::F64 => sweep::<f64>(op, opset, &small::<f64>()),
                        DataType::I8 => sweep::<i8>(op, opset, &small::<i8>()),
                        DataType::I16 => sweep::<i16>(op, opset, &small::<i16>()),
                        DataType::I32 => sweep::<i32>(op, opset, &small::<i32>()),
                        DataType::I64 => sweep::<i64>(op, opset, &small::<i64>()),
                        DataType::U8 => sweep::<u8>(op, opset, &small::<u8>()),
                        DataType::U16 => sweep::<u16>(op, opset, &small::<u16>()),
                        DataType::U32 => sweep::<u32>(op, opset, &small::<u32>()),
                        DataType::U64 => sweep::<u64>(op, opset, &small::<u64>()),
                        DataType::Bool => {
                            sweep::<bool>(op, opset, &[true, false, true, false, false, true])
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases.offered(), (CONCAT.len() + SPLIT.len()) * 2 * DataType::ALL.len());
}

/// Under Miri, every this many kernels of the sweep run.
const SWEEP_MIRI_STRIDE: usize = 23;
