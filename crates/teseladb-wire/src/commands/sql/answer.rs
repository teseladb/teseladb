//! What a statement of the `sql` command answers: its columns and its rows as documents, or the messages of the Arrow
//! stream when the cursor is asked for as Arrow (FR-074, FR-076), and the statement's errors with their codes.

use super::*;

/// The columns of `schema` and the rows of `batches`.
pub(super) fn answer_of(schema: &Schema, batches: &[Batch]) -> Result<SqlAnswer, CommandError> {
    let columns = columns_of(schema);
    let mut rows = Vec::with_capacity(batches.iter().map(RecordBatch::num_rows).sum());
    for batch in batches {
        rows.extend(rows_of(batch, &columns)?);
    }
    Ok(SqlAnswer { columns, rows, explained: None })
}

/// The names and the types of the columns of a result of `schema`; a name that repeats gets `_2`, `_3`…
/// (`contracts/sql-command.md`).
#[must_use]
pub fn columns_of(schema: &Schema) -> Vec<(String, String)> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut columns = Vec::with_capacity(schema.fields().len());
    for field in schema.fields() {
        let n = seen.entry(field.name().as_str()).or_insert(0);
        *n += 1;
        let name = if *n == 1 { field.name().clone() } else { format!("{}_{n}", field.name()) };
        columns.push((name, field.data_type().to_string()));
    }
    columns
}

/// A document for each row of `batch`, with a key for each of `columns` ([`columns_of`] of its schema) in order.
///
/// # Errors
///
/// `BadValue` for a value without a BSON form (a decimal out of the range of Decimal128).
pub fn rows_of(batch: &Batch, columns: &[(String, String)]) -> Result<Vec<Document>, CommandError> {
    let mut rows = Vec::with_capacity(batch.num_rows());
    for row in 0..batch.num_rows() {
        let mut document = Document::new();
        for (i, (name, _)) in columns.iter().enumerate() {
            document.push(name.as_str(), value_at(batch.column(i).as_ref(), row)?);
        }
        rows.push(document);
    }
    Ok(rows)
}

/// The field of a document of a statement's cursor asked for as Arrow ([`SqlWant::arrow`]): the bytes of messages of
/// the Arrow stream, each with its marker and its length, as the stream writes them (the contract of the HTTP and Flight SQL ports).
pub const ARROW_BYTES: &str = "ipc";
/// The most bytes of messages a document carries: a batch whose messages pass it goes in two halves, so that a
/// document stays under the largest document of 16 MiB.
pub const ARROW_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

fn arrow_error(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(crate::error::INTERNAL_ERROR, format!("the rows do not write as Arrow: {e}"))
}

fn arrow_document(bytes: Vec<u8>) -> Document {
    Document::new().with(ARROW_BYTES, Value::Binary { subtype: 0, bytes })
}

/// The bytes of the messages that document `doc` of a cursor asked for as Arrow carries.
#[must_use]
pub fn arrow_bytes(doc: &Document) -> Option<&[u8]> {
    match doc.get(ARROW_BYTES) {
        Some(Value::Binary { bytes, .. }) => Some(bytes.as_slice()),
        _ => None,
    }
}

/// The schema of the Arrow messages of a result of `schema`: its fields, with their types, nullability and metadata,
/// named with the unique names of `columns` ([`columns_of`]), as the rows' keys are (FR-074, FR-076).
#[must_use]
pub fn stream_schema(schema: &Schema, columns: &[(String, String)]) -> SchemaRef {
    let fields: Vec<teseladb_columns::datatypes::Field> = schema
        .fields()
        .iter()
        .zip(columns)
        .map(|(field, (name, _))| (**field).clone().with_name(name.as_str()))
        .collect();
    Rc::new(Schema::new(fields))
}

/// The document of the schema message of a result of Arrow schema `schema` ([`stream_schema`]): the first a cursor
/// asked for as Arrow gives.
///
/// # Errors
///
/// `InternalError` for a type the format does not write.
pub fn arrow_schema_document(schema: &Schema) -> Result<Document, CommandError> {
    let mut bytes = Vec::new();
    teseladb_columns::ipc::schema_message(schema).map_err(arrow_error)?.encapsulate(&mut bytes);
    Ok(arrow_document(bytes))
}

/// The documents of the messages of `batch` (its dictionaries, then the batch) under Arrow schema `schema`: one, or
/// more when they pass [`ARROW_DOCUMENT_BYTES`]; none for a batch without rows. The batch's columns go as they are,
/// with the types the statement gave them.
///
/// # Errors
///
/// `InternalError` for a batch that does not fit `schema` or a type the format does not write.
pub fn arrow_documents(batch: &Batch, schema: &SchemaRef) -> Result<Vec<Document>, CommandError> {
    if batch.num_rows() == 0 {
        return Ok(Vec::new());
    }
    // A result without columns keeps its rows by their count.
    let batch =
        with_rows(schema, batch.columns().to_vec(), batch.num_rows()).map_err(arrow_error)?;
    let mut out = Vec::new();
    arrow_halves(&batch, &mut out)?;
    Ok(out)
}

/// How a statement's batches go to its cursor: its columns for the rows, its Arrow schema for the messages, and
/// whether the schema's message went already (FR-073, FR-074, FR-076).
#[derive(Debug, Clone)]
pub struct SqlShape {
    /// The names, made unique, and the types of its columns.
    pub columns: Vec<(String, String)>,
    /// The schema of its Arrow messages.
    pub arrow: SchemaRef,
    schema_given: bool,
}

impl SqlShape {
    /// The shape of a result of `schema` ([`columns_of`], [`stream_schema`]).
    #[must_use]
    pub fn of(schema: &Schema) -> SqlShape {
        let columns = columns_of(schema);
        let arrow = stream_schema(schema, &columns);
        SqlShape { columns, arrow, schema_given: false }
    }

    /// The shape of a result with `columns`, whose Arrow messages have schema `arrow`.
    #[must_use]
    pub fn with(columns: Vec<(String, String)>, arrow: SchemaRef) -> SqlShape {
        SqlShape { columns, arrow, schema_given: false }
    }

    /// The answer to an ask `want` with `batch` (none: no rows), `done` once nothing follows: its rows as documents,
    /// or its Arrow messages, after the schema's at the first ask for Arrow. An ask that takes nothing gives nothing.
    ///
    /// # Errors
    ///
    /// `BadValue` for a value without a BSON form; `InternalError` for a type the Arrow format does not write.
    pub fn part(
        &mut self,
        want: SqlWant,
        batch: Option<&Batch>,
        done: bool,
    ) -> Result<SqlPart, CommandError> {
        if want.empty {
            return Ok(SqlPart::default());
        }
        let mut documents = Vec::new();
        if want.arrow && !self.schema_given {
            documents.push(arrow_schema_document(&self.arrow)?);
            self.schema_given = true;
        }
        if let Some(batch) = batch {
            if want.arrow {
                documents.extend(arrow_documents(batch, &self.arrow)?);
            } else {
                documents.extend(rows_of(batch, &self.columns)?);
            }
        }
        Ok(SqlPart { documents, done })
    }
}

fn arrow_halves(batch: &RecordBatch, out: &mut Vec<Document>) -> Result<(), CommandError> {
    let mut bytes = Vec::new();
    for message in teseladb_columns::ipc::batch_messages(batch).map_err(arrow_error)? {
        message.encapsulate(&mut bytes);
    }
    let rows = batch.num_rows();
    if bytes.len() <= ARROW_DOCUMENT_BYTES || rows < 2 {
        out.push(arrow_document(bytes));
        return Ok(());
    }
    let half = rows / 2;
    arrow_halves(&compacted(batch, 0, half)?, out)?;
    arrow_halves(&compacted(batch, half, rows - half)?, out)
}

/// Rows `offset..offset + len` of `batch` in buffers of their own: a slice would keep, and the writer write, the
/// buffers of the whole batch.
fn compacted(batch: &RecordBatch, offset: usize, len: usize) -> Result<RecordBatch, CommandError> {
    use teseladb_columns::data::transform::MutableArrayData;
    let mut columns = Vec::with_capacity(batch.num_columns());
    for column in batch.columns() {
        let data = column.to_data();
        let mut copy = MutableArrayData::new(vec![&data], false, len);
        copy.try_extend(0, offset, offset + len).map_err(arrow_error)?;
        columns.push(teseladb_columns::array::make_array(copy.freeze()));
    }
    with_rows(&batch.schema(), columns, len).map_err(arrow_error)
}

/// The BSON value of row `row` of `array` (`contracts/sql-command.md`, types of the result).
fn value_at(array: &dyn Array, row: usize) -> Result<Value, CommandError> {
    // A column of type Null (`SELECT NULL AS role`, as Metabase writes) has no null buffer, so `is_null` is false.
    if array.is_null(row) || *array.data_type() == DataType::Null {
        return Ok(Value::Null);
    }
    if let Some(vector) = bson_vector_at(array, row) {
        return Ok(vector);
    }
    match array.data_type() {
        // A list view is a list (`contracts/sql-command.md`: List goes as an array), whatever its layout.
        DataType::List(_)
        | DataType::LargeList(_)
        | DataType::FixedSizeList(_, _)
        | DataType::ListView(_)
        | DataType::LargeListView(_) => {
            let scalar = ScalarValue::try_from_array(array, row).map_err(|e| command_error(&e))?;
            let values = match scalar {
                ScalarValue::List(list) => list.value(0),
                ScalarValue::LargeList(list) => list.value(0),
                ScalarValue::FixedSizeList(list) => list.value(0),
                ScalarValue::ListView(list) => list.value(0),
                ScalarValue::LargeListView(list) => list.value(0),
                _ => return Ok(Value::Null),
            };
            (0..values.len())
                .map(|i| value_at(values.as_ref(), i))
                .collect::<Result<_, _>>()
                .map(Value::Array)
        }
        // A map is a subdocument of its entries, each key written as its text, in the order the map keeps them.
        DataType::Map(_, _) => {
            let entries = array.as_map().value(row);
            let (keys, values) = (entries.column(0), entries.column(1));
            let mut document = Document::new();
            for entry in 0..entries.len() {
                let key = ScalarValue::try_from_array(keys.as_ref(), entry)
                    .map_err(|e| command_error(&e))?
                    .to_string();
                document.push(key.as_str(), value_at(values.as_ref(), entry)?);
            }
            Ok(Value::Document(document))
        }
        DataType::Struct(fields) => {
            let s = array.as_struct();
            let mut document = Document::new();
            for (i, field) in fields.iter().enumerate() {
                document.push(field.name().as_str(), value_at(s.column(i).as_ref(), row)?);
            }
            Ok(Value::Document(document))
        }
        _ => scalar_value(ScalarValue::try_from_array(array, row).map_err(|e| command_error(&e))?),
    }
}

/// Row `row` of a vector column (`VECTOR(n)` or `VECTOR`) as a BSON vector of float32, binary subtype 9 (026
/// FR-059). `None` for a column of another type and for a row with a NULL component, which goes as an array.
fn bson_vector_at(array: &dyn Array, row: usize) -> Option<Value> {
    use teseladb_columns::array::AsArray;
    use teseladb_columns::datatypes::Float32Type;
    use teseladb_sql::types::{VECTOR_FLOAT32, VECTOR_SUBTYPE, vector_dimensions};

    vector_dimensions(array.data_type())?;
    let values = match array.data_type() {
        DataType::FixedSizeList(..) => array.as_fixed_size_list().value(row),
        _ => array.as_list::<i32>().value(row),
    };
    let values = values.as_primitive::<Float32Type>();
    if values.null_count() > 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(2 + 4 * values.len());
    bytes.extend_from_slice(&[VECTOR_FLOAT32, 0]);
    values.values().iter().for_each(|v| bytes.extend_from_slice(&v.to_le_bytes()));
    Some(Value::Binary { subtype: VECTOR_SUBTYPE, bytes })
}

/// The BSON value of a scalar that is not a list or a structure.
fn scalar_value(scalar: ScalarValue) -> Result<Value, CommandError> {
    let micros_ms = |v: i64, unit: TimeUnit| match unit {
        TimeUnit::Second => v.saturating_mul(1_000),
        TimeUnit::Millisecond => v,
        TimeUnit::Microsecond => v.div_euclid(1_000),
        TimeUnit::Nanosecond => v.div_euclid(1_000_000),
    };
    Ok(match scalar {
        // A dictionary's value goes as the value it holds, by that value's type: a binary as binData, not as the text
        // of its bytes.
        ScalarValue::Dictionary(_, value) => return scalar_value(*value),
        ScalarValue::Boolean(Some(b)) => Value::Boolean(b),
        ScalarValue::Int8(Some(v)) => Value::Int64(v.into()),
        ScalarValue::Int16(Some(v)) => Value::Int64(v.into()),
        ScalarValue::Int32(Some(v)) => Value::Int64(v.into()),
        ScalarValue::Int64(Some(v)) => Value::Int64(v),
        ScalarValue::UInt8(Some(v)) => Value::Int64(v.into()),
        ScalarValue::UInt16(Some(v)) => Value::Int64(v.into()),
        ScalarValue::UInt32(Some(v)) => Value::Int64(v.into()),
        // A UInt64 above int64's largest goes whole as a decimal128 of scale 0: as a double it would lose its last
        // digits (18446744073709551615 would read 18446744073709552000).
        ScalarValue::UInt64(Some(v)) => match i64::try_from(v) {
            Ok(v) => Value::Int64(v),
            Err(_) => Decimal128::from_parts(false, u128::from(v), 0)
                .map(Value::Decimal128)
                .ok_or_else(|| CommandError::new(BAD_VALUE, "a UInt64 out of Decimal128"))?,
        },
        ScalarValue::Float32(Some(v)) => Value::Double(v.into()),
        ScalarValue::Float64(Some(v)) => Value::Double(v),
        // A decimal of 32 or 64 bits is a decimal as one of 128 bits is, with fewer digits: it goes as a decimal128
        // with its scale too (as text it would not read back into a decimal column).
        ScalarValue::Decimal32(Some(v), _, scale) => decimal_value(i128::from(v), scale)?,
        ScalarValue::Decimal64(Some(v), _, scale) => decimal_value(i128::from(v), scale)?,
        ScalarValue::Decimal128(Some(v), _, scale) => decimal_value(v, scale)?,
        ScalarValue::Utf8(Some(s))
        | ScalarValue::LargeUtf8(Some(s))
        | ScalarValue::Utf8View(Some(s)) => Value::String(s),
        ScalarValue::FixedSizeBinary(12, Some(bytes)) => {
            match <[u8; 12]>::try_from(bytes.as_slice()) {
                Ok(id) => Value::ObjectId(id),
                Err(_) => Value::Binary { subtype: 0, bytes },
            }
        }
        ScalarValue::Binary(Some(bytes))
        | ScalarValue::LargeBinary(Some(bytes))
        | ScalarValue::BinaryView(Some(bytes))
        | ScalarValue::FixedSizeBinary(_, Some(bytes)) => Value::Binary { subtype: 0, bytes },
        ScalarValue::TimestampSecond(Some(v), _) => Value::DateTime(micros_ms(v, TimeUnit::Second)),
        ScalarValue::TimestampMillisecond(Some(v), _) => Value::DateTime(v),
        ScalarValue::TimestampMicrosecond(Some(v), _) => {
            Value::DateTime(micros_ms(v, TimeUnit::Microsecond))
        }
        ScalarValue::TimestampNanosecond(Some(v), _) => {
            Value::DateTime(micros_ms(v, TimeUnit::Nanosecond))
        }
        ScalarValue::Date32(Some(days)) => {
            Value::DateTime(i64::from(days).saturating_mul(86_400_000))
        }
        ScalarValue::Date64(Some(ms)) => Value::DateTime(ms),
        ScalarValue::IntervalMonthDayNano(Some(v)) => Value::Document(
            Document::new()
                .with("months", i64::from(v.months))
                .with("days", i64::from(v.days))
                .with("nanos", v.nanoseconds),
        ),
        ScalarValue::IntervalYearMonth(Some(months)) => Value::Document(
            Document::new()
                .with("months", i64::from(months))
                .with("days", 0_i64)
                .with("nanos", 0_i64),
        ),
        ScalarValue::IntervalDayTime(Some(v)) => Value::Document(
            Document::new()
                .with("months", 0_i64)
                .with("days", i64::from(v.days))
                .with("nanos", i64::from(v.milliseconds).saturating_mul(1_000_000)),
        ),
        other if other.is_null() => Value::Null,
        other => Value::String(other.to_string()),
    })
}

/// The decimal128 of the unscaled `value` of a decimal of scale `scale`; `BadValue` out of its range.
fn decimal_value(value: i128, scale: i8) -> Result<Value, CommandError> {
    Decimal128::from_parts(value < 0, value.unsigned_abs(), -i32::from(scale))
        .map(Value::Decimal128)
        .ok_or_else(|| CommandError::new(BAD_VALUE, "a decimal out of the range of Decimal128"))
}

/// The error of the command for `error`, with the code of `contracts/sql-command.md`.
pub fn command_error(error: &SqlError) -> CommandError {
    if let Some(coded) = teseladb_sqlexec::error::coded_of(error) {
        return CommandError::new(
            Code { code: coded.code, name: coded.name },
            coded.message.clone(),
        );
    }
    let text = error.to_string();
    let code = match error.find_root() {
        SqlError::SQL(e, _) if matches!(**e, ParserError::NotSupported(_)) => COMMAND_NOT_SUPPORTED,
        SqlError::SQL(..) => FAILED_TO_PARSE,
        SqlError::NotImplemented(_) => COMMAND_NOT_SUPPORTED,
        SqlError::Plan(m) if m.contains("not found") && m.starts_with("table") => {
            NAMESPACE_NOT_FOUND
        }
        SqlError::Plan(m) if is_type_mismatch(m) => TYPE_MISMATCH,
        _ => BAD_VALUE,
    };
    let unknown_column = matches!(
        error.find_root(),
        SqlError::SchemaError(e, _)
            if matches!(**e, teseladb_sqlplan::common::error::SchemaError::FieldNotFound { .. })
    );
    let mut error = CommandError::new(code, text);
    if code == COMMAND_NOT_SUPPORTED {
        // A statement out of scope (FR-022): the SQLSTATE the port of the BI tools gives for it.
        error.extra.insert("sqlState", Value::from("0A000"));
    } else if unknown_column {
        // An unknown column (`contracts/sql-command.md`): the command may sample the schema again (FR-019).
        error.extra.insert("sqlState", Value::from(UNKNOWN_COLUMN_SQLSTATE));
    }
    error
}

/// The SQLSTATE of a column the schema does not have.
const UNKNOWN_COLUMN_SQLSTATE: &str = "42703";

/// Whether `error` is that of a fragment that found its collection's schema at a newer version than the one its
/// statement was planned with (F013, `teseladb_sql::schema_gate`): the statement is planned again.
pub(super) fn is_schema_changed(error: &CommandError) -> bool {
    error.code == COMMAND_NOT_SUPPORTED
        && error.errmsg.contains(teseladb_sql::schema_gate::PLANNED_WITH)
}

/// Whether `error` is that of a column the schema of a table does not have.
pub(super) fn is_unknown_column(error: &CommandError) -> bool {
    error.extra.get("sqlState") == Some(&Value::from(UNKNOWN_COLUMN_SQLSTATE))
}

/// Whether a planning error says that the types of an expression do not fit together (contract: `TypeMismatch`):
/// the analyzer's coercion finds no common type for an operator, or no signature of a function for its arguments.
fn is_type_mismatch(message: &str) -> bool {
    const TYPE_ERRORS: [&str; 4] = [
        "Cannot infer common",
        "Cannot coerce",
        "Failed to coerce arguments",
        "No function matches the given name and argument types",
    ];
    TYPE_ERRORS.iter().any(|prefix| message.contains(prefix))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_uint64_above_int64_goes_whole_as_a_decimal128_and_one_within_as_an_int64() {
        let largest = scalar_value(ScalarValue::UInt64(Some(u64::MAX))).expect("value");
        let whole = Decimal128::from_parts(false, u128::from(u64::MAX), 0).expect("decimal");
        assert_eq!(largest, Value::Decimal128(whole));
        let within = scalar_value(ScalarValue::UInt64(Some(42))).expect("value");
        assert_eq!(within, Value::Int64(42));
    }

    #[test]
    fn a_decimal_of_32_or_64_bits_goes_as_a_decimal128_with_its_scale_as_one_of_128_bits_does() {
        let expected = Value::Decimal128(Decimal128::from_parts(true, 150, -2).expect("decimal"));
        let narrow = scalar_value(ScalarValue::Decimal32(Some(-150), 9, 2)).expect("value");
        let wide = scalar_value(ScalarValue::Decimal64(Some(-150), 18, 2)).expect("value");
        let widest = scalar_value(ScalarValue::Decimal128(Some(-150), 38, 2)).expect("value");
        assert_eq!((narrow, wide), (expected.clone(), expected.clone()));
        assert_eq!(widest, expected);
        let negative_scale = scalar_value(ScalarValue::Decimal64(Some(7), 18, -3)).expect("value");
        let thousands = Decimal128::from_parts(false, 7, 3).expect("decimal");
        assert_eq!(negative_scale, Value::Decimal128(thousands));
    }

    #[test]
    fn a_list_view_goes_as_an_array_as_a_list_does() {
        use teseladb_columns::array::{LargeListViewArray, ListViewArray};
        use teseladb_columns::datatypes::Int64Type;

        let rows = vec![Some(vec![Some(1), Some(2)]), None];
        let view = ListViewArray::from_iter_primitive::<Int64Type, _, _>(rows.clone());
        let large = LargeListViewArray::from_iter_primitive::<Int64Type, _, _>(rows);
        let expected = Value::Array(vec![Value::Int64(1), Value::Int64(2)]);
        assert_eq!(value_at(&view, 0).expect("value"), expected);
        assert_eq!(value_at(&large, 0).expect("value"), expected);
        assert_eq!(value_at(&view, 1).expect("value"), Value::Null);
    }

    /// 026 FR-059: a vector column, `VECTOR(n)` or `VECTOR`, goes as a BSON vector of float32 (binary subtype 9); a
    /// list of other numbers is still an array.
    #[test]
    fn a_vector_goes_as_a_bson_vector_of_float32() {
        use teseladb_columns::array::{FixedSizeListArray, Float32Array, ListArray};
        use teseladb_columns::datatypes::{Float32Type, Int64Type};
        use teseladb_sql::types::{VECTOR_FLOAT32, VECTOR_SUBTYPE, vector_type};

        let DataType::FixedSizeList(vector_element, _) = vector_type(2) else {
            panic!("a fixed-size list")
        };
        let bson = |values: &[f32]| {
            let mut bytes = vec![VECTOR_FLOAT32, 0];
            values.iter().for_each(|v| bytes.extend_from_slice(&v.to_le_bytes()));
            Value::Binary { subtype: VECTOR_SUBTYPE, bytes }
        };
        let values = Rc::new(Float32Array::from(vec![1.5, -2.0, 0.25, 4.0]));
        let fixed = FixedSizeListArray::new(vector_element, 2, values, None);
        assert_eq!(value_at(&fixed, 0).expect("value"), bson(&[1.5, -2.0]));
        assert_eq!(value_at(&fixed, 1).expect("value"), bson(&[0.25, 4.0]));
        let variable = ListArray::from_iter_primitive::<Float32Type, _, _>(vec![
            Some(vec![Some(1.0), Some(2.0), Some(3.0)]),
            None,
        ]);
        assert_eq!(value_at(&variable, 0).expect("value"), bson(&[1.0, 2.0, 3.0]));
        assert_eq!(value_at(&variable, 1).expect("value"), Value::Null);
        // A component that is NULL has no float32 to write: the row stays an array.
        let holed =
            ListArray::from_iter_primitive::<Float32Type, _, _>(vec![Some(vec![Some(1.0), None])]);
        assert_eq!(
            value_at(&holed, 0).expect("value"),
            Value::Array(vec![Value::Double(1.0), Value::Null])
        );
        let numbers = ListArray::from_iter_primitive::<Int64Type, _, _>(vec![Some(vec![Some(1)])]);
        assert_eq!(value_at(&numbers, 0).expect("value"), Value::Array(vec![Value::Int64(1)]));
    }

    #[test]
    fn a_dictionary_value_goes_as_the_value_it_holds() {
        use teseladb_columns::datatypes::DataType;

        let binary = ScalarValue::Dictionary(
            Box::new(DataType::Int32),
            Box::new(ScalarValue::Binary(Some(vec![0x61]))),
        );
        assert_eq!(
            scalar_value(binary).expect("value"),
            Value::Binary { subtype: 0, bytes: vec![0x61] }
        );
        let number = ScalarValue::Dictionary(
            Box::new(DataType::Int32),
            Box::new(ScalarValue::Int32(Some(7))),
        );
        assert_eq!(scalar_value(number).expect("value"), Value::Int64(7));
    }

    #[test]
    fn a_map_goes_as_a_subdocument_of_its_entries_in_their_order() {
        use teseladb_columns::array::{Int64Builder, MapBuilder, StringBuilder};

        let mut builder = MapBuilder::new(None, StringBuilder::new(), Int64Builder::new());
        builder.keys().append_value("b");
        builder.values().append_value(2);
        builder.keys().append_value("a");
        builder.values().append_value(1);
        builder.append(true).expect("entry");
        builder.append(true).expect("empty entry");
        let map = builder.finish();
        let first = Document::new().with("b", 2_i64).with("a", 1_i64);
        assert_eq!(value_at(&map, 0).expect("value"), Value::Document(first));
        assert_eq!(value_at(&map, 1).expect("value"), Value::Document(Document::new()));
    }
}
