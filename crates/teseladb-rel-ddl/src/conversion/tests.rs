use crate::testing::{kit, script};

#[test]
fn the_conversions_are_those_of_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/conversion.out"));
}
