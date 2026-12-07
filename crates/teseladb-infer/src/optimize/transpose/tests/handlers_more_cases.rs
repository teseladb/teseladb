//! Cases of the handlers of Squeeze, the quantization operators, ArgMin and ArgMax, Slice, Gather and Tile that the
//! original's tests do not build (026 T374): weights shared with another reader, and axes the inference of a declared
//! shape lets through that the permutation does not index.

use super::*;

const OPSET: i64 = 18;

/// `input -> Transpose(perm) -> ...`: the Transpose's output, declared of rank `declared` when given.
fn transposed(
    b: &mut TestBuilder,
    dims: Option<&[i64]>,
    perm: &[i64],
    declared: Option<usize>,
) -> u32 {
    let input = b.input(DataType::F32, dims);
    let feed: Vec<usize> = dims.map_or_else(
        || vec![1; perm.len()],
        |d| d.iter().map(|&x| usize::try_from(x).unwrap_or(1)).collect(),
    );
    b.feed_range(input, &feed, 0.0, 1.0);
    let out = b.intermediate();
    if let Some(rank) = declared {
        b.b.graph.values[out as usize].ty = Some(ValueType {
            dtype: DataType::F32,
            shape: Some(SymbolicShape::new(vec![Dim::Unknown; rank]).expect("a shape")),
        });
    }
    let t = b.node("Transpose", &[input], &[out]);
    b.ints(t, "perm", perm);
    out
}

/// The name of a value of the builder.
fn name_of(b: &TestBuilder, value: u32) -> String {
    b.b.graph.values[value as usize].name.clone()
}

/// Whether a node of `op` reads the value named `name` at `input`.
fn reads(g: &Graph, op: &str, input: usize, name: &str) -> bool {
    g.nodes.iter().any(|n| {
        n.op_type == op
            && n.inputs
                .get(input)
                .copied()
                .flatten()
                .is_some_and(|v| g.values[v as usize].name == name)
    })
}

/// The op type of the node that writes the first input of the first node of `op`.
fn producer_of(g: &Graph, op: &str) -> Option<String> {
    let node = g.nodes.iter().find(|n| n.op_type == op)?;
    g.nodes.iter().find(|n| n.outputs.contains(&node.inputs[0])).map(|n| n.op_type.clone())
}

#[test]
fn squeeze_axes_read_by_another_squeeze_stay() {
    let mut b = TestBuilder::new(OPSET);
    let t = transposed(&mut b, Some(&[2, 1, 3]), &[1, 0, 2], None);
    let axes = b.init_i64(&[1], &[0]);
    let other = b.input(DataType::F32, Some(&[1, 4]));
    b.feed_range(other, &[1, 4], 0.0, 1.0);
    let (out, other_out) = (b.output(), b.output());
    b.node("Squeeze", &[t, axes], &[out]);
    b.node("Squeeze", &[other, axes], &[other_out]);
    let name = name_of(&b, axes);
    check(b, |g| {
        assert_eq!(count(g, "Squeeze"), 2);
        assert!(reads(g, "Squeeze", 1, &name));
    });
}

#[test]
fn slice_starts_of_unknown_length_are_left_alone() {
    let mut b = TestBuilder::new(OPSET);
    let t = transposed(&mut b, Some(&[2, 3]), &[1, 0], None);
    let starts = b.input(DataType::I64, Some(&[-1]));
    b.feed_values(starts, &[1], &[0.0]);
    let ends = b.input(DataType::I64, Some(&[-1]));
    b.feed_values(ends, &[1], &[1.0]);
    let out = b.output();
    b.node("Slice", &[t, starts, ends], &[out]);
    check(b, |g| {
        assert_eq!(producer_of(g, "Slice").as_deref(), Some("Transpose"));
    });
}

#[test]
fn slice_axes_read_by_another_slice_stay() {
    let mut b = TestBuilder::new(OPSET);
    let t = transposed(&mut b, Some(&[2, 3]), &[1, 0], None);
    let starts = b.init_i64(&[1], &[0]);
    let ends = b.init_i64(&[1], &[1]);
    let axes = b.init_i64(&[1], &[0]);
    let other = b.input(DataType::F32, Some(&[4, 4]));
    b.feed_range(other, &[4, 4], 0.0, 1.0);
    let (out, other_out) = (b.output(), b.output());
    b.node("Slice", &[t, starts, ends, axes], &[out]);
    b.node("Slice", &[other, starts, ends, axes], &[other_out]);
    let name = name_of(&b, axes);
    check(b, |g| {
        assert_eq!(count(g, "Slice"), 2);
        assert!(reads(g, "Slice", 3, &name));
    });
}

/// A Reshape that splits a transposed axis moves before the Transpose; its old shape, read by another Reshape, stays.
#[test]
fn reshape_split_shape_read_by_another_reshape_stays() {
    let mut b = TestBuilder::new(OPSET);
    let t = transposed(&mut b, Some(&[2, 6]), &[1, 0], None);
    let shape = b.init_i64(&[3], &[2, 3, 2]);
    let other = b.input(DataType::F32, Some(&[12]));
    b.feed_range(other, &[12], 0.0, 1.0);
    let (out, other_out) = (b.output(), b.output());
    b.node("Reshape", &[t, shape], &[out]);
    b.node("Reshape", &[other, shape], &[other_out]);
    let name = name_of(&b, shape);
    check(b, |g| {
        assert_eq!(count(g, "Reshape"), 2);
        assert!(reads(g, "Reshape", 1, &name));
        assert_eq!(producer_of(g, "Transpose").as_deref(), Some("Reshape"));
    });
}

#[test]
fn tile_repeats_read_by_another_tile_stay() {
    let mut b = TestBuilder::new(OPSET);
    let t = transposed(&mut b, Some(&[2, 3]), &[1, 0], None);
    let repeats = b.init_i64(&[2], &[1, 2]);
    let other = b.input(DataType::F32, Some(&[4, 4]));
    b.feed_range(other, &[4, 4], 0.0, 1.0);
    let (out, other_out) = (b.output(), b.output());
    b.node("Tile", &[t, repeats], &[out]);
    b.node("Tile", &[other, repeats], &[other_out]);
    let name = name_of(&b, repeats);
    check(b, |g| {
        assert_eq!(count(g, "Tile"), 2);
        assert!(reads(g, "Tile", 1, &name));
    });
}

/// A Transpose of perm `[1, 0]` whose output is declared of rank 5, read by `op` of axis 4: the handler finds no
/// such axis in the permutation and leaves the Transpose before the node.
fn axis_past_the_perm(op: &str, extra: impl FnOnce(&mut TestBuilder) -> Vec<u32>) {
    let mut b = TestBuilder::new(OPSET);
    let t = transposed(&mut b, None, &[1, 0], Some(5));
    let mut inputs = vec![t];
    inputs.extend(extra(&mut b));
    let out = b.output();
    let node = b.node(op, &inputs, &[out]);
    b.int(node, "axis", 4);
    check(b, |g| {
        assert_eq!(producer_of(g, op).as_deref(), Some("Transpose"), "{op}");
    });
}

#[test]
fn axes_past_the_perm_are_left_alone() {
    axis_past_the_perm("ArgMax", |_| Vec::new());
    axis_past_the_perm("ArgMin", |_| Vec::new());
    axis_past_the_perm("Gather", |b| vec![b.init_i64(&[], &[0])]);
    axis_past_the_perm("QuantizeLinear", |b| {
        vec![b.init_f32(&[3], &[0.05; 3]), b.init_u8(&[3], &[0; 3])]
    });
}
