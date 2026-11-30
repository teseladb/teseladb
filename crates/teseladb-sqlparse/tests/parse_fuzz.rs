//! Fuzzing of the analyser: statements of every kind (the ones below, the texts of the grammar's oracle and the
//! benchmark's queries the other tests analyse), mutated (bytes flipped, cut, repeated, pieces of other
//! statements and runs of nesting spliced in) and arbitrary bytes, which must give a tree or an error and never a
//! panic or a stack overflow. A tree is written back, and what it writes is analysed again, which must not panic
//! either.
//!
//! By default a few seconds run with fixed seeds; `TESELADB_FUZZ_SECS=<n>` runs `n` seconds with seeds that change
//! every round (the long runs before a release), and `TESELADB_FUZZ_SEED` replays one seed.

use std::time::{Duration, Instant};

use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlparse::tokenizer::Tokenizer;
use teseladb_types::Rng;

mod analysis_stack;

const DEFAULT_ROUNDS: u64 = 20_000;
const ROUNDS_PER_SEED: u64 = 100;
const MAX_NESTING_RUN: usize = 400;

const SEEDS: [&str; 16] = [
    "SELECT a, b + 1 AS c, count(*) FROM t WHERE a > 10 AND b IN (1, 2, 3) GROUP BY a, b HAVING count(*) > 1 ORDER BY a DESC LIMIT 10 OFFSET 5",
    "SELECT u.name, sum(o.total) FROM users AS u LEFT JOIN orders AS o ON u.id = o.user_id WHERE o.at BETWEEN '2026-01-01' AND '2026-12-31' GROUP BY u.name",
    "WITH recent AS (SELECT * FROM events WHERE ts > now() - INTERVAL '7' DAY) SELECT country, count(DISTINCT user_id) FROM recent GROUP BY country",
    "SELECT rank() OVER (PARTITION BY country ORDER BY amount DESC ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM events",
    "SELECT CASE WHEN x IS NULL THEN 'none' WHEN x LIKE 'a%' ESCAPE '\\' THEN 'a' ELSE CAST(x AS VARCHAR(10)) END FROM t",
    "SELECT a FROM t UNION ALL SELECT b FROM u EXCEPT SELECT c FROM v INTERSECT SELECT d FROM w",
    "SELECT \"Quoted Name\".\"col\", t.a['key'][1], $1::BIGINT, ARRAY[1, 2, 3], {'k': 1} FROM \"Quoted Name\" AS t",
    "SELECT * FROM a NATURAL JOIN b CROSS JOIN c FULL OUTER JOIN d USING (id) WHERE EXISTS (SELECT 1 FROM e WHERE e.id = a.id)",
    "EXPLAIN ANALYZE SELECT x FROM (SELECT y AS x FROM t WHERE y NOT IN (SELECT z FROM u)) AS s",
    "SHOW TABLES",
    "SET search_path = public",
    "SELECT extract(YEAR FROM ts), position('a' IN s), substring(s FROM 1 FOR 3), trim(BOTH ' ' FROM s) FROM t",
    "SELECT -1.5e10, 0x1F, 'it''s', E'\\n', TRUE, NULL, 1 <> 2, 3 % 2, 2 ^ 8, a || b, a::TEXT FROM t",
    "INSERT INTO t (a, b) VALUES (1, 'x'), (2, 'y')",
    "CREATE TABLE t (id BIGINT PRIMARY KEY, name VARCHAR(40) NOT NULL DEFAULT '', at TIMESTAMP WITH TIME ZONE)",
    "/* a comment */ SELECT 1; -- and another\nSELECT 2",
];

const PIECES: [&str; 40] = [
    "SELECT", "FROM", "WHERE", "GROUP BY", "ORDER BY", "JOIN", "ON", "AS", "AND", "OR", "NOT",
    "IN", "(", ")", ",", ";", "*", "'", "\"", "$1", "::", "CASE", "WHEN", "THEN", "END", "WITH",
    "UNION", "OVER", "INTERVAL", "ARRAY[", "]", "{", "}", "--", "/*", "*/", "NULL", "1e999",
    "\u{0}", "é🦀",
];

const NESTERS: [(&str, &str); 6] = [
    ("(", ")"),
    ("(SELECT ", ")"),
    ("f(", ")"),
    ("CASE WHEN ", " THEN 1 END"),
    ("NOT ", ""),
    ("[", "]"),
];

/// The texts of the grammar's oracle, both those the analyser takes and those it refuses.
const ORACLE: &str = include_str!("data/grammar_oracle.tsv");

/// The 22 queries of the decision-support benchmark the tests analyse.
const BENCHMARK: [&str; 22] = [
    include_str!("queries/tpch/1.sql"),
    include_str!("queries/tpch/2.sql"),
    include_str!("queries/tpch/3.sql"),
    include_str!("queries/tpch/4.sql"),
    include_str!("queries/tpch/5.sql"),
    include_str!("queries/tpch/6.sql"),
    include_str!("queries/tpch/7.sql"),
    include_str!("queries/tpch/8.sql"),
    include_str!("queries/tpch/9.sql"),
    include_str!("queries/tpch/10.sql"),
    include_str!("queries/tpch/11.sql"),
    include_str!("queries/tpch/12.sql"),
    include_str!("queries/tpch/13.sql"),
    include_str!("queries/tpch/14.sql"),
    include_str!("queries/tpch/15.sql"),
    include_str!("queries/tpch/16.sql"),
    include_str!("queries/tpch/17.sql"),
    include_str!("queries/tpch/18.sql"),
    include_str!("queries/tpch/19.sql"),
    include_str!("queries/tpch/20.sql"),
    include_str!("queries/tpch/21.sql"),
    include_str!("queries/tpch/22.sql"),
];

/// The seed corpus: the statements above, the texts of the oracle and the benchmark's queries without the
/// comment lines at their head.
fn corpus() -> Vec<String> {
    let oracle = ORACLE
        .lines()
        .filter_map(|line| line.split('\t').next())
        .map(|text| text.replace("{NL}", "\n").replace("{CR}", "\r").replace("{TAB}", "\t"));
    let benchmark = BENCHMARK.iter().map(|query| {
        query.lines().filter(|line| !line.starts_with("--")).collect::<Vec<_>>().join("\n")
    });
    SEEDS
        .iter()
        .map(|s| (*s).to_owned())
        .chain(oracle)
        .chain(benchmark)
        .filter(|text| !text.is_empty())
        .collect()
}

fn mutated(rng: &mut Rng, seeds: &[String]) -> Vec<u8> {
    let mut out = seeds[rng.below(seeds.len())].as_bytes().to_vec();
    for _ in 0..rng.range(1, 6) {
        let at = rng.below(out.len() + 1);
        match rng.range(0, 8) {
            0 if at < out.len() => out[at] ^= 1 << rng.below(8),
            1 if at < out.len() => {
                out.remove(at);
            }
            2 => out.truncate(at),
            3 => {
                let piece = PIECES[rng.below(PIECES.len())].as_bytes();
                out.splice(at..at, piece.iter().copied());
            }
            4 => {
                let other = seeds[rng.below(seeds.len())].as_bytes();
                let from = rng.below(other.len());
                out.splice(at..at, other[from..].iter().copied());
            }
            5 => {
                let (open, close) = NESTERS[rng.below(NESTERS.len())];
                let levels = rng.below(MAX_NESTING_RUN);
                let run = format!("{}1{}", open.repeat(levels), close.repeat(levels));
                out.splice(at..at, run.bytes());
            }
            6 if at < out.len() => {
                let copy = out[at..].to_vec();
                out.extend(copy);
            }
            _ => out.insert(at, rng.next_u64().to_le_bytes()[0]),
        }
    }
    out
}

fn arbitrary(rng: &mut Rng) -> Vec<u8> {
    let alphabet =
        b"SELCTFROMWHselctfromwh0123456789 ()[]{},;.*'\"`$:=<>!+-/%|&^~@#?\\\n\t\xc3\xa9\xff\x00";
    (0..rng.below(120)).map(|_| alphabet[rng.below(alphabet.len())]).collect()
}

/// Gives the analyser one input. Whatever it answers, it answers: a panic fails the test with the input.
fn feed(input: &[u8]) {
    let sql = String::from_utf8_lossy(input);
    let _ = Tokenizer::new(&Dialect, &sql).tokenize();
    if let Ok(statements) = Parser::parse_sql(&Dialect, &sql) {
        for statement in &statements {
            let written = statement.to_string();
            let _ = Parser::parse_sql(&Dialect, &written);
        }
    }
}

#[test]
fn the_analyser_survives_mutated_statements_and_arbitrary_bytes() {
    let secs: Option<u64> = std::env::var("TESELADB_FUZZ_SECS").ok().and_then(|s| s.parse().ok());
    let replay: Option<u64> = std::env::var("TESELADB_FUZZ_SEED").ok().and_then(|s| s.parse().ok());
    let seeds = corpus();
    let rounds = analysis_stack::on_analysis_stack(move || {
        let start = Instant::now();
        let mut seed = replay.unwrap_or(0x5eed_05a1);
        let mut rounds = 0u64;
        loop {
            let mut rng = Rng::new(seed);
            for _ in 0..ROUNDS_PER_SEED {
                let input =
                    if rng.chance(0.8) { mutated(&mut rng, &seeds) } else { arbitrary(&mut rng) };
                if std::panic::catch_unwind(|| feed(&input)).is_err() {
                    panic!(
                        "seed {seed}: the analyser panicked on {:?}",
                        String::from_utf8_lossy(&input)
                    );
                }
                rounds += 1;
            }
            if replay.is_some() {
                break;
            }
            match secs {
                Some(s) if start.elapsed() < Duration::from_secs(s) => {
                    seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15)
                }
                None if rounds < DEFAULT_ROUNDS => seed += 1,
                _ => break,
            }
        }
        eprintln!("fuzz: {rounds} inputs in {:?}", start.elapsed());
        rounds
    });
    assert!(rounds >= ROUNDS_PER_SEED);
}
