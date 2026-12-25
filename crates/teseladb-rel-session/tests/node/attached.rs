//! Rows for a table that another session is giving a partition to. The answers are those of the reference.

use std::cell::Cell;
use std::rc::Rc;

use crate::statements::{Client, when_it_waits};

/// A table whose partition by default has its own one, and another table with the rows of a partition to come.
const TABLES: [&str; 10] = [
    "create table tpart (i int, j text) partition by range (i)",
    "create table tpart_1 (like tpart)",
    "create table tpart_2 (like tpart)",
    "create table tpart_default (a int, j text, i int) partition by list (j)",
    "create table tpart_default_default (a int, i int, b int, j text)",
    "alter table tpart_default_default drop b",
    "alter table tpart_default attach partition tpart_default_default default",
    "alter table tpart_default drop a",
    "alter table tpart attach partition tpart_default default",
    "alter table tpart attach partition tpart_1 for values from (0) to (100)",
];

const ATTACH: &str = "alter table tpart attach partition tpart_2 for values from (100) to (200)";

/// Runs a statement that has to wait for a session that gives the table a partition, and gives what it answers and the rows
/// there are then.
fn run(text: &str) -> (String, String) {
    let mut c = Client::new();
    for text in TABLES {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    assert_eq!(c.send("insert into tpart values (1, 'a')"), "[INSERT 0 1]\n");
    let mut other = c.another();
    assert_eq!(other.send("begin"), "[BEGIN]\n");
    assert_eq!(other.send(ATTACH), "[ALTER TABLE]\n");
    let waited = Rc::new(Cell::new(false));
    let told = waited.clone();
    when_it_waits(&c.cluster, move || {
        told.set(true);
        assert_eq!(other.send("commit"), "[COMMIT]\n");
    });
    let answer = c.send(text);
    assert!(waited.get(), "{text}");
    (answer, c.send("select tableoid::regclass, i from tpart order by i"))
}

/// It waits once it knows where the row goes.
#[test]
fn a_row_does_not_go_to_a_partition_that_does_not_take_it_any_more() {
    for text in [
        "insert into tpart values (110, 'x'), (120, 'y')",
        "insert into tpart_default (i, j) values (110, 'x')",
        "update tpart set i = 110 where i = 1",
    ] {
        let (answer, left) = run(text);
        let error = "ERROR: new row for relation \"tpart_default\" violates partition constraint";
        assert!(answer.starts_with(error), "{text}: {answer}");
        assert_eq!(left, "tableoid|i\ntpart_1|1\n[SELECT 1]\n", "{text}");
    }
}

/// It reads the partitions too, and waits before it knows where the row goes.
#[test]
fn a_row_goes_to_the_partition_that_came_while_its_statement_was_planned() {
    for (text, done) in [
        (
            "merge into tpart t using (values (110)) v (n) on t.i = v.n \
             when not matched then insert values (n, 'x')",
            "[MERGE 1]\n",
        ),
        (
            "with r as (select count(*) c from tpart) insert into tpart select 110, c from r",
            "[INSERT 0 1]\n",
        ),
    ] {
        let (answer, left) = run(text);
        assert_eq!(answer, done, "{text}");
        assert_eq!(left, "tableoid|i\ntpart_1|1\ntpart_2|110\n[SELECT 2]\n", "{text}");
    }
}
