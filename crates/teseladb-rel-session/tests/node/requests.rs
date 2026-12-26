//! What a statement that is prepared asks of the ranges each time that it runs: work counted, not time.

use crate::statements::Client;

/// The executions after which a prepared statement keeps its plan (`choose_custom_plan` of the reference), and one more.
const UNTIL_KEPT: u32 = 7;

fn prepare(c: &mut Client, name: &str, text: &str) {
    let parse = [name.as_bytes(), b"\0", text.as_bytes(), b"\0\0\0"].concat();
    let said = c.message(b'P', &parse) + &c.message(b'S', b"");
    assert_eq!(said, "", "{text}");
}

/// Runs a prepared statement with some values, as texts.
fn run(c: &mut Client, name: &str, values: &[&str]) -> String {
    let count = u16::try_from(values.len()).unwrap().to_be_bytes();
    let mut bind = [b"\0", name.as_bytes(), b"\0\0\0", &count].concat();
    for value in values {
        bind.extend(u32::try_from(value.len()).unwrap().to_be_bytes());
        bind.extend(value.as_bytes());
    }
    bind.extend(b"\0\0");
    c.message(b'B', &bind) + &c.message(b'E', b"\0\0\0\0\0") + &c.message(b'S', b"")
}

/// A client of a database with a table of a thousand rows, which its core has already read.
fn with_accounts() -> Client {
    let mut c = Client::new();
    for text in [
        "create table accounts (id bigint primary key, balance bigint not null, filler text not null)",
        "insert into accounts select g, 0, repeat('x', 80) from generate_series(1, 1000) g",
        "analyze accounts",
    ] {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    c
}

/// What a client asks of the ranges when it runs a prepared statement that keeps its plan, once for each value and by
/// kind.
fn asked(c: &mut Client, name: &str, values: &dyn Fn(u32) -> Vec<String>) -> Vec<&'static str> {
    let mut last = Vec::new();
    for n in 0..=UNTIL_KEPT {
        c.cluster.heard();
        let values = values(n);
        let values: Vec<&str> = values.iter().map(String::as_str).collect();
        let said = run(c, name, &values);
        assert!(!said.contains("ERROR"), "{name}: {said}");
        last = c.cluster.heard().into_iter().map(|(kind, _)| kind).collect();
    }
    last
}

/// A write by key: the row is read once, and the write takes its lock and checks that it is still the one that was read. All of
/// it is in one range, so the commit has no record to begin and leaves nothing to release (033 FR-004).
const WRITES: [&str; 3] = ["scan", "write", "commit"];

/// The first client of a node after the schema changed: the change is known to be done with the first lease, and from then on
/// nothing but the row is read.
#[test]
fn a_row_is_read_by_its_key_with_one_request_also_after_a_change_of_the_schema() {
    let c = with_accounts();
    for mut c in [c.another(), c.elsewhere()] {
        prepare(&mut c, "point", "select balance from accounts where id = $1");
        assert_eq!(asked(&mut c, "point", &|n| vec![(n + 10).to_string()]), ["scan"]);
    }
}

/// The plan of a table of a few rows scans it whole, and the ranges are asked for the row alone all the same.
#[test]
fn a_row_of_a_small_table_is_looked_for_by_its_key_whatever_the_plan_says() {
    let mut c = with_accounts();
    for text in [
        "create table branches (id bigint primary key, balance bigint not null)",
        "insert into branches select g, 0 from generate_series(1, 10) g",
        "analyze branches",
    ] {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let row = "from branches where id = 7";
    let plan = c.send(&format!("explain (costs off) select balance {row}"));
    assert!(plan.contains("Seq Scan on branches"), "{plan}");
    let spoken = |c: &mut Client, text: &str| {
        c.cluster.heard();
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
        c.cluster.heard()
    };
    // The first time the catalogs are read too.
    let last = |c: &mut Client| {
        spoken(c, &format!("select balance {row}"));
        spoken(c, &format!("select balance {row}"))
    };
    let by_scan = last(&mut c);
    c.send("set enable_seqscan = off");
    let by_index = last(&mut c);
    c.send("set enable_seqscan = on");
    assert_eq!(by_scan, by_index);
    let kinds: Vec<_> = by_scan.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, ["scan"]);
    // The changes of a table are told to the ranges less and less often: with these, not among the next ones.
    for _ in 0..40 {
        c.send("update branches set balance = 0");
    }
    prepare(&mut c, "branch", "update branches set balance = balance + 1 where id = $1");
    assert_eq!(asked(&mut c, "branch", &|n| vec![(n % 10 + 1).to_string()]), WRITES);
}

/// How many times a table was read whole in the transaction, and how many of its rows.
fn read_whole(c: &mut Client, table: &str) -> [i64; 2] {
    let said = c.send(&format!(
        "select seq_scan || ' ' || seq_tup_read from pg_stat_xact_user_tables where relname = '{table}'"
    ));
    let line =
        said.lines().find(|l| l.split(' ').all(|n| n.parse::<i64>().is_ok())).expect("the counts");
    let all: Vec<i64> = line.split(' ').map(|n| n.parse().expect("a number")).collect();
    [all[0], all[1]]
}

/// The row that a scan of the whole table finds by its key is the one row it counts as read; with `EXPLAIN ANALYZE` it
/// reads them all, to say how many it left out.
#[test]
fn a_scan_that_finds_its_row_by_its_key_counts_one_row_read() {
    let mut c = with_accounts();
    for text in [
        "create table branches (id bigint primary key, balance bigint not null)",
        "insert into branches select g, 0 from generate_series(1, 10) g",
        "analyze branches",
        "begin",
    ] {
        let said = c.send(text);
        assert!(!said.contains("ERROR"), "{text}: {said}");
    }
    let row = "select balance from branches where id = 7";
    let plan = c.send(&format!("explain (costs off) {row}"));
    assert!(plan.contains("Seq Scan on branches"), "{plan}");
    let before = read_whole(&mut c, "branches");
    let said = c.send(row);
    assert!(said.ends_with("[SELECT 1]\n"), "{said}");
    let after = read_whole(&mut c, "branches");
    assert_eq!([after[0] - before[0], after[1] - before[1]], [1, 1]);
    let said = c
        .send(&format!("explain (analyze, costs off, timing off, summary off, buffers off) {row}"));
    assert!(said.contains("Rows Removed by Filter: 9"), "{said}");
    let last = read_whole(&mut c, "branches");
    assert_eq!([last[0] - after[0], last[1] - after[1]], [1, 10]);
}

#[test]
fn the_rows_between_two_keys_that_fill_a_page_are_read_with_one_request() {
    let mut c = with_accounts();
    let from_to =
        "select sum(balance) from accounts where id between $1::bigint and $1::bigint + 99";
    prepare(&mut c, "range", from_to);
    assert_eq!(asked(&mut c, "range", &|n| vec![(n + 10).to_string()]), ["scan"]);
    prepare(&mut c, "back", "select id from accounts where id <= 100 order by id desc");
    assert_eq!(asked(&mut c, "back", &|_| Vec::new()), ["scan"]);
    for (last, count) in [(100, 100), (101, 101), (199, 199), (302, 302)] {
        for order in ["", " desc"] {
            let text = format!("select id from accounts where id <= {last} order by id{order}");
            let said = c.send(&text);
            assert!(said.ends_with(&format!("[SELECT {count}]\n")), "{text}: {said}");
        }
    }
}

#[test]
fn a_row_that_changes_by_its_key_is_read_once_and_locked_by_its_write() {
    let mut c = with_accounts();
    c.send("create index on accounts (balance)");
    prepare(&mut c, "update", "update accounts set filler = $2 where id = $1");
    let row = |n: u32| vec![(n + 10).to_string(), "new".to_owned()];
    assert_eq!(asked(&mut c, "update", &row), WRITES);
    // With an entry of an index that changes too.
    prepare(
        &mut c,
        "add",
        "update accounts set balance = balance + $2 where id = $1 returning balance",
    );
    assert_eq!(asked(&mut c, "add", &|n| vec![(n + 10).to_string(), "1".to_owned()]), WRITES);
    prepare(&mut c, "take", "delete from accounts where id = $1 returning balance");
    assert_eq!(asked(&mut c, "take", &|n| vec![(n + 10).to_string()]), WRITES);
}

#[test]
fn a_new_row_is_written_without_reading_any() {
    let mut c = with_accounts();
    prepare(&mut c, "new", "insert into accounts values ($1, 0, $2)");
    let row = |n: u32| vec![(n + 2000).to_string(), "new".to_owned()];
    assert_eq!(asked(&mut c, "new", &row), ["write", "commit"]);
}

/// Each number of a sequence is written before it is given, as it has no block of its own unless it says so.
#[test]
fn a_new_row_whose_key_is_of_a_sequence_asks_for_its_number_too() {
    let mut c = with_accounts();
    c.send(
        "create table history (id bigint generated always as identity primary key, account bigint)",
    );
    // The changes of a table are told to the ranges less and less often: with these, not among the next ones.
    c.send("insert into history (account) select g from generate_series(1, 1000) g");
    prepare(&mut c, "log", "insert into history (account) values ($1)");
    let expected = ["number", "write", "commit"];
    assert_eq!(asked(&mut c, "log", &|n| vec![n.to_string()]), expected);
}

/// The row that was there comes with the refusal of the new one. It is locked before its conditions are looked at, so it is
/// read again with the lock.
#[test]
fn a_new_row_that_finds_its_key_locks_the_one_there_was_and_changes_it() {
    let mut c = with_accounts();
    let text = "insert into accounts values ($1, 0, $2) on conflict (id) do update set balance = 1";
    prepare(&mut c, "upsert", text);
    let row = |n: u32| vec![(n + 10).to_string(), "new".to_owned()];
    let expected = ["write", "lock", "write", "commit"];
    assert_eq!(asked(&mut c, "upsert", &row), expected);
}

#[test]
fn a_row_that_is_read_to_be_locked_is_not_read_again() {
    let mut c = with_accounts();
    prepare(&mut c, "lock", "select balance from accounts where id = $1 for update");
    let expected = ["scan", "lock", "commit"];
    assert_eq!(asked(&mut c, "lock", &|n| vec![(n + 10).to_string()]), expected);
}
