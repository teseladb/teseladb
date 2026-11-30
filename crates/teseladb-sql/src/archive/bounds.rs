//! The least and the greatest value of a column in a row group of an archived file from the file's statistics (025,
//! the original's `AggregateStatistics` for `min` and `max`), only where they are exact for the column's type.
//!
//! The writer keeps a row group's least and greatest value of each column, and may cut those of a text or a binary
//! column; a cut bound is marked as such (`min_is_exact`, `max_is_exact`), and is then only a bound. A double's
//! statistics leave NaN out and do not tell `-0.0` from `0.0`, where the kernels of `min` and `max` place them: no
//! double column is answered. The answer is the row group's: a caller whose read takes only part of a row group (the
//! keys of a span, a window hidden at its mark) reads it instead.

use teseladb_columns::array::{Array, ArrayRef};
use teseladb_columns::datatypes::{DataType, Schema, TimeUnit};
use teseladb_parquet::format::arrow::arrow_reader::statistics::StatisticsConverter;
use teseladb_parquet::format::file::metadata::ParquetMetaData;

/// The least and the greatest value of column `field` of `schema` (the file's) among the rows of row group `group`
/// of the file whose footer is `metadata`, each an array of one row of the column's type, when the file's statistics
/// give them exactly: an integer, a date in milliseconds, a boolean or a text column whose bounds the writer did not
/// cut. `None` otherwise (another type, no statistics, a row group whose values are all NULL, a cut bound).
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
    if !stats.min_is_exact() || !stats.max_is_exact() {
        return None;
    }
    let converter =
        StatisticsConverter::try_new(field, schema, metadata.file_metadata().schema_descr())
            .ok()?;
    let groups = std::slice::from_ref(rg);
    let mins = converter.row_group_mins(groups.iter()).ok()?;
    let maxes = converter.row_group_maxes(groups.iter()).ok()?;
    let one = |a: &ArrayRef| a.len() == 1 && !a.is_null(0) && a.data_type() == data_type;
    (one(&mins) && one(&maxes)).then_some((mins, maxes))
}
