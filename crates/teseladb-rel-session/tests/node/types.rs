//! The files of the battery of the reference that are of the scalar types (029 SC-001), one after another in a database, as
//! the reference answered them. The cases are those of the crate of the types, which `scripts/rel-battery-cases.py` writes.

use teseladb_names::rel::{PRODUCT, PRODUCT_LOWER, PRODUCT_SHORT};
use teseladb_rel_session::channel::Port;
use teseladb_rel_session::dispatch::{self, Flow};
use teseladb_sqlwire::rel::frame::Message;

use crate::statements::Client;

/// What the stack of a thread has to have for the planner and the executor without optimizations.
const STACK: usize = 64 << 20;
/// In microseconds: the clock of a session of the tests starts in 2000.
const THIRTY_YEARS: u64 = 30 * 365 * 86_400 * 1_000_000;
/// What the reference adds to an `EXPLAIN VERBOSE` when it counts its statements, as the one that was asked did.
const IDENTIFIER: &str = "Query Identifier: ";

/// The statements that this server answers in its own way, by its registry of differences, and what it says.
const OWN: [(&str, &str); 2] = [
    // DP-026: a long value is in the space of its table, which has no other table for them.
    (
        "SELECT pg_relation_size(reltoastrelid) = 0 AS is_empty\n  FROM pg_class where relname = 'toasttest';",
        "<null>",
    ),
    // DP-020: a function gets a value that is not compressed any more.
    (
        "SELECT pg_column_compression(f1) AS f1_comp, pg_column_compression(f2) AS f2_comp\n  FROM toasttest;",
        "<null>|<null>",
    ),
];

/// The statement of a case, and the answer.
fn cases(file: &str) -> impl Iterator<Item = (&str, &str)> {
    file.split("\n%%\n").filter_map(|case| {
        let case = case.strip_suffix("\n%%").unwrap_or(case);
        case.split_once("\n%=\n").or_else(|| case.strip_suffix("\n%=").map(|text| (text, "")))
    })
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A message to the client: its level or its code, the text, and what explains it.
fn told(body: &[u8]) -> String {
    let of = |kind: u8| {
        body.split(|b| *b == 0).find(|field| field.first() == Some(&kind)).map(|f| text(&f[1..]))
    };
    let (level, code) = (of(b'V').expect("a level"), of(b'C').expect("a code"));
    let start = if level == "ERROR" { format!("!{code}") } else { level };
    let mut out = format!("{start} {}\n", of(b'M').expect("a text"));
    let fields = [
        ("detail", b'D'),
        ("hint", b'H'),
        ("SCHEMA NAME: ", b's'),
        ("TABLE NAME: ", b't'),
        ("COLUMN NAME: ", b'c'),
        ("DATATYPE NAME: ", b'd'),
        ("CONSTRAINT NAME: ", b'n'),
    ];
    for (name, kind) in fields {
        if let Some(text) = of(kind) {
            out += &format!("{name} {text}\n");
        }
    }
    out
}

/// The values of a row, with the bars of the client of the reference between them.
fn row(body: &[u8]) -> String {
    let (mut values, mut at) = (Vec::new(), 2);
    while let Some(length) = body.get(at..at + 4) {
        let length = i32::from_be_bytes(length.try_into().expect("four bytes"));
        at += 4;
        let Ok(length) = usize::try_from(length) else {
            values.push("<null>".to_owned());
            continue;
        };
        values.push(text(&body[at..at + length]));
        at += length;
    }
    values.join("|") + "\n"
}

/// What the client of the reference shows of a statement.
fn answer(c: &mut Client, statement: &str) -> String {
    let body = [statement.as_bytes(), b"\0"].concat();
    assert_eq!(dispatch::handle(&mut c.session, &Message { tag: b'Q', body }), Flow::Next);
    let sent = c.sent();
    let (mut bytes, mut out, mut rows) = (&sent[..], String::new(), String::new());
    while let [tag, a, b, c, d, rest @ ..] = bytes {
        let (body, rest) = rest.split_at(u32::from_be_bytes([*a, *b, *c, *d]) as usize - 4);
        bytes = rest;
        match tag {
            b'D' => rows += &row(body),
            // The client shows no rows of a statement that fails after them.
            b'E' => {
                rows.clear();
                out += &told(body);
            }
            b'N' => out += &told(body),
            _ => {}
        }
    }
    out + &rows
}

/// Whether two answers are the same. The order of the rows is of the plan when the statement does not ask for one.
fn is_same(statement: &str, shown: &str, answer: &str) -> bool {
    let answer = answer.split_once(IDENTIFIER).map_or(answer, |(answer, _)| answer);
    let (shown, answer) = (shown.trim_end_matches('\n'), answer.trim_end_matches('\n'));
    let sorted = |text: &str| {
        let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
        lines.sort_unstable();
        lines
    };
    shown == answer
        || !statement.to_lowercase().contains("order by") && sorted(shown) == sorted(answer)
}

/// What the client of the battery asks for as it connects.
fn settings() -> [(String, String); 3] {
    [
        ("timezone".to_owned(), "America/Los_Angeles".to_owned()),
        ("datestyle".to_owned(), format!("{PRODUCT_SHORT}, MDY")),
        ("intervalstyle".to_owned(), format!("{PRODUCT_LOWER}_verbose")),
    ]
}

/// Runs the files one after another, each one in a session of its own, and tells every statement with another answer.
fn check(files: &[(&str, &str)]) {
    let mut node = Client::new();
    assert_eq!(node.send("grant all on schema public to public"), "[GRANT]\n");
    // The program that makes a cluster of the reference leaves its catalogs analyzed.
    assert_eq!(node.send("analyze pg_class; analyze pg_proc"), "[ANALYZE]\n[ANALYZE]\n");
    let (mut told, mut count, mut wrong) = (String::new(), 0, 0);
    for (name, file) in files {
        let mut c = node.asking(&settings());
        // Some ask whether they run in this century.
        c.port.sleep(THIRTY_YEARS);
        let file = file
            .replace("{PRODUCT}", PRODUCT)
            .replace("{PRODUCT_SHORT}", PRODUCT_SHORT)
            .replace("{PRODUCT_LOWER}", PRODUCT_LOWER);
        let mut here = 0;
        for (statement, answer) in cases(&file) {
            count += 1;
            let own = OWN.iter().find(|(text, _)| *text == statement);
            let answer = own.map_or(answer, |(_, answer)| *answer);
            let shown = self::answer(&mut c, statement);
            if !is_same(statement, &shown, answer) {
                here += 1;
                told += &format!(
                    "### {name}\n{statement}\n--- expected\n{answer}\n--- given\n{shown}\n"
                );
            }
        }
        wrong += here;
        if here > 0 {
            told += &format!("=== {name}: {here}\n");
        }
    }
    assert!(wrong == 0, "{told}\n{wrong} of {count} are not as in the reference");
}

macro_rules! files {
    ($($file:literal)+) => {
        &[$(($file, include_str!(concat!(
            "../../../teseladb-rel-types/tests/battery/cases/",
            $file,
            ".txt"
        )))),+]
    };
}

#[test]
fn the_types_answer_as_in_the_reference() {
    let files: &[(&str, &str)] = files!(
        "test_setup" "boolean" "char" "name" "varchar" "text" "int2" "int4" "int8" "oid" "float4" "float8" "bit" "numeric"
        "txid" "uuid" "money" "pg_lsn" "regproc" "strings" "md5" "numerology" "point" "lseg" "line" "box" "path" "polygon"
        "circle" "date" "time" "timetz" "timestamp" "timestamptz" "interval" "inet" "macaddr" "macaddr8" "geometry"
        "horology" "regex" "comments" "unicode" "xid" "oid8" "hash_func" "collate" "collate.utf8" "collate.icu.utf8"
        "numeric_big" "random" "conversion"
    );
    let run = std::thread::Builder::new().stack_size(STACK).spawn(|| check(files));
    if let Err(panic) = run.expect("a thread").join() {
        std::panic::resume_unwind(panic);
    }
}

/// What a `ctid` carries of its row is not for the function, and the other arguments are given whole. The answers are those of
/// the reference.
#[test]
fn a_function_that_takes_a_ctid_is_given_the_others_whole() {
    let mut c = Client::new();
    for text in [
        "create table abcdefghijk (a int)",
        "insert into abcdefghijk values (1)",
        "create function g(text, tid) returns tid language plpgsql as \
         $$ begin raise notice '%', $1; return $2; end $$",
        "create function h(name text, place anyelement) returns text language plpgsql as \
         $$ begin return name || place; end $$",
    ] {
        let answer = c.send(text);
        assert!(!answer.contains("ERROR"), "{text}: {answer}");
    }
    let given = c.send("select g('abcdefghijk', '(0,1)')");
    assert_eq!(given, "g\nNOTICE: abcdefghijk\n(0,1)\n[SELECT 1]\n");
    let rows = c.send(
        "select h('abcdefghijk', ctid) as p, h('abcdefghijk', a) as a from abcdefghijk for update",
    );
    assert_eq!(rows, "p|a\nabcdefghijk(0,1)|abcdefghijk1\n[SELECT 1]\n");
    let changed = "update abcdefghijk set a = 2 where h('abcdefghijk', ctid) = 'abcdefghijk(0,1)'";
    assert_eq!(c.send(changed), "[UPDATE 1]\n");
}

/// A value of a column takes what the column keeps of it, and one that the statement makes is whole. The answers are those of
/// the reference.
#[test]
fn a_value_is_measured_as_the_column_keeps_it() {
    let mut c = Client::new();
    c.send("create table sz (a text, r numrange, b text)");
    c.send("insert into sz values ('abc', numrange(1, 2), repeat('x', 200))");
    for (values, sizes) in [
        (
            "numrange(1, 2)), pg_column_size(array[repeat('x', 100)]), \
             pg_column_size(row(repeat('x', 100))), pg_column_size('abc'::text",
            "19|128|125|7",
        ),
        ("a), pg_column_size(a::varchar), pg_column_size(r), pg_column_size(b", "4|4|16|204"),
        ("a || ''), pg_column_size(b::varchar(200)", "7|204"),
    ] {
        let given = c.send(&format!("select pg_column_size({values}) from sz"));
        assert_eq!(given.lines().nth(1), Some(sizes), "{given}");
    }
    let given = c.send("select pg_column_size(x) from (select a as x from sz offset 0) q");
    assert_eq!(given.lines().nth(1), Some("4"), "{given}");
}

/// The values that others have inside are measured as the reference stores them.
#[test]
fn the_size_of_a_value_is_the_one_of_the_reference() {
    let mut c = Client::new();
    for statement in [
        "create type pair_of as (a int, b text, c bigint)",
        "create domain span_of as numrange",
        "create table sizes (i int, r numrange, d span_of, e int4range, m int4multirange, n nummultirange, t text[], g int[], \
         p pair_of, q pair_of[])",
        "insert into sizes values \
         (1, numrange(1, 2), numrange(1, 2), int4range(1, 5), '{[1,2),[3,4)}', '{[1,2),[3,4)}', array['a', 'b'], \
          array[1, 2], row(1, 'a', 2), array[row(1, 'a', 2)::pair_of]), \
         (2, '[1,)', '(,2]', 'empty', '{}', '{(,1.5)}', array['a', null, 'bcd'], array[1, null], row(null, 'a', null), \
          '{}'), \
         (3, numrange(repeat('1', 300)::numeric, null), null, '(,)', '{(,)}', '{}', array[repeat('x', 100)], '{}', \
          row(1, repeat('x', 100), 2), array[null, row(null, repeat('x', 200), 1)::pair_of])",
    ] {
        let answer = c.send(statement);
        assert!(!answer.contains("ERROR"), "{statement}: {answer}");
    }
    let sizes = c.send(
        "select pg_column_size(r) as r, pg_column_size(d) as d, pg_column_size(e) as e, pg_column_size(m) as m, \
         pg_column_size(n) as n, pg_column_size(t) as t, pg_column_size(g) as g, pg_column_size(p) as p, \
         pg_column_size(q) as q from sizes order by i",
    );
    let expected = "r|d|e|m|n|t|g|p|q\n16|16|14|33|41|37|29|37|61\n11|11|6|9|21|45|33|23|13\n\
                    167|null|6|13|9|125|13|144|272\n[SELECT 3]\n";
    assert_eq!(sizes, expected);
}
