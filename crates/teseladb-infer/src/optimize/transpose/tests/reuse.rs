//! Transposes the optimizer reuses (026 FR-126, T374): the other input of a node a transpose moves through is read
//! by a Transpose of the permutation it needs, and that Transpose serves both.

use super::*;
use crate::tensor::DataType;

/// `a` and `a2` are transposed to channel last and concatenated with `c`, the result transposed back; `c` is also
/// transposed to channel first for a second output. Pushing the first transposes through the Concat transposes `c` to
/// channel first, which the Transpose of the second output already does.
#[test]
fn transpose_of_the_other_input_is_reused() {
    let mut b = TestBuilder::new(15);
    let a = b.input(DataType::F32, Some(&[1, 2, 3, 4]));
    b.feed_range(a, &[1, 2, 3, 4], 0.0, 1.0);
    let a2 = b.input(DataType::F32, Some(&[1, 2, 3, 4]));
    b.feed_range(a2, &[1, 2, 3, 4], 0.0, 1.0);
    let c = b.input(DataType::F32, Some(&[1, 3, 4, 2]));
    b.feed_range(c, &[1, 3, 4, 2], 0.0, 1.0);
    let (ta, ta2, cat) = (b.intermediate(), b.intermediate(), b.intermediate());
    let (out1, out2) = (b.output(), b.output());
    for (x, t) in [(a, ta), (a2, ta2)] {
        let n = b.node("Transpose", &[x], &[t]);
        b.ints(n, "perm", &[0, 2, 3, 1]);
    }
    let concat = b.node("Concat", &[ta, ta2, c], &[cat]);
    b.int(concat, "axis", 3);
    let t2 = b.node("Transpose", &[cat], &[out1]);
    b.ints(t2, "perm", &[0, 3, 1, 2]);
    let t3 = b.node("Transpose", &[c], &[out2]);
    b.ints(t3, "perm", &[0, 3, 1, 2]);
    check(b, |g| {
        assert_eq!(count(g, "Transpose"), 1, "{:?}", sorted_perms(g));
        let concat = g.nodes.iter().find(|n| n.op_type == "Concat").expect("the Concat");
        let t = g.nodes.iter().find(|n| n.op_type == "Transpose").expect("the Transpose");
        assert!(concat.inputs.contains(&t.outputs[0]), "the Concat reads the Transpose kept");
    });
}
