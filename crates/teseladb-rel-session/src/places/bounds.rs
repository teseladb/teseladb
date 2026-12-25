//! The bounds of the ranges of a table as values of its key, and the key of the values that somebody writes.

use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::order::take_uint;
use teseladb_rel_core::ids::{pg_class, pg_type as t};
use teseladb_rel_core::quote::quote_literal;
use teseladb_rel_core::{Datum, HashSet, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, SelectStmt, TypeCast, TypeName};
use teseladb_rel_store::key::KeyColumn;
use teseladb_rel_store::online::alone;
use teseladb_rel_store::table::{Index, Method, Table};
use teseladb_rel_store::{RelStore, size};
use teseladb_rel_types::support::type_output;

use super::covered::leaves;
use super::{Place, full_name};

/// Where the rows of a table are, or the entries of an index, and what their keys are made of.
#[derive(Clone, Debug)]
pub struct Shape {
    /// The whole name of the table or the index: of the partition, when a partitioned one was asked for.
    pub name: String,
    /// The first key.
    pub start: Vec<u8>,
    /// The first key out.
    pub end: Vec<u8>,
    columns: Vec<KeyColumn>,
    /// Whether the key is a number that nobody sees.
    is_numbered: bool,
}

/// The shape of a table or an index, or those of its partitions.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn shapes(s: &mut Session, place: &Place) -> SqlResult<Vec<Shape>> {
    alone(s, |s| {
        let mut found = Vec::new();
        for leaf in leaves(s, place.relation, &HashSet::default())? {
            found.extend(shape(s, leaf)?);
        }
        Ok(found)
    })
}

fn shape(s: &mut Session, oid: Oid) -> SqlResult<Option<Shape>> {
    let source = RelStore::of(s)?.source();
    let rel = s.relation(oid)?;
    let Some((space, part)) = size::part_of(&source, s, &rel)? else { return Ok(None) };
    let owner = if rel.kind == pg_class::RELKIND_INDEX { s.relation(rel.table)? } else { rel };
    let (kv, at) = (source.kv(s)?, source.at(s)?);
    let table = Table::open(s, &owner, &kv, at)?;
    let name = full_name(s, oid)?.unwrap_or_default();
    let of_rows = part == table.layout.part;
    let columns = if of_rows {
        table.layout.key.iter().map(|k| k.column.clone()).collect()
    } else {
        table.indexes.iter().find(|i| i.oid == oid).map(columns_of).unwrap_or_default()
    };
    let is_numbered = of_rows && table.layout.key.is_empty();
    Ok(Some(Shape::new(name, (space, part), columns, is_numbered)))
}

/// The columns of the keys of an index, when these are values in order.
fn columns_of(index: &Rc<Index>) -> Vec<KeyColumn> {
    if index.method == Method::Btree { index.keys.clone() } else { Vec::new() }
}

impl Shape {
    fn new(
        name: String,
        (space, part): (TableSpace, u32),
        columns: Vec<KeyColumn>,
        is_numbered: bool,
    ) -> Shape {
        let (start, end) = space.part_span(part);
        Shape { name, start, end, columns, is_numbered }
    }

    fn prefix(&self) -> usize {
        teseladb_keys::rel::PART_LEN
    }
}

/// A bound of a range as a row of SQL with the first columns of the key: `(5, 'a')`; `None` when the bound is at the
/// beginning of the rows or before it, or past their end. Of a table without a key it is the number of a row, and of keys
/// that are not values, their bytes.
///
/// # Errors
///
/// The catalogs cannot be read.
pub fn bound(s: &mut Session, shape: &Shape, key: &[u8]) -> SqlResult<Option<String>> {
    if key <= shape.start.as_slice() || key >= shape.end.as_slice() {
        return Ok(None);
    }
    let mut rest = &key[shape.prefix()..];
    if shape.is_numbered
        && let Some(number) = take_uint(&mut &*rest)
    {
        return Ok(Some(format!("(row {number})")));
    }
    let shown = alone(s, |s| {
        let mut values = Vec::new();
        for column in &shape.columns {
            if rest.is_empty() {
                break;
            }
            // A bound may be in the middle of a value.
            let Ok(value) = column.equal(&mut rest) else { break };
            values.push(written(s, column.type_oid, value)?);
        }
        Ok(values)
    })?;
    Ok(Some(match shown.is_empty() {
        true => {
            let bytes = &key[shape.prefix()..];
            format!("(\\x{})", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
        }
        false => format!("({})", shown.join(", ")),
    }))
}

/// A value as a literal of its column.
fn written(s: &mut Session, type_oid: Oid, value: Option<Datum>) -> SqlResult<String> {
    let Some(value) = value else { return Ok("NULL".into()) };
    if let Datum::Bool(value) = value {
        return Ok(value.to_string());
    }
    let text = type_output(s, type_oid, &value)?.as_str()?.to_owned();
    let is_number = matches!(
        type_oid,
        t::INT2OID
            | t::INT4OID
            | t::INT8OID
            | t::OIDOID
            | t::NUMERICOID
            | t::FLOAT4OID
            | t::FLOAT8OID
    );
    // Not every number is written with digits: there are infinities.
    let is_plain = is_number && text.ends_with(|c: char| c.is_ascii_digit());
    Ok(if is_plain { text } else { quote_literal(&text) })
}

/// The key of some values written as a row of SQL, `(5, 'a')`, which can be only those of the first columns.
///
/// # Errors
///
/// They are not values of the key.
pub fn key_of(s: &mut Session, shape: &Shape, text: &str) -> SqlResult<Vec<u8>> {
    if shape.columns.is_empty() {
        let what = if shape.is_numbered {
            "has no primary key"
        } else {
            "is not in the order of its values"
        };
        let message = format!("{} {what}, so its ranges are not split by values", shape.name);
        return Err(super::wrong(message));
    }
    alone(s, |s| {
        let values = row(s, text)?;
        if values.len() > shape.columns.len() {
            let message = format!(
                "the key of {} has {} columns, not {}",
                shape.name,
                shape.columns.len(),
                values.len()
            );
            return Err(SqlError::new(states::SYNTAX_ERROR, message));
        }
        let mut key = shape.start.clone();
        for (column, value) in shape.columns.iter().zip(values) {
            let value = evaluated(s, column.type_oid, value)?;
            column.encode(s, value.as_ref(), &mut key)?;
        }
        Ok(key)
    })
}

/// The expressions of a row, as `VALUES` takes it.
fn row(s: &mut Session, text: &str) -> SqlResult<Vec<Node>> {
    let parse = s.slot::<Pipeline>().parse;
    let mut statements = parse(s, &format!("VALUES {text}"))?;
    let one = statements.pop().filter(|_| statements.is_empty()).and_then(|raw| raw.stmt);
    if let Some(Node::SelectStmt(stmt)) = one {
        let mut stmt = *stmt;
        let mut rows = std::mem::take(&mut stmt.values_lists);
        if let (Some(Node::List(values)), true, true) =
            (rows.pop(), rows.is_empty(), stmt == SelectStmt::default())
        {
            return Ok(values);
        }
    }
    let message = format!("not a row of values: {text}");
    Err(SqlError::new(states::SYNTAX_ERROR, message))
}

/// The value of an expression without columns, as one of a type.
fn evaluated(s: &mut Session, type_oid: Oid, value: Node) -> SqlResult<Option<Datum>> {
    let of_type = TypeName { type_oid, typemod: -1, location: -1, ..TypeName::default() };
    let cast = TypeCast { arg: Some(value), type_name: Some(Box::new(of_type)), location: -1 };
    let expression = s.slot::<Definitions>().expression;
    let kind = DefinitionExpr::PartitionBound;
    let scope = ExprScope { kind, relation: Oid::INVALID, value: None, text: "" };
    let expr = expression(s, &cast.into(), &scope)?;
    let Pipeline { prepare, evaluate, .. } = *s.slot::<Pipeline>();
    let expr = prepare(s, expr)?;
    evaluate(s, &expr, &Row::default())
}
