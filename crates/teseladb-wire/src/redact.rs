//! `redactClientLogData` (013 FR-027): the documents of the clients written to the log keep their
//! field names and the length of their arrays, and every value becomes `"###"`, as the reference
//! server Enterprise 9.0.4 writes them (measured 31-10-2026 on the validation lines 20294 and
//! 7488700).

use teseladb_bson::{Document, Value};

/// What a redacted value is written as.
pub const REDACTED: &str = "###";

/// `doc` with each value redacted.
pub fn document(doc: &Document) -> Document {
    let mut out = Document::new();
    for (k, v) in doc.iter() {
        out.push(k, value(v));
    }
    out
}

/// `v` redacted: a document and an array keep their shape, anything else is [`REDACTED`].
pub fn value(v: &Value) -> Value {
    match v {
        Value::Document(d) => Value::Document(document(d)),
        Value::Array(a) => Value::Array(a.iter().map(value).collect()),
        _ => Value::from(REDACTED),
    }
}

/// What a literal of a statement's text is written as.
pub const SQL_LITERAL: &str = "?";

/// The text of a SQL statement with each literal (numbers and strings of any quoting) written as [`SQL_LITERAL`]
/// (025 FR-078): its names, keywords, operators, parameters (`$1`) and spacing stay, so the statement can still be
/// recognised. A text that does not tokenize is written as a whole literal: none of it is known to be safe to show.
#[must_use]
pub fn sql_text(text: &str) -> String {
    use teseladb_sqlparse::dialect::Dialect;
    use teseladb_sqlparse::tokenizer::{Token, Tokenizer};
    let Ok(tokens) = Tokenizer::new(&Dialect, text).tokenize() else {
        return SQL_LITERAL.to_owned();
    };
    let mut out = String::with_capacity(text.len());
    for token in tokens {
        match token {
            Token::Number(..)
            | Token::SingleQuotedString(_)
            | Token::DollarQuotedString(_)
            | Token::SingleQuotedByteStringLiteral(_)
            | Token::DoubleQuotedByteStringLiteral(_)
            | Token::SingleQuotedRawStringLiteral(_)
            | Token::DoubleQuotedRawStringLiteral(_)
            | Token::TripleSingleQuotedRawStringLiteral(_)
            | Token::TripleDoubleQuotedRawStringLiteral(_)
            | Token::NationalStringLiteral(_)
            | Token::QuoteDelimitedStringLiteral(_)
            | Token::NationalQuoteDelimitedStringLiteral(_)
            | Token::EscapedStringLiteral(_)
            | Token::UnicodeStringLiteral(_)
            | Token::HexStringLiteral(_) => out.push_str(SQL_LITERAL),
            other => {
                use std::fmt::Write;
                let _ = write!(out, "{other}");
            }
        }
    }
    out
}

/// The `sql` command `cmd` as the audit writes it (025 FR-078): its text with [`sql_text`] and without the values of
/// its `parameters`, which keep their count; every other field as [`document`] writes it.
#[must_use]
pub fn sql_audit_command(cmd: &Document) -> Document {
    let mut out = Document::new();
    for (k, v) in cmd.iter() {
        let kept = match (k, v) {
            ("sql", Value::String(text)) => Value::String(sql_text(text)),
            ("parameters", Value::Array(values)) => {
                Value::Array(values.iter().map(|_| Value::from(REDACTED)).collect())
            }
            ("$db", other) => other.clone(),
            (_, other) => value(other),
        };
        out.push(k, kept);
    }
    out
}

/// The command `cmd` as the log, `currentOp` and the profiler show it: a `sql` command with `redact` on has the
/// literals of its text as [`SQL_LITERAL`] and none of its parameters' values (025 FR-078); any other command, and
/// a `sql` command without `redact`, as it came.
pub fn sql_command(cmd: &Document, redact: bool) -> Document {
    if !redact || cmd.iter().next().is_none_or(|(name, _)| name != "sql") {
        return cmd.clone();
    }
    let mut out = Document::new();
    for (k, v) in cmd.iter() {
        let shown = match (k, v) {
            ("sql", Value::String(text)) => Value::from(sql_text(text)),
            ("sql", _) => Value::from(REDACTED),
            ("parameters", Value::Array(values)) => {
                Value::Array(values.iter().map(|_| Value::from(SQL_LITERAL)).collect())
            }
            ("parameters", _) => Value::from(SQL_LITERAL),
            _ => v.clone(),
        };
        out.push(k, shown);
    }
    out
}

/// The command `cmd` as the slow query log and `currentOp` show it (013 FR-027): with `redact`, a `sql` command as
/// [`sql_command`] writes it and any other with its values as [`value`] writes them, its name's value (the
/// collection) and `$db` kept, so that no value of a document, no query text and no vector of a search (026 FR-108)
/// reaches them; without `redact`, as it came. The keys of an embedding provider are hidden either way (026 FR-063).
#[must_use]
pub fn command(cmd: &Document, redact: bool) -> Document {
    if !redact {
        return crate::commands::embedding_providers::hide_keys(cmd);
    }
    let Some((name, _)) = cmd.iter().next() else { return Document::new() };
    if name == "sql" {
        return sql_command(cmd, true);
    }
    let mut out = Document::new();
    for (i, (k, v)) in cmd.iter().enumerate() {
        let shown = if i == 0 || k == "$db" { v.clone() } else { value(v) };
        out.push(k, shown);
    }
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// 025 FR-078, T190.
    #[test]
    fn a_statement_keeps_its_shape_and_loses_its_literals() {
        assert_eq!(
            sql_text("SELECT name, total FROM orders WHERE country = 'ES' AND total > 100.5"),
            "SELECT name, total FROM orders WHERE country = ? AND total > ?"
        );
        assert_eq!(sql_text("SELECT * FROM t WHERE a = $1"), "SELECT * FROM t WHERE a = $1");
        assert_eq!(
            sql_text("SELECT \"Name\" FROM t WHERE x = E'a\\nb'"),
            "SELECT \"Name\" FROM t WHERE x = ?"
        );
        assert_eq!(sql_text("SELECT 'unterminated"), SQL_LITERAL);
        let cmd = Document::new()
            .with("sql", "SELECT 1 FROM t WHERE s = 'secret'")
            .with("parameters", Value::Array(vec![Value::from("card"), Value::Int32(4)]))
            .with("batchSize", 10)
            .with("$db", "shop");
        let want = Document::new()
            .with("sql", "SELECT ? FROM t WHERE s = ?")
            .with("parameters", Value::Array(vec![Value::from(REDACTED), Value::from(REDACTED)]))
            .with("batchSize", REDACTED)
            .with("$db", "shop");
        assert_eq!(sql_audit_command(&cmd), want);
    }

    #[test]
    fn the_literals_of_a_sql_text_become_question_marks_and_names_stay() {
        let text = "SELECT name, 'secret' AS s FROM people WHERE age > 42 AND tag = $1 LIMIT 10";
        let shown = sql_text(text);
        assert_eq!(
            shown, "SELECT name, ? AS s FROM people WHERE age > ? AND tag = $1 LIMIT ?",
            "{shown}"
        );
        assert!(!sql_text("SELECT E'a\\'b', X'ff', 1.5e3").contains(['a', 'f', '5']));
    }

    #[test]
    fn a_sql_command_hides_its_literals_and_parameters_only_when_asked() {
        let cmd = Document::new()
            .with("sql", "SELECT * FROM t WHERE ssn = '123-45-6789'")
            .with("parameters", Value::Array(vec![Value::from("card"), Value::Int32(7)]))
            .with("$db", "db");
        let shown = sql_command(&cmd, true);
        assert_eq!(shown.get("sql"), Some(&Value::from("SELECT * FROM t WHERE ssn = ?")));
        assert_eq!(
            shown.get("parameters"),
            Some(&Value::Array(vec![Value::from("?"), Value::from("?")]))
        );
        assert_eq!(shown.get("$db"), Some(&Value::from("db")));
        assert_eq!(sql_command(&cmd, false), cmd);
        let find = Document::new().with("find", "t").with("filter", Document::new().with("a", 1));
        assert_eq!(sql_command(&find, true), find, "other commands keep their own rules");
    }

    /// 026 FR-108 (T108): the query text and the vectors of a search are client data.
    #[test]
    fn a_command_under_redaction_shows_no_query_text_nor_vector() {
        let spec = Document::new()
            .with("index", "vs")
            .with("path", "v")
            .with("query", Document::new().with("text", "secret query text"))
            .with("numCandidates", 10)
            .with("limit", 5);
        let pipeline = Value::Array(vec![
            Value::Document(Document::new().with("$vectorSearch", spec)),
            Value::Document(Document::new().with(
                "$match",
                Document::new().with("v", Value::Array(vec![Value::Double(0.25)])),
            )),
        ]);
        let cmd = Document::new()
            .with("aggregate", "c")
            .with("pipeline", pipeline)
            .with("cursor", Document::new())
            .with("$db", "shop");
        let shown = command(&cmd, true);
        let text = format!("{shown:?}");
        assert!(!text.contains("secret query text") && !text.contains("0.25"), "{text}");
        let Some(Value::Array(stages)) = shown.get("pipeline") else { panic!("{shown:?}") };
        let Some(Value::Document(first)) = stages.first() else { panic!("{shown:?}") };
        let Some(Value::Document(spec)) = first.get("$vectorSearch") else { panic!("{shown:?}") };
        assert_eq!(
            spec.get("query"),
            Some(&Value::Document(Document::new().with("text", REDACTED)))
        );
        assert_eq!(shown.get("aggregate"), Some(&Value::from("c")), "the collection stays");
        assert_eq!(shown.get("$db"), Some(&Value::from("shop")));
        assert_eq!(command(&cmd, false), cmd);
        let sql = Document::new().with("sql", "SELECT 1 FROM t WHERE s = 'x'");
        assert_eq!(command(&sql, true), sql_command(&sql, true), "a statement keeps its rule");
    }

    #[test]
    fn values_go_and_names_and_shapes_stay() {
        let doc = Document::new()
            .with("_id", 2)
            .with("a", "secretvalue2")
            .with("n", Document::new().with("x", 6))
            .with("arr", Value::Array(vec![Value::Int32(1), Value::from("s")]));
        let want = Document::new()
            .with("_id", REDACTED)
            .with("a", REDACTED)
            .with("n", Document::new().with("x", REDACTED))
            .with("arr", Value::Array(vec![Value::from(REDACTED), Value::from(REDACTED)]));
        assert_eq!(document(&doc), want);
        assert_eq!(value(&Value::Null), Value::from(REDACTED));
    }
}
