//! Scans of a whole table that are repeated, whose rows are kept from one time to the next: the answers are those of the
//! reference.

use crate::statements::Client;

/// Sends some statements that have to go well.
fn made(c: &mut Client, all: &[&str]) {
    for text in all {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
}

/// The values of the rows an answer has, without its header and its end.
fn values(answer: &str) -> Vec<&str> {
    assert!(!answer.contains("ERROR"), "{answer}");
    answer.lines().skip(1).filter(|line| !line.starts_with('[')).collect()
}

fn nine() -> Client {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create table kept_t (id int primary key, product int not null)",
            "insert into kept_t select g, g % 3 from generate_series(1, 9) g",
        ],
    );
    c
}

const WITHOUT_INDEXES: [&str; 3] = [
    "set local enable_indexscan = off",
    "set local enable_bitmapscan = off",
    "set local enable_indexonlyscan = off",
];

/// How many times a table was read whole in the transaction, and how many rows.
fn counts(c: &mut Client, table: &str) -> [i64; 2] {
    let answer = c.send(&format!(
        "select seq_scan || ' ' || seq_tup_read from pg_stat_xact_user_tables where relname = '{table}'"
    ));
    let all: Vec<i64> =
        values(&answer)[0].split(' ').map(|n| n.parse().expect("a number")).collect();
    [all[0], all[1]]
}

#[test]
fn every_repetition_counts_as_a_scan_and_its_rows_as_read() {
    let mut c = nine();
    made(&mut c, &["begin"]);
    made(&mut c, &WITHOUT_INDEXES);
    let before = counts(&mut c, "kept_t");
    let answer = c.send(
        "select o.id || ' ' || (select count(*) from kept_t t where t.product = o.product) from kept_t o \
         where o.id <= 4 order by o.id",
    );
    assert_eq!(values(&answer), ["1 3", "2 3", "3 3", "4 3"]);
    let after = counts(&mut c, "kept_t");
    // One for the rows of the statement and one for each product, all of them of nine rows: the fourth row has the product of
    // the first, whose count is known.
    assert_eq!([after[0] - before[0], after[1] - before[1]], [4, 36]);
}

#[test]
fn a_cursor_that_starts_again_goes_both_ways() {
    let mut c = nine();
    made(&mut c, &["begin", "declare c scroll cursor for select id from kept_t"]);
    let steps: [(&str, &[&str]); 11] = [
        ("fetch 3 from c", &["1", "2", "3"]),
        ("move absolute 0 in c", &[]),
        ("fetch 4 from c", &["1", "2", "3", "4"]),
        ("fetch backward 2 from c", &["3", "2"]),
        ("fetch forward all from c", &["3", "4", "5", "6", "7", "8", "9"]),
        ("fetch backward 2 from c", &["9", "8"]),
        ("move absolute 0 in c", &[]),
        ("fetch 2 from c", &["1", "2"]),
        ("fetch absolute 9 from c", &["9"]),
        ("fetch next from c", &[]),
        ("fetch prior from c", &["9"]),
    ];
    for (text, rows) in steps {
        let answer = c.send(text);
        assert_eq!(values(&answer), rows, "{text}");
    }
}

/// The rows that fit are not all: what was kept is left and the scan goes on from where it was.
#[test]
fn a_table_that_does_not_fit_gives_the_same() {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create table wide (id int primary key, product int not null, amount numeric not null, note text not null)",
            "insert into wide select g, g % 7, g * 7919 % 1000, repeat('x', 100) from generate_series(1, 1500) g",
        ],
    );
    let by_join = "select count(*) from wide s join (select product, avg(amount) as mean, max(length(note)) as most \
                   from wide group by product) m on m.product = s.product where s.id <= 30 and s.amount > m.mean \
                   and m.most = 100";
    let repeated = "select count(*) from wide s where s.id <= 30 and s.amount > (select avg(t.amount) from wide t \
                    where t.product = s.product and length(t.note) = 100)";
    let expected = c.send(by_join);
    assert_eq!(c.send(repeated), expected);
    made(&mut c, &["set work_mem = '64kB'"]);
    assert_eq!(c.send(repeated), expected);
}

/// What the statement writes as it goes is not among the rows of a repetition.
#[test]
fn a_repetition_does_not_see_what_the_statement_writes() {
    let mut c = nine();
    made(
        &mut c,
        &["create function more() returns int volatile language sql as \
             'insert into kept_t select max(id) + 1, 0 from kept_t returning id'"],
    );
    let answer = c.send(
        "select more() || ' ' || (select count(*) from kept_t t where t.product >= o.product * 0) from kept_t o \
         where o.id <= 4",
    );
    assert_eq!(values(&answer), ["10 9", "11 9", "12 9", "13 9"]);
    let answer = c.send("select count(*) from kept_t");
    assert_eq!(values(&answer), ["13"]);
}

/// A table large enough to be read by columns.
#[test]
fn a_repetition_by_columns_counts_all_its_rows() {
    let mut c = Client::new();
    made(
        &mut c,
        &[
            "create table by_c (id int, product int not null, amount numeric not null, note text not null)",
            "insert into by_c select g, g % 10, g * 7919 % 1000, repeat('x', 20) from generate_series(1, 10000) g",
            "analyze by_c",
        ],
    );
    let query = "select count(*) from by_c s where s.id <= 30 and s.amount > (select avg(t.amount) from by_c t \
                 where t.product = s.product)";
    let plan =
        format!("explain (analyze, costs off, timing off, summary off, buffers off) {query}");
    let shown = c.send(&plan);
    assert!(shown.contains("Custom Scan (Columns)"), "{shown}");
    assert!(shown.contains("Seq Scan on by_c t (actual rows=1000.00 loops=10)"), "{shown}");
    assert!(shown.contains("Rows Removed by Filter: 9000\n"), "{shown}");
    // With room for the rows and without it.
    for work_mem in ["set local work_mem = '4MB'", "set local work_mem = '64kB'"] {
        made(&mut c, &["begin", work_mem]);
        let before = counts(&mut c, "by_c");
        assert_eq!(values(&c.send(query)), ["18"]);
        let after = counts(&mut c, "by_c");
        assert_eq!([after[0] - before[0], after[1] - before[1]], [11, 110_000], "{work_mem}");
        made(&mut c, &["commit"]);
    }
}
