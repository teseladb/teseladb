//! The operators against what the reference says.

use crate::testing::{kit, script::check};

#[test]
fn the_operators_are_those_of_the_reference() {
    check(&mut kit(), include_str!("../testing/data/operator.out"));
}
