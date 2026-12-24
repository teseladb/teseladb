//! Tables, queries, schemas and the database written as documents, by sections 9.10 to 9.17 of SQL/XML.

use std::rc::Rc;

use teseladb_rel_core::ids::{pg_class, pg_database, pg_namespace};
use teseladb_rel_core::row::{Row, TupleDesc};
use teseladb_rel_core::services::SpiResult;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, functions as f, states,
};

use super::names::to_xml;
use super::schema::{of_database, of_schema, of_table};
use super::values::text_of;

pub(super) fn register(table: &mut FnTable) {
    table.add(&[
        ("table_to_xml", |s, call| {
            let shape = Shape::of(call, 1)?;
            text(table_rows(s, call.arg_oid(0)?, None, &shape, true))
        }),
        ("query_to_xml", |s, call| {
            let shape = Shape::of(call, 1)?;
            text(query(s, call.arg_str(0)?, None, None, &shape, true))
        }),
        ("cursor_to_xml", cursor),
        ("table_to_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            text(schema_of_relation(s, call.arg_oid(0)?, &shape))
        }),
        ("query_to_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            text(schema_of_query(s, call.arg_str(0)?, &shape))
        }),
        ("cursor_to_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            let name = call.arg_str(0)?;
            need_cursor(s, name)?;
            let desc = s.spi().fetch(s, name, 0)?.desc;
            text(of_table(s, &desc, None, &shape))
        }),
        ("table_to_xml_and_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            let relation = call.arg_oid(0)?;
            let schema = schema_of_relation(s, relation, &shape)?;
            text(table_rows(s, relation, Some(&schema), &shape, true))
        }),
        ("query_to_xml_and_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            let query_text = call.arg_str(0)?;
            let schema = schema_of_query(s, query_text, &shape)?;
            text(query(s, query_text, None, Some(&schema), &shape, true))
        }),
        ("schema_to_xml", |s, call| {
            let shape = Shape::of(call, 1)?;
            let schema = schema_named(s, call.arg_str(0)?)?;
            text(schema_rows(s, schema, None, &shape, true))
        }),
        ("schema_to_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            text(schema_of_schema(s, call.arg_str(0)?, &shape))
        }),
        ("schema_to_xml_and_xmlschema", |s, call| {
            let shape = Shape::of(call, 1)?;
            let name = call.arg_str(0)?;
            let schema = schema_named(s, name)?;
            let described = schema_of_schema(s, name, &shape)?;
            text(schema_rows(s, schema, Some(&described), &shape, true))
        }),
        ("database_to_xml", |s, call| {
            let shape = Shape::of(call, 0)?;
            text(database_rows(s, None, &shape))
        }),
        ("database_to_xmlschema", |s, call| {
            let shape = Shape::of(call, 0)?;
            text(schema_of_database(s, &shape))
        }),
        ("database_to_xml_and_xmlschema", |s, call| {
            let shape = Shape::of(call, 0)?;
            let schema = schema_of_database(s, &shape)?;
            text(database_rows(s, Some(&schema), &shape))
        }),
    ]);
}

/// What every one of these functions is asked: whether the nulls are written, whether each row is an element apart instead
/// of one inside of the table, and the namespace of the document.
pub(super) struct Shape {
    pub nulls: bool,
    pub is_forest: bool,
    pub space: String,
}

impl Shape {
    fn of(call: &FnCall<'_>, first: usize) -> SqlResult<Shape> {
        Ok(Shape {
            nulls: call.arg_bool(first)?,
            is_forest: call.arg_bool(first + 1)?,
            space: call.arg_str(first + 2)?.to_owned(),
        })
    }
}

fn text(text: SqlResult<String>) -> SqlResult<Option<Datum>> {
    text.map(|text| Some(text.into_bytes().into()))
}

/// The relations with rows, by their kinds.
const KINDS: &str = "'r','m','v'";

const SCHEMAS: &str = "SELECT oid FROM pg_catalog.pg_namespace WHERE pg_catalog.has_schema_privilege (oid, 'USAGE') AND NOT (nspname ~ '^pg_' OR nspname = 'information_schema')";

fn oids(s: &mut Session, text: &str) -> SqlResult<Vec<Oid>> {
    let rows = select(s, text)?.rows;
    rows.iter().filter_map(|row| row.get(1)).map(Datum::as_oid).collect()
}

fn tables_of(s: &mut Session, schema: Oid) -> SqlResult<Vec<Oid>> {
    oids(
        s,
        &format!(
            "SELECT oid FROM pg_catalog.pg_class WHERE relnamespace = {schema} AND relkind IN ({KINDS}) AND pg_catalog.has_table_privilege (oid, 'SELECT') ORDER BY relname;"
        ),
    )
}

fn schemas(s: &mut Session) -> SqlResult<Vec<Oid>> {
    oids(s, &format!("{SCHEMAS} ORDER BY nspname;"))
}

/// Runs a query that has to give rows.
fn select(s: &mut Session, text: &str) -> SqlResult<SpiResult> {
    let spi = s.spi();
    let plan = spi.prepare(s, text, &[])?;
    let result = spi.execute(s, &plan, &[], true, 0)?;
    if result.tag.split(' ').next() != Some("SELECT") {
        return Err(SqlError::new(states::DATA_EXCEPTION, "invalid query"));
    }
    Ok(result)
}

pub(super) fn database_name(s: &mut Session) -> SqlResult<Option<String>> {
    let row = s.lookup(CacheId::Databaseoid, &[s.database.into()])?;
    row.map(|row| Ok(row.str(pg_database::DATNAME)?.to_owned())).transpose()
}

/// The name of a schema, which can be gone since it was found.
pub(super) fn schema_name(s: &mut Session, schema: Oid) -> SqlResult<Option<String>> {
    let row = s.lookup(CacheId::Namespaceoid, &[schema.into()])?;
    row.map(|row| Ok(row.str(pg_namespace::NSPNAME)?.to_owned())).transpose()
}

pub(super) fn need_schema_name(s: &mut Session, schema: Oid) -> SqlResult<String> {
    schema_name(s, schema)?.ok_or_else(|| {
        let message = format!("schema with OID {schema} does not exist");
        SqlError::new(states::UNDEFINED_SCHEMA, message)
    })
}

/// The schema of a name, which the role has to be able to use.
fn schema_named(s: &mut Session, name: &str) -> SqlResult<Oid> {
    if name == "pg_temp" {
        let own = s.call(f::F_PG_MY_TEMP_SCHEMA, Oid::INVALID, &[])?;
        if let Some(own) = own.map(|own| own.as_oid()).transpose()?.filter(|own| own.is_valid()) {
            return Ok(own);
        }
    }
    let Some(row) = s.lookup(CacheId::Namespacename, &[name.into()])? else {
        let message = format!("schema \"{name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_SCHEMA, message));
    };
    let schema = row.oid(pg_namespace::OID)?;
    let args = [Some(schema.into()), Some("USAGE".into())];
    let can_use = s.call(f::F_HAS_SCHEMA_PRIVILEGE_OID_TEXT, Oid::INVALID, &args)?;
    if !can_use.is_some_and(|can| can.as_bool().unwrap_or(false)) {
        let message = format!("permission denied for schema {name}");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    Ok(schema)
}

/// The start of the element that has all the others. Only the first one of a document says the namespaces.
fn start(out: &mut String, name: &str, schema: Option<&str>, shape: &Shape, is_top: bool) {
    out.push_str(&format!("<{name}"));
    if is_top {
        out.push_str(" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"");
        if !shape.space.is_empty() {
            out.push_str(&format!(" xmlns=\"{}\"", shape.space));
        }
    }
    if schema.is_some() {
        if shape.space.is_empty() {
            out.push_str(" xsi:noNamespaceSchemaLocation=\"#\"");
        } else {
            out.push_str(&format!(" xsi:schemaLocation=\"{} #\"", shape.space));
        }
    }
    out.push_str(">\n");
}

fn row_element(
    s: &mut Session,
    out: &mut String,
    desc: &TupleDesc,
    row: &Row,
    table: Option<&str>,
    shape: &Shape,
    is_top: bool,
) -> SqlResult<()> {
    let name = table.unwrap_or("row");
    if shape.is_forest {
        start(out, name, None, shape, is_top);
    } else {
        out.push_str("<row>\n");
    }
    for (n, column) in desc.attributes.iter().enumerate() {
        let name = to_xml(&column.name, true, false);
        match row.0.get(n).and_then(Option::as_ref) {
            Some(value) => {
                let text = text_of(s, value, column.type_oid, true)?;
                out.push_str(&format!("  <{name}>{text}</{name}>\n"));
            }
            None if shape.nulls => out.push_str(&format!("  <{name} xsi:nil=\"true\"/>\n")),
            None => {}
        }
    }
    let name = if shape.is_forest { name } else { "row" };
    out.push_str(&format!("</{name}>\n\n"));
    Ok(())
}

/// The rows of a query, which can be those of a table.
fn query(
    s: &mut Session,
    text: &str,
    table: Option<&str>,
    schema: Option<&str>,
    shape: &Shape,
    is_top: bool,
) -> SqlResult<String> {
    let table = table.map(|name| to_xml(name, true, false));
    let name = table.as_deref().unwrap_or("table");
    let result = select(s, text)?;
    let mut out = String::new();
    if !shape.is_forest {
        start(&mut out, name, schema, shape, is_top);
        out.push('\n');
    }
    if let Some(schema) = schema {
        out.push_str(&format!("{schema}\n\n"));
    }
    for row in &result.rows {
        row_element(s, &mut out, &result.desc, row, table.as_deref(), shape, is_top)?;
    }
    if !shape.is_forest {
        out.push_str(&format!("</{name}>\n"));
    }
    Ok(out)
}

pub(super) fn relation_name(s: &mut Session, relation: Oid) -> SqlResult<Option<String>> {
    let row = s.lookup(CacheId::Reloid, &[relation.into()])?;
    row.map(|row| Ok(row.str(pg_class::RELNAME)?.to_owned())).transpose()
}

fn table_rows(
    s: &mut Session,
    relation: Oid,
    schema: Option<&str>,
    shape: &Shape,
    is_top: bool,
) -> SqlResult<String> {
    let whole = s.call(f::F_REGCLASSOUT, Oid::INVALID, &[Some(relation.into())])?;
    let whole = whole.ok_or_else(|| SqlError::internal("regclassout returned NULL"))?;
    let name = relation_name(s, relation)?;
    let text = format!("SELECT * FROM {}", whole.as_str()?);
    query(s, &text, name.as_deref(), schema, shape, is_top)
}

fn need_cursor(s: &mut Session, name: &str) -> SqlResult<()> {
    if s.spi().is_open(s, name)? {
        return Ok(());
    }
    Err(SqlError::new(states::UNDEFINED_CURSOR, format!("cursor \"{name}\" does not exist")))
}

fn cursor(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (name, count) = (call.arg_str(0)?, call.arg_i32(1)?);
    let shape = Shape::of(call, 2)?;
    let mut out = String::new();
    if !shape.is_forest {
        start(&mut out, "table", None, &shape, true);
        out.push('\n');
    }
    need_cursor(s, name)?;
    let result = s.spi().fetch(s, name, i64::from(count))?;
    for row in &result.rows {
        row_element(s, &mut out, &result.desc, row, None, &shape, true)?;
    }
    if !shape.is_forest {
        out.push_str("</table>\n");
    }
    text(Ok(out))
}

fn columns_of(s: &mut Session, relation: Oid) -> SqlResult<Rc<TupleDesc>> {
    match s.catalog().relation(s, relation)? {
        Some(relation) => Ok(relation.desc.clone()),
        None => {
            let message = format!("could not open relation with OID {relation}");
            Err(SqlError::new(states::UNDEFINED_TABLE, message))
        }
    }
}

fn schema_of_relation(s: &mut Session, relation: Oid, shape: &Shape) -> SqlResult<String> {
    let desc = columns_of(s, relation)?;
    of_table(s, &desc, Some(relation), shape)
}

fn schema_of_query(s: &mut Session, text: &str, shape: &Shape) -> SqlResult<String> {
    let spi = s.spi();
    let plan = spi.prepare(s, text, &[])?;
    let cursor = spi.open(s, None, &plan, &[], true)?;
    let desc = spi.fetch(s, &cursor, 0)?.desc;
    let schema = of_table(s, &desc, None, shape)?;
    spi.close(s, &cursor)?;
    Ok(schema)
}

fn schema_rows(
    s: &mut Session,
    schema: Oid,
    described: Option<&str>,
    shape: &Shape,
    is_top: bool,
) -> SqlResult<String> {
    let name = to_xml(&need_schema_name(s, schema)?, true, false);
    let mut out = String::new();
    start(&mut out, &name, described, shape, is_top);
    out.push('\n');
    if let Some(described) = described {
        out.push_str(&format!("{described}\n\n"));
    }
    for relation in tables_of(s, schema)? {
        out.push_str(&table_rows(s, relation, None, shape, false)?);
        out.push('\n');
    }
    out.push_str(&format!("</{name}>\n"));
    Ok(out)
}

fn schema_of_schema(s: &mut Session, name: &str, shape: &Shape) -> SqlResult<String> {
    let schema = schema_named(s, name)?;
    let relations = tables_of(s, schema)?;
    let mut descs = Vec::with_capacity(relations.len());
    for relation in &relations {
        descs.push(columns_of(s, *relation)?);
    }
    of_schema(s, schema, &relations, &descs, shape)
}

fn database_rows(s: &mut Session, described: Option<&str>, shape: &Shape) -> SqlResult<String> {
    let name = to_xml(&database_name(s)?.unwrap_or_default(), true, false);
    let mut out = String::new();
    start(&mut out, &name, described, shape, true);
    out.push('\n');
    if let Some(described) = described {
        out.push_str(&format!("{described}\n\n"));
    }
    for schema in schemas(s)? {
        out.push_str(&schema_rows(s, schema, None, shape, false)?);
        out.push('\n');
    }
    out.push_str(&format!("</{name}>\n"));
    Ok(out)
}

fn schema_of_database(s: &mut Session, shape: &Shape) -> SqlResult<String> {
    let relations = oids(
        s,
        &format!(
            "SELECT oid FROM pg_catalog.pg_class WHERE relkind IN ({KINDS}) AND pg_catalog.has_table_privilege(pg_class.oid, 'SELECT') AND relnamespace IN ({SCHEMAS});"
        ),
    )?;
    let schemas = schemas(s)?;
    let mut descs = Vec::with_capacity(relations.len());
    for relation in relations {
        descs.push(columns_of(s, relation)?);
    }
    of_database(s, &schemas, &descs, shape)
}
