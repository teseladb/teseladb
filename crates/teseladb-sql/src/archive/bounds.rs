//! The rows, and the least and the greatest value of a column, of a row group of an archived file from the file's
//! statistics (025 T240, the original's `AggregateStatistics` for `count(*)`, `min` and `max`), only where they are
//! exact for the column's type and for the read.
//!
//! The writer keeps a row group's least and greatest value of each column, and may cut those of a text or a binary
//! column; a cut bound is marked as such (`min_is_exact`, `max_is_exact`), and is then only a bound. A double's
//! statistics are in the order SQL's `min` and `max` follow ([`f64::total_cmp`]: `-0.0` before `0.0`), leave NaNs
//! out and count them; the file's own record ([`super::file::META_NANS`]) gives the least and the greatest NaN of
//! each row group that holds one, so a double column is answered too. A row group whose values are all NULL gives
//! NULL, as `min` and `max` over no value.
//!
//! The answer is the row group's: a read takes it whole only when every row of the row group is a row of the read
//! ([`group_answer`]): its keys inside the read's keys, and none of them a key the local part of the read holds
//! again (a document written over a released one, which the read takes from the local part instead). The rows of a
//! file all lie in its window by construction (the archive job writes the documents of one window into it). Any
//! other row group is read.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Float64Array, RecordBatch, new_null_array};
use teseladb_columns::datatypes::{DataType, Schema, SchemaRef, TimeUnit};
use teseladb_parquet::format::arrow::arrow_reader::statistics::StatisticsConverter;
use teseladb_parquet::format::file::metadata::ParquetMetaData;
use teseladb_sqlexec::statistics::{ArchiveShape, bound_states, count_states};
use teseladb_sqlplan::common::{Result, SqlError};

use super::FileRead;
use super::file::{KEY_COLUMN, nans_in};

/// The least and the greatest value of column `field` of `schema` (the file's) among the rows of row group `group`
/// of the file whose footer is `metadata`, each an array of one row of the column's type, when the file's statistics
/// give them exactly: an integer, a double, a date in milliseconds, a boolean or a text column whose bounds the
/// writer did not cut; NULL for a row group whose values are all NULL. `None` otherwise (another type, no
/// statistics, a cut bound, a double column with NaNs the file does not say).
#[must_use]
pub fn row_group_min_max(
    metadata: &ParquetMetaData,
    schema: &Schema,
    group: usize,
    field: &str,
) -> Option<(ArrayRef, ArrayRef)> {
    let data_type = schema.field_with_name(field).ok()?.data_type();
    let kept = matches!(
        data_type,
        DataType::Int64
            | DataType::Float64
            | DataType::Boolean
            | DataType::Utf8
            | DataType::Timestamp(TimeUnit::Millisecond, _)
    );
    if !kept || group >= metadata.num_row_groups() {
        return None;
    }
    let rg = metadata.row_group(group);
    let chunk = rg.columns().iter().find(|c| c.column_path().string() == field)?;
    let stats = chunk.statistics()?;
    let rows = u64::try_from(rg.num_rows()).ok()?;
    let nulls = stats.null_count_opt()?;
    if nulls == rows {
        return Some((new_null_array(data_type, 1), new_null_array(data_type, 1)));
    }
    if !stats.min_is_exact() || !stats.max_is_exact() {
        return None;
    }
    let converter =
        StatisticsConverter::try_new(field, schema, metadata.file_metadata().schema_descr())
            .ok()?;
    let groups = std::slice::from_ref(rg);
    let mins = converter.row_group_mins(groups.iter()).ok()?;
    let maxes = converter.row_group_maxes(groups.iter()).ok()?;
    if *data_type == DataType::Float64 {
        let values = rows.checked_sub(nulls)?;
        let nans = stats.nan_count_opt()?;
        let (lo, hi) = double_min_max(metadata, group, field, values, nans, &mins, &maxes)?;
        return Some((
            Rc::new(Float64Array::from(vec![lo])),
            Rc::new(Float64Array::from(vec![hi])),
        ));
    }
    let one = |a: &ArrayRef| a.len() == 1 && !a.is_null(0) && a.data_type() == data_type;
    (one(&mins) && one(&maxes)).then_some((mins, maxes))
}

/// The least and the greatest of the `values` values (not NULL) of a double column in a row group, `nans` of them
/// NaN: the statistics' bounds of the numbers, and the file's least and greatest NaN of the row group, in total order.
fn double_min_max(
    metadata: &ParquetMetaData,
    group: usize,
    field: &str,
    values: u64,
    nans: u64,
    mins: &ArrayRef,
    maxes: &ArrayRef,
) -> Option<(f64, f64)> {
    let found = |a: &ArrayRef| {
        let a = a.as_any().downcast_ref::<Float64Array>()?;
        (a.len() == 1 && !a.is_null(0)).then(|| a.value(0))
    };
    let numbers = match values.checked_sub(nans)? {
        0 => None,
        _ => {
            let (lo, hi) = (found(mins)?, found(maxes)?);
            // The statistics of a row group with numbers leave the NaNs out.
            if lo.is_nan() || hi.is_nan() {
                return None;
            }
            Some((lo, hi))
        }
    };
    let nan_bounds = match nans {
        0 => None,
        _ => Some(nans_in(metadata.file_metadata().key_value_metadata(), group, field)??),
    };
    [numbers, nan_bounds].into_iter().flatten().reduce(|(a, b), (c, d)| {
        (if c.total_cmp(&a).is_lt() { c } else { a }, if b.total_cmp(&d).is_lt() { d } else { b })
    })
}

/// What a row group a read takes whole gives from its statistics alone.
#[derive(Debug, Clone)]
pub struct GroupAnswer {
    /// The row group.
    pub group: usize,
    /// Its rows.
    pub rows: u64,
    /// The least and the greatest value of each asked column, in the order they were asked, each an array of one
    /// row of the column's type (NULL when the row group has no value of it).
    pub bounds: Vec<(ArrayRef, ArrayRef)>,
}

/// What row group `group` of the file `read` reads, whose footer is `metadata` and whose schema is `schema`, gives
/// from its statistics alone: its rows and the least and greatest value of each of `columns`, when every row of the
/// row group is a row of the read and the statistics of each column are exact ([`row_group_min_max`]). `rewritten`
/// are the keys, in order, the local part of the read holds inside the read's keys (a document written over a
/// released one, or deleted): a row group whose keys may include one of them is read, since the read takes that key
/// from the local part. `None` sends the row group to be read.
#[must_use]
pub fn group_answer(
    metadata: &ParquetMetaData,
    schema: &Schema,
    group: usize,
    read: &FileRead,
    columns: &[String],
    rewritten: &[Vec<u8>],
) -> Option<GroupAnswer> {
    if group >= metadata.num_row_groups() {
        return None;
    }
    let rg = metadata.row_group(group);
    let keys = rg.columns().iter().find(|c| c.column_path().string() == KEY_COLUMN)?;
    let stats = keys.statistics()?;
    // A cut least key is a prefix of the least key, and a cut greatest key is raised: both stay bounds.
    let (least, greatest) = (stats.min_bytes_opt()?, stats.max_bytes_opt()?);
    let inside = least >= read.keys.0.as_slice()
        && (read.keys.1.is_empty() || greatest < read.keys.1.as_slice());
    if !inside || stats.null_count_opt().is_some_and(|n| n > 0) {
        return None;
    }
    let first = rewritten.partition_point(|k| k.as_slice() < least);
    if rewritten.get(first).is_some_and(|k| k.as_slice() <= greatest) {
        return None;
    }
    let bounds = columns
        .iter()
        .map(|column| row_group_min_max(metadata, schema, group, column))
        .collect::<Option<Vec<_>>>()?;
    Some(GroupAnswer { group, rows: u64::try_from(rg.num_rows()).ok()?, bounds })
}

/// Why [`group_answer`] gives `None` for row group `group` of `read`, as it decides it, step by step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    /// No such row group, or its `_key` column has no statistics, or no least or greatest key.
    KeyStatistics,
    /// Its keys do not all lie inside the read's.
    Span,
    /// Its `_key` column counts nulls, or a key the local part holds again lies between its bounds.
    Keys,
    /// A column's least or greatest value is not exact, or its rows do not count.
    Inexact,
}

/// The step of [`group_answer`] that refuses row group `group` of `read`; `None` when it answers it.
#[must_use]
pub fn group_unanswered(
    metadata: &ParquetMetaData,
    schema: &Schema,
    group: usize,
    read: &FileRead,
    columns: &[String],
    rewritten: &[Vec<u8>],
) -> Option<Unanswered> {
    if group >= metadata.num_row_groups() {
        return Some(Unanswered::KeyStatistics);
    }
    let rg = metadata.row_group(group);
    let Some(stats) = rg
        .columns()
        .iter()
        .find(|c| c.column_path().string() == KEY_COLUMN)
        .and_then(|k| k.statistics())
    else {
        return Some(Unanswered::KeyStatistics);
    };
    let (Some(least), Some(greatest)) = (stats.min_bytes_opt(), stats.max_bytes_opt()) else {
        return Some(Unanswered::KeyStatistics);
    };
    let inside = least >= read.keys.0.as_slice()
        && (read.keys.1.is_empty() || greatest < read.keys.1.as_slice());
    if !inside {
        return Some(Unanswered::Span);
    }
    let first = rewritten.partition_point(|k| k.as_slice() < least);
    if stats.null_count_opt().is_some_and(|n| n > 0)
        || rewritten.get(first).is_some_and(|k| k.as_slice() <= greatest)
    {
        return Some(Unanswered::Keys);
    }
    match group_answer(metadata, schema, group, read, columns, rewritten) {
        Some(_) => None,
        None => Some(Unanswered::Inexact),
    }
}

/// The states the partial half of the fragment's aggregation gives for the answered row group `answer`, of its output
/// `schema`: the count of its rows for a [`ArchiveShape::Count`], or each aggregate's least or greatest value for
/// [`ArchiveShape::Bounds`], whose row groups were answered for [`ArchiveShape::columns`].
///
/// # Errors
///
/// An answer without a column the aggregates name, or states of another type (the caller then reads the files).
pub fn group_states(
    schema: &SchemaRef,
    shape: &ArchiveShape,
    answer: &GroupAnswer,
) -> Result<RecordBatch> {
    let bounds = match shape {
        ArchiveShape::Count => return count_states(schema, answer.rows),
        ArchiveShape::Bounds(bounds) => bounds,
    };
    let columns = shape.columns();
    let values = bounds
        .iter()
        .map(|bound| {
            let at = columns.iter().position(|c| *c == bound.column)?;
            let (lo, hi) = answer.bounds.get(at)?;
            Some(Rc::clone(if bound.greatest { hi } else { lo }))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| SqlError::Internal("a row group answered without a column".into()))?;
    bound_states(schema, values)
}
