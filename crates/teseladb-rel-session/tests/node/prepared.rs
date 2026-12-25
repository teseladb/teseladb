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

#[test]
fn a_parameter_in_the_query_of_an_insert_takes_the_type_of_its_column() {
    let mut c = Client::new();
    let types =
        "select name, parameter_types from pg_prepared_statements order by length(name), name";
    let expected = "name|parameter_types\n\
        p1|{uuid,uuid}\n\
        p2|{uuid}\n\
        p3|{integer,\"character varying\",numeric,date,integer[]}\n\
        p4|{uuid,\"character varying\",text}\n\
        p5|{uuid,\"character varying\",\"character varying\",uuid}\n\
        p6|{integer,\"character varying\",numeric,date,integer[]}\n\
        p7|{integer}\n\
        p8|{integer,integer}\n\
        p9|{integer,text}\n\
        p10|{\"character varying\",bigint}\n\
        p11|{\"character varying\",integer}\n\
        [SELECT 11]";
    let row = "a|b|c|d|e\n9|abc|3.46|2026-05-06|{7}\n[SELECT 1]";
    let text = "ERROR: column \"a\" is of type integer but expression is of type text";
    let twice =
        "ERROR: inconsistent types deduced for parameter $1 (integer versus character varying)";
    let long = "ERROR: value too long for type character varying(3)";
    let conflict = "on conflict (id) do update set name = $3 where m.org = $4";
    let updating = format!("prepare p5 as insert into m select $1, id, $2 from o {conflict}");
    let rows = "prepare p3 as insert into v values ($1, $2, $3, $4, $5), (2, 'x', '1.5', '2026-01-01', '{1}')";
    let union =
        "prepare p2 as insert into m select id, id, name from o union select $1, id, name from o";
    let literals = "insert into v (a, b) select '5', 'q' union all select '6', 'r'";
    check(
        &mut c,
        &[
            ("create temp table o (id uuid, name text)", "[CREATE TABLE]"),
            (
                "create temp table m (id uuid primary key, org uuid, name varchar(5))",
                "[CREATE TABLE]",
            ),
            (
                "create temp table v (a int, b varchar(3), c numeric(6,2), d date, e int[])",
                "[CREATE TABLE]",
            ),
            ("prepare p1 as insert into m select $1, id, name from o where id = $2", "[PREPARE]"),
            (union, "[PREPARE]"),
            (rows, "[PREPARE]"),
            ("prepare p4 as insert into m select $1, id, $2 from o returning id, $3", "[PREPARE]"),
            (&updating, "[PREPARE]"),
            ("prepare p6 as insert into v select $1, $2, $3, $4, $5", "[PREPARE]"),
            (
                "prepare p7 as insert into v (a, b) select $1, 'abc' from o where $1 > 3",
                "[PREPARE]",
            ),
            ("prepare p8 as insert into v (e[1], e[2]) select $1, $2", "[PREPARE]"),
            (
                "prepare p9 as insert into v (a, b) select $1, b from (values ($2), ('y')) t (b)",
                "[PREPARE]",
            ),
            ("prepare p10 as insert into v (b) select $1 limit $2", "[PREPARE]"),
            ("prepare p11 (unknown, int) as insert into v (b, a) select $1, $2", "[PREPARE]"),
            (types, expected),
            ("prepare x as insert into v (a, b) select $1, $1", twice),
            ("prepare x as insert into v (a) select x from (select $1 as x) q", text),
            ("prepare x as insert into v (a) select distinct $1 from o", text),
            (literals, text),
            (
                "insert into v (a) select 'zz'",
                "ERROR: invalid input syntax for type integer: \"zz\"",
            ),
            ("execute p6 (9, 'toolong', '3.456', '2026-05-06', '{7}')", long),
            ("execute p6 (9, 'abc', '3.456', '2026-05-06', '{7}')", "[INSERT 0 1]"),
            ("select * from v", row),
        ],
    );
}
