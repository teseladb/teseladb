//! The refusals of Einsum's kernel (026 T247, T374): each equation the original's `EinsumEquationPreprocessor`
//! refuses, run on the kernel itself (not the schema's inference), with its message.

use crate::tests::support::OpTester;

/// The reason the kernel refuses `equation` over inputs of `shapes`.
fn refusal(equation: &str, shapes: &[&[usize]]) -> String {
    let mut t = OpTester::with_opset("Einsum", 12);
    t.add_attribute_string("equation", equation);
    for dims in shapes {
        t.add_input::<f32>(dims, &vec![1.0; dims.iter().product()]);
    }
    t.add_output::<f32>(&[1], &[0.0]);
    match t.outputs() {
        Err(e) => e,
        Ok(_) => panic!("{equation} ran"),
    }
}

#[test]
fn refuses_malformed_equations() {
    let cases: [(&str, &[&[usize]], &str); 13] = [
        (
            "ij,jk->ik",
            &[&[2, 2]],
            "Number of subscripts in the input equation does not match number of input tensors",
        ),
        ("....i->i", &[&[2, 2, 2]], "Found a '.' not part of an ellipsis in input: 0"),
        ("...ijk->i", &[&[2, 2]], "Einsum subscripts string contains too many subscript labels"),
        (
            "...i,...i->i",
            &[&[2, 3], &[2, 2, 3]],
            "Ellipsis must indicate a fixed number of dimensions across all inputs",
        ),
        ("i..j->ij", &[&[2, 2]], "Found '.' not part of an ellipsis in input: 0"),
        ("i1->i", &[&[2, 2]], "The only subscript labels allowed are lower-cased letters"),
        ("ijk->i", &[&[2, 2]], "Einsum subscripts string contains too many subscript labels"),
        ("ii->i", &[&[2, 3]], "Einsum operands could not be broadcast together"),
        (
            "i->i",
            &[&[2, 3]],
            "Einsum subscripts does not contain enough subscript labels and there is no ellipsis",
        ),
        (
            "...i,...i->...i",
            &[&[2, 3], &[4, 3]],
            "The broadcasted dimensions of the inputs are incompatible",
        ),
        (
            "...i->i",
            &[&[2, 3]],
            "Inputs have ellipses in them but the provided output subscript does not contain an ellipsis",
        ),
        ("ij->ii", &[&[2, 3]], "Output subscript contains repeated letters"),
        ("ij->ik", &[&[2, 3]], "Output subscript contains letters not seen in the inputs"),
    ];
    for (equation, shapes, message) in cases {
        let got = refusal(equation, shapes);
        assert!(got.contains(message), "{equation}: {got}");
    }
    for output in ["...i->....i", "i->.i"] {
        let got = refusal(output, &[&[2]]);
        assert!(
            got.contains("not part of an ellipsis in the output subscript provided"),
            "{output}: {got}"
        );
    }
    assert!(refusal("i1j->ij", &[&[2, 2, 2]]).contains("The only subscript labels allowed"));
    assert!(refusal("ij->i1", &[&[2, 2]]).contains("The only subscript labels allowed"));
}

#[test]
fn broadcasts_a_dimension_of_one_and_needs_the_equation() {
    // A dimension of 1 against 2 of the same label broadcasts, in either order.
    for shapes in [[&[1, 3][..], &[2, 3]], [&[2, 3], &[1, 3]]] {
        let mut t = OpTester::with_opset("Einsum", 12);
        t.add_attribute_string("equation", "ij,ij->ij");
        t.add_input::<f32>(shapes[0], &vec![2.0; shapes[0].iter().product()]);
        t.add_input::<f32>(shapes[1], &vec![3.0; shapes[1].iter().product()]);
        t.add_output::<f32>(&[2, 3], &[6.0; 6]);
        t.run();
    }
    let mut t = OpTester::with_opset("Einsum", 12);
    t.add_input::<f32>(&[2], &[1.0, 2.0]);
    assert!(t.create_kernel().unwrap_err().contains("Missing 'equation' attribute"));
}
