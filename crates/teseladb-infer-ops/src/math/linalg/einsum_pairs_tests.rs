//! Einsum's pairs of operands against a direct sum over every label (026 T374): chains of three operands whose
//! intermediate results are transposed, and labels of the ellipsis broadcast from one operand and summed away in a
//! pair.

use std::collections::BTreeMap;

use crate::tests::support::{OpTester, uniform};

/// The kernel's output of `equation` over `inputs` of `shapes`.
fn kernel(equation: &str, shapes: &[&[usize]], inputs: &[Vec<f32>], out: &[usize]) -> Vec<f32> {
    let mut t = OpTester::with_opset("Einsum", 12);
    t.add_attribute_string("equation", equation);
    for (dims, data) in shapes.iter().zip(inputs) {
        t.add_input::<f32>(dims, data);
    }
    t.add_output::<f32>(out, &vec![0.0; out.iter().product()]);
    t.outputs().expect("Einsum runs")[0].as_slice::<f32>().expect("floats").to_vec()
}

/// The direct sum of an explicit equation of letters: every assignment of the labels, the product of the inputs'
/// elements added to the output's element. A label of 1 in an input is broadcast: that input reads its only element
/// along it.
fn direct(equation: &str, shapes: &[&[usize]], inputs: &[Vec<f32>]) -> (Vec<f32>, Vec<usize>) {
    let (lhs, rhs) = equation.split_once("->").expect("explicit");
    let terms: Vec<&str> = lhs.split(',').collect();
    let mut sizes: BTreeMap<char, usize> = BTreeMap::new();
    for (term, dims) in terms.iter().zip(shapes) {
        for (label, &dim) in term.chars().zip(dims.iter()) {
            let size = sizes.entry(label).or_insert(1);
            *size = (*size).max(dim);
        }
    }
    let labels: Vec<char> = sizes.keys().copied().collect();
    let out_dims: Vec<usize> = rhs.chars().map(|l| sizes[&l]).collect();
    let mut out = vec![0.0f32; out_dims.iter().product()];
    let total: usize = labels.iter().map(|l| sizes[l]).product();
    let offset = |term: &str, dims: &[usize], values: &BTreeMap<char, usize>| {
        term.chars().zip(dims).fold(0, |at, (l, &d)| at * d + if d == 1 { 0 } else { values[&l] })
    };
    for flat in 0..total {
        let mut rest = flat;
        let mut values = BTreeMap::new();
        for l in labels.iter().rev() {
            values.insert(*l, rest % sizes[l]);
            rest /= sizes[l];
        }
        let product: f32 = terms
            .iter()
            .zip(shapes)
            .zip(inputs)
            .map(|((term, dims), data)| data[offset(term, dims, &values)])
            .product();
        out[offset(rhs, &out_dims, &values)] += product;
    }
    (out, out_dims)
}

fn check(equation: &str, shapes: &[&[usize]]) {
    let inputs: Vec<Vec<f32>> = shapes
        .iter()
        .enumerate()
        .map(|(i, dims)| uniform(i as u64 + 1, dims.iter().product(), -1.0, 1.0))
        .collect();
    let (want, out_dims) = direct(equation, shapes, &inputs);
    let got = kernel(equation, shapes, &inputs, &out_dims);
    assert_eq!(got.len(), want.len(), "{equation}");
    for (g, w) in got.iter().zip(&want) {
        assert!((g - w).abs() <= 1e-4, "{equation}: {got:?} against {want:?}");
    }
}

#[test]
fn chains_of_three_operands_give_the_direct_sum() {
    check("ab,bc,cd->ad", &[&[2, 3], &[3, 4], &[4, 5]]);
    check("abc,cd,ae->bde", &[&[2, 3, 4], &[4, 2], &[2, 3]]);
    check("ij,ki,jk->", &[&[2, 3], &[4, 2], &[3, 4]]);
    check("abc,bd,ca->d", &[&[2, 3, 4], &[3, 5], &[4, 2]]);
    check("ab,cd,bc->da", &[&[2, 3], &[4, 5], &[3, 4]]);
    check("abc,dc,bd->ad", &[&[2, 3, 4], &[5, 4], &[3, 5]]);
}

/// Labels of 1 in some operands and above 1 in others, in every role of a pair: kept by both, by one, summed by both
/// or by one, and in the output with a size only one input gives. The sizes of each product come from the checked
/// labels, which must give the direct sum as the operands' own dimensions did.
#[test]
fn labels_broadcast_in_chains_give_the_direct_sum() {
    check("ab,bc,cd->ad", &[&[2, 1], &[3, 4], &[1, 5]]);
    check("ab,bc,cd->ad", &[&[1, 3], &[3, 1], &[4, 5]]);
    check("abc,bd,ca->abd", &[&[2, 1, 4], &[3, 5], &[4, 1]]);
    check("ij,jk,kl,lm->im", &[&[2, 3], &[1, 4], &[4, 1], &[1, 2]]);
    check("ab,ab,ab->b", &[&[3, 1], &[1, 2], &[3, 2]]);
    check("abc,abc->", &[&[1, 3, 1], &[2, 1, 4]]);
    check("ab->b", &[&[3, 1]]);
}

/// A label of 3 in one operand and 1 (broadcast) in the other, summed away in the pair: the operand that has it sums
/// it alone.
#[test]
fn a_label_broadcast_from_one_operand_is_summed_in_the_other() {
    let a = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    let b = vec![10.0, 100.0];
    assert_eq!(
        kernel("ij,ij->j", &[&[3, 2], &[1, 2]], &[a.clone(), b.clone()], &[2]),
        [90.0, 1200.0]
    );
    assert_eq!(kernel("ij,ij->j", &[&[1, 2], &[3, 2]], &[b, a], &[2]), [90.0, 1200.0]);
}
