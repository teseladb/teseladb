//! The commands that define functions, with what the reference answered to them.

use crate::double::shell::compare;

#[test]
fn the_commands_that_define_functions_answer_as_the_reference() {
    compare(include_str!("function.txt"));
}
