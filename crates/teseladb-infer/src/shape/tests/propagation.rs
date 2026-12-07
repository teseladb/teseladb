//! The propagation of the data of shapes (026 FR-120), function by function: what each writes for the data of its
//! inputs, where it declines (no data) and where it fails.

use super::super::data_propagation::{self as dp, DataPropagationContext, ShapeData, ShapeValue};
use super::super::{InferenceFailure, TypeInfo};
use crate::model::{AttrValue, Attribute, Node};
use crate::tensor::{DataType, Dim};

type Propagate = fn(&mut DataPropagationContext<'_>) -> Result<(), InferenceFailure>;

/// A node of `inputs` inputs, one output and the given attributes.
fn node(inputs: usize, attributes: Vec<(&str, AttrValue)>) -> Node {
    Node {
        name: "n".into(),
        domain: String::new(),
        op_type: "Op".into(),
        overload: String::new(),
        version: 17,
        inputs: (0..inputs).map(|i| Some(u32::try_from(i).expect("few"))).collect(),
        outputs: vec![Some(100)],
        attributes: attributes
            .into_iter()
            .map(|(name, value)| Attribute { name: name.into(), value })
            .collect(),
    }
}

fn ints(v: &[i64]) -> AttrValue {
    AttrValue::Ints(v.to_vec())
}

fn list(v: &[i64]) -> Option<ShapeData> {
    Some(ShapeData::list(v.iter().copied().map(ShapeValue::Value).collect()))
}

fn scalar(v: i64) -> Option<ShapeData> {
    Some(ShapeData::scalar(ShapeValue::Value(v)))
}

fn unknowns(n: usize) -> Option<ShapeData> {
    Some(ShapeData::list(vec![ShapeValue::Unknown; n]))
}

/// What `f` writes for a node with the data `data` (one input each) and, for the first input, the shape `shape`.
fn run_with(
    f: Propagate,
    node: &Node,
    shape: Option<Vec<Dim>>,
    data: Vec<Option<ShapeData>>,
) -> Result<Option<ShapeData>, InferenceFailure> {
    let mut types = vec![None; data.len()];
    if let Some(first) = types.first_mut() {
        *first = Some(TypeInfo { elem: Some(DataType::I64), shape });
    }
    let mut ctx = DataPropagationContext::new(node, types, data);
    f(&mut ctx)?;
    let outputs = ctx.into_outputs();
    assert_eq!(outputs.len(), 1, "one output written at most");
    Ok(outputs.into_iter().next().flatten())
}

fn run(
    f: Propagate,
    attributes: Vec<(&str, AttrValue)>,
    data: Vec<Option<ShapeData>>,
) -> Option<ShapeData> {
    let n = node(data.len(), attributes);
    run_with(f, &n, None, data).expect("propagates")
}

fn message(
    f: Propagate,
    attributes: Vec<(&str, AttrValue)>,
    data: Vec<Option<ShapeData>>,
) -> String {
    let n = node(data.len(), attributes);
    run_with(f, &n, Some(vec![Dim::Value(2)]), data).expect_err("fails").message
}

#[test]
fn size_counts_the_elements_of_its_data() {
    assert_eq!(run(dp::size, vec![], vec![list(&[4, 5, 6])]), list(&[3]));
    assert_eq!(run(dp::size, vec![], vec![None]), None);
}

#[test]
fn concat_needs_an_integer_axis_inside_the_rank_and_writes_no_empty_list() {
    // An axis of another type is missing for the propagation.
    let float_axis = vec![("axis", AttrValue::Float(0.0))];
    assert_eq!(
        message(dp::concat, float_axis, vec![list(&[1])]),
        "Required attribute axis is missing"
    );
    let below = vec![("axis", AttrValue::Int(-2))];
    assert_eq!(message(dp::concat, below, vec![list(&[1])]), "axis must be in [-rank, rank-1].");
    let last = vec![("axis", AttrValue::Int(-1))];
    let n = node(2, last);
    let joined =
        run_with(dp::concat, &n, Some(vec![Dim::Value(1)]), vec![list(&[1]), list(&[2, 3])]);
    assert_eq!(joined.expect("propagates"), list(&[1, 2, 3]));
    let zero = || vec![("axis", AttrValue::Int(0))];
    assert_eq!(run(dp::concat, zero(), vec![list(&[]), list(&[])]), None);
    assert_eq!(run(dp::concat, zero(), vec![list(&[]), list(&[7])]), list(&[7]));
}

#[test]
fn gather_takes_known_indices_inside_the_list() {
    assert_eq!(run(dp::gather, vec![], vec![list(&[4, 5, 6]), list(&[-1, 0])]), list(&[6, 4]));
    assert_eq!(run(dp::gather, vec![], vec![list(&[4, 5, 6]), scalar(1)]), scalar(5));
    // An index that is not a number declines; one outside the list fails on either side.
    assert_eq!(run(dp::gather, vec![], vec![list(&[4, 5, 6]), unknowns(1)]), None);
    for i in [3, -4] {
        let e = message(dp::gather, vec![], vec![list(&[4, 5, 6]), list(&[i])]);
        assert_eq!(e, "indices must be in [-rank, rank-1].", "{i}");
    }
}

#[test]
fn slice_of_the_first_axis_with_either_step() {
    let data = || list(&[10, 11, 12, 13, 14]);
    assert_eq!(run(dp::slice, vec![], vec![data(), list(&[1]), list(&[4])]), list(&[11, 12, 13]));
    let back = vec![data(), list(&[-1]), list(&[-6]), list(&[0]), list(&[-2])];
    assert_eq!(run(dp::slice, vec![], back), list(&[14, 12, 10]));
    // Nothing between the bounds writes no data.
    assert_eq!(run(dp::slice, vec![], vec![data(), list(&[3]), list(&[1])]), None);
    // Another axis, several axes, several starts or several steps decline.
    for (axes, starts, ends, steps) in [
        (list(&[1]), list(&[0]), list(&[1]), list(&[1])),
        (list(&[0, 0]), list(&[0]), list(&[1]), list(&[1])),
        (list(&[0]), list(&[0]), list(&[1]), list(&[1, 1])),
        (list(&[0]), list(&[0]), list(&[1]), unknowns(1)),
    ] {
        assert_eq!(run(dp::slice, vec![], vec![data(), starts, ends, axes, steps]), None);
    }
    assert_eq!(run(dp::slice, vec![], vec![data(), list(&[0, 0]), list(&[1, 1])]), None);
    let e = message(dp::slice, vec![], vec![data(), list(&[0, 1]), list(&[1])]);
    assert_eq!(e, "Input rank for starts and ends should be the same: (2) vs (1).");
    let e =
        message(dp::slice, vec![], vec![data(), list(&[0]), list(&[1]), list(&[0]), list(&[0])]);
    assert_eq!(e, "'step' cannot be 0 for Slice");
}

#[test]
fn squeeze_of_known_and_unknown_lists() {
    // A scalar passes; a list of known sizes loses its ones, or the elements at its axes (negative included).
    assert_eq!(run(dp::squeeze, vec![], vec![scalar(4)]), scalar(4));
    assert_eq!(run(dp::squeeze, vec![], vec![list(&[1, 3, 1])]), list(&[3]));
    assert_eq!(
        run(dp::squeeze, vec![("axes", ints(&[-1]))], vec![list(&[2, 3, 4])]),
        list(&[2, 3])
    );
    // An axis outside the list falls to the rule of lists of unknown sizes, which keeps a list it does not squeeze.
    assert_eq!(run(dp::squeeze, vec![("axes", ints(&[5]))], vec![list(&[2, 3])]), list(&[2, 3]));
    // A list of one element squeezed on its first or last axis gives a scalar; on others, or on several, it stays.
    assert_eq!(
        run(dp::squeeze, vec![("axes", ints(&[-1]))], vec![unknowns(1)]),
        Some(ShapeData::scalar(ShapeValue::Unknown))
    );
    assert_eq!(run(dp::squeeze, vec![("axes", ints(&[0, 1]))], vec![unknowns(1)]), unknowns(1));
    assert_eq!(run(dp::squeeze, vec![("axes", ints(&[2]))], vec![unknowns(1)]), unknowns(1));
    // A list of several unknown sizes squeezed on its first axis declines.
    assert_eq!(run(dp::squeeze, vec![("axes", ints(&[0]))], vec![unknowns(2)]), None);
}

#[test]
fn unsqueeze_of_scalars_and_known_lists() {
    assert_eq!(run(dp::unsqueeze, vec![("axes", ints(&[-1]))], vec![scalar(4)]), list(&[4]));
    // A scalar on another axis, on several, or without axes declines.
    for axes in [vec![("axes", ints(&[1]))], vec![("axes", ints(&[0, 1]))], vec![]] {
        assert_eq!(run(dp::unsqueeze, axes, vec![scalar(4)]), None);
    }
    assert_eq!(
        run(dp::unsqueeze, vec![("axes", ints(&[1]))], vec![list(&[2, 3])]),
        list(&[2, 1, 3])
    );
    // A known list without axes declines.
    assert_eq!(run(dp::unsqueeze, vec![], vec![list(&[2, 3])]), None);
}

#[test]
fn arithmetic_broadcasts_a_single_element_and_refuses_other_lengths() {
    assert_eq!(run(dp::add, vec![], vec![list(&[1, 2]), list(&[10, 20])]), list(&[11, 22]));
    assert_eq!(run(dp::sub, vec![], vec![list(&[5, 6]), list(&[1])]), list(&[4, 5]));
    assert_eq!(
        run(dp::div, vec![], vec![list(&[8]), list(&[2, 0])]),
        Some(ShapeData::list(vec![ShapeValue::Value(4), ShapeValue::Unknown]))
    );
    let e = message(dp::mul, vec![], vec![list(&[1, 2]), list(&[1, 2, 3])]);
    assert_eq!(e, "Invalid rank for Op broadcasting: (2) vs (3).");
}
