//! The functions the BI protocol's own syntax becomes ([`super::syntax`]), for any statement:
//!
//! - `pg_text(x)`: `x::text` of a document (Struct), a map or a list, written as JSON text as the protocol writes a
//!   `jsonb` value, since the cast kernel cannot cast them to text. [`documents_as_text`] puts it in a planned
//!   statement where a cast to text meets such a type; every other cast to text stays a cast;
//! - `json_path_text(document, path)`: `document #>> path`, the field at `path` (a list of names) as text, NULL when
//!   a name is missing;
//! - `pg_expandarray(list)`: the list of `{x, n}` (each element and its place from 1) that `_pg_expandarray` sets out
//!   row by row once unnested.

use std::fmt::Write as _;
use std::rc::Rc;

use teseladb_columns::array::cast::AsArray;
use teseladb_columns::array::types::Int64Type;
use teseladb_columns::array::{Array, ArrayRef, Int64Array, ListArray, StringArray, StructArray};
use teseladb_columns::buffer::{NullBuffer, OffsetBuffer};
use teseladb_columns::compute::cast::cast;
use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_columns::util::display::{ArrayFormatter, FormatOptions};
use teseladb_sqlplan::common::tree_node::{Transformed, TreeNode};
use teseladb_sqlplan::common::{DFSchema, Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::expr::{Cast, ScalarFunction};
use teseladb_sqlplan::expr::expr_rewriter::NamePreserver;
use teseladb_sqlplan::expr::utils::merge_schema;
use teseladb_sqlplan::expr::{
    ColumnarValue, Expr, ExprSchemable, LogicalPlan, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
    Signature, Volatility,
};

/// Whether a value of `data_type` is written as JSON text: a document, a map or a list.
fn is_nested(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Struct(_)
            | DataType::Map(_, _)
            | DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(_, _)
            | DataType::ListView(_)
            | DataType::LargeListView(_)
    )
}

/// Whether `data_type` is text.
fn is_text(data_type: &DataType) -> bool {
    matches!(data_type, DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View)
}

/// `expr` with a cast to text of a nested value (by `schema`) as `pg_text`, cast again when the text type is not
/// `Utf8`.
fn document_cast(
    expr: Expr,
    schema: &DFSchema,
    pg_text: &Rc<ScalarUDF>,
) -> PlanResult<Transformed<Expr>> {
    match expr {
        Expr::Cast(Cast { expr: inner, field })
            if is_text(field.data_type())
                && inner.get_type(schema).is_ok_and(|t| is_nested(&t)) =>
        {
            let call =
                Expr::ScalarFunction(ScalarFunction::new_udf(Rc::clone(pg_text), vec![*inner]));
            let out = if *field.data_type() == DataType::Utf8 {
                call
            } else {
                Expr::Cast(Cast { expr: Box::new(call), field })
            };
            Ok(Transformed::yes(out))
        }
        other => Ok(Transformed::no(other)),
    }
}

/// `plan` with each cast to text of a document, a map or a list as `pg_text`, decided by the type of what is cast
/// as the plan gives it; every other cast stays a cast, so the optimizer folds and pushes it as before. The names of
/// the expressions are kept, so the plan's columns do not change.
pub fn documents_as_text(plan: LogicalPlan) -> PlanResult<LogicalPlan> {
    let pg_text = Rc::new(ScalarUDF::new_from_impl(PgText::new()));
    plan.transform_up_with_subqueries(|node| {
        let mut schema = merge_schema(&node.inputs());
        if let LogicalPlan::TableScan(scan) = &node {
            let source = DFSchema::try_from_qualified_schema(
                scan.table_name.clone(),
                &scan.source.schema(),
            )?;
            schema.merge(&source);
        }
        let names = NamePreserver::new(&node);
        let rewritten = node.map_expressions(|expr| {
            let name = names.save(&expr);
            expr.transform_up(|e| document_cast(e, &schema, &pg_text))
                .map(|t| t.update_data(|e| name.restore(e)))
        })?;
        if rewritten.transformed {
            rewritten.map_data(LogicalPlan::recompute_schema)
        } else {
            Ok(rewritten)
        }
    })
    .map(|t| t.data)
}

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
        // Refused only for a type the formatter has no text for: such a value of the catalogue is shown empty, as a
        // listing goes on past it.
        Err(_) => String::new(),
    }
}

/// The value of `array` at `row` written as JSON into `out`.
fn write_json(out: &mut String, array: &dyn Array, row: usize) {
    if array.is_null(row) {
        out.push_str("null");
        return;
    }
    // The type of an array names the array it is, so each downcast below holds.
    match array.data_type() {
        DataType::Struct(_) => {
            let fields = array.as_struct();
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
        DataType::List(_) => write_elements(out, array.as_list::<i32>().value(row).as_ref()),
        DataType::LargeList(_) => write_elements(out, array.as_list::<i64>().value(row).as_ref()),
        DataType::FixedSizeList(_, _) => {
            write_elements(out, array.as_fixed_size_list().value(row).as_ref());
        }
        // A map is an object whose names are its keys as text.
        DataType::Map(_, _) => {
            let entries = array.as_map().value(row);
            let (keys, values) = (entries.column(0), entries.column(1));
            out.push('{');
            for at in 0..entries.len() {
                if at > 0 {
                    out.push_str(", ");
                }
                write_string(out, &text_at(keys.as_ref(), at).unwrap_or_default());
                out.push_str(": ");
                write_json(out, values.as_ref(), at);
            }
            out.push('}');
        }
        DataType::Boolean => {
            out.push_str(if array.as_boolean().value(row) { "true" } else { "false" });
        }
        data_type if data_type.is_numeric() => out.push_str(&formatted(array, row)),
        _ => write_string(out, &text_at(array, row).unwrap_or_default()),
    }
}

/// The elements of one list written as a JSON array into `out`.
fn write_elements(out: &mut String, values: &dyn Array) {
    out.push('[');
    for at in 0..values.len() {
        if at > 0 {
            out.push_str(", ");
        }
        write_json(out, values, at);
    }
    out.push(']');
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
            data_type if is_nested(data_type) => {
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
        // A child's values under a NULL document are not the document's: a NULL on the way is a missing field.
        if current.is_null(row) {
            return None;
        }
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
        let (mut xs, mut ns, mut lengths) = (Vec::new(), Vec::new(), Vec::new());
        let mut valid = Vec::with_capacity(input.len());
        for row in 0..input.len() {
            let values = match lists {
                Some(lists) if !lists.is_null(row) => Some(lists.value(row)),
                _ => None,
            };
            let mut length = 0;
            if let Some(values) = &values {
                // A cast to Int64 gives an Int64 array.
                let elements = cast(values.as_ref(), &DataType::Int64)?;
                for (at, element) in elements.as_primitive::<Int64Type>().iter().enumerate() {
                    xs.push(element);
                    ns.push(i64::try_from(at + 1).unwrap_or(i64::MAX));
                }
                length = elements.len();
            }
            valid.push(values.is_some());
            lengths.push(length);
        }
        // The elements come from the input's own list, whose offsets are `i32`: their count fits.
        let offsets = OffsetBuffer::<i32>::from_lengths(lengths);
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
            offsets,
            Rc::new(elements),
            Some(NullBuffer::from(valid)),
        )?;
        answer(Rc::new(out), scalars)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use teseladb_columns::array::{BooleanArray, FixedSizeListArray, LargeListArray, MapArray};
    use teseladb_columns::datatypes::Schema;
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::expr::col;

    /// `function` called with `args` over as many rows as the first array has, or one.
    fn call(function: &dyn ScalarUDFImpl, args: Vec<ColumnarValue>) -> PlanResult<ColumnarValue> {
        let number_rows = args
            .iter()
            .find_map(|arg| match arg {
                ColumnarValue::Array(array) => Some(array.len()),
                ColumnarValue::Scalar(_) => None,
            })
            .unwrap_or(1);
        function.invoke_with_args(ScalarFunctionArgs {
            args,
            arg_fields: Vec::new(),
            number_rows,
            return_field: Rc::new(Field::new("out", DataType::Utf8, true)),
            config_options: Rc::new(ConfigOptions::default()),
        })
    }

    fn texts(value: ColumnarValue) -> Vec<Option<String>> {
        let ColumnarValue::Array(array) = value else {
            panic!("an array expected");
        };
        array.as_string::<i32>().iter().map(|text| text.map(str::to_owned)).collect()
    }

    fn document(fields: Vec<(&str, ArrayRef)>) -> ArrayRef {
        let (names, columns): (Vec<_>, Vec<_>) = fields
            .into_iter()
            .map(|(name, column)| (Field::new(name, column.data_type().clone(), true), column))
            .unzip();
        Rc::new(StructArray::try_new(Fields::from(names), columns, None).unwrap())
    }

    #[test]
    fn booleans_lists_and_fixed_size_lists_are_written_as_json() {
        let flags: ArrayRef = Rc::new(BooleanArray::from(vec![true, false]));
        let list: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(1), Some(2)]),
            Some(vec![]),
        ]));
        let fixed: ArrayRef = Rc::new(FixedSizeListArray::from_iter_primitive::<Int64Type, _, _>(
            vec![Some(vec![Some(3), None]), Some(vec![Some(4), Some(5)])],
            2,
        ));
        let row = document(vec![("ok", flags), ("list", list), ("pair", fixed)]);
        let mut text = String::new();
        write_json(&mut text, row.as_ref(), 0);
        assert_eq!(text, r#"{"ok": true, "list": [1, 2], "pair": [3, null]}"#);
        let mut text = String::new();
        write_json(&mut text, row.as_ref(), 1);
        assert_eq!(text, r#"{"ok": false, "list": [], "pair": [4, 5]}"#);
    }

    #[test]
    fn a_control_character_is_written_as_a_unicode_escape() {
        let mut text = String::new();
        write_string(&mut text, "a\u{1}\"\\\n\r\tb");
        assert_eq!(text, r#""a\u0001\"\\\n\r\tb""#);
    }

    #[test]
    fn pg_text_writes_documents_as_json_and_casts_other_values_to_text() {
        let function = PgText::new();
        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![Some(7), None]));
        assert_eq!(
            texts(call(&function, vec![ColumnarValue::Array(numbers)]).unwrap()),
            vec![Some("7".to_owned()), None]
        );
        let words: ArrayRef = Rc::new(StringArray::from(vec!["x"]));
        assert_eq!(
            texts(call(&function, vec![ColumnarValue::Array(words)]).unwrap()),
            vec![Some("x".to_owned())]
        );
        let doc = document(vec![("n", Rc::new(Int64Array::from(vec![1])) as ArrayRef)]);
        assert_eq!(
            texts(call(&function, vec![ColumnarValue::Array(doc)]).unwrap()),
            vec![Some(r#"{"n": 1}"#.to_owned())]
        );
        // Every argument a scalar: the answer is one.
        let answer =
            call(&function, vec![ColumnarValue::Scalar(ScalarValue::Int64(Some(5)))]).unwrap();
        assert!(
            matches!(answer, ColumnarValue::Scalar(ScalarValue::Utf8(Some(ref t))) if t == "5"),
            "{answer:?}"
        );
        let error = call(&function, Vec::new()).unwrap_err();
        assert!(error.to_string().contains("pg_text takes one argument"), "{error}");
    }

    #[test]
    fn json_path_text_follows_a_path_of_names_or_one_name() {
        let function = JsonPathText::new();
        let cities: ArrayRef =
            Rc::new(StringArray::from(vec!["Madrid", "Lugo", "Vigo", "Ourense"]));
        let inner = document(vec![("city", cities)]);
        let doc: ArrayRef = Rc::new(
            StructArray::try_new(
                Fields::from(vec![Field::new("address", inner.data_type().clone(), true)]),
                vec![inner],
                Some(NullBuffer::from(vec![true, true, true, false])),
            )
            .unwrap(),
        );
        // A list of names, a path with a NULL name, a NULL path, and a NULL document.
        let paths: ArrayRef = Rc::new({
            let names = StringArray::from(vec![Some("address"), Some("city"), None]);
            ListArray::try_new(
                Rc::new(Field::new("item", DataType::Utf8, true)),
                OffsetBuffer::<i32>::from_lengths([2, 1, 0, 0]),
                Rc::new(names),
                Some(NullBuffer::from(vec![true, true, false, true])),
            )
            .unwrap()
        });
        let out = call(
            &function,
            vec![ColumnarValue::Array(Rc::clone(&doc)), ColumnarValue::Array(paths)],
        )
        .unwrap();
        assert_eq!(texts(out), vec![Some("Madrid".to_owned()), None, None, None]);
        // One name as text gives the subdocument as JSON; a NULL document gives NULL.
        let out = call(
            &function,
            vec![
                ColumnarValue::Array(doc),
                ColumnarValue::Scalar(ScalarValue::Utf8(Some("address".into()))),
            ],
        )
        .unwrap();
        assert_eq!(
            texts(out),
            vec![
                Some(r#"{"city": "Madrid"}"#.to_owned()),
                Some(r#"{"city": "Lugo"}"#.to_owned()),
                Some(r#"{"city": "Vigo"}"#.to_owned()),
                None
            ]
        );
        let error =
            call(&function, vec![ColumnarValue::Scalar(ScalarValue::Utf8(None))]).unwrap_err();
        assert!(error.to_string().contains("takes a document and a path"), "{error}");
    }

    #[test]
    fn pg_expandarray_numbers_each_element_and_keeps_null_lists_null() {
        let function = PgExpandArray::new();
        let lists: ArrayRef = Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![
            Some(vec![Some(10), Some(20)]),
            None,
        ]));
        let ColumnarValue::Array(out) = call(&function, vec![ColumnarValue::Array(lists)]).unwrap()
        else {
            panic!("an array expected");
        };
        let out = out.as_list::<i32>();
        assert!(out.is_valid(0) && out.is_null(1));
        let pairs = out.value(0);
        let pairs = pairs.as_struct();
        assert_eq!(pairs.column(0).as_primitive::<Int64Type>().values(), &[10, 20]);
        assert_eq!(pairs.column(1).as_primitive::<Int64Type>().values(), &[1, 2]);
        // What is not a list has no elements.
        let numbers: ArrayRef = Rc::new(Int64Array::from(vec![1]));
        let ColumnarValue::Array(out) =
            call(&function, vec![ColumnarValue::Array(numbers)]).unwrap()
        else {
            panic!("an array expected");
        };
        assert!(out.is_null(0));
        let error = call(&function, Vec::new()).unwrap_err();
        assert!(error.to_string().contains("pg_expandarray takes one list"), "{error}");
    }

    #[test]
    fn a_document_cast_to_another_text_type_is_pg_text_cast_again() {
        let fields = Fields::from(vec![Field::new("n", DataType::Int64, true)]);
        let schema =
            DFSchema::try_from(Schema::new(vec![Field::new("d", DataType::Struct(fields), true)]))
                .unwrap();
        let pg_text = Rc::new(ScalarUDF::new_from_impl(PgText::new()));
        let cast_to = |data_type| Expr::Cast(Cast::new(Box::new(col("d")), data_type));
        let out = document_cast(cast_to(DataType::LargeUtf8), &schema, &pg_text).unwrap();
        assert!(out.transformed);
        let Expr::Cast(Cast { expr, field }) = out.data else {
            panic!("a cast expected");
        };
        assert_eq!(field.data_type(), &DataType::LargeUtf8);
        assert!(matches!(*expr, Expr::ScalarFunction(ref f) if f.name() == "pg_text"));
        let out = document_cast(cast_to(DataType::Utf8), &schema, &pg_text).unwrap();
        assert!(matches!(out.data, Expr::ScalarFunction(_)));
        // A cast to another type stays.
        let out = document_cast(cast_to(DataType::Int64), &schema, &pg_text).unwrap();
        assert!(!out.transformed);
    }

    #[test]
    fn a_map_is_written_as_a_json_object_and_a_large_list_as_an_array() {
        let values = Int64Array::from(vec![1, 2]);
        let map = MapArray::new_from_strings(["a", "b"].into_iter(), &values, &[0, 2]).unwrap();
        assert!(is_nested(map.data_type()));
        let mut text = String::new();
        write_json(&mut text, &map, 0);
        assert_eq!(text, r#"{"a": 1, "b": 2}"#);

        let large =
            LargeListArray::from_iter_primitive::<teseladb_columns::array::types::Int64Type, _, _>(
                vec![Some(vec![Some(1), None])],
            );
        let mut text = String::new();
        write_json(&mut text, &large, 0);
        assert_eq!(text, "[1, null]");
    }

    #[test]
    fn a_path_through_a_null_subdocument_gives_null_not_the_childs_stale_value() {
        // `address` is NULL in the row, but its child column still holds a value there, as arrow allows.
        let city = Fields::from(vec![Field::new("city", DataType::Utf8, true)]);
        let address = StructArray::try_new(
            city.clone(),
            vec![Rc::new(StringArray::from(vec!["stale"])) as ArrayRef],
            Some(NullBuffer::from(vec![false])),
        )
        .unwrap();
        let document: ArrayRef = Rc::new(
            StructArray::try_new(
                Fields::from(vec![Field::new("address", DataType::Struct(city), true)]),
                vec![Rc::new(address) as ArrayRef],
                None,
            )
            .unwrap(),
        );
        let names = ["address".to_owned(), "city".to_owned()];
        assert_eq!(field_text(&document, 0, &names), None);
        assert_eq!(field_text(&document, 0, &names[..1]), None);
    }
}
