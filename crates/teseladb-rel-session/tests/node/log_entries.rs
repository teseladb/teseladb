//! How many entries of the log a statement costs once its table is known to the session (033 FR-004): what is of one range
//! is one, whatever it writes.

use crate::statements::Client;

/// The first rows of `t` are many so that the changes that follow wait to be told for the statistics: they are told less and
/// less often, each time in an entry of its own.
const TABLES: [&str; 5] = [
    "create table t (id int primary key, n int, v text)",
    "create index t_n on t (n)",
    "insert into t select i, i, 'many' from generate_series(1001, 2000) i",
    "create table u (id int primary key, n int)",
    "insert into u select i, i from generate_series(1, 9) i",
];

/// The entries of some texts.
fn cost(c: &mut Client, texts: &[&str]) -> u64 {
    let before = c.cluster.entries();
    for text in texts {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    c.cluster.entries() - before
}

#[test]
fn a_statement_alone_is_one_entry() {
    let mut c = Client::new();
    cost(&mut c, &TABLES);
    for i in 1..=5 {
        let texts = [
            format!("insert into t values ({i}, {i}, 'one')"),
            format!("update t set v = 'two' where id = {i}"),
            format!("update t set n = n + 100 where id = {i}"),
            format!("update u set n = n + 100 where id = {i}"),
            format!("delete from t where id = {i}"),
        ];
        let costs = texts.each_ref().map(|t| cost(&mut c, &[t]));
        // The first ones also take what the session keeps from then on, as the numbers of the transactions.
        assert!(i == 1 || costs == [1; 5], "{costs:?}");
    }
}

#[test]
fn and_so_are_the_statements_of_a_block() {
    let mut c = Client::new();
    cost(&mut c, &TABLES);
    let block = |i: i32| {
        let insert = format!("insert into t values ({i}, {i}, 'one')");
        let update = format!("update u set n = n + 1 where id = {i}");
        let undone = format!("delete from u where id = {i}");
        let again = format!("update t set v = 'two' where id = {i}");
        ["begin", &insert, &update, "savepoint s", &undone, "rollback to s", &again, "commit"]
            .map(str::to_owned)
    };
    for i in 1..=3 {
        let texts = block(i);
        let costs = cost(&mut c, &texts.each_ref().map(String::as_str));
        assert!(i == 1 || costs == 1, "{costs}");
    }
    let found =
        c.send("select count(*) from t join u on t.id = u.id where v = 'two' and u.n = u.id + 1");
    assert!(found.contains('3'), "{found}");
}
