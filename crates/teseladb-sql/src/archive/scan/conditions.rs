//! The conditions of an archive scan over a file: its filter without the key's conditions and field by field, the
//! bounds of a row group's statistics, the key bounds a row group meets, and the bloom filters a value is checked
//! against.

use super::*;

/// A file that does not read: `DataCorruptionDetected` (347).
pub(super) fn corrupt(e: impl std::fmt::Display) -> teseladb_sqlplan::common::SqlError {
    error::data_corruption(format!("an archive file does not read: {e}"))
}

/// The filter without its conditions on a field of the documents named [`KEY_COLUMN`]: the statistics and the pages
/// of a file's column of that name are those of the keys, not of the field, and would rule out rows the filter keeps.
/// Dropping a conjunct lets through more rows, never fewer; the plan applies the whole filter again.
pub(super) fn without_key_conditions(filter: Document) -> Option<Document> {
    fn names_key(filter: &Document) -> bool {
        filter.iter().any(|(key, value)| match (key, value) {
            ("$and" | "$or", Value::Array(parts)) => parts.iter().any(|part| match part {
                Value::Document(part) => names_key(part),
                _ => false,
            }),
            (field, _) => field == KEY_COLUMN,
        })
    }
    let parts = match filter.get("$and") {
        Some(Value::Array(parts)) if filter.iter().count() == 1 => parts.clone(),
        _ => return (!names_key(&filter)).then_some(filter),
    };
    let mut kept: Vec<Value> = parts
        .into_iter()
        .filter(|part| !matches!(part, Value::Document(part) if names_key(part)))
        .collect();
    match kept.len() {
        0 => None,
        1 => match kept.pop() {
            Some(Value::Document(part)) => Some(part),
            _ => None,
        },
        _ => Some(Document::new().with("$and", kept)),
    }
}

/// The top-level fields a filter names, its operators' arguments aside.
pub(super) fn filter_fields(filter: Option<&Document>) -> Vec<String> {
    fn walk(filter: &Document, out: &mut Vec<String>) {
        for (key, value) in filter.iter() {
            match (key, value) {
                ("$and" | "$or", Value::Array(parts)) => {
                    for part in parts {
                        if let Value::Document(part) = part {
                            walk(part, out);
                        }
                    }
                }
                (field, _) if !field.starts_with('$') && !out.iter().any(|f| f == field) => {
                    out.push(field.to_owned());
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    if let Some(filter) = filter {
        walk(filter, &mut out);
    }
    out
}

/// The conditions of a filter that is a conjunction of conditions on fields, by field; `None` for any other.
pub(super) fn per_field(filter: &Document) -> Option<Vec<(String, Document)>> {
    fn walk(filter: &Document, out: &mut Vec<(String, Document)>) -> bool {
        filter.iter().all(|(key, value)| match (key, value) {
            ("$and", Value::Array(parts)) => parts.iter().all(|part| match part {
                Value::Document(part) => walk(part, out),
                _ => false,
            }),
            (field, Value::Document(ops)) if !field.starts_with('$') => {
                out.push((field.to_owned(), Document::new().with(field, ops.clone())));
                true
            }
            _ => false,
        })
    }
    let mut out = Vec::new();
    walk(filter, &mut out).then_some(out)
}

/// A document of one field's bound, or empty when there is none.
pub(super) fn bound_doc(field: &str, value: Option<Value>) -> Document {
    match value {
        Some(value) => Document::new().with(field, value),
        None => Document::new(),
    }
}

/// The least and greatest values of `fields` in row group `group`, as its statistics give them.
pub(super) fn group_bounds(
    metadata: &ParquetMetaData,
    schema: &Schema,
    group: usize,
    fields: &[&str],
) -> Result<Bounds, teseladb_sqlplan::common::SqlError> {
    let mut bounds = Bounds::default();
    for &field in fields {
        let Ok(converter) =
            StatisticsConverter::try_new(field, schema, metadata.file_metadata().schema_descr())
        else {
            continue;
        };
        let rg = std::slice::from_ref(metadata.row_group(group));
        let mins = converter.row_group_mins(rg.iter()).map_err(corrupt)?;
        let maxes = converter.row_group_maxes(rg.iter()).map_err(corrupt)?;
        let (min, max) = match field == KEY_COLUMN {
            true => (binary_at(mins.as_ref()), binary_at(maxes.as_ref())),
            false => (value_at(mins.as_ref(), 0), value_at(maxes.as_ref(), 0)),
        };
        if let (Some(min), Some(max)) = (min, max) {
            bounds.min = std::mem::take(&mut bounds.min).with(field, min);
            bounds.max = std::mem::take(&mut bounds.max).with(field, max);
        }
    }
    Ok(bounds)
}

/// The first value of a binary array as a BSON binary (the keys' bounds).
fn binary_at(array: &dyn Array) -> Option<Value> {
    let array = array.as_any().downcast_ref::<BinaryArray>()?;
    (!array.is_empty() && !array.is_null(0))
        .then(|| Value::Binary { subtype: 0, bytes: array.value(0).to_vec() })
}

/// Whether a row group whose keys lie between the bounds of [`KEY_COLUMN`] may hold a key of `keys`.
pub(super) fn key_bounds_meet(bounds: &Bounds, keys: &(Vec<u8>, Vec<u8>)) -> bool {
    let (Some(Value::Binary { bytes: min, .. }), Some(Value::Binary { bytes: max, .. })) =
        (bounds.min.get(KEY_COLUMN), bounds.max.get(KEY_COLUMN))
    else {
        return true;
    };
    // A cut statistic of a binary column stays a bound: the writer cuts a minimum short and raises a cut maximum.
    max.as_slice() >= keys.0.as_slice() && (keys.1.is_empty() || min.as_slice() < keys.1.as_slice())
}

/// The values the filter asks for by equality on a column with a Bloom filter, for each row group, with the range
/// of the group's filter and the value's bytes as the format hashes them.
pub(super) fn bloom_checks(
    metadata: &ParquetMetaData,
    schema: &Schema,
    groups: &[usize],
    filter: Option<&Document>,
) -> Vec<BloomCheck> {
    let Some(conditions) = filter.and_then(per_field) else { return Vec::new() };
    let descr = metadata.file_metadata().schema_descr();
    let mut checks = Vec::new();
    for (field, condition) in conditions {
        let Some(Value::Document(ops)) = condition.get(&field) else { continue };
        let Some(value) = ops.get("$eq") else { continue };
        if schema.index_of(&field).is_err() {
            continue;
        }
        let Some(column) =
            (0..descr.num_columns()).find(|&c| descr.column(c).path().parts() == [field.as_str()])
        else {
            continue;
        };
        let Some(bytes) = hashed_bytes(descr.column(column).physical_type(), value) else {
            continue;
        };
        for &group in groups {
            let chunk = metadata.row_group(group).column(column);
            let (Some(offset), Some(length)) =
                (chunk.bloom_filter_offset(), chunk.bloom_filter_length())
            else {
                continue;
            };
            let (Ok(offset), Ok(length)) = (u64::try_from(offset), u64::try_from(length)) else {
                continue;
            };
            checks.push(BloomCheck { group, range: offset..offset + length, value: bytes.clone() });
        }
    }
    checks
}

/// The byte range of the Bloom filter of [`KEY_COLUMN`] in row group `group`, when the file wrote one.
pub(super) fn key_filter_range(metadata: &ParquetMetaData, group: usize) -> Option<Range<u64>> {
    let descr = metadata.file_metadata().schema_descr();
    let column =
        (0..descr.num_columns()).find(|&c| descr.column(c).path().parts() == [KEY_COLUMN])?;
    let chunk = metadata.row_group(group).column(column);
    let offset = u64::try_from(chunk.bloom_filter_offset()?).ok()?;
    let length = u64::try_from(chunk.bloom_filter_length()?).ok()?;
    Some(offset..offset + length)
}

/// The bytes the format hashes for `value` in a column of `physical` type, when the value has exactly that type's
/// meaning; `None` makes no check.
fn hashed_bytes(physical: PhysicalType, value: &Value) -> Option<Vec<u8>> {
    Some(match (physical, value) {
        (PhysicalType::INT64, Value::Int64(v)) => v.to_le_bytes().to_vec(),
        (PhysicalType::INT64, Value::Int32(v)) => i64::from(*v).to_le_bytes().to_vec(),
        (PhysicalType::INT64, Value::DateTime(v)) => v.to_le_bytes().to_vec(),
        (PhysicalType::INT32, Value::Int32(v)) => v.to_le_bytes().to_vec(),
        (PhysicalType::BYTE_ARRAY, Value::String(v)) => v.as_bytes().to_vec(),
        (PhysicalType::FIXED_LEN_BYTE_ARRAY, Value::ObjectId(v)) => v.to_vec(),
        _ => return None,
    })
}
