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

/// The `sql` command `cmd` as the logs, `currentOp`, the profiler and the audit write it with
/// `redactClientLogData` (025 FR-078): its text with [`sql_text`] and without the values of its `parameters`, which
/// keep their count; every other field as [`document`] writes it.
#[must_use]
pub fn sql_command(cmd: &Document) -> Document {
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
        assert_eq!(sql_command(&cmd), want);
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
