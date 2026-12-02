//! The kernels of one and two operands (025 T043, T212), as the original answers them: operands of other lengths are
//! refused, empty operands give an empty array, and the kernels that reuse their operand's buffer give its values.

use teseladb_columns::array::Int32Array;
use teseladb_columns::compute::arith::arity::{
    binary, binary_mut, try_binary, try_binary_mut, try_unary, try_unary_mut, unary_mut,
};
use teseladb_columns::error::ArrowError;

#[test]
fn operands_of_other_lengths_are_refused() {
    let two = Int32Array::from(vec![1, 2]);
    let three = Int32Array::from(vec![1, 2, 3]);
    let sum: Result<Int32Array, ArrowError> = binary(&two, &three, |a: i32, b: i32| a + b);
    assert!(sum.is_err());
    let tried: Result<Int32Array, ArrowError> =
        try_binary(&two, &three, |a: i32, b: i32| Ok::<i32, ArrowError>(a + b));
    assert!(tried.is_err());
    assert!(matches!(binary_mut(two.clone(), &three, |a: i32, b: i32| a + b), Ok(Err(_))));
    assert!(matches!(try_binary_mut(two, &three, |a, b| Ok(a + b)), Ok(Err(_))));
}

#[test]
fn empty_operands_give_an_empty_array_and_owned_operands_are_reused() {
    let empty = || Int32Array::from(Vec::<i32>::new());
    let out = try_binary_mut(empty(), &empty(), |a, b| Ok(a + b));
    assert!(matches!(out, Ok(Ok(ref array)) if array.is_empty()));
    // Each operand owned alone, so its buffer can be reused.
    let values = || Int32Array::from(vec![Some(1), None, Some(3)]);
    let doubled = unary_mut(values(), |v| v * 2).expect("an owned buffer");
    assert_eq!(doubled, Int32Array::from(vec![Some(2), None, Some(6)]));
    let tried = try_unary_mut(values(), |v| Ok(v + 1)).expect("an owned buffer");
    assert_eq!(tried.expect("no error"), Int32Array::from(vec![Some(2), None, Some(4)]));
    let failed = try_unary_mut(values(), |_| Err(ArrowError::ComputeError("no".into())))
        .expect("an owned buffer");
    assert!(failed.is_err());
    let copied: Int32Array =
        try_unary(&values(), |v| Ok::<i32, ArrowError>(v - 1)).expect("no error");
    assert_eq!(copied, Int32Array::from(vec![Some(0), None, Some(2)]));
    let failing =
        try_binary_mut(values(), &values(), |_, _| Err(ArrowError::ComputeError("no".into())));
    assert!(matches!(failing, Ok(Err(_))));
    // A shared buffer is given back unchanged.
    let shared = values();
    assert!(unary_mut(shared.clone(), |v| v * 2).is_err());
}
