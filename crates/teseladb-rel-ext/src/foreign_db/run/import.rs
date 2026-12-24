//! `IMPORT FOREIGN SCHEMA`, and the tables that are left empty in the other server.

use std::rc::Rc;

use teseladb_rel_catalog::foreign::{mapping, server, table};
use teseladb_rel_core::ids::{pg_attribute, pg_class};
use teseladb_rel_core::quote::{quote_identifier, quote_literal};
use teseladb_rel_core::remote::Tuples;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{DropBehavior, ImportForeignSchemaStmt, ImportForeignSchemaType, Node};

use super::super::connection::connection;
use super::super::deparse;
use super::super::options::boolean;
use super::sample::text;

/// The options of the statement.
struct Asked {
    collate: bool,
    default: bool,
    generated: bool,
    not_null: bool,
}

fn asked(options: &[Node]) -> SqlResult<Asked> {
    let mut asked = Asked { collate: true, default: false, generated: true, not_null: true };
    for option in options {
        let Node::DefElem(option) = option else { continue };
        let name = option.defname.as_deref().unwrap_or_default();
        let place = match name {
            "import_collate" => &mut asked.collate,
            "import_default" => &mut asked.default,
            "import_generated" => &mut asked.generated,
            "import_not_null" => &mut asked.not_null,
            _ => {
                let message = format!("invalid option \"{name}\"");
                return Err(SqlError::new(states::FDW_INVALID_OPTION_NAME, message));
            }
        };
        // The grammar only takes texts here.
        let value = match &option.arg {
            Some(Node::String(text)) => Some(text.as_str()),
            _ => None,
        };
        *place = boolean(name, value)?;
    }
    Ok(asked)
}

/// The statement that asks for the columns of the tables of a schema.
fn columns_sql(
    stmt: &ImportForeignSchemaStmt,
    schema: &str,
    version: i32,
    collate: bool,
) -> String {
    const HAS_GENERATED: i32 = 120_000;
    const HAS_PARTITIONS: i32 = 100_000;
    let mut sql = "SELECT relname, attname, format_type(atttypid, atttypmod), attnotnull, \
                   pg_get_expr(adbin, adrelid), "
        .to_owned();
    sql.push_str(if version >= HAS_GENERATED { "attgenerated, " } else { "NULL, " });
    sql.push_str(if collate { "collname, collnsp.nspname " } else { "NULL, NULL " });
    sql.push_str(
        "FROM pg_class c JOIN pg_namespace n ON relnamespace = n.oid \
         LEFT JOIN pg_attribute a ON attrelid = c.oid AND attnum > 0 AND NOT attisdropped \
         LEFT JOIN pg_attrdef ad ON adrelid = c.oid AND adnum = attnum ",
    );
    if collate {
        sql.push_str(
            "LEFT JOIN pg_collation coll ON coll.oid = attcollation \
             LEFT JOIN pg_namespace collnsp ON collnsp.oid = collnamespace ",
        );
    }
    let kinds = [
        pg_class::RELKIND_RELATION,
        pg_class::RELKIND_VIEW,
        pg_class::RELKIND_FOREIGN_TABLE,
        pg_class::RELKIND_MATVIEW,
        pg_class::RELKIND_PARTITIONED_TABLE,
    ];
    let kinds = kinds.map(|kind| format!("'{}'", char::from(kind))).join(",");
    let schema = quote_literal(schema);
    sql.push_str(&format!("WHERE c.relkind IN ({kinds}) AND n.nspname = {schema}"));
    let names_them = stmt.list_type == ImportForeignSchemaType::FdwImportSchemaLimitTo;
    // A partition is only taken when it is named.
    if version >= HAS_PARTITIONS && !names_them {
        sql.push_str(" AND NOT c.relispartition");
    }
    if stmt.list_type != ImportForeignSchemaType::FdwImportSchemaAll {
        let names = stmt.table_list.iter().filter_map(|node| match node {
            Node::RangeVar(name) => name.relname.as_deref().map(quote_literal),
            _ => None,
        });
        let not = if names_them { "" } else { "NOT " };
        let names = names.collect::<Vec<_>>().join(", ");
        sql.push_str(&format!(" AND c.relname {not}IN ({names})"));
    }
    sql.push_str(" ORDER BY c.relname, a.attnum");
    sql
}

/// The definition of the column that a row of that statement says; `None` when its table has none.
fn definition(s: &Session, tuples: &Tuples, row: usize, asked: &Asked) -> Option<String> {
    let of = |column: usize| text(tuples, row, column);
    let name = of(1)?;
    let mut column = format!(
        "  {} {} OPTIONS (column_name {})",
        quote_identifier(s, name),
        of(2).unwrap_or_default(),
        quote_literal(name)
    );
    if asked.collate
        && let (Some(collation), Some(schema)) = (of(6), of(7))
    {
        let (schema, collation) = (quote_identifier(s, schema), quote_identifier(s, collation));
        column.push_str(&format!(" COLLATE {schema}.{collation}"));
    }
    let generated = of(5).and_then(|kind| kind.bytes().next());
    if let Some(value) = of(4) {
        if asked.default && generated.is_none() {
            column.push_str(&format!(" DEFAULT {value}"));
        }
        if asked.generated && generated == Some(pg_attribute::ATTRIBUTE_GENERATED_STORED) {
            column.push_str(&format!(" GENERATED ALWAYS AS ({value}) STORED"));
        }
    }
    if asked.not_null && of(3).is_some_and(|value| value.starts_with('t')) {
        column.push_str(" NOT NULL");
    }
    Some(column)
}

/// `ImportForeignSchema`
pub fn import_schema(
    s: &mut Session,
    stmt: &ImportForeignSchemaStmt,
    of: Oid,
) -> SqlResult<Vec<String>> {
    const HAS_COLLATIONS: i32 = 90_100;
    let mut asked = asked(&stmt.options)?;
    let server = server(s, of)?;
    let user = s.user;
    let user = mapping(s, user, of)?;
    let link = connection(s, &user, false)?;
    let version = link.version();
    asked.collate &= version >= HAS_COLLATIONS;
    let schema = stmt.remote_schema.as_deref().unwrap_or_default();
    let written = quote_literal(schema);
    let sql = format!("SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = {written}");
    if link.rows(s, &sql)?.rows.len() != 1 {
        let name = &server.name;
        let message = format!("schema \"{schema}\" is not present on foreign server \"{name}\"");
        return Err(SqlError::new(states::FDW_SCHEMA_NOT_FOUND, message));
    }
    let tuples = link.rows(s, &columns_sql(stmt, schema, version, asked.collate))?;
    let server = quote_identifier(s, &server.name);
    let mut commands = Vec::new();
    let mut row = 0;
    while let Some(name) = text(&tuples, row, 0) {
        let mut columns = Vec::new();
        while text(&tuples, row, 0) == Some(name) {
            columns.extend(definition(s, &tuples, row, &asked));
            row += 1;
        }
        // The names there are given for the table not to lose them when it is given another here.
        commands.push(format!(
            "CREATE FOREIGN TABLE {} (\n{}\n) SERVER {server}\nOPTIONS (schema_name {written}, table_name {});",
            quote_identifier(s, name),
            columns.join(",\n"),
            quote_literal(name)
        ));
    }
    Ok(commands)
}

/// Whether the options let a table be left empty: those of the table are over those of its server.
fn lets(options: &[(String, String)], otherwise: bool) -> SqlResult<bool> {
    let given = options.iter().find(|(name, _)| name == "truncatable");
    given.map_or(Ok(otherwise), |(name, value)| boolean(name, Some(value)))
}

/// `ExecForeignTruncate`: all the tables are of one server.
pub fn leave_empty(
    s: &mut Session,
    tables: &[Rc<Relation>],
    behavior: DropBehavior,
    restarts: bool,
) -> SqlResult<()> {
    let Some(first) = tables.first() else { return Ok(()) };
    let of = table(s, first.oid)?.server;
    let of_server = lets(&server(s, of)?.options, true)?;
    for relation in tables {
        if !lets(&table(s, relation.oid)?.options, of_server)? {
            let message = format!("foreign table \"{}\" does not allow truncates", relation.name);
            return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
        }
    }
    let user = s.user;
    let user = mapping(s, user, of)?;
    let link = connection(s, &user, false)?;
    let tables: Vec<&Relation> = tables.iter().map(Rc::as_ref).collect();
    let sql = deparse::truncate(s, &tables, behavior, restarts)?;
    link.command(s, &sql)
}
