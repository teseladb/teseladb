use crate::testing::{kit, script};

#[test]
fn names_and_schemas_change_as_in_the_reference() {
    script::check(&mut kit(), include_str!("../testing/data/rename.out"));
}
