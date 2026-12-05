//! A runner of sqllogictest files over any engine that answers a statement with its rows as text (026 T148).
//!
//! It reads the records the node's own files use: `query <types> [rowsort]` with its statement, `----` and the rows
//! (each row's values separated by single spaces), and `query error <text>` or `statement error <text>`, which pass
//! when the engine's error holds the text. `statement ok` runs a statement and expects no error. A line starting with
//! `#` is a comment, and a blank line ends a record. The files live in `slt/` beside this crate; `sql/slt/slt.py` of
//! the compatibility repository runs them against a node.

/// What a record expects.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Expect {
    /// These rows, sorted first when the record says `rowsort`.
    Rows { rows: Vec<String>, sort: bool },
    /// An error whose text holds this.
    Error(String),
    /// No error.
    Ok,
}

/// A record of a file: its line, its statement and what it expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// The line of its header, from 1.
    pub line: usize,
    /// The statement.
    pub sql: String,
    expect: Expect,
}

/// A record that did not get what it expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The line of the record's header.
    pub line: usize,
    /// What it expected and what it got.
    pub why: String,
}

/// The records of the text of a file.
///
/// # Panics
///
/// On a header the runner does not know, which is a fault of the file.
pub fn records(text: &str) -> Vec<Record> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let header = lines[i].trim();
        i += 1;
        if header.is_empty() || header.starts_with('#') {
            continue;
        }
        let line = i;
        let mut sql = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() && lines[i].trim() != "----" {
            sql.push(lines[i]);
            i += 1;
        }
        let mut rows = Vec::new();
        if i < lines.len() && lines[i].trim() == "----" {
            i += 1;
            while i < lines.len() && !lines[i].trim().is_empty() {
                rows.push(lines[i].trim().to_owned());
                i += 1;
            }
        }
        let words: Vec<&str> = header.split_whitespace().collect();
        let expect = match words.as_slice() {
            ["query" | "statement", "error", ..] => {
                let at = header.find("error").map_or(header.len(), |at| at + "error".len());
                Expect::Error(header[at..].trim().to_owned())
            }
            ["statement", "ok"] => Expect::Ok,
            ["query", _types] => Expect::Rows { rows, sort: false },
            ["query", _types, "rowsort"] => Expect::Rows { rows, sort: true },
            _ => panic!("line {line}: the runner does not know the record {header:?}"),
        };
        out.push(Record { line, sql: sql.join("\n"), expect });
    }
    out
}

/// Runs the records of `text` with `run`, which answers a statement with its rows, each its values as text in
/// order, or with its error as text. The failures, in the order of the file.
pub fn run_file(
    text: &str,
    mut run: impl FnMut(&str) -> Result<Vec<Vec<String>>, String>,
) -> Vec<Failure> {
    let mut failures = Vec::new();
    for record in records(text) {
        let got = run(&record.sql);
        let why = match (&record.expect, got) {
            (Expect::Rows { rows, sort }, Ok(got)) => {
                let mut got: Vec<String> = got.iter().map(|row| row.join(" ")).collect();
                let mut want = rows.clone();
                if *sort {
                    got.sort();
                    want.sort();
                }
                (got != want).then(|| format!("rows {got:?}, expected {want:?}"))
            }
            (Expect::Rows { .. } | Expect::Ok, Err(error)) => Some(format!("error {error}")),
            (Expect::Ok, Ok(_)) => None,
            (Expect::Error(text), Err(error)) => (!error.contains(text.as_str()))
                .then(|| format!("error {error}, expected {text:?}")),
            (Expect::Error(text), Ok(rows)) => {
                Some(format!("rows {rows:?}, expected the error {text:?}"))
            }
        };
        if let Some(why) = why {
            failures.push(Failure { line: record.line, why });
        }
    }
    failures
}

/// A double as the reference's runner writes it: rounded to 12 decimals, without trailing zeros.
pub fn double(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    let text = format!("{value:.12}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    match text {
        "-0" => "0".to_owned(),
        other => other.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# a comment\n\
        query I\nSELECT 1\n----\n1\n\n\
        query IT rowsort\nSELECT 2\n----\nb 2\na 1\n\n\
        query error boom\nSELECT 3\n\n\
        statement ok\nSET x = 1\n";

    #[test]
    fn reads_the_records_of_a_file() {
        let records = records(FILE);
        assert_eq!(records.len(), 4);
        assert_eq!((records[0].line, records[0].sql.as_str()), (2, "SELECT 1"));
        assert_eq!(records[2].expect, Expect::Error("boom".into()));
        assert_eq!(records[3].expect, Expect::Ok);
    }

    #[test]
    fn a_record_passes_with_what_it_expects_and_fails_otherwise() {
        let answers = |sql: &str| match sql {
            "SELECT 1" => Ok(vec![vec!["1".to_owned()]]),
            "SELECT 2" => Ok(vec![vec!["a".into(), "1".into()], vec!["b".into(), "2".into()]]),
            "SELECT 3" => Err("it went boom".to_owned()),
            _ => Ok(Vec::new()),
        };
        assert!(run_file(FILE, answers).is_empty());
        let wrong = |sql: &str| match sql {
            "SELECT 3" => Ok(Vec::new()),
            _ => Err("no".to_owned()),
        };
        let failures = run_file(FILE, wrong);
        assert_eq!(failures.iter().map(|f| f.line).collect::<Vec<_>>(), [2, 7, 13, 16]);
    }

    #[test]
    #[should_panic(expected = "does not know")]
    fn an_unknown_record_is_a_fault_of_the_file() {
        records("hash-threshold 8\n");
    }

    #[test]
    fn doubles_are_written_as_the_reference_writes_them() {
        assert_eq!(double(5.0), "5");
        assert_eq!(double(0.1 + 0.2), "0.3");
        assert_eq!(double(-0.0), "0");
        assert_eq!(double(1.5), "1.5");
        assert_eq!(double(f64::NAN), "NaN");
    }
}
