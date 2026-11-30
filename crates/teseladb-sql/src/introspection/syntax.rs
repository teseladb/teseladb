//! The protocol's own syntax that the BI tools write in their introspection, in the planner's terms (025 FR-072,
//! contracts/bi-wire.md; the statements of the traces of T176):
//!
//! - `OPERATOR(pg_catalog.~)` and the other qualified operators are the operator itself;
//! - `COLLATE` is dropped: the node compares texts by their bytes;
//! - casts to the catalogue's types: `x::regclass` is the relation's name when `x` is a column or a number, and its
//!   identifier when `x` is a text (`to_regclass`); `x::regtype` is `format_type(x, -1)`; `x::regnamespace` is the
//!   schema's name; `oid` is `BIGINT`; `name`, `char` and `pg_catalog.text` are `TEXT`; a cast to an array type is
//!   dropped, as its value already is a list;
//! - `user` is `current_user` and `current_catalog` is `current_database()`;
//! - the privilege functions with the user as their first argument (`has_table_privilege(current_user, t, p)`) ask
//!   for the session's user: the argument is dropped; the pretty-print flag of `pg_get_expr`, `pg_get_indexdef` and
//!   `pg_get_constraintdef` is dropped;
//! - `format(text, ...)` with `%s`, `%I` and `%%` becomes the concatenation it gives.
//!
//! Each rewrite builds its expression as text and parses it again, so the result is what the parser gives for it.

use std::ops::ControlFlow;

use teseladb_sqlparse::ast::{
    BinaryOperator, CastKind, DataType as SqlType, Expr, FunctionArg, FunctionArgExpr,
    FunctionArguments, ObjectName, ObjectNamePart, Statement, Value as SqlValue,
    visit_expressions_mut,
};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;

/// `statement` with the protocol's own syntax of the introspection in the planner's terms.
pub fn normalize(statement: &mut Statement) {
    let _ = visit_expressions_mut(statement, |expr| {
        if let Some(rewritten) = rewrite(expr) {
            *expr = rewritten;
        }
        ControlFlow::<()>::Continue(())
    });
}

/// The expression `sql`, if it parses.
fn parsed(sql: &str) -> Option<Expr> {
    Parser::new(&Dialect).try_with_sql(sql).ok()?.parse_expr().ok()
}

/// The expression `expr` stands for, when it is one of the protocol's own forms.
fn rewrite(expr: &Expr) -> Option<Expr> {
    match expr {
        Expr::BinaryOp { left, op: BinaryOperator::PGCustomBinaryOperator(parts), right } => {
            let op = match parts.last().map(String::as_str)? {
                "~" => BinaryOperator::PGRegexMatch,
                "!~" => BinaryOperator::PGRegexNotMatch,
                "~*" => BinaryOperator::PGRegexIMatch,
                "!~*" => BinaryOperator::PGRegexNotIMatch,
                "=" => BinaryOperator::Eq,
                "<>" => BinaryOperator::NotEq,
                "<" => BinaryOperator::Lt,
                "<=" => BinaryOperator::LtEq,
                ">" => BinaryOperator::Gt,
                ">=" => BinaryOperator::GtEq,
                _ => return None,
            };
            Some(Expr::BinaryOp { left: left.clone(), op, right: right.clone() })
        }
        Expr::Collate { expr, .. } => Some((**expr).clone()),
        Expr::Cast { kind: CastKind::Cast | CastKind::DoubleColon, expr, data_type, .. } => {
            cast(expr, data_type)
        }
        Expr::Identifier(ident) if ident.quote_style.is_none() => session_word(&ident.value),
        Expr::Function(function) => {
            let name = last_part(&function.name)?;
            match &function.args {
                FunctionArguments::None => session_word(&name),
                FunctionArguments::List(list) => call(&function.name, &name, &list.args),
                FunctionArguments::Subquery(_) => None,
            }
        }
        _ => None,
    }
}

/// `user` and `current_catalog`, written without parentheses.
fn session_word(word: &str) -> Option<Expr> {
    match word.to_ascii_lowercase().as_str() {
        "user" => parsed("current_user"),
        "current_catalog" => parsed("current_database()"),
        _ => None,
    }
}

/// The last part of a name, in lower case, and whether it had a schema.
fn last_part(name: &ObjectName) -> Option<String> {
    name.0.last().map(|part| match part {
        ObjectNamePart::Identifier(ident) => ident.value.to_ascii_lowercase(),
    })
}

/// Whether `inner` names a relation by a column or a number, so that `::regclass` gives its name.
fn by_number(inner: &Expr) -> bool {
    match inner {
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) => true,
        Expr::Value(value) => matches!(value.value, SqlValue::Number(..)),
        _ => false,
    }
}

/// The cast of `inner` to `data_type`, when the type is one of the catalogue's.
fn cast(inner: &Expr, data_type: &SqlType) -> Option<Expr> {
    let (name, qualified) = match data_type {
        SqlType::Array(_) => return Some(inner.clone()),
        SqlType::Regclass => ("regclass".to_owned(), false),
        SqlType::Char(_) => ("char".to_owned(), false),
        SqlType::Custom(name, _) => (last_part(name)?, name.0.len() > 1),
        _ => return None,
    };
    match name.as_str() {
        "regclass" if by_number(inner) => parsed(&format!("regclass_name({inner})")),
        "regclass" => parsed(&format!("to_regclass({inner})")),
        "regtype" => parsed(&format!("format_type({inner}, -1)")),
        "regnamespace" => parsed(&format!("regnamespace_name({inner})")),
        "oid" | "regproc" | "xid" => parsed(&format!("CAST({inner} AS BIGINT)")),
        "name" | "char" | "bpchar" => parsed(&format!("CAST({inner} AS TEXT)")),
        "text" | "int2" | "int4" | "int8" | "bool" | "float8" | "numeric" if qualified => {
            let unqualified = match name.as_str() {
                "text" => "TEXT",
                "int2" => "SMALLINT",
                "int4" => "INT",
                "int8" => "BIGINT",
                "bool" => "BOOLEAN",
                "float8" => "DOUBLE",
                _ => "DECIMAL",
            };
            parsed(&format!("CAST({inner} AS {unqualified})"))
        }
        _ => None,
    }
}

/// A call of `name` (written `written`) with `args`, when it is one the introspection writes differently.
fn call(written: &ObjectName, name: &str, args: &[FunctionArg]) -> Option<Expr> {
    let texts: Vec<String> = args.iter().map(ToString::to_string).collect();
    let with = |args: &[String]| parsed(&format!("{written}({})", args.join(", ")));
    match (name, texts.len()) {
        (
            "has_table_privilege"
            | "has_schema_privilege"
            | "has_any_column_privilege"
            | "has_database_privilege",
            3,
        ) => with(&texts[1..]),
        ("pg_get_expr", 3) => with(&texts[..2]),
        ("pg_get_constraintdef", 2) | ("pg_get_indexdef", 3) => with(&texts[..1]),
        ("format", n) if n >= 1 => format_call(args),
        _ => None,
    }
}

/// `format(text, ...)` as the concatenation it gives, when its text is a literal with only `%s`, `%I` and `%%`:
/// `%s` is the argument as text (NULL as empty), `%I` the argument quoted as an identifier.
fn format_call(args: &[FunctionArg]) -> Option<Expr> {
    let (first, rest) = args.split_first()?;
    let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Value(value))) = first else {
        return None;
    };
    let SqlValue::SingleQuotedString(template) = &value.value else {
        return None;
    };
    let mut values = rest.iter().map(ToString::to_string);
    let mut pieces: Vec<String> = Vec::new();
    let mut literal = String::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            literal.push(c);
            continue;
        }
        match chars.next()? {
            '%' => literal.push('%'),
            spec @ ('s' | 'I') => {
                if !literal.is_empty() {
                    pieces.push(quoted(&std::mem::take(&mut literal)));
                }
                let value = values.next()?;
                pieces.push(if spec == 's' {
                    format!("COALESCE(CAST({value} AS TEXT), '')")
                } else {
                    format!("quote_ident(CAST({value} AS TEXT))")
                });
            }
            _ => return None,
        }
    }
    if !literal.is_empty() || pieces.is_empty() {
        pieces.push(quoted(&literal));
    }
    parsed(&format!("({})", pieces.join(" || ")))
}

/// `text` as a literal.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized(sql: &str) -> String {
        let mut statement = Parser::parse_sql(&Dialect, sql).unwrap().remove(0);
        normalize(&mut statement);
        statement.to_string()
    }

    #[test]
    fn a_qualified_operator_and_a_collation_are_the_plain_operator() {
        let sql = "SELECT 1 FROM t WHERE c.relname OPERATOR(pg_catalog.~) '^(orders)$' COLLATE pg_catalog.default";
        assert_eq!(normalized(sql), "SELECT 1 FROM t WHERE c.relname ~ '^(orders)$'");
    }

    #[test]
    fn regclass_of_a_column_is_a_name_and_of_a_text_an_identifier() {
        assert_eq!(normalized("SELECT c.oid::pg_catalog.regclass"), "SELECT regclass_name(c.oid)");
        assert_eq!(normalized("SELECT 'pg_class'::regclass"), "SELECT to_regclass('pg_class')");
        assert_eq!(
            normalized("SELECT c.oid::pg_catalog.regclass::pg_catalog.text"),
            "SELECT CAST(regclass_name(c.oid) AS TEXT)"
        );
    }

    #[test]
    fn the_privilege_functions_ask_for_the_sessions_user() {
        assert_eq!(
            normalized("SELECT pg_catalog.has_table_privilege(current_user, 't', 'delete')"),
            "SELECT pg_catalog.has_table_privilege('t', 'delete')"
        );
    }

    #[test]
    fn format_is_the_concatenation_it_gives() {
        assert_eq!(
            normalized("SELECT FORMAT('\"%s\".\"%s\"', a, b)"),
            "SELECT ('\"' || COALESCE(CAST(a AS TEXT), '') || '\".\"' || COALESCE(CAST(b AS TEXT), '') || '\"')"
        );
    }

    #[test]
    fn an_array_cast_is_dropped_and_user_is_the_sessions_user() {
        assert_eq!(normalized("SELECT array[$1]::text[]"), "SELECT ARRAY[$1]");
        assert_eq!(normalized("SELECT user"), "SELECT current_user");
    }
}
