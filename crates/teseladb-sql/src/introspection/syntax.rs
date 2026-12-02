//! The protocol's own syntax that the BI tools write in their introspection, in the planner's terms (025 FR-072,
//! contracts/bi-wire.md; the statements of the traces of T176):
//!
//! - `OPERATOR(pg_catalog.~)` and the other qualified operators are the operator itself;
//! - `COLLATE` is dropped: the node compares texts by their bytes;
//! - casts to the catalogue's types: `x::regclass` is the relation's name when `x` is a column or a number, and its
//!   identifier when `x` is a text (`to_regclass`); `x::regtype` is `format_type(x, -1)`; `x::regnamespace` is the
//!   schema's name; `oid` is `BIGINT`; `name`, `char` and the qualified scalar types are the planner's; a cast to an
//!   array type is dropped, as its value already is a list; a cast to text stays a cast (one of a document becomes
//!   `pg_text` on the plan, [`super::values::documents_as_text`]);
//! - `user` is `current_user` and `current_catalog` is `current_database()`;
//! - the privilege functions with the user as their first argument (`has_table_privilege(current_user, t, p)`) ask
//!   for the session's user: the argument is dropped; the pretty-print flag of `pg_get_expr`, `pg_get_indexdef` and
//!   `pg_get_constraintdef` is dropped;
//! - `format(text, ...)` with `%s`, `%I` and `%%` becomes the concatenation it gives;
//! - `array_lower(a, 1)` and `array_upper(a, 1)` are the bounds of a list from 1; `array(SELECT e ...)` is
//!   `(SELECT array_agg(e ...) ...)`; a text such as `'{0}'` compared with `=` or `<>` is the list it writes;
//!   `information_schema._pg_expandarray(a)` is `unnest(pg_expandarray(a))`; `document #>> path` is
//!   `json_path_text(document, path)`; a text such as `'t'` compared with `=` or `<>` to a boolean column of the
//!   catalogue is the boolean it spells;
//! - a function in `FROM` is a derived table: `generate_series(a, b) AS i` gives a row per number, any other
//!   function one row with its value, under the alias, at any depth of the statement (a derived table, a common
//!   table expression, a join between parentheses);
//! - a statement over a table of the catalogue the node never has rows in ([`super::pg_catalog::ALWAYS_EMPTY`]),
//!   written under `pg_catalog` or alone when the session's database has no collection of that name, has no rows:
//!   the subqueries it would compute per row become NULL (text), and so does a scalar subquery over one,
//!   which is how psql's correlated subqueries of `\d` and of its policies and publications plan without being
//!   decorrelated.
//!
//! Each rewrite builds its expression as text and parses it again, so the result is what the parser gives for it.
//! The visit is bottom-up: an expression is rewritten after the expressions inside it.

mod query;

use std::ops::ControlFlow;

use teseladb_sqlparse::ast::{
    AccessExpr, ArrayElemTypeDef, BinaryOperator, CastKind, DataType as SqlType, Expr, FunctionArg,
    FunctionArgExpr, FunctionArguments, GroupByExpr, Ident, JoinOperator, ObjectName,
    ObjectNamePart, OrderByKind, Query, Select, SelectItem, SetExpr, Statement, Subscript,
    TableFactor, TableWithJoins, Value as SqlValue, Visit, Visitor, visit_expressions,
    visit_expressions_mut,
};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;

use super::pg_catalog::{ALWAYS_EMPTY, columns_of, is_bool_column as is_bool_catalogue_column};
use super::table::Kind;
use super::{INFORMATION_SCHEMA, PG_CATALOG};

use query::{array_of, constant_set, reads_an_empty_table, rewrite_query};

/// What an expression of a statement over a table without rows becomes.
const NULL_TEXT: &str = "CAST(NULL AS TEXT)";

/// `statement` with the protocol's own syntax of the introspection in the planner's terms.
pub fn normalize(statement: &mut Statement) {
    normalize_over(statement, &|_| false);
}

/// `statement` normalized as [`normalize`] does, where a table of the catalogue written without schema for which
/// `shadowed` holds is the session database's own collection of that name, as the statement's catalogue resolves it
/// ([`crate::catalog::StatementCatalog::shadows_catalogue`]): its columns are the collection's, never rewritten as
/// the catalogue's.
pub fn normalize_over(statement: &mut Statement, shadowed: &dyn Fn(&str) -> bool) {
    let reads = CatalogueReads::of(statement, shadowed);
    let _ = visit_expressions_mut(statement, |expr| {
        if let Some(rewritten) = rewrite(expr, &reads) {
            *expr = rewritten;
            return ControlFlow::<()>::Continue(());
        }
        match expr {
            Expr::Subquery(query) | Expr::Exists { subquery: query, .. } => {
                rewrite_query(query, &reads)
            }
            Expr::InSubquery { subquery, .. } => rewrite_query(subquery, &reads),
            _ => {}
        }
        if let Some(rewritten) = constant_set(expr) {
            *expr = rewritten;
        }
        ControlFlow::<()>::Continue(())
    });
    // The query of an `EXPLAIN` is rewritten as the query alone is, so that what it plans is what would run.
    let query = match statement {
        Statement::Query(query) => Some(query),
        Statement::Explain { statement: inner, .. } => match inner.as_mut() {
            Statement::Query(query) => Some(query),
            _ => None,
        },
        _ => None,
    };
    if let Some(query) = query {
        rewrite_query(query, &reads);
    }
}

/// The tables `statement` reads that may be the catalogue's (written alone or under `pg_catalog`), each with the
/// name its columns are qualified by (its alias, else the table), in lower case, and whether it is written alone.
fn catalogue_names(statement: &Statement) -> Vec<(String, String, bool)> {
    struct Tables(Vec<(String, String, bool)>);
    impl Visitor for Tables {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            if let TableFactor::Table { name, alias, args: None, .. } = factor
                && let Some(table) = names_catalogue_table(name)
            {
                let qualifier = alias
                    .as_ref()
                    .map_or_else(|| table.clone(), |alias| alias.name.value.to_ascii_lowercase());
                self.0.push((table, qualifier, name.0.len() == 1));
            }
            ControlFlow::Continue(())
        }
    }
    let mut tables = Tables(Vec::new());
    let _ = statement.visit(&mut tables);
    tables.0
}

/// Whether `statement` reads a table that is not one of the catalogue's: one under another schema than
/// `pg_catalog` and `information_schema`, or written alone with a name the catalogue's tables do not have (theirs
/// start with `pg_`).
fn reads_other_tables(statement: &Statement) -> bool {
    struct Other(bool);
    impl Visitor for Other {
        type Break = ();
        fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
            let catalogue = |name: &ObjectName| {
                let parts: Vec<String> = name
                    .0
                    .iter()
                    .map(|ObjectNamePart::Identifier(ident)| ident.value.to_ascii_lowercase())
                    .collect();
                match parts.as_slice() {
                    [table] => table.starts_with("pg_"),
                    [schema, _] => schema == PG_CATALOG || schema == INFORMATION_SCHEMA,
                    _ => false,
                }
            };
            // A function in `FROM` (`generate_series(1, 3) AS i`) reads no table.
            if let TableFactor::Table { name, args: None, .. } = factor
                && !catalogue(name)
            {
                self.0 = true;
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }
    }
    let mut other = Other(false);
    let _ = statement.visit(&mut other);
    other.0
}

/// The tables written without schema in `statement` whose columns a rewrite reads as the catalogue's (`pg_index`,
/// the tables of [`LIST_COLUMNS`] and those with a boolean column) or that a rewrite takes as having no rows
/// ([`ALWAYS_EMPTY`]): if the session database has a collection of one of those names, the statement is normalized
/// again over it ([`normalize_over`]).
pub fn shadowable_tables(statement: &Statement) -> Vec<String> {
    let mut tables: Vec<String> = catalogue_names(statement)
        .into_iter()
        .filter(|(table, _, bare)| {
            *bare
                && (table == "pg_index"
                    || LIST_COLUMNS.iter().any(|(owner, _)| *owner == table.as_str())
                    || has_bool_column(table)
                    || ALWAYS_EMPTY.contains(&table.as_str()))
        })
        .map(|(table, _, _)| table)
        .collect();
    tables.sort();
    tables.dedup();
    tables
}

/// The expression `sql`, if it parses.
fn parsed(sql: &str) -> Option<Expr> {
    Parser::new(&Dialect).try_with_sql(sql).ok()?.parse_expr().ok()
}

/// The tables of the catalogue a statement reads, each with the name its columns are qualified by (its alias, else
/// the table's name), in lower case. A column of the catalogue is told from a collection's field of the same name
/// by them: `i.indkey` is `pg_index`'s only when `i` reads `pg_index`.
struct CatalogueReads {
    /// Each table of the catalogue read, with the name its columns are qualified by.
    tables: Vec<(String, String)>,
    /// The names written without schema that are the session database's own collections, not the catalogue's.
    shadowed: Vec<String>,
    /// Whether the statement reads a table that is not the catalogue's: a collection.
    reads_collection: bool,
}

impl CatalogueReads {
    /// The tables of the catalogue `statement` reads, in any of its queries; a name without schema for which
    /// `shadowed` holds is the session database's collection, not the catalogue's.
    fn of(statement: &Statement, shadowed: &dyn Fn(&str) -> bool) -> Self {
        let mut tables = Vec::new();
        let mut collections = Vec::new();
        for (table, qualifier, bare) in catalogue_names(statement) {
            if bare && shadowed(&table) {
                collections.push(table);
            } else {
                tables.push((table, qualifier));
            }
        }
        let reads_collection = !collections.is_empty() || reads_other_tables(statement);
        Self { tables, shadowed: collections, reads_collection }
    }

    /// Whether `table`, written without schema, is the session database's own collection.
    fn shadows(&self, table: &str) -> bool {
        self.shadowed.iter().any(|shadowed| shadowed == table)
    }

    /// Whether the column written `qualifier.name` (or `name` alone) is the column `column` of the catalogue's
    /// `table` the statement reads: under that table's name or alias, or alone when the statement reads the table.
    fn is_column(
        &self,
        qualifier: Option<&Ident>,
        name: &Ident,
        table: &str,
        column: &str,
    ) -> bool {
        name.value.eq_ignore_ascii_case(column)
            && self.tables.iter().any(|(read, as_name)| {
                read == table
                    && qualifier
                        .is_none_or(|qualifier| qualifier.value.eq_ignore_ascii_case(as_name))
            })
    }

    /// Whether `expr` (`name` or `qualifier.name`) is the column `column` of the catalogue's `table`.
    fn is_column_expr(&self, expr: &Expr, table: &str, column: &str) -> bool {
        match expr {
            Expr::Identifier(name) => self.is_column(None, name, table, column),
            Expr::CompoundIdentifier(parts) => match parts.as_slice() {
                [qualifier, name] => self.is_column(Some(qualifier), name, table, column),
                _ => false,
            },
            _ => false,
        }
    }
}

/// The expression `expr` stands for, when it is one of the protocol's own forms.
fn rewrite(expr: &Expr, reads: &CatalogueReads) -> Option<Expr> {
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
        Expr::BinaryOp { left, op: BinaryOperator::HashLongArrow, right } => {
            parsed(&format!("json_path_text({left}, {right})"))
        }
        Expr::BinaryOp { left, op: op @ (BinaryOperator::Eq | BinaryOperator::NotEq), right }
            if is_list_column(left, reads) =>
        {
            let list = list_literal(right)?;
            parsed(&format!("{left} {op} {list}"))
        }
        Expr::BinaryOp { left, op: op @ (BinaryOperator::Eq | BinaryOperator::NotEq), right }
            if is_bool_column(left, reads) || is_bool_column(right, reads) =>
        {
            bool_comparison(left, op, right, reads)
        }
        Expr::Collate { expr, .. } => Some((**expr).clone()),
        Expr::Cast { kind: CastKind::Cast | CastKind::DoubleColon, expr, data_type, .. } => {
            cast(expr, data_type)
        }
        Expr::Function(function) => {
            let name = last_part(&function.name)?;
            match &function.args {
                FunctionArguments::None => session_word(&name, reads),
                FunctionArguments::List(list) => call(&function.name, &name, &list.args),
                FunctionArguments::Subquery(query) if name == "array" => array_of(query),
                FunctionArguments::Subquery(_) => None,
            }
        }
        Expr::Subquery(query) if reads_an_empty_table(query, reads) => parsed(NULL_TEXT),
        Expr::CompoundFieldAccess { root, access_chain } => {
            index_key_at(root, access_chain, reads).or_else(|| composite_fields(root, access_chain))
        }
        _ => None,
    }
}

/// A subscript of the column `indkey` of `pg_index` counted from 1: the protocol's `int2vector` counts from 0, and
/// the node keeps it as a list, which counts from 1 (the ODBC driver's primary keys read `i.indkey[ia.attnum - 1]`).
/// The parser writes `i.indkey[x]` as the root `i` with the chain `.indkey`, `[x]`, and `indkey[x]` as the root
/// `indkey` with the chain `[x]`. Only `pg_index`'s column: a collection's field `indkey` keeps its subscripts.
fn index_key_at(root: &Expr, chain: &[AccessExpr], reads: &CatalogueReads) -> Option<Expr> {
    let (column, index) = match (root, chain) {
        (
            Expr::Identifier(qualifier),
            [
                AccessExpr::Dot(Expr::Identifier(name)),
                AccessExpr::Subscript(Subscript::Index { index }),
            ],
        ) if reads.is_column(Some(qualifier), name, "pg_index", "indkey") => {
            (format!("{qualifier}.{name}"), index)
        }
        (Expr::Identifier(name), [AccessExpr::Subscript(Subscript::Index { index })])
            if reads.is_column(None, name, "pg_index", "indkey") =>
        {
            (name.to_string(), index)
        }
        _ => return None,
    };
    parsed(&format!("{column}[({index}) + 1]"))
}

/// `(expr).field`, the protocol's access to a field of a composite value (Metabase's primary keys read
/// `(information_schema._pg_expandarray(con.conkey)).n` and `(result.KEYS).x`), as the planner's `expr['field']`:
/// the planner, as the original's, takes a dot after an expression only with a quoted name. A chain that starts with
/// names (`t.c`, `s.t.c`) names a column up to its first subscript and keeps those dots. A name without quotes is
/// folded to lower case, as any identifier.
fn composite_fields(root: &Expr, chain: &[AccessExpr]) -> Option<Expr> {
    let column_names = if matches!(root, Expr::Identifier(_)) {
        chain
            .iter()
            .take_while(|access| matches!(access, AccessExpr::Dot(Expr::Identifier(_))))
            .count()
    } else {
        0
    };
    let mut changed = false;
    let access_chain: Vec<AccessExpr> = chain
        .iter()
        .enumerate()
        .map(|(at, access)| match access {
            AccessExpr::Dot(Expr::Identifier(name)) if at >= column_names => {
                changed = true;
                let field = match name.quote_style {
                    Some(_) => name.value.clone(),
                    None => name.value.to_lowercase(),
                };
                AccessExpr::Subscript(Subscript::Index {
                    index: Expr::Value(SqlValue::SingleQuotedString(field).with_empty_span()),
                })
            }
            other => other.clone(),
        })
        .collect();
    changed.then(|| Expr::CompoundFieldAccess { root: Box::new(root.clone()), access_chain })
}

/// `user` and `current_catalog`, written without parentheses. In a statement over a collection `user` is left as
/// it is, which the planner reads as the collection's field `user`, as the original does.
fn session_word(word: &str, reads: &CatalogueReads) -> Option<Expr> {
    match word.to_ascii_lowercase().as_str() {
        "user" if !reads.reads_collection => parsed("current_user"),
        "current_catalog" => parsed("current_database()"),
        _ => None,
    }
}

/// The last part of a name, in lower case.
fn last_part(name: &ObjectName) -> Option<String> {
    name.0.last().map(|part| match part {
        ObjectNamePart::Identifier(ident) => ident.value.to_ascii_lowercase(),
    })
}

/// Whether `name` is the catalogue's table `table`: written alone or under `pg_catalog`.
fn names_catalogue_table(name: &ObjectName) -> Option<String> {
    let table = last_part(name)?;
    let schema_ok = match name.0.len() {
        1 => true,
        2 => last_part(&ObjectName(vec![name.0[0].clone()])).as_deref() == Some(PG_CATALOG),
        _ => false,
    };
    schema_ok.then_some(table)
}

/// The list columns of the catalogue, each with its table, which the tools compare with a list written as text.
const LIST_COLUMNS: [(&str, &str); 6] = [
    ("pg_constraint", "conkey"),
    ("pg_constraint", "confkey"),
    ("pg_database", "datacl"),
    ("pg_policy", "polroles"),
    ("pg_publication_rel", "prattrs"),
    ("pg_statistic_ext", "stxkind"),
];

/// Whether `expr` is one of the catalogue's list columns, of a table of the catalogue the statement reads: a text
/// such as `'{0}'` beside it is a list. A collection's field of the same name keeps its text.
fn is_list_column(expr: &Expr, reads: &CatalogueReads) -> bool {
    LIST_COLUMNS.iter().any(|(table, column)| reads.is_column_expr(expr, table, column))
}

/// Whether `expr` (`name` or `qualifier.name`) is a boolean column of a table of the catalogue the statement reads:
/// a text such as `'t'` beside it is a boolean, as the protocol reads an untyped text (the ODBC driver's primary
/// keys write `i.indisprimary = 't'`). A collection's field of the same name keeps its text.
fn is_bool_column(expr: &Expr, reads: &CatalogueReads) -> bool {
    let (qualifier, name) = match expr {
        Expr::Identifier(name) => (None, name),
        Expr::CompoundIdentifier(parts) => match parts.as_slice() {
            [qualifier, name] => (Some(qualifier), name),
            _ => return false,
        },
        _ => return false,
    };
    reads.tables.iter().any(|(table, _)| {
        is_bool_catalogue_column(table, &name.value)
            && reads.is_column(qualifier, name, table, &name.value)
    })
}

/// Whether the catalogue's table `table` has a boolean column.
fn has_bool_column(table: &str) -> bool {
    columns_of(table).is_some_and(|columns| columns.iter().any(|(_, kind)| *kind == Kind::Bool))
}

/// `left op right` with the text beside a boolean column of the catalogue written as the boolean it spells, or
/// `None` when the other side is not such a text (the comparison is then planned as written).
fn bool_comparison(
    left: &Expr,
    op: &BinaryOperator,
    right: &Expr,
    reads: &CatalogueReads,
) -> Option<Expr> {
    if is_bool_column(left, reads) {
        let value = bool_literal(right)?;
        parsed(&format!("{left} {op} {value}"))
    } else {
        let value = bool_literal(left)?;
        parsed(&format!("{value} {op} {right}"))
    }
}

/// The boolean a text writes in the protocol's input forms (`'t'`, `'true'`, `'yes'`, `'on'`, `'1'` and their
/// opposites, in any case).
fn bool_literal(expr: &Expr) -> Option<&'static str> {
    let Expr::Value(value) = expr else { return None };
    let SqlValue::SingleQuotedString(text) = &value.value else { return None };
    match text.trim().to_ascii_lowercase().as_str() {
        "t" | "true" | "y" | "yes" | "on" | "1" => Some("true"),
        "f" | "false" | "n" | "no" | "off" | "0" => Some("false"),
        _ => None,
    }
}

/// A text that writes a list in the protocol's form (`'{0}'`, `'{a,b}'`) as the list itself.
fn list_literal(expr: &Expr) -> Option<String> {
    let Expr::Value(value) = expr else { return None };
    let SqlValue::SingleQuotedString(text) = &value.value else { return None };
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let elements: Vec<&str> = if inner.trim().is_empty() {
        Vec::new()
    } else {
        inner.split(',').map(str::trim).collect()
    };
    let numbers = elements.iter().all(|e| e.parse::<i64>().is_ok());
    let written: Vec<String> = elements
        .iter()
        .map(|e| if numbers { (*e).to_owned() } else { format!("'{}'", e.replace('\'', "''")) })
        .collect();
    Some(format!("make_array({})", written.join(", ")))
}

/// Whether `inner` names a relation by a column or a number, so that `::regclass` gives its name.
fn by_number(inner: &Expr) -> bool {
    match inner {
        Expr::Identifier(_) | Expr::CompoundIdentifier(_) => true,
        Expr::Value(value) => matches!(value.value, SqlValue::Number(..)),
        _ => false,
    }
}

/// The cast of `inner` to `data_type`, when the type is one of the catalogue's. A cast to text stays a cast here:
/// one of a document is decided on the plan, where its type is known ([`super::values::documents_as_text`]).
fn cast(inner: &Expr, data_type: &SqlType) -> Option<Expr> {
    let (name, qualified) = match data_type {
        SqlType::Array(element) => return array_cast(inner, element, data_type),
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

/// A cast to a list type. A text that writes a list (`'{1,2}'::int[]`) is that list, its elements cast as the type
/// says, or kept as texts for a list of texts. Any other value keeps its cast to a list of SQL's types, texts too (the
/// cast gives the list that type, `[]::text[]` a list of texts and not of nulls), and drops one to a list of the
/// catalogue's own types (`name[]`, `regclass[]`), which the planner does not know and whose values already are
/// lists of texts.
fn array_cast(inner: &Expr, element: &ArrayElemTypeDef, data_type: &SqlType) -> Option<Expr> {
    let (ArrayElemTypeDef::AngleBracket(element)
    | ArrayElemTypeDef::SquareBracket(element, _)
    | ArrayElemTypeDef::Qualified(element, _)) = element;
    let catalogue = matches!(element.as_ref(), SqlType::Custom(..) | SqlType::Regclass);
    let texts = catalogue
        || matches!(
            element.as_ref(),
            SqlType::Text
                | SqlType::TinyText
                | SqlType::MediumText
                | SqlType::LongText
                | SqlType::String(_)
                | SqlType::Char(_)
                | SqlType::Character(_)
                | SqlType::CharVarying(_)
                | SqlType::CharacterVarying(_)
                | SqlType::Varchar(_)
                | SqlType::Nvarchar(_)
        );
    if let Some(list) = list_literal_of_texts(inner) {
        return if texts { parsed(&list) } else { parsed(&format!("CAST({list} AS {data_type})")) };
    }
    catalogue.then(|| inner.clone())
}

/// A text that writes a list in the protocol's form (`'{1,2}'`) as the list of its elements as texts.
fn list_literal_of_texts(expr: &Expr) -> Option<String> {
    let Expr::Value(value) = expr else { return None };
    let SqlValue::SingleQuotedString(text) = &value.value else { return None };
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let elements: Vec<String> = if inner.trim().is_empty() {
        Vec::new()
    } else {
        inner.split(',').map(|element| quoted(element.trim())).collect()
    };
    Some(format!("make_array({})", elements.join(", ")))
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
        ) if names_the_sessions_user(&args[0]) => with(&texts[1..]),
        ("pg_get_expr", 3) => with(&texts[..2]),
        ("pg_get_constraintdef", 2) | ("pg_get_indexdef", 3) => with(&texts[..1]),
        // The lists of the node start at 1 and have one dimension: an empty list, or another dimension, has no
        // bounds.
        ("array_lower", 2) => parsed(&format!(
            "CASE WHEN ({1}) = 1 AND array_length({0}, 1) > 0 THEN 1 END",
            texts[0], texts[1]
        )),
        ("array_upper", 2) => parsed(&format!(
            "CASE WHEN ({1}) = 1 AND array_length({0}, 1) > 0 \
             THEN CAST(array_length({0}, 1) AS BIGINT) END",
            texts[0], texts[1]
        )),
        ("_pg_expandarray", 1) if names_information_schema(written) => {
            parsed(&format!("unnest(pg_expandarray({}))", texts[0]))
        }
        ("format", n) if n >= 1 => format_call(args),
        _ => None,
    }
}

/// Whether `arg` names the session's user (`current_user`, `session_user`, `current_role`; `user` is already
/// `current_user`): the node answers the privilege functions for that user only, so another user is not dropped.
fn names_the_sessions_user(arg: &FunctionArg) -> bool {
    let FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Function(function))) = arg else {
        return false;
    };
    matches!(function.args, FunctionArguments::None)
        && last_part(&function.name).is_some_and(|name| {
            matches!(name.as_str(), "current_user" | "session_user" | "current_role")
        })
}

/// Whether `name` is written alone or under `information_schema`.
fn names_information_schema(name: &ObjectName) -> bool {
    match name.0.len() {
        1 => true,
        2 => last_part(&ObjectName(vec![name.0[0].clone()])).as_deref() == Some(INFORMATION_SCHEMA),
        _ => false,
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
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn normalized(sql: &str) -> String {
        let mut statement = Parser::parse_sql(&Dialect, sql).unwrap().remove(0);
        normalize(&mut statement);
        statement.to_string()
    }

    /// The statement `sql` as the parser writes it back, to compare with what a rewrite gives.
    fn written(sql: &str) -> String {
        Parser::parse_sql(&Dialect, sql).unwrap().remove(0).to_string()
    }

    #[test]
    fn a_subscript_of_the_index_key_counts_from_one() {
        let sql =
            "SELECT 1 FROM pg_index i, pg_attribute ta WHERE ta.attnum = i.indkey[ia.attnum-1]";
        assert_eq!(
            normalized(sql),
            written(
                "SELECT 1 FROM pg_index i, pg_attribute ta WHERE ta.attnum = i.indkey[(ia.attnum - 1) + 1]"
            )
        );
        // Another list keeps its subscripts.
        let other = "SELECT conkey[1] FROM pg_constraint";
        assert_eq!(normalized(other), written(other));
    }

    #[test]
    fn the_odbc_primary_key_listing_reads_the_index_key_from_one() {
        let odbc = "select ta.attname, ia.attnum, ic.relname, n.nspname, tc.relname from \
              pg_catalog.pg_attribute ta, pg_catalog.pg_attribute ia, pg_catalog.pg_class tc, \
              pg_catalog.pg_index i, pg_catalog.pg_namespace n, pg_catalog.pg_class ic where \
              tc.relname = 'orders' AND n.nspname = 'shop' AND tc.oid = i.indrelid AND \
              n.oid = tc.relnamespace AND i.indisprimary = 't' AND ia.attrelid = i.indexrelid AND \
              ta.attrelid = i.indrelid AND ta.attnum = i.indkey[ia.attnum-1] AND (NOT ta.attisdropped) \
              AND (NOT ia.attisdropped) AND ic.oid = i.indexrelid order by ia.attnum";
        assert_eq!(
            normalized(odbc),
            written(
                &odbc
                    .replace("i.indkey[ia.attnum-1]", "i.indkey[(ia.attnum - 1) + 1]")
                    .replace("i.indisprimary = 't'", "i.indisprimary = true")
            )
        );
        // Written alone in a statement over `pg_index`.
        assert_eq!(
            normalized("SELECT indkey[0] FROM pg_catalog.pg_index"),
            written("SELECT indkey[(0) + 1] FROM pg_catalog.pg_index")
        );
    }

    #[test]
    fn a_text_beside_a_boolean_column_of_the_catalogue_is_the_boolean_it_spells() {
        assert_eq!(
            normalized(
                "SELECT 1 FROM pg_index i WHERE i.indisprimary = 't' AND 'F' <> indisunique"
            ),
            written(
                "SELECT 1 FROM pg_index i WHERE i.indisprimary = true AND false <> indisunique"
            )
        );
        // A text that spells no boolean, a text column and a collection's field keep their texts.
        for sql in [
            "SELECT 1 FROM pg_index i WHERE i.indisprimary = 'maybe'",
            "SELECT 1 FROM pg_class c WHERE c.relkind = 't'",
            "SELECT 1 FROM orders o WHERE o.indisprimary = 't'",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
    }

    #[test]
    fn a_written_list_beside_a_collections_field_named_like_a_catalogue_list_stays_text() {
        for sql in [
            "SELECT 1 FROM orders WHERE conkey = '{0}'",
            "SELECT 1 FROM orders o WHERE o.polroles = '{0}'",
            "SELECT 1 FROM orders o, pg_catalog.pg_policy p WHERE o.polroles = '{0}'",
            // The column of another catalogue table than the one the statement reads.
            "SELECT 1 FROM pg_catalog.pg_database d WHERE d.conkey = '{0}'",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
        assert_eq!(
            normalized("SELECT 1 FROM pg_catalog.pg_constraint WHERE conkey = '{1,2}'"),
            written("SELECT 1 FROM pg_catalog.pg_constraint WHERE conkey = make_array(1, 2)")
        );
    }

    #[test]
    fn a_field_named_user_after_a_dot_stays_a_field() {
        // The parser reads `user` alone as the function; after a dot, in an access chain, it is a field's name.
        let sql = "SELECT o.user[1], o.current_catalog[1] FROM orders o";
        assert_eq!(normalized(sql), written(sql));
        assert_eq!(normalized("SELECT user"), written("SELECT current_user"));
        assert_eq!(
            normalized("SELECT user FROM pg_catalog.pg_class"),
            written("SELECT current_user FROM pg_catalog.pg_class")
        );
    }

    #[test]
    fn user_alone_in_a_statement_over_a_collection_is_the_collections_field() {
        // As the planner reads a word without parentheses that names no function: the column of that name.
        for sql in ["SELECT user FROM t_with_user", "SELECT * FROM t WHERE user = 'foo'"] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
    }

    #[test]
    fn a_bare_catalogue_name_shadowed_by_a_collection_is_not_rewritten_as_the_catalogue() {
        let over = |sql: &str, shadowed: &[&str]| {
            let mut statement = Parser::parse_sql(&Dialect, sql).unwrap().remove(0);
            normalize_over(&mut statement, &|table| shadowed.contains(&table));
            statement.to_string()
        };
        // A collection `pg_index` / `pg_constraint` of the session's database: its own columns.
        for sql in [
            "SELECT i.indkey[0], indkey[1] FROM pg_index i",
            "SELECT 1 FROM pg_constraint c WHERE c.conkey = '{0}'",
        ] {
            assert_eq!(over(sql, &["pg_index", "pg_constraint"]), written(sql), "{sql}");
        }
        // Under `pg_catalog`, the catalogue's even beside such a collection.
        assert_eq!(
            over("SELECT i.indkey[0] FROM pg_catalog.pg_index i", &["pg_index"]),
            written("SELECT i.indkey[(0) + 1] FROM pg_catalog.pg_index i")
        );
        // Another shadowed name does not change the catalogue's.
        assert_eq!(
            over("SELECT i.indkey[0] FROM pg_index i", &["pg_constraint"]),
            written("SELECT i.indkey[(0) + 1] FROM pg_index i")
        );
    }

    #[test]
    fn the_shadowable_tables_are_the_bare_names_a_rewrite_reads_as_the_catalogues() {
        let tables =
            |sql: &str| shadowable_tables(&Parser::parse_sql(&Dialect, sql).unwrap().remove(0));
        // `pg_class` has boolean columns, which a text beside them is read as (`relhasindex = 't'`); a name under
        // `pg_catalog` is never a collection.
        assert_eq!(
            tables("SELECT 1 FROM pg_index i, pg_constraint c, pg_catalog.pg_policy p, pg_class r"),
            vec!["pg_class".to_owned(), "pg_constraint".to_owned(), "pg_index".to_owned()]
        );
        assert!(tables("SELECT 1 FROM orders").is_empty());
    }

    #[test]
    fn a_collections_indkey_field_keeps_its_subscripts() {
        for sql in [
            // A collection's array field named `indkey`, alone or qualified.
            "SELECT indkey[1] FROM orders",
            "SELECT o.indkey[1] FROM orders o",
            // Qualified by a collection's alias in a statement that also reads `pg_index`.
            "SELECT o.indkey[1] FROM orders o, pg_catalog.pg_index i",
            // A slice and two subscripts are not the one subscript the rewrite moves.
            "SELECT i.indkey[1:2] FROM pg_catalog.pg_index i",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
    }

    #[test]
    fn a_qualified_operator_and_a_collation_are_the_plain_operator() {
        let sql = "SELECT 1 FROM t WHERE c.relname OPERATOR(pg_catalog.~) '^(orders)$' COLLATE pg_catalog.default";
        assert_eq!(normalized(sql), written("SELECT 1 FROM t WHERE c.relname ~ '^(orders)$'"));
    }

    #[test]
    fn regclass_of_a_column_is_a_name_and_of_a_text_an_identifier() {
        assert_eq!(
            normalized("SELECT c.oid::pg_catalog.regclass"),
            written("SELECT regclass_name(c.oid)")
        );
        assert_eq!(
            normalized("SELECT 'pg_class'::regclass"),
            written("SELECT to_regclass('pg_class')")
        );
        assert_eq!(
            normalized("SELECT c.oid::pg_catalog.regclass::pg_catalog.text"),
            written("SELECT CAST(regclass_name(c.oid) AS TEXT)")
        );
    }

    #[test]
    fn the_privilege_functions_ask_for_the_sessions_user() {
        assert_eq!(
            normalized("SELECT pg_catalog.has_table_privilege(current_user, 't', 'delete')"),
            written("SELECT pg_catalog.has_table_privilege('t', 'delete')")
        );
    }

    #[test]
    fn a_privilege_function_for_another_user_is_not_answered_for_the_sessions() {
        let sql = "SELECT has_table_privilege('someone_else', 't', 'select')";
        assert_eq!(normalized(sql), written(sql));
        assert_eq!(
            normalized("SELECT has_schema_privilege(session_user, 's', 'usage')"),
            written("SELECT has_schema_privilege('s', 'usage')")
        );
    }

    #[test]
    fn the_bounds_of_a_list_are_those_of_its_only_dimension() {
        assert_eq!(
            normalized("SELECT array_lower(a, 1), array_upper(a, 2) FROM t"),
            written(
                "SELECT CASE WHEN (1) = 1 AND array_length(a, 1) > 0 THEN 1 END, \
                 CASE WHEN (2) = 1 AND array_length(a, 1) > 0 \
                 THEN CAST(array_length(a, 1) AS BIGINT) END FROM t"
            )
        );
    }

    #[test]
    fn format_is_the_concatenation_it_gives() {
        assert_eq!(
            normalized("SELECT FORMAT('\"%s\".\"%s\"', a, b)"),
            written(
                "SELECT ('\"' || COALESCE(CAST(a AS TEXT), '') || '\".\"' || COALESCE(CAST(b AS TEXT), '') || '\"')"
            )
        );
    }

    #[test]
    fn an_array_cast_to_the_catalogues_types_is_dropped_and_user_is_the_sessions_user() {
        assert_eq!(normalized("SELECT array[$1]::name[]"), written("SELECT ARRAY[$1]"));
        assert_eq!(normalized("SELECT a::regclass[] FROM t"), written("SELECT a FROM t"));
        assert_eq!(normalized("SELECT user"), written("SELECT current_user"));
    }

    #[test]
    fn a_cast_to_a_list_of_texts_stays_so_the_list_has_that_type() {
        // The original's array_reverse.slt: `[]::text[]` is a list of texts; without its cast it is a list of nulls.
        for kept in
            ["SELECT []::text[]", "SELECT array[$1]::text[]", "SELECT CAST(a AS VARCHAR[]) FROM t"]
        {
            assert_eq!(normalized(kept), written(kept));
        }
    }

    #[test]
    fn a_cast_to_a_list_of_numbers_converts_and_a_written_list_is_a_list() {
        // The cast converts the elements: dropping it would leave texts, or the text itself.
        let numbers = "SELECT CAST(a AS INT[]) FROM t";
        assert_eq!(normalized(numbers), written(numbers));
        assert_eq!(
            normalized("SELECT '{1,2}'::int[], '{a,b}'::text[]"),
            written("SELECT CAST(make_array('1', '2') AS INT[]), make_array('a', 'b')")
        );
    }

    #[test]
    fn a_set_returning_function_in_from_gives_rows_or_stays_for_the_planner_to_refuse() {
        assert_eq!(
            normalized("SELECT s FROM string_to_table('a,b', ',') AS s, range(1, 3) AS r"),
            written(
                "SELECT s FROM (SELECT unnest(string_to_array('a,b', ',')) AS s) AS s, \
                 (SELECT unnest(range(1, 3)) AS value) AS r"
            )
        );
        assert_eq!(
            normalized("SELECT i FROM generate_subscripts(l, 1) AS i"),
            written(
                "SELECT i FROM (SELECT unnest(generate_series(1, CASE WHEN (1) = 1 \
                 THEN COALESCE(array_length(l, 1), 0) ELSE 0 END)) AS i) AS i"
            )
        );
        let unexpanded = "SELECT * FROM regexp_split_to_table('a b', ' ') AS w";
        assert_eq!(normalized(unexpanded), written(unexpanded));
        // A scalar function in FROM is one row, as in the protocol.
        assert_eq!(
            normalized("SELECT v FROM upper('a') AS v"),
            written("SELECT v FROM (SELECT upper('a') AS v) AS v")
        );
    }

    #[test]
    fn a_function_in_from_keeps_its_column_alias_and_ordinality() {
        assert_eq!(
            normalized("SELECT n FROM generate_series(1, 2) AS g(n)"),
            written("SELECT n FROM (SELECT unnest(generate_series(1, 2)) AS n) AS g")
        );
        let ordinality = "SELECT * FROM generate_series(1, 2) WITH ORDINALITY AS g(n, o)";
        assert_eq!(normalized(ordinality), written(ordinality));
    }

    #[test]
    fn a_function_in_from_is_a_derived_table() {
        assert_eq!(
            normalized(
                "SELECT s[i] FROM generate_series(1, 2) AS i, string_to_array('a,b', ',') s"
            ),
            written(
                "SELECT s[i.value] FROM (SELECT unnest(generate_series(1, 2)) AS value) AS i, \
                 (SELECT string_to_array('a,b', ',') AS s) AS s"
            )
        );
    }

    #[test]
    fn a_series_in_from_names_its_column_value_unless_the_alias_names_it() {
        // As the reference's table functions: `value`, under the function's name or the table alias.
        assert_eq!(
            normalized("SELECT value FROM generate_series(1, 3)"),
            written(
                "SELECT value FROM (SELECT unnest(generate_series(1, 3)) AS value) AS generate_series"
            )
        );
        assert_eq!(
            normalized("SELECT t.value FROM range(3) AS t"),
            written("SELECT t.value FROM (SELECT unnest(range(3)) AS value) AS t")
        );
        // `AS t(v)` names the column.
        assert_eq!(
            normalized("SELECT v FROM generate_series(1, 3) AS t(v)"),
            written("SELECT v FROM (SELECT unnest(generate_series(1, 3)) AS v) AS t")
        );
        // A bare alias is the value, as the protocol reads it, and keeps its name as a column.
        assert_eq!(
            normalized("SELECT i, i + 1 FROM generate_series(1, 3) AS i"),
            written(
                "SELECT i.value AS i, i.value + 1 FROM \
                 (SELECT unnest(generate_series(1, 3)) AS value) AS i"
            )
        );
        // Beside a collection, whose own column `i` would come first, a bare `i` stays as written.
        assert_eq!(
            normalized("SELECT i FROM orders, generate_series(1, 3) AS i"),
            written("SELECT i FROM orders, (SELECT unnest(generate_series(1, 3)) AS value) AS i")
        );
    }

    #[test]
    fn a_series_in_from_is_a_derived_table_at_any_depth() {
        // In a derived table, as `CREATE TABLE ... AS SELECT ... FROM generate_series(...)` is read.
        assert_eq!(
            normalized("SELECT * FROM (SELECT v AS i FROM generate_series(0, 3) AS t(v))"),
            written(
                "SELECT * FROM (SELECT v AS i FROM \
                 (SELECT unnest(generate_series(0, 3)) AS v) AS t)"
            )
        );
        // In a common table expression, and in a derived table under it.
        assert_eq!(
            normalized(
                "WITH s AS (SELECT value FROM range(1, 4)) \
                 SELECT * FROM (SELECT value FROM generate_series(1, 2)), s"
            ),
            written(
                "WITH s AS (SELECT value FROM (SELECT unnest(range(1, 4)) AS value) AS range) \
                 SELECT * FROM (SELECT value FROM \
                 (SELECT unnest(generate_series(1, 2)) AS value) AS generate_series), s"
            )
        );
        // In a join between parentheses and in each branch of a set operation.
        assert_eq!(
            normalized(
                "SELECT 1 FROM (t JOIN range(2) AS r ON true) \
                 UNION ALL SELECT 2 FROM (SELECT value FROM range(1))"
            ),
            written(
                "SELECT 1 FROM (t JOIN (SELECT unnest(range(2)) AS value) AS r ON true) \
                 UNION ALL SELECT 2 FROM (SELECT value FROM \
                 (SELECT unnest(range(1)) AS value) AS range)"
            )
        );
        // A series nested this way is no table of the statement.
        let analysed = crate::statement::Analysed::parse_all(
            "SELECT * FROM (SELECT value FROM generate_series(1, 100))",
        )
        .unwrap();
        assert_eq!(analysed[0].tables("shop").unwrap(), Vec::new());
    }

    #[test]
    fn the_query_of_an_explain_is_normalized_as_the_query_alone() {
        // array_has.slt explains a query whose common table expression reads a series.
        let query =
            "WITH test AS (SELECT i FROM generate_series(1, 10) AS t(i)) SELECT count(*) FROM test";
        assert_eq!(
            normalized(&format!("EXPLAIN {query}")),
            format!("EXPLAIN {}", normalized(query))
        );
        let analysed = crate::statement::Analysed::parse_all(&format!("EXPLAIN {query}")).unwrap();
        assert_eq!(analysed[0].tables("shop").unwrap(), Vec::new());
    }

    #[test]
    fn a_set_that_reads_no_table_is_a_scalar_list_and_a_sort_by_it_a_hidden_column() {
        assert_eq!(
            normalized(
                "SELECT 1 FROM t WHERE CASE WHEN x IN (SELECT trim(s[i]) FROM generate_series(1, 2) AS i, \
                 string_to_array('a,b', ',') s) THEN true END"
            ),
            written(
                "SELECT 1 FROM t WHERE CASE WHEN (CASE \
                 WHEN (SELECT count(*) FROM (SELECT unnest(generate_series(1, 2)) AS value) AS i, \
                 (SELECT string_to_array('a,b', ',') AS s) AS s) = 0 THEN false \
                 WHEN (x) IS NULL THEN NULL \
                 WHEN array_has((SELECT array_agg(trim(s[i.value])) FROM \
                 (SELECT unnest(generate_series(1, 2)) AS value) AS i, \
                 (SELECT string_to_array('a,b', ',') AS s) AS s), x) THEN true \
                 WHEN (SELECT count(*) - count(trim(s[i.value])) FROM \
                 (SELECT unnest(generate_series(1, 2)) AS value) AS i, \
                 (SELECT string_to_array('a,b', ',') AS s) AS s) > 0 THEN NULL \
                 ELSE false END) THEN true END"
            )
        );
        assert_eq!(
            normalized("SELECT a AS \"table\" FROM t ORDER BY (SELECT 1) DESC, 1"),
            written(
                "SELECT \"table\" FROM (SELECT a AS \"table\", (SELECT 1) AS __sort1 FROM t) AS __sorted \
                 ORDER BY __sort1 DESC, \"table\""
            )
        );
    }

    #[test]
    fn a_subquery_over_a_table_without_rows_is_null() {
        assert_eq!(
            normalized(
                "SELECT a.attname, (SELECT d.adbin FROM pg_catalog.pg_attrdef d WHERE d.adrelid = a.attrelid) FROM pg_attribute a"
            ),
            written("SELECT a.attname, CAST(NULL AS TEXT) FROM pg_attribute a")
        );
        assert_eq!(
            normalized(
                "SELECT p.polname, array(SELECT rolname FROM pg_roles WHERE oid = ANY(p.polroles)) FROM pg_catalog.pg_policy p"
            ),
            written("SELECT p.polname, CAST(NULL AS TEXT) FROM pg_catalog.pg_policy p")
        );
    }

    #[test]
    fn a_constant_not_in_set_keeps_the_three_values_of_not_in() {
        // Over no rows `x NOT IN (...)` is true (array_agg would be NULL); with a NULL in the set and `x` not in it,
        // NULL; for a NULL `x`, NULL. The CASE says each before array_has is asked.
        let got = normalized(
            "SELECT 1 FROM t WHERE a OR b NOT IN (SELECT s FROM \
             (SELECT unnest(generate_series(1, 0)) AS s) AS s)",
        );
        let set = "FROM (SELECT unnest(generate_series(1, 0)) AS s) AS s";
        assert_eq!(
            got,
            written(&format!(
                "SELECT 1 FROM t WHERE a OR NOT (CASE WHEN (SELECT count(*) {set}) = 0 THEN false \
                 WHEN (b) IS NULL THEN NULL WHEN array_has((SELECT array_agg(s) {set}), b) THEN true \
                 WHEN (SELECT count(*) - count(s) {set}) > 0 THEN NULL ELSE false END)"
            ))
        );
    }

    #[test]
    fn a_rewrite_that_would_drop_a_clause_leaves_the_statement_as_it_is() {
        // `array(...)` with DISTINCT, grouping or LIMIT: array_agg would take every row.
        for sql in [
            "SELECT array(SELECT DISTINCT a FROM t)",
            "SELECT array(SELECT a FROM t GROUP BY a)",
            "SELECT array(SELECT a FROM t ORDER BY a LIMIT 3)",
            "SELECT array(SELECT a FROM t ORDER BY a FETCH FIRST 3 ROWS ONLY)",
            "SELECT array(WITH w AS (SELECT 1 AS a) SELECT a FROM w)",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
        // A sort by a subquery: FETCH FIRST and QUALIFY would be lost in the wrapping select.
        for sql in [
            "SELECT a AS x FROM t ORDER BY (SELECT 1) FETCH FIRST 1 ROWS ONLY",
            "SELECT a AS x FROM t QUALIFY row_number() OVER (ORDER BY a) = 1 ORDER BY (SELECT 1)",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
        // A set that reads no table, grouped: the grouping would be lost in array_agg.
        let grouped = "SELECT 1 FROM t WHERE CASE WHEN x IN (SELECT s FROM \
                       (SELECT unnest(generate_series(1, 2)) AS s) AS s GROUP BY s HAVING count(*) > 1) \
                       THEN true END";
        assert_eq!(normalized(grouped), written(grouped));
    }

    #[test]
    fn an_aggregate_or_an_outer_join_over_an_empty_catalogue_table_keeps_its_subqueries() {
        // Over no rows, an aggregate still gives one row: `count(*)` is 0, not NULL.
        let scalar = "SELECT a.k, (SELECT count(*) FROM pg_catalog.pg_inherits i WHERE i.inhrelid = a.k) FROM a";
        assert_eq!(normalized(scalar), written(scalar));
        let outer = "SELECT count(*), (SELECT max(x) FROM t) FROM pg_catalog.pg_policy p";
        assert_eq!(normalized(outer), written(outer));
        let filtered =
            "SELECT (SELECT max(v) FILTER (WHERE v > 0) FROM pg_catalog.pg_enum e) FROM a";
        assert_eq!(normalized(filtered), written(filtered));
        // A right or full join brings the rows of the other table.
        let right = "SELECT (SELECT 1 FROM t WHERE t.k = a.k) FROM pg_catalog.pg_policy p RIGHT JOIN a ON p.k = a.k";
        assert_eq!(normalized(right), written(right));
        let full = "SELECT (SELECT 1 FROM t WHERE t.k = a.k) FROM pg_catalog.pg_policy p FULL JOIN a ON p.k = a.k";
        assert_eq!(normalized(full), written(full));
        // An aggregate inside the subquery does not make the outer statement give a row.
        assert_eq!(
            normalized("SELECT (SELECT count(*) FROM t) FROM pg_catalog.pg_policy p"),
            written("SELECT CAST(NULL AS TEXT) FROM pg_catalog.pg_policy p")
        );
    }

    #[test]
    fn a_table_named_like_an_empty_catalogue_table_without_its_schema_keeps_its_subqueries() {
        // Written alone, `pg_policy` is first the session database's own collection, which may have rows: over such
        // a collection the statement keeps its subqueries.
        let over = |sql: &str, collection: &str| {
            let mut statement = Parser::parse_sql(&Dialect, sql).unwrap().remove(0);
            assert_eq!(shadowable_tables(&statement), [collection.to_owned()], "{sql}");
            normalize_over(&mut statement, &|table| table == collection);
            statement.to_string()
        };
        let sql = "SELECT p.a, (SELECT max(x) FROM t WHERE t.k = p.k) FROM pg_policy p";
        assert_eq!(over(sql, "pg_policy"), written(sql));
        let scalar = "SELECT (SELECT d.v FROM pg_attrdef d WHERE d.k = a.k) FROM a";
        assert_eq!(over(scalar, "pg_attrdef"), written(scalar));
        // Without the collection, the name is the catalogue's, which has no rows (the .NET driver's types).
        assert_eq!(
            normalized("SELECT (SELECT rngtypid FROM pg_range WHERE rngmultitypid = t.oid) FROM t"),
            written("SELECT CAST(NULL AS TEXT) FROM t")
        );
    }

    #[test]
    fn an_array_of_a_subquery_with_any_other_clause_is_left_as_written() {
        for sql in [
            "SELECT array(SELECT /*+ hint */ a FROM t)",
            "SELECT array(SELECT TOP 1 a FROM t)",
            "SELECT array(SELECT a INTO x FROM t)",
            "SELECT array(SELECT a FROM t LATERAL VIEW explode(b) v AS c)",
            "SELECT array(SELECT a FROM t PREWHERE a > 1)",
            "SELECT array(SELECT a FROM t CONNECT BY a = b)",
            "SELECT array(SELECT a FROM t CLUSTER BY a)",
            "SELECT array(SELECT a FROM t DISTRIBUTE BY a)",
            "SELECT array(SELECT a FROM t SORT BY a)",
            "SELECT array(SELECT a FROM t WINDOW w AS (ORDER BY a))",
            "SELECT array(SELECT a FROM t FOR UPDATE)",
            "SELECT array(SELECT a FROM t FOR BROWSE)",
            "SELECT array(SELECT a FROM t SETTINGS max_threads = 1)",
            "SELECT array(SELECT a FROM t FORMAT JSON)",
            // A set operation, or more than one column.
            "SELECT array(SELECT a FROM t UNION SELECT b FROM u)",
            "SELECT array(SELECT a, b FROM t)",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
    }

    #[test]
    fn a_constant_set_with_a_join_is_computed_once_and_one_with_order_or_limit_is_left() {
        let joined = normalized(
            "SELECT 1 FROM t WHERE CASE WHEN x IN (SELECT s FROM (SELECT 1 AS s) AS a \
             JOIN (SELECT 2 AS z) AS b ON true) THEN true END",
        );
        assert!(joined.contains("array_has"), "{joined}");
        for sql in [
            "SELECT 1 FROM t WHERE CASE WHEN x IN (SELECT s FROM (SELECT 1 AS s) AS a ORDER BY s) THEN true END",
            "SELECT 1 FROM t WHERE CASE WHEN x IN (SELECT s FROM (SELECT 1 AS s) AS a LIMIT 1) THEN true END",
            "SELECT 1 FROM t WHERE CASE WHEN x IN (SELECT s FROM (SELECT 1 AS s) AS a \
             FETCH FIRST 1 ROWS ONLY) THEN true END",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
    }

    #[test]
    fn a_sort_by_a_subquery_and_a_named_column_or_over_a_union() {
        assert_eq!(
            normalized("SELECT a AS x FROM t ORDER BY (SELECT 1), x"),
            written(
                "SELECT x FROM (SELECT a AS x, (SELECT 1) AS __sort1 FROM t) AS __sorted \
                 ORDER BY __sort1, x"
            )
        );
        // Its limit stays on the sorted query.
        assert_eq!(
            normalized("SELECT a AS x FROM t ORDER BY (SELECT 1) LIMIT 5"),
            written(
                "SELECT x FROM (SELECT a AS x, (SELECT 1) AS __sort1 FROM t) AS __sorted \
                 ORDER BY __sort1 LIMIT 5"
            )
        );
        let union = "SELECT a FROM t UNION SELECT b FROM u ORDER BY (SELECT 1)";
        assert_eq!(normalized(union), written(union));
    }

    #[test]
    fn over_an_empty_catalogue_table_a_window_is_no_aggregate_and_an_ordered_set_one_is() {
        assert_eq!(
            normalized("SELECT (SELECT 1), count(*) OVER () FROM pg_catalog.pg_policy p"),
            written("SELECT CAST(NULL AS TEXT), count(*) OVER () FROM pg_catalog.pg_policy p")
        );
        for sql in [
            "SELECT (SELECT 1), percentile_cont(0.5) WITHIN GROUP (ORDER BY x) FROM pg_catalog.pg_policy p",
            "SELECT (SELECT 1) FROM pg_catalog.pg_policy p HAVING true",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
    }

    #[test]
    fn a_function_joined_in_from_is_a_derived_table() {
        assert_eq!(
            normalized("SELECT 1 FROM t JOIN generate_series(1, 2) AS g ON true"),
            written(
                "SELECT 1 FROM t JOIN (SELECT unnest(generate_series(1, 2)) AS value) AS g ON true"
            )
        );
    }

    #[test]
    fn what_spells_no_boolean_or_list_beside_a_catalogue_column_stays_as_written() {
        for sql in [
            // Beside a boolean column: another column and a boolean already.
            "SELECT 1 FROM pg_index i WHERE i.indisprimary = i.indisunique",
            "SELECT 1 FROM pg_index i WHERE i.indisprimary = true",
            // Beside a list column: a number.
            "SELECT 1 FROM pg_catalog.pg_constraint WHERE conkey = 5",
            // A function over a subquery other than `array`.
            "SELECT exists_in((SELECT 1))",
            // `format` without arguments, or whose text is not a literal text.
            "SELECT format()",
            "SELECT format(1, a) FROM t",
        ] {
            assert_eq!(normalized(sql), written(sql), "{sql}");
        }
        // An empty written list is the empty list.
        assert_eq!(
            normalized("SELECT 1 FROM pg_catalog.pg_constraint WHERE conkey = '{}'"),
            written("SELECT 1 FROM pg_catalog.pg_constraint WHERE conkey = make_array()")
        );
        // An empty template gives the empty text.
        assert_eq!(normalized("SELECT format('')"), written("SELECT ('')"));
    }

    #[test]
    fn a_cast_to_a_list_of_texts_of_an_empty_written_list_or_a_number_and_an_unqualified_type() {
        assert_eq!(normalized("SELECT '{}'::text[]"), written("SELECT make_array()"));
        assert_eq!(normalized("SELECT 5::text[]"), written("SELECT 5::text[]"));
        // A quoted name of the protocol's types without its schema is a type of that name, which the planner plans
        // or refuses; under `pg_catalog` it is the protocol's.
        let unqualified = "SELECT a::\"int4\" FROM t";
        assert_eq!(normalized(unqualified), written(unqualified));
        assert_eq!(
            normalized("SELECT a::pg_catalog.int4 FROM t"),
            written("SELECT CAST(a AS INT) FROM t")
        );
    }

    #[test]
    fn the_other_forms_become_the_nodes_functions() {
        assert_eq!(
            normalized("SELECT address #>> ARRAY['city'], CAST(address AS TEXT) FROM orders"),
            written(
                "SELECT json_path_text(address, ARRAY['city']), CAST(address AS TEXT) FROM orders"
            )
        );
        assert_eq!(
            normalized("SELECT 1 FROM pg_policy p WHERE p.polroles = '{0}'"),
            written("SELECT 1 FROM pg_policy p WHERE p.polroles = make_array(0)")
        );
        assert_eq!(
            normalized(
                "SELECT (information_schema._pg_expandarray(c.conkey)).n FROM pg_constraint c"
            ),
            written("SELECT (unnest(pg_expandarray(c.conkey)))['n'] FROM pg_constraint c")
        );
        // The field of a composite value after any expression; a column's qualified name keeps its dots.
        assert_eq!(
            normalized(
                "SELECT r.k FROM (SELECT 1 AS k) r WHERE (r.KEYS).x = r.a.b AND (r.s).\"Y\" = 1"
            ),
            written(
                "SELECT r.k FROM (SELECT 1 AS k) r WHERE (r.KEYS)['x'] = r.a.b AND (r.s)['Y'] = 1"
            )
        );
        assert_eq!(
            normalized("SELECT array(SELECT rolname FROM pg_roles WHERE oid = 10 ORDER BY 1)"),
            written(
                "SELECT COALESCE((SELECT array_agg(rolname ORDER BY rolname) FROM pg_roles \
                 WHERE oid = 10), make_array())"
            )
        );
    }
}
