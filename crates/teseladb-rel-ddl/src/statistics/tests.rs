use crate::testing::{kit, script};

#[test]
fn the_statistics_over_several_columns_are_those_of_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/statistics.out"));
}
