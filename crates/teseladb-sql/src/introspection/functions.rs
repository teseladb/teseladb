//! The functions of the introspection (contracts/bi-wire.md): `version()`, `current_database()`, `current_schema()`,
//! `current_schemas(bool)`, `current_user`, `pg_get_expr`, `format_type`, `pg_table_is_visible`, `obj_description`,
//! `col_description`, `pg_encoding_to_char`, `has_schema_privilege`, `has_table_privilege` and `pg_backend_pid()`.
//! Their values are the session's, so they are made for each statement. A collection has no defaults and no
//! comments; what the user cannot list is not in the catalogue, so every privilege asked for there holds.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int64Array, StringArray};
use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDF, Volatility, create_udf};

use super::{PG_CATALOG, Visible, pg_types};
use crate::vars::Vars;

/// What the session gives the functions besides what the user can list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    /// The text of `version()`.
    pub version: String,
    /// The number of `pg_backend_pid()`: the connection's.
    pub backend_pid: i64,
}

fn constant(name: &str, inputs: Vec<DataType>, value: ScalarValue) -> Rc<ScalarUDF> {
    let data_type = value.data_type();
    let fun = Rc::new(move |_: &[ColumnarValue]| Ok(ColumnarValue::Scalar(value.clone())));
    // Made for each statement: within it the value never changes, so planning may fold it.
    Rc::new(create_udf(name, inputs, data_type, Volatility::Immutable, fun))
}

/// The number of rows of the arguments: that of their first array, or one.
fn rows(args: &[ColumnarValue]) -> Option<usize> {
    args.iter().find_map(|arg| match arg {
        ColumnarValue::Array(array) => Some(array.len()),
        ColumnarValue::Scalar(_) => None,
    })
}

/// `format_type(type, typmod)`: the name of the type of identifier `type`, NULL for an unknown one.
fn format_type() -> Rc<ScalarUDF> {
    let name_of = |oid: Option<i64>| oid.and_then(pg_types::by_oid).map(|t| t.sql_name);
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        let Some(first) = args.first() else {
            return Err(SqlError::Plan("format_type takes two arguments".into()));
        };
        match first {
            ColumnarValue::Scalar(ScalarValue::Int64(oid)) => {
                Ok(ColumnarValue::Scalar(ScalarValue::Utf8(name_of(*oid).map(str::to_owned))))
            }
            ColumnarValue::Scalar(_) => Ok(ColumnarValue::Scalar(ScalarValue::Utf8(None))),
            ColumnarValue::Array(array) => {
                let oids = array.as_any().downcast_ref::<Int64Array>().ok_or_else(|| {
                    SqlError::Plan("format_type takes the identifier of a type".into())
                })?;
                let names: StringArray = oids.iter().map(name_of).collect();
                Ok(ColumnarValue::Array(Rc::new(names) as ArrayRef))
            }
        }
    });
    let inputs = vec![DataType::Int64, DataType::Int64];
    Rc::new(create_udf("format_type", inputs, DataType::Utf8, Volatility::Immutable, fun))
}

/// A function that gives `value` for every row of its arguments.
fn per_row(name: &str, inputs: Vec<DataType>, value: ScalarValue) -> Rc<ScalarUDF> {
    let data_type = value.data_type();
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        Ok(match rows(args) {
            Some(rows) => ColumnarValue::Array(value.to_array_of_size(rows)?),
            None => ColumnarValue::Scalar(value.clone()),
        })
    });
    Rc::new(create_udf(name, inputs, data_type, Volatility::Stable, fun))
}

/// The functions of the introspection for a statement of a session.
pub fn functions(visible: &Visible, vars: &Vars, facts: &SessionFacts) -> Vec<Rc<ScalarUDF>> {
    let text = |value: &str| ScalarValue::Utf8(Some(value.to_owned()));
    let no_text = ScalarValue::Utf8(None);
    let schema = vars.database().unwrap_or(&visible.current_database).to_owned();
    let schemas = ScalarValue::List(ScalarValue::new_list_nullable(
        &[text(&schema), text(PG_CATALOG)],
        &DataType::Utf8,
    ));
    vec![
        constant("version", Vec::new(), text(&facts.version)),
        constant("current_database", Vec::new(), text(&visible.current_database)),
        constant("current_schema", Vec::new(), text(&schema)),
        constant("current_schemas", vec![DataType::Boolean], schemas),
        constant("current_user", Vec::new(), text(&visible.user)),
        constant("pg_backend_pid", Vec::new(), ScalarValue::Int64(Some(facts.backend_pid))),
        format_type(),
        per_row("pg_get_expr", vec![DataType::Utf8, DataType::Int64], no_text.clone()),
        per_row("pg_table_is_visible", vec![DataType::Int64], ScalarValue::Boolean(Some(true))),
        per_row("obj_description", vec![DataType::Int64, DataType::Utf8], no_text.clone()),
        per_row("col_description", vec![DataType::Int64, DataType::Int64], no_text),
        per_row("pg_encoding_to_char", vec![DataType::Int64], text("UTF8")),
        per_row(
            "has_schema_privilege",
            vec![DataType::Utf8, DataType::Utf8],
            ScalarValue::Boolean(Some(true)),
        ),
        per_row(
            "has_table_privilege",
            vec![DataType::Utf8, DataType::Utf8],
            ScalarValue::Boolean(Some(true)),
        ),
    ]
}
