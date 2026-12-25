//! What a statement asks of the ranges once what its plan needs is known: its rows and nothing else.

use teseladb_keys::rel::split;
use teseladb_rel_catalog::lease::TTL;

use crate::statements::Client;

/// The first number of the tables of the users.
const FIRST_OF_USERS: u32 = 16_384;

fn run(c: &mut Client, text: &str) -> String {
    let answer = c.send(text);
    assert!(!answer.contains("ERROR"), "{text}: {answer}");
    answer
}

fn ready(rows: u32) -> Client {
    let mut c = Client::new();
    run(
        &mut c,
        "create table acc (aid int primary key, bid int not null, bal int, filler char(84))",
    );
    let fill = "insert into acc select n, n % 7, 0, '' from generate_series(1, ";
    run(&mut c, &format!("{fill}{rows}) n"));
    run(&mut c, "vacuum analyze acc");
    c
}

/// The requests to the ranges of a statement: those of the catalogs and those of the tables of the users.
fn requests(c: &mut Client, text: &str) -> (usize, usize) {
    c.cluster.take_requests();
    run(c, text);
    let of_users = |key: &Vec<u8>| split(key).is_some_and(|(s, _, _)| s.table >= FIRST_OF_USERS);
    let all = c.cluster.take_requests();
    let users = all.iter().filter(|key| of_users(key)).count();
    (all.len() - users, users)
}

/// The rows a plan expects.
fn rows(text: &str) -> u64 {
    let at = text.find("rows=").expect("an estimate") + 5;
    let digits = text[at..].split(' ').next().expect("a number");
    digits.parse().expect("a number")
}

fn plan(c: &mut Client, text: &str) -> String {
    run(c, &format!("explain (costs off) {text}"))
}

#[test]
fn a_read_by_key_asks_only_for_its_row() {
    for rows in [2_000, 20_000] {
        let mut c = ready(rows);
        run(&mut c, "select bal from acc where aid = 1");
        for aid in 2..5 {
            let text = format!("select bal from acc where aid = {aid}");
            assert_eq!(requests(&mut c, &text), (0, 1), "{rows} rows, {text}");
        }
        // Another session of the node knows what the first one found out.
        let mut other = c.another();
        // How the rows are laid out, once for each session.
        assert_eq!(requests(&mut other, "select bal from acc where aid = 8"), (0, 2));
        assert_eq!(requests(&mut other, "select bal from acc where aid = 9"), (0, 1));
    }
}

#[test]
fn a_node_without_the_replicas_asks_whether_the_sizes_are_the_same() {
    let c = ready(20_000);
    let mut far = c.elsewhere();
    run(&mut far, "select bal from acc where aid = 1");
    // The change it was told of before its first lease can be still to commit for as long as a lease lasts.
    far.port.rest(TTL + 1);
    run(&mut far, "select bal from acc where aid = 1");
    let (catalogs, table) = requests(&mut far, "select bal from acc where aid = 2");
    // The row, and how much the table takes now for each time that its plan asks for it.
    assert_eq!(catalogs, 0);
    assert!(table <= 4, "{table}");
}

#[test]
fn what_another_session_does_to_the_table_is_seen_by_the_next_statement() {
    let c = ready(100);
    for mut reader in [c.another(), c.elsewhere()] {
        let mut writer = c.another();
        let text = "select * from acc where aid = 1";
        run(&mut reader, text);
        run(&mut reader, text);
        run(&mut writer, "alter table acc add column more int default 7");
        assert!(run(&mut reader, text).contains("more"));
        run(&mut writer, "alter table acc drop column more");
        assert!(!run(&mut reader, text).contains("more"));
        // A condition that no row can meet is known by the constraint, until it goes.
        let nulls = "select * from acc where bid is null";
        assert!(plan(&mut reader, nulls).contains("One-Time Filter: false"));
        run(&mut writer, "alter table acc alter column bid drop not null");
        assert!(!plan(&mut reader, nulls).contains("One-Time Filter"));
        run(&mut writer, "alter table acc alter column bid set not null");
        assert!(plan(&mut reader, nulls).contains("One-Time Filter: false"));
    }
}

#[test]
fn what_another_session_finds_out_of_the_rows_changes_the_next_plan() {
    let c = ready(100);
    let estimate = |c: &mut Client| run(c, "explain select * from acc where bid = 3");
    for mut reader in [c.another(), c.elsewhere()] {
        let mut writer = c.another();
        run(&mut writer, "update acc set bid = aid % 7");
        run(&mut writer, "analyze acc");
        let before = estimate(&mut reader);
        assert_eq!(estimate(&mut reader), before);
        run(&mut writer, "update acc set bid = 3");
        run(&mut writer, "analyze acc");
        let after = estimate(&mut reader);
        assert!(after.contains("rows=100 "), "{before}{after}");
    }
}

#[test]
fn a_table_that_grows_or_shrinks_has_its_size_in_the_next_plan() {
    let c = ready(100);
    let estimate = |c: &mut Client| run(c, "explain select * from acc");
    for mut reader in [c.another(), c.elsewhere()] {
        let mut writer = c.another();
        let few = rows(&estimate(&mut reader));
        assert_eq!(rows(&estimate(&mut reader)), few);
        run(&mut writer, "insert into acc select n, 1, 0, '' from generate_series(1001, 6000) n");
        let many = rows(&estimate(&mut reader));
        assert!(many > few * 20, "{few} and then {many}");
        run(&mut writer, "delete from acc where aid > 1000");
        assert!(rows(&estimate(&mut reader)) < few * 3);
    }
}

#[test]
fn what_a_transaction_writes_counts_for_its_plans_only_while_it_stands() {
    let c = ready(100);
    let (mut writer, mut other) = (c.another(), c.another());
    let estimate = |c: &mut Client| run(c, "explain select * from acc");
    let (before, seen) = (estimate(&mut writer), estimate(&mut other));
    assert_eq!(before, seen);
    run(&mut writer, "begin");
    run(&mut writer, "savepoint a");
    run(&mut writer, "insert into acc select n, 1, 0, '' from generate_series(1001, 4000) n");
    assert_ne!(estimate(&mut writer), before);
    assert_eq!(estimate(&mut other), before);
    run(&mut writer, "rollback to a");
    assert_eq!(estimate(&mut writer), before);
    run(&mut writer, "rollback");
    assert_eq!(estimate(&mut writer), before);
}

#[test]
fn a_table_that_another_transaction_is_writing_has_the_size_it_had() {
    let c = ready(100);
    let mut writer = c.another();
    run(&mut writer, "begin");
    run(&mut writer, "update acc set bal = 1 where aid = 1");
    // Neither knows any size yet.
    for mut reader in [c.elsewhere(), c.elsewhere()] {
        assert_eq!(rows(&run(&mut reader, "explain select * from acc")), 100);
    }
    run(&mut writer, "rollback");
}

#[test]
fn what_writes_and_what_is_prepared_plan_without_reading_the_catalogs() {
    let mut c = ready(20_000);
    run(&mut c, "create table his (aid int, delta int, at timestamptz)");
    run(&mut c, "prepare r (int) as select bal from acc where aid = $1");
    run(&mut c, "prepare u (int) as update acc set bal = bal + 1 where aid = $1");
    let of_catalogs = |c: &mut Client, text: &str| {
        c.cluster.take_requests();
        run(c, text);
        let of_catalog =
            |key: &Vec<u8>| split(key).is_some_and(|(s, _, _)| s.table < FIRST_OF_USERS);
        let asked = c.cluster.take_requests();
        (asked.iter().filter(|key| of_catalog(key)).count(), asked.len())
    };
    // Each statement without its key, and the most requests it makes.
    for (text, most) in [
        ("update acc set bal = bal + 1 where aid = ", 9),
        ("insert into his (at, delta, aid) select now(), 5, ", 4),
        ("delete from acc where aid = ", 8),
    ] {
        run(&mut c, &format!("{text}11"));
        run(&mut c, &format!("{text}12"));
        for aid in 13..16 {
            let (catalogs, all) = of_catalogs(&mut c, &format!("{text}{aid}"));
            assert_eq!(catalogs, 0, "{text}{aid}");
            assert!(all <= most, "{text}{aid}: {all}");
        }
    }
    // The first five are planned again for their values, and those after them are not: they ask for the same.
    for (name, most) in [("r", 1), ("u", 9)] {
        run(&mut c, &format!("execute {name}(20)"));
        for aid in 21..28 {
            let (catalogs, all) = of_catalogs(&mut c, &format!("execute {name}({aid})"));
            assert_eq!(catalogs, 0, "{name}({aid})");
            assert!(all <= most, "{name}({aid}): {all}");
        }
    }
}
