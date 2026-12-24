//! What these functions say, against the reference.

use crate::testing::{kit, script::check};

#[test]
fn the_facts_are_those_of_the_reference() {
    check(&mut kit(), include_str!("../testing/data/facts.out"));
}
