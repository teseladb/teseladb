//! The aggregates against what the reference says.

use crate::testing::{kit, script::check};

#[test]
fn the_aggregates_are_those_of_the_reference() {
    check(&mut kit(), include_str!("../testing/data/aggregate.out"));
}
