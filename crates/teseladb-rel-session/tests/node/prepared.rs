//! Tables made with the rows of a prepared statement. The answers are those of the reference.

use crate::sender::check;
use crate::statements::Client;

#[test]
fn a_table_is_made_of_the_rows_of_a_prepared_statement() {
    let mut c = Client::new();
    let missing = "ERROR: wrong number of parameters for prepared statement \"r\" (Expected 1 parameters but got 0.)";
    check(
        &mut c,
        &[
            ("prepare q as select 1 as a", "[PREPARE]"),
            // The arguments of a statement without parameters are not looked at.
            ("execute q(1)", "a\n1\n[SELECT 1]"),
            ("create temp table z as execute q(1)", "[SELECT 1]"),
            ("select * from z", "a\n1\n[SELECT 1]"),
            ("prepare w as insert into z values (2)", "[PREPARE]"),
            ("create temp table z2 as execute w", "ERROR: prepared statement is not a SELECT"),
            (
                "create temp table z2 as execute nope",
                "ERROR: prepared statement \"nope\" does not exist",
            ),
            ("prepare r(int) as select $1 + 1 as b", "[PREPARE]"),
            ("create temp table z2 as execute r(4)", "[SELECT 1]"),
            ("select * from z2", "b\n5\n[SELECT 1]"),
            ("create temp table z3 as execute r(4) with no data", "[SELECT 0]"),
            ("select * from z3", "b\n[SELECT 0]"),
            ("create temp table z4 as execute r", missing),
        ],
    );
}

#[test]
fn the_names_a_variable_takes_have_to_be_of_the_right_kind() {
    let mut c = Client::new();
    let method = "ERROR: invalid value for parameter \"default_table_access_method\"";
    let bad = format!("{method}: \"BTree\" (Table access method \"BTree\" does not exist.)");
    let not = "ERROR: access method \"btree\" is not of type TABLE";
    let missing = "NOTICE: table access method \"No_Such\" does not exist\n[ALTER ROLE]";
    check(
        &mut c,
        &[
            ("set default_table_access_method = 'btree'", not),
            ("set default_table_access_method = 'BTree'", &bad),
            ("set default_table_access_method = 'heap'", "[SET]"),
            ("alter role current_user set default_table_access_method = 'No_Such'", missing),
            ("set temp_tablespaces = 'No_Such'", "ERROR: tablespace \"No_Such\" does not exist"),
            ("set temp_tablespaces = 'pg_default', ''", "[SET]"),
            ("set temp_tablespaces = 'pg_global'", "[SET]"),
        ],
    );
}
