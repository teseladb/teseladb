//! The rewrites of the BI tools' own syntax (025 FR-072, `introspection::syntax`) against any statement text
//! (025 FR-092): the statements of the tools' traces the rewrites were written for, mutated, and statements drawn
//! from a grammar that names nothing of the catalogue nor any of the protocol's own forms. Normalizing never
//! panics; a statement of the grammar comes out exactly as it went in; and whatever a rewrite gives parses again
//! whenever the statement it started from does, since each rewrite builds its expression as text.
//!
//! By default a fixed number of inputs from fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that
//! change every batch (`scripts/fuzz-sql-24h.sh`), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::Instant;

use teseladb_sql::introspection::syntax::{normalize, normalize_over, shadowable_tables};
use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqltest::fuzz::{self, Budget};
use teseladb_sqltest::rand::StdRng;

const CASES: u64 = if cfg!(miri) { 50 } else { 20_000 };
/// How deep a drawn expression nests.
const DEPTH: u32 = 4;

/// Statements of the BI tools' introspection, each with one or more of the forms the rewrites take.
const SEEDS: [&str; 34] = [
    "SELECT 1 FROM pg_index i, pg_attribute ta WHERE ta.attnum = i.indkey[ia.attnum-1]",
    "SELECT indkey[0] FROM pg_catalog.pg_index",
    "SELECT o.indkey[1] FROM orders o, pg_catalog.pg_index i",
    "SELECT i.indkey[1:2] FROM pg_catalog.pg_index i",
    "SELECT 1 FROM pg_catalog.pg_constraint WHERE conkey = '{1,2}'",
    "SELECT 1 FROM orders o, pg_catalog.pg_policy p WHERE o.polroles = '{0}'",
    "SELECT o.user[1], o.current_catalog[1] FROM orders o",
    "SELECT user, current_catalog",
    "SELECT 1 FROM t WHERE c.relname OPERATOR(pg_catalog.~) '^(orders)$' COLLATE pg_catalog.default",
    "SELECT c.oid::pg_catalog.regclass, 'pg_class'::regclass, c.oid::pg_catalog.regclass::pg_catalog.text",
    "SELECT t.oid::regtype, n.oid::regnamespace, c.relname::name, c.relkind::\"char\", x::oid FROM t",
    "SELECT a::pg_catalog.int4, b::pg_catalog.bool, c::pg_catalog.float8, d::pg_catalog.numeric FROM t",
    "SELECT pg_catalog.has_table_privilege(current_user, 't', 'delete'), has_schema_privilege(session_user, 's', 'usage')",
    "SELECT pg_get_expr(d.adbin, d.adrelid, true), pg_get_indexdef(i.indexrelid, 0, true), pg_get_constraintdef(c.oid, true) FROM t",
    "SELECT array_lower(a, 1), array_upper(a, 1) FROM t",
    "SELECT format('%s.%I %% %s', a, b, c) FROM t",
    "SELECT array[$1]::text[], '{1,2}'::int[], '{a,b}'::text[], CAST(a AS INT[]) FROM t",
    "SELECT (information_schema._pg_expandarray(i.indkey)).n FROM pg_catalog.pg_index i",
    "SELECT doc #>> '{a,b}' FROM orders",
    "SELECT s FROM string_to_table('a,b', ',') AS s, range(1, 3) AS r",
    "SELECT i FROM generate_subscripts(l, 1) AS i",
    "SELECT * FROM regexp_split_to_table('a b', ' ') AS w",
    "SELECT n FROM generate_series(1, 2) AS g(n)",
    "SELECT s[i] FROM generate_series(1, 2) AS i, string_to_array('a,b', ',') s",
    "SELECT value FROM generate_series(1, 3)",
    "SELECT i, i + 1 FROM orders, generate_series(1, 3) AS i",
    "SELECT a AS x FROM t ORDER BY (SELECT 1) DESC, 1",
    "SELECT a.attname, (SELECT d.adbin FROM pg_catalog.pg_attrdef d WHERE d.adrelid = a.attrelid) FROM pg_attribute a",
    "SELECT p.polname, array(SELECT rolname FROM pg_roles WHERE oid = ANY(p.polroles)) FROM pg_catalog.pg_policy p",
    "SELECT array(SELECT DISTINCT a FROM t ORDER BY a LIMIT 3)",
    "SELECT CASE WHEN x IN (SELECT s FROM generate_series(1, 3) AS s WHERE s > 1) THEN 1 END FROM t",
    "SELECT x NOT IN (SELECT unnest(string_to_array('a,b', ','))) FROM t",
    "SELECT count(*), (SELECT 1 FROM pg_catalog.pg_publication p) FROM pg_catalog.pg_policy pol",
    "SELECT c.relname FROM pg_catalog.pg_class c LEFT JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     WHERE c.relkind IN ('r','p','v','m','f','') AND n.nspname <> 'pg_catalog' AND n.nspname !~ '^pg_toast' \
     AND pg_catalog.pg_table_is_visible(c.oid) ORDER BY 1",
];

/// Tables and columns of the grammar: none is a table of the catalogue the rewrites read, nor a column of one.
const TABLES: [&str; 4] = ["orders", "items", "shop.people", "\"Mixed Case\""];
const COLUMNS: [&str; 7] = ["a", "b", "total", "o.a", "i.b", "\"Name\"", "created"];
/// Functions of the grammar: none is one the rewrites take.
const FUNCTIONS: [&str; 7] = ["abs", "lower", "upper", "length", "coalesce", "round", "concat"];
const AGGREGATES: [&str; 4] = ["count", "sum", "min", "max"];
/// Types of the grammar's casts: the planner's own, which the rewrites leave.
const TYPES: [&str; 6] = ["BIGINT", "TEXT", "DOUBLE", "BOOLEAN", "DATE", "INT"];

fn budget() -> Budget {
    Budget::parse(
        std::env::var("TESELADB_FUZZ_SECS").ok().as_deref(),
        std::env::var("TESELADB_FUZZ_SEED").ok().as_deref(),
    )
}

/// The statements of `sql`, if it parses.
fn parsed(sql: &str) -> Option<Vec<Statement>> {
    Parser::parse_sql(&Dialect, sql).ok()
}

/// Normalizes each statement of `sql`, over a part of the names a collection may shadow, and checks that what
/// it gives parses again when the statement it started from does.
fn normalize_all(rng: &mut StdRng, sql: &str) {
    let Some(statements) = parsed(sql) else { return };
    for statement in statements {
        let shadowed: Vec<String> =
            shadowable_tables(&statement).into_iter().filter(|_| rng.random_bool(0.5)).collect();
        let mut normalized = statement.clone();
        normalize_over(&mut normalized, &|table| shadowed.iter().any(|s| s == table));
        let before = statement.to_string();
        let after = normalized.to_string();
        if parsed(&before).is_some() {
            assert!(
                parsed(&after).is_some(),
                "the rewrite of `{before}` gives `{after}`, which does not parse"
            );
        }
    }
}

fn leaf(rng: &mut StdRng) -> String {
    match rng.random_range(0..5u8) {
        0 | 1 => (*fuzz::pick(rng, &COLUMNS)).to_owned(),
        2 => rng.random_range(-5..1_000i64).to_string(),
        3 => format!("'{}'", fuzz::pick(rng, &["x", "{0}", "a b", "it''s", ""])),
        _ => (*fuzz::pick(rng, &["NULL", "TRUE", "FALSE", "2.5"])).to_owned(),
    }
}

/// An expression of the grammar, `depth` levels deep at most.
fn expr(rng: &mut StdRng, depth: u32) -> String {
    if depth == 0 || rng.random_bool(0.3) {
        return leaf(rng);
    }
    let d = depth - 1;
    match rng.random_range(0..10u8) {
        0 => {
            let op = fuzz::pick(rng, &["+", "-", "*", "/", "%", "||"]);
            format!("{} {op} {}", expr(rng, d), expr(rng, d))
        }
        1 => {
            let op = fuzz::pick(rng, &["=", "<>", "<", ">=", "LIKE"]);
            format!("{} {op} {}", expr(rng, d), expr(rng, d))
        }
        2 => {
            let op = fuzz::pick(rng, &["AND", "OR"]);
            format!("({} {op} {})", expr(rng, d), expr(rng, d))
        }
        3 => {
            let function = fuzz::pick(rng, &FUNCTIONS);
            let args: Vec<String> = (0..rng.random_range(1..=3u8)).map(|_| expr(rng, d)).collect();
            format!("{function}({})", args.join(", "))
        }
        4 => format!("CASE WHEN {} THEN {} ELSE {} END", expr(rng, d), expr(rng, d), expr(rng, d)),
        5 => format!("CAST({} AS {})", expr(rng, d), fuzz::pick(rng, &TYPES)),
        6 => format!("{} IN (SELECT a FROM items WHERE b > {})", expr(rng, d), expr(rng, d)),
        7 => format!("EXISTS (SELECT 1 FROM items i WHERE i.a = {})", expr(rng, d)),
        8 => format!("(SELECT max(b) FROM items WHERE a = {})", expr(rng, d)),
        _ => format!("NOT ({})", expr(rng, d)),
    }
}

fn from_clause(rng: &mut StdRng) -> String {
    let first = format!("{} o", fuzz::pick(rng, &TABLES));
    match rng.random_range(0..4u8) {
        0 => first,
        1 => format!("{first}, {} i", fuzz::pick(rng, &TABLES)),
        2 => format!("{first} JOIN {} i ON o.a = i.a", fuzz::pick(rng, &TABLES)),
        _ => format!(
            "{first} LEFT JOIN (SELECT a, b FROM {} WHERE {}) AS i ON o.a = i.a",
            fuzz::pick(rng, &TABLES),
            expr(rng, 2)
        ),
    }
}

fn select(rng: &mut StdRng) -> String {
    let grouped = rng.random_bool(0.3);
    let mut columns: Vec<String> = (0..rng.random_range(1..=3u8))
        .map(|_| match rng.random_range(0..3u8) {
            0 => format!("{} AS c{}", expr(rng, DEPTH), rng.random_range(0..9u8)),
            _ => expr(rng, DEPTH),
        })
        .collect();
    if grouped {
        columns = vec!["a".to_owned(), format!("{}(b)", fuzz::pick(rng, &AGGREGATES))];
    }
    let mut sql = format!("SELECT {} FROM {}", columns.join(", "), from_clause(rng));
    if rng.random_bool(0.6) {
        sql.push_str(&format!(" WHERE {}", expr(rng, DEPTH)));
    }
    if grouped {
        sql.push_str(" GROUP BY a");
        if rng.random_bool(0.5) {
            sql.push_str(&format!(" HAVING count(*) > {}", rng.random_range(0..9u8)));
        }
    }
    sql
}

/// A statement of the grammar: a query, or a change whose expressions the rewrites visit as well.
fn statement(rng: &mut StdRng) -> String {
    match rng.random_range(0..6u8) {
        0 => format!("{} UNION ALL {}", select(rng), select(rng)),
        1 => format!(
            "UPDATE {} SET a = {} WHERE {}",
            fuzz::pick(rng, &TABLES),
            expr(rng, DEPTH),
            expr(rng, DEPTH)
        ),
        2 => format!("DELETE FROM {} WHERE {}", fuzz::pick(rng, &TABLES), expr(rng, DEPTH)),
        3 => format!(
            "INSERT INTO {} (a, b) VALUES ({}, {})",
            fuzz::pick(rng, &TABLES),
            expr(rng, DEPTH),
            expr(rng, DEPTH)
        ),
        _ => {
            let mut sql = select(rng);
            // Sorted by columns or positions only: a subquery in `ORDER BY` is one of the rewrites' forms.
            if rng.random_bool(0.5) {
                let key = fuzz::pick(rng, &["a", "1", "o.a"]);
                let direction = fuzz::pick(rng, &["", " DESC", " ASC NULLS FIRST"]);
                sql.push_str(&format!(" ORDER BY {key}{direction}"));
            }
            if rng.random_bool(0.3) {
                sql.push_str(&format!(" LIMIT {}", rng.random_range(0..100u8)));
            }
            sql
        }
    }
}

#[test]
fn a_statement_without_the_catalogues_names_or_the_protocols_forms_comes_out_as_it_went_in() {
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5359_4e54,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let sql = statement(rng);
            let statements = parsed(&sql).unwrap_or_else(|| panic!("the grammar's `{sql}` parses"));
            for statement in statements {
                let mut normalized = statement.clone();
                normalize(&mut normalized);
                assert_eq!(normalized.to_string(), statement.to_string(), "{sql}");
            }
        },
    );
}

#[test]
fn damaged_introspection_statements_normalize_to_statements_that_parse() {
    let seeds: Vec<Vec<u8>> = SEEDS.iter().map(|s| s.as_bytes().to_vec()).collect();
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5359_4e55,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            let seed = fuzz::pick(rng, &seeds);
            let other = fuzz::pick(rng, &seeds);
            let damaged = fuzz::damage(rng, seed, 3, other);
            normalize_all(rng, &String::from_utf8_lossy(&damaged));
        },
    );
}

#[test]
fn the_introspection_statements_and_their_pieces_put_together_normalize_to_statements_that_parse() {
    for sql in SEEDS {
        assert!(parsed(sql).is_some(), "the seed `{sql}` parses");
    }
    let start = Instant::now();
    fuzz::run(
        budget(),
        0x5359_4e56,
        CASES,
        || start.elapsed(),
        |rng: &mut StdRng| {
            // A seed's start with another's end, cut at spaces, and an expression of the grammar inside.
            let first: Vec<&str> = fuzz::pick(rng, &SEEDS).split(' ').collect();
            let second: Vec<&str> = fuzz::pick(rng, &SEEDS).split(' ').collect();
            let head = &first[..rng.random_range(1..=first.len())];
            let tail = &second[rng.random_range(0..second.len())..];
            let sql = format!("{} {} {}", head.join(" "), expr(rng, 2), tail.join(" "));
            normalize_all(rng, &sql);
        },
    );
}
