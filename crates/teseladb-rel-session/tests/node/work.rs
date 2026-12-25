//! How much statements ask of the ranges.

use crate::statements::Client;

/// How many reads of the ranges a statement takes.
fn reads(c: &mut Client, text: &str) -> usize {
    c.cluster.reads();
    let said = c.send(text);
    assert!(!said.contains("ERROR"), "{text}: {said}");
    c.cluster.reads().len()
}

#[test]
fn the_rows_an_index_finds_are_asked_for_together() {
    let mut c = Client::new();
    c.send("create table t (a int primary key, b int, c int)");
    c.send("create index on t (b)");
    c.send("insert into t select g, g % 10, g from generate_series(1, 2000) g");
    c.send("set enable_seqscan = off; set enable_indexscan = off");
    c.send("prepare p as select sum(c) from t where b = 3");
    let plan = c.send("explain (costs off) execute p");
    assert!(plan.contains("Bitmap Heap Scan"), "{plan}");
    c.send("execute p");
    let asked = reads(&mut c, "execute p");
    assert!(asked <= 8, "{asked} reads for 200 rows");
}

#[test]
fn a_table_is_analyzed_without_reading_the_catalogs_for_each_column() {
    let mut c = Client::new();
    c.send("create table t (a int primary key, b int, c int, d text)");
    c.send("insert into t select g, g % 7, 0, repeat('x', 84) from generate_series(1, 2000) g");
    // The second time there are rows of statistics to change.
    for _ in 0..2 {
        for (table, most) in [("t", 160), ("pg_range", 200)] {
            let asked = reads(&mut c, &format!("analyze {table}"));
            assert!(asked <= most, "{asked} reads for {table}");
        }
    }
}
