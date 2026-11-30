//! The functions the BI protocol's own syntax becomes ([`super::syntax`]), for any statement:
//!
//! - `pg_text(x)`: `x::text` of a column. A document (Struct) or a list is written as JSON text, as the protocol
//!   writes a `jsonb` value; any other value is cast to text as `CAST` does, which cannot cast a Struct;
//! - `json_path_text(document, path)`: `document #>> path`, the field at `path` (a list of names) as text, NULL when
//!   a name is missing;
//! - `pg_expandarray(list)`: the list of `{x, n}` (each element and its place from 1) that `_pg_expandarray` sets out
//!   row by row once unnested.

use std::fmt::Write as _;
use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, Int64Array, ListArray, StringArray, StructArray,
};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer, ScalarBuffer};
use teseladb_columns::compute::cast::cast;
use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_columns::util::display::{ArrayFormatter, FormatOptions};
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{
    ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
};

/// The functions of this module.
pub fn functions() -> Vec<Rc<ScalarUDF>> {
    vec![
        Rc::new(ScalarUDF::new_from_impl(PgText::new())),
        Rc::new(ScalarUDF::new_from_impl(JsonPathText::new())),
        Rc::new(ScalarUDF::new_from_impl(PgExpandArray::new())),
    ]
}

/// The arrays of `args` and whether they were all scalars (then each array has one row and so must the answer).
fn arrays_of(args: &[ColumnarValue]) -> PlanResult<(Vec<ArrayRef>, bool)> {
    let scalars = args.iter().all(|arg| matches!(arg, ColumnarValue::Scalar(_)));
    Ok((ColumnarValue::values_to_arrays(args)?, scalars))
}

/// `out` as the answer: a scalar when every argument was one.
fn answer(out: ArrayRef, scalars: bool) -> PlanResult<ColumnarValue> {
    if scalars {
        Ok(ColumnarValue::Scalar(ScalarValue::try_from_array(&out, 0)?))
    } else {
        Ok(ColumnarValue::Array(out))
    }
}

/// `text` as a JSON string.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// The value of `array` at `row` as its text, as the cast to text writes it.
fn formatted(array: &dyn Array, row: usize) -> String {
    let options = FormatOptions::default();
    match ArrayFormatter::try_new(array, &options) {
        Ok(formatter) => formatter.value(row).to_string(),
        Err(_) => String::new(),
    }
}

/// The value of `array` at `row` written as JSON into `out`.
fn write_json(out: &mut String, array: &dyn Array, row: usize) {
    if array.is_null(row) {
        out.push_str("null");
        return;
    }
    match array.data_type() {
        DataType::Struct(_) => {
            let Some(fields) = array.as_any().downcast_ref::<StructArray>() else {
                out.push_str("null");
                return;
            };
            out.push('{');
            for (at, (field, column)) in fields.fields().iter().zip(fields.columns()).enumerate() {
                if at > 0 {
                    out.push_str(", ");
                }
                write_string(out, field.name());
                out.push_str(": ");
                write_json(out, column.as_ref(), row);
            }
            out.push('}');
        }
        DataType::List(_) => {
            let Some(lists) = array.as_any().downcast_ref::<ListArray>() else {
                out.push_str("null");
                return;
            };
            let values = lists.value(row);
            out.push('[');
            for at in 0..values.len() {
                if at > 0 {
                    out.push_str(", ");
                }
                write_json(out, values.as_ref(), at);
            }
            out.push(']');
        }
        DataType::Boolean => {
            let value = array.as_any().downcast_ref::<BooleanArray>().is_some_and(|b| b.value(row));
            out.push_str(if value { "true" } else { "false" });
        }
        data_type if data_type.is_numeric() => out.push_str(&formatted(array, row)),
        _ => write_string(out, &text_at(array, row).unwrap_or_default()),
    }
}

/// The text of a value that is not a document: the text itself, or what the cast to text writes.
fn text_at(array: &dyn Array, row: usize) -> Option<String> {
    if array.is_null(row) {
        return None;
    }
    match array.as_any().downcast_ref::<StringArray>() {
        Some(texts) => Some(texts.value(row).to_owned()),
        None => Some(formatted(array, row)),
    }
}

/// `pg_text(x)`: the text of `x`, with documents and lists as JSON.
#[derive(Debug, PartialEq, Eq, Hash)]
struct PgText {
    signature: Signature,
}

impl PgText {
    fn new() -> Self {
        Self { signature: Signature::any(1, Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for PgText {
    fn name(&self) -> &str {
        "pg_text"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> PlanResult<DataType> {
        Ok(DataType::Utf8)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> PlanResult<ColumnarValue> {
        let (arrays, scalars) = arrays_of(&args.args)?;
        let Some(input) = arrays.first() else {
            return Err(SqlError::Plan("pg_text takes one argument".into()));
        };
        let out: ArrayRef = match input.data_type() {
            DataType::Utf8 => Rc::clone(input),
            DataType::Struct(_) | DataType::List(_) => {
                let texts: StringArray = (0..input.len())
                    .map(|row| {
                        (!input.is_null(row)).then(|| {
                            let mut text = String::new();
                            write_json(&mut text, input.as_ref(), row);
                            text
                        })
                    })
                    .collect();
                Rc::new(texts)
            }
            _ => cast(input.as_ref(), &DataType::Utf8)?,
        };
        answer(out, scalars)
    }
}

/// `json_path_text(document, path)`: `document #>> path`.
#[derive(Debug, PartialEq, Eq, Hash)]
struct JsonPathText {
    signature: Signature,
}

impl JsonPathText {
    fn new() -> Self {
        Self { signature: Signature::any(2, Volatility::Immutable) }
    }
}

/// The names of `path` at `row`: a list of texts, or one text.
fn path_at(path: &dyn Array, row: usize) -> Option<Vec<String>> {
    if path.is_null(row) {
        return None;
    }
    if let Some(lists) = path.as_any().downcast_ref::<ListArray>() {
        let names = lists.value(row);
        return (0..names.len()).map(|at| text_at(names.as_ref(), at)).collect();
    }
    text_at(path, row).map(|name| vec![name])
}

/// The value of `document` at `row` under `names`, as text.
fn field_text(document: &ArrayRef, row: usize, names: &[String]) -> Option<String> {
    let mut current = Rc::clone(document);
    for name in names {
        let fields = current.as_any().downcast_ref::<StructArray>()?;
        let next = Rc::clone(fields.column_by_name(name)?);
        current = next;
    }
    if current.is_null(row) {
        return None;
    }
    match current.data_type() {
        DataType::Struct(_) | DataType::List(_) => {
            let mut text = String::new();
            write_json(&mut text, current.as_ref(), row);
            Some(text)
        }
        _ => text_at(current.as_ref(), row),
    }
}

impl ScalarUDFImpl for JsonPathText {
    fn name(&self) -> &str {
        "json_path_text"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> PlanResult<DataType> {
        Ok(DataType::Utf8)
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> PlanResult<ColumnarValue> {
        let (arrays, scalars) = arrays_of(&args.args)?;
        let [document, path] = arrays.as_slice() else {
            return Err(SqlError::Plan("json_path_text takes a document and a path".into()));
        };
        let texts: StringArray = (0..document.len())
            .map(|row| {
                if document.is_null(row) {
                    return None;
                }
                let names = path_at(path.as_ref(), row)?;
                field_text(document, row, &names)
            })
            .collect();
        answer(Rc::new(texts), scalars)
    }
}

/// `pg_expandarray(list)`: each element with its place.
#[derive(Debug, PartialEq, Eq, Hash)]
struct PgExpandArray {
    signature: Signature,
}

impl PgExpandArray {
    fn new() -> Self {
        Self { signature: Signature::any(1, Volatility::Immutable) }
    }

    fn element_fields() -> Fields {
        Fields::from(vec![
            Field::new("x", DataType::Int64, true),
            Field::new("n", DataType::Int64, false),
        ])
    }

    fn element_field() -> Rc<Field> {
        Rc::new(Field::new("item", DataType::Struct(Self::element_fields()), true))
    }
}

impl ScalarUDFImpl for PgExpandArray {
    fn name(&self) -> &str {
        "pg_expandarray"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> PlanResult<DataType> {
        Ok(DataType::List(Self::element_field()))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> PlanResult<ColumnarValue> {
        let (arrays, scalars) = arrays_of(&args.args)?;
        let Some(input) = arrays.first() else {
            return Err(SqlError::Plan("pg_expandarray takes one list".into()));
        };
        let lists = input.as_any().downcast_ref::<ListArray>();
        let (mut xs, mut ns, mut offsets) = (Vec::new(), Vec::new(), vec![0_i32]);
        let mut valid = Vec::with_capacity(input.len());
        for row in 0..input.len() {
            let values = match lists {
                Some(lists) if !lists.is_null(row) => Some(lists.value(row)),
                _ => None,
            };
            if let Some(values) = &values {
                let elements = cast(values.as_ref(), &DataType::Int64)?;
                let elements = elements.as_any().downcast_ref::<Int64Array>().ok_or_else(|| {
                    SqlError::Plan("pg_expandarray takes a list of numbers".into())
                })?;
                for (at, element) in elements.iter().enumerate() {
                    xs.push(element);
                    ns.push(i64::try_from(at + 1).unwrap_or(i64::MAX));
                }
            }
            valid.push(values.is_some());
            let end = i32::try_from(xs.len())
                .map_err(|_| SqlError::Plan("pg_expandarray: a list too long".into()))?;
            offsets.push(end);
        }
        let elements = StructArray::try_new(
            Self::element_fields(),
            vec![
                Rc::new(Int64Array::from(xs)) as ArrayRef,
                Rc::new(Int64Array::from(ns)) as ArrayRef,
            ],
            None,
        )?;
        let out = ListArray::try_new(
            Self::element_field(),
            OffsetBuffer::new(ScalarBuffer::from(offsets)),
            Rc::new(elements),
            Some(NullBuffer::from(valid)),
        )?;
        answer(Rc::new(out), scalars)
    }
}
