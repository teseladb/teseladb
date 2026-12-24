//! The classes and the families of operators against what the reference says.

use crate::testing::{kit, script::check};

#[test]
fn the_classes_and_the_families_are_those_of_the_reference() {
    check(&mut kit(), include_str!("../testing/data/opclass.out"));
}
