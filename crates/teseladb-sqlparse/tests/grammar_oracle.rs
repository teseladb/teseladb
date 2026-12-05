//! The analyser answers every text of `data/grammar_oracle.tsv` as its original does with the generic dialect: the
//! file holds, per line, the text, `OK` and the statements written back, or `ERR` and the original's error. The
//! answers were taken from the original (the version pinned in `scripts/sql-import.txt`, generic dialect) by a program that parses each text and
//! prints them (the oracle of 025 T043). Where the node's grammar is narrower than the original's on purpose, the
//! line says `OWN-OK` or `OWN-ERR` and holds the node's own answer: the statements it does not run (D-200, refused
//! as not supported), `EXPLAIN` of a table and `DESCRIBE` (not in the grammar), the types of other dialects that the
//! syntax tree no longer has (read as a type of the user's, written with its name as typed), and the column list
//! of `OPENJSON(..) WITH (..)`, which the node reads as table hints, and the hex, byte and raw string literals
//! with their quote inside, which the node writes back with the quote doubled so the text reads as the same
//! literal again (025 T216; the original writes the quote single and the text no longer parses as it was), and the
//! bitwise not, which the node writes apart from its operand as 0.64.0 of the original does (025 T216). The node's
//! grammar is wider in one place: `<->` and `<#>`, the distance operators of vectors (026 FR-052), are operators the
//! original does not read with the generic dialect.
//!
//! In a text and in an answer, `{NL}`, `{CR}` and `{TAB}` stand for those characters.

use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlparse::test_utils::exercise;

const ORACLE: &str = include_str!("data/grammar_oracle.tsv");

fn text_of(line: &str) -> String {
    line.replace("{NL}", "\n").replace("{CR}", "\r").replace("{TAB}", "\t")
}

fn marked(text: &str) -> String {
    text.replace('\n', "{NL}").replace('\r', "{CR}").replace('\t', "{TAB}")
}

/// What the node answers for a text, in the file's form.
fn answer(sql: &str) -> (String, String) {
    match Parser::parse_sql(&Dialect, sql) {
        Ok(statements) => {
            for statement in &statements {
                exercise(statement);
            }
            let text: Vec<String> = statements.iter().map(|s| s.to_string()).collect();
            ("OK".to_string(), marked(&text.join("; ")))
        }
        Err(error) => ("ERR".to_string(), marked(&error.to_string())),
    }
}

#[test]
fn every_text_of_the_oracle_is_answered_as_the_original_answers_it() {
    let mut differences = Vec::new();
    let mut rows = 0;
    for line in ORACLE.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(sql), Some(kind), Some(expected)) = (fields.next(), fields.next(), fields.next())
        else {
            panic!("a line of the oracle without three fields: {line:?}");
        };
        rows += 1;
        let (got_kind, got) = answer(&text_of(sql));
        let same = match kind {
            "OK" | "ERR" => got_kind == kind && got == expected,
            "OWN-OK" | "OWN-ERR" => kind.ends_with(got_kind.as_str()) && got == expected,
            other => panic!("unknown answer {other:?} in {line:?}"),
        };
        if !same {
            differences.push(format!("{sql}\t{got_kind}\t{got}\n   expected {kind}\t{expected}"));
        }
    }
    assert!(rows > 800, "the oracle file lost its lines: {rows}");
    assert!(
        differences.is_empty(),
        "{} differences:\n{}",
        differences.len(),
        differences.join("\n")
    );
}
