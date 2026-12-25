//! What the errors of a write say of a row, as far as the user can read it. Translated from
//! `ExecBuildSlotValueDescription` of executor/execMain.c and `BuildIndexValueDescription` of access/index/genam.c of the
//! reference (see NOTICE).

use teseladb_rel_core::ids::{pg_class, pg_index, pg_namespace};
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{
    CacheId, Datum, Oid, Relation, Row, Session, SqlError, SqlResult, functions, states,
};
use teseladb_rel_nodes::partition::PartitionKey;
use teseladb_rel_nodes::{Bitmapset, CoercionForm, Node, to_text};

use super::target::index_expressions;
use crate::permissions::{has_on_column, has_on_table, is_plain_owner};

/// The members of the sets of columns count from the lowest system column.
pub(super) const FIRST_COLUMN: i32 = 7;
/// How many bytes of each value are written.
const MAX_FIELD: usize = 64;

/// The error with the schema and the name of a table.
pub(super) fn of_table(s: &mut Session, rel: &Relation, error: SqlError) -> SqlError {
    let error = error.table(&rel.name);
    match s.lookup(CacheId::Namespaceoid, &[rel.namespace.into()]) {
        Ok(Some(row)) => match row.str(pg_namespace::NSPNAME) {
            Ok(schema) => error.schema(schema),
            Err(_) => error,
        },
        _ => error,
    }
}

/// The name of the schema of a table.
pub(crate) fn schema_of(s: &mut Session, rel: &Relation) -> SqlResult<String> {
    let row = s.need(CacheId::Namespaceoid, &[rel.namespace.into()])?;
    Ok(row.str(pg_namespace::NSPNAME)?.to_owned())
}

/// Whether policies hide rows of a table from the user.
fn hides_rows(s: &mut Session, rel: &Relation) -> SqlResult<bool> {
    if !rel.row.bool(pg_class::RELROWSECURITY)? {
        return Ok(false);
    }
    let args = [Some(rel.oid.into())];
    Ok(s.call(functions::F_ROW_SECURITY_ACTIVE_OID, Oid::INVALID, &args)? == Some(true.into()))
}

/// Whether the user can read every column of a table.
fn reads_table(s: &mut Session, rel: &Relation) -> SqlResult<bool> {
    Ok(is_plain_owner(rel, s.user)? || has_on_table(s, s.user, rel.oid, "SELECT")?)
}

fn reads_column(s: &mut Session, rel: &Relation, attnum: i16) -> SqlResult<bool> {
    has_on_column(s, s.user, (rel.oid, attnum), "SELECT")
}

/// The text of a value.
fn written(s: &mut Session, value: Option<&Datum>, type_oid: Oid) -> SqlResult<String> {
    let Some(value) = value else { return Ok("null".to_owned()) };
    let output = s.type_info(type_oid)?.io[1];
    match s.call(output, Oid::INVALID, &[Some(value.clone())])? {
        Some(text) => Ok(text.as_str()?.to_owned()),
        None => Err(SqlError::internal(format!("function {output} returned NULL"))),
    }
}

/// A text cut to the bytes an error writes of a value.
fn clipped(text: String) -> String {
    if text.len() <= MAX_FIELD {
        return text;
    }
    format!("{}...", &text[..text.floor_char_boundary(MAX_FIELD)])
}

/// The values of a row, such as `(1, null)`. When the user can only read some of its columns, or gave their values
/// (`given`), those alone with their names; `None` when there are none.
pub fn row_text(
    s: &mut Session,
    rel: &Relation,
    row: &Row,
    given: &Bitmapset,
) -> SqlResult<Option<String>> {
    if hides_rows(s, rel)? {
        return Ok(None);
    }
    let whole = reads_table(s, rel)?;
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for (i, column) in rel.desc.attributes.iter().enumerate() {
        if column.dropped {
            continue;
        }
        if !whole {
            let attnum = i as i16 + 1;
            let known = given.contains((i32::from(attnum) + FIRST_COLUMN) as usize);
            if !known && !reads_column(s, rel, attnum)? {
                continue;
            }
            names.push(&*column.name);
        }
        values.push(if column.generated == b'v' {
            "virtual".to_owned()
        } else {
            clipped(written(s, row.0[i].as_ref(), column.type_oid)?)
        });
    }
    let values = values.join(", ");
    Ok(match (whole, names.is_empty()) {
        (true, _) => Some(format!("({values})")),
        (false, true) => None,
        (false, false) => Some(format!("({}) = ({values})", names.join(", "))),
    })
}

/// The key of a row in an index, such as `(id)=(1)`; `None` when the user cannot read it.
pub fn key_text(
    s: &mut Session,
    rel: &Relation,
    index: &Relation,
    row: &Row,
) -> SqlResult<Option<String>> {
    let Some(info) = &index.index else {
        return Err(SqlError::internal(format!("{} is not an index", index.name)));
    };
    if hides_rows(s, rel)? {
        return Ok(None);
    }
    let columns = &info.columns[..info.key_columns];
    if !reads_table(s, rel)? {
        for column in columns {
            if *column == 0 || !reads_column(s, rel, *column)? {
                return Ok(None);
            }
        }
    }
    let (mut names, mut values) = (Vec::new(), Vec::new());
    let mut expressions = index_expressions(s, info)?.into_iter();
    for (i, column) in columns.iter().enumerate() {
        let (value, type_oid) = if let Some(attribute) = rel.desc.attribute(*column) {
            names.push(quote_identifier(s, &attribute.name));
            (row.get(*column).cloned(), attribute.type_oid)
        } else {
            let node = expressions
                .next()
                .ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
            let args = [Some(index.oid.into()), Some((i as i32 + 1).into()), Some(true.into())];
            let name = s.call(functions::F_PG_GET_INDEXDEF_OID_INT4_BOOL, Oid::INVALID, &args)?;
            names.push(name.map_or(Ok(String::new()), |n| n.as_str().map(str::to_owned))?);
            (crate::evaluate(s, &node, row)?, crate::typing::expr_type(s, &node)?)
        };
        values.push(written(s, value.as_ref(), type_oid)?);
    }
    Ok(Some(format!("({})=({})", names.join(", "), values.join(", "))))
}

/// The error of a row with the key of another in an index. `existing` is the other, when it can be seen.
#[cold]
pub(crate) fn duplicate(
    s: &mut Session,
    rel: &Relation,
    index: Oid,
    row: &Row,
    existing: Option<&Row>,
) -> SqlResult<SqlError> {
    let index = s.relation(index)?;
    let name = &index.name;
    let new = key_text(s, rel, &index, row)?;
    // That of a key without overlaps is unique and of an exclusion: it is its operators that refuse the row.
    let excludes = match &index.index {
        Some(info) => info.row.bool(pg_index::INDISEXCLUSION)?,
        None => false,
    };
    let error = if !excludes {
        let message = format!("duplicate key value violates unique constraint \"{name}\"");
        let error = SqlError::new(states::UNIQUE_VIOLATION, message);
        match new {
            Some(key) => error.detail(format!("Key {key} already exists.")),
            None => error,
        }
    } else {
        let message = format!("conflicting key value violates exclusion constraint \"{name}\"");
        let error = SqlError::new(states::EXCLUSION_VIOLATION, message);
        let old = match existing {
            Some(old) => key_text(s, rel, &index, old)?,
            None => None,
        };
        error.detail(match (new, old) {
            (Some(new), Some(old)) => format!("Key {new} conflicts with existing key {old}."),
            _ => "Key conflicts with existing key.".to_owned(),
        })
    };
    Ok(of_table(s, rel, error).constraint(name))
}

/// The key of a row that no partition of a table takes, such as `(a, b) = (1, null)`; `None` when the user cannot read it
/// (`ExecBuildSlotPartitionKeyDescription`).
pub(super) fn key_of_partitions(
    s: &mut Session,
    rel: &Relation,
    key: &PartitionKey,
    values: &[Option<Datum>],
) -> SqlResult<Option<String>> {
    if hides_rows(s, rel)? {
        return Ok(None);
    }
    if !reads_table(s, rel)? {
        for column in &key.columns {
            if column.attribute == 0 || !reads_column(s, rel, column.attribute)? {
                return Ok(None);
            }
        }
    }
    let (mut names, mut texts) = (Vec::new(), Vec::new());
    for (column, value) in key.columns.iter().zip(values) {
        names.push(match (&column.expr, rel.desc.attribute(column.attribute)) {
            (None, Some(attribute)) => quote_identifier(s, &attribute.name),
            (Some(node), _) => expression_text(s, rel, node)?,
            (None, None) => return Err(SqlError::internal("a partition key has no column")),
        });
        texts.push(clipped(written(s, value.as_ref(), column.typed.oid)?));
    }
    Ok(Some(format!("({}) = ({})", names.join(", "), texts.join(", "))))
}

/// An expression of a key, between parentheses unless it is written as a call.
fn expression_text(s: &mut Session, rel: &Relation, node: &Node) -> SqlResult<String> {
    let args = [Some(Datum::text(to_text(node))), Some(rel.oid.into()), Some(true.into())];
    let text = s.call(functions::F_PG_GET_EXPR_PG_NODE_TREE_OID_BOOL, Oid::INVALID, &args)?;
    let text = text.map_or(Ok(String::new()), |t| t.as_str().map(str::to_owned))?;
    let is_call = match node {
        Node::FuncExpr(call) => matches!(
            call.funcformat,
            CoercionForm::CoerceExplicitCall | CoercionForm::CoerceSqlSyntax
        ),
        Node::CoalesceExpr(_)
        | Node::MinMaxExpr(_)
        | Node::NullIfExpr(_)
        | Node::SQLValueFunction(_)
        | Node::XmlExpr(_)
        | Node::JsonExpr(_) => true,
        _ => false,
    };
    Ok(if is_call { text } else { format!("({text})") })
}
