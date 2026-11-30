// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Runtime configuration, via [`ConfigOptions`]

use crate::common::error::{_config_err, _config_error};
use crate::common::format::{ExplainAnalyzeCategories, ExplainFormat, MetricType};
use crate::common::parquet_config::{
    DFParquetCompression, DFParquetEncoding, DFParquetStatistics, DFParquetWriterVersion,
    DFTimeUnit, RowGroupRangeAssignment,
};
use crate::common::parsers::{CompressionTypeVariant, CsvQuoteStyle};
use crate::common::utils::get_available_parallelism;
use crate::common::{Result, SqlError};
use std::any::Any;
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fmt::{self, Display};
use std::num::NonZeroUsize;
use std::str::FromStr;

/// A macro that wraps a configuration struct and automatically derives
/// [`Default`] and [`ConfigField`] for it, allowing it to be used
/// in the [`ConfigOptions`] configuration tree.
///
/// `transform` is used to normalize values before parsing.
///
/// For example,
///
/// ```text
/// config_namespace! {
///    /// Amazing config
///    pub struct MyConfig {
///        /// Field 1 doc
///        field1: String, transform = str::to_lowercase, default = "".to_string()
///
///        /// Field 2 doc
///        field2: usize, default = 232
///
///        /// Field 3 doc
///        field3: Option<usize>, default = None
///    }
/// }
/// ```
///
/// Will generate
///
/// ```text
/// /// Amazing config
/// #[derive(Debug, Clone)]
/// #[non_exhaustive]
/// pub struct MyConfig {
///     /// Field 1 doc
///     field1: String,
///     /// Field 2 doc
///     field2: usize,
///     /// Field 3 doc
///     field3: Option<usize>,
/// }
/// impl ConfigField for MyConfig {
///     fn set(&mut self, key: &str, value: &str) -> Result<()> {
///         let (key, rem) = key.split_once('.').unwrap_or((key, ""));
///         match key {
///             "field1" => {
///                 let value = str::to_lowercase(value);
///                 self.field1.set(rem, value.as_ref())
///             },
///             "field2" => self.field2.set(rem, value.as_ref()),
///             "field3" => self.field3.set(rem, value.as_ref()),
///             _ => _internal_err!(
///                 "Config value \"{}\" not found on MyConfig",
///                 key
///             ),
///         }
///     }
///
///     fn visit<V: Visit>(&self, v: &mut V, key_prefix: &str, _description: &'static str) {
///         let key = format!("{}.field1", key_prefix);
///         let desc = "Field 1 doc";
///         self.field1.visit(v, key.as_str(), desc);
///         let key = format!("{}.field2", key_prefix);
///         let desc = "Field 2 doc";
///         self.field2.visit(v, key.as_str(), desc);
///         let key = format!("{}.field3", key_prefix);
///         let desc = "Field 3 doc";
///         self.field3.visit(v, key.as_str(), desc);
///     }
/// }
///
/// impl Default for MyConfig {
///     fn default() -> Self {
///         Self {
///             field1: "".to_string(),
///             field2: 232,
///             field3: None,
///         }
///     }
/// }
/// ```
///
/// NB: Misplaced commas may result in nonsensical errors
#[macro_export]
macro_rules! config_namespace {
    (
        $(#[doc = $struct_d:tt])* // Struct-level documentation attributes
        $(#[deprecated($($struct_depr:tt)*)])? // Optional struct-level deprecated attribute
        $(#[allow($($struct_de:tt)*)])?
        $vis:vis struct $struct_name:ident {
            $(
                $(#[doc = $d:tt])* // Field-level documentation attributes
                $(#[deprecated($($field_depr:tt)*)])? // Optional field-level deprecated attribute
                $(#[allow($($field_de:tt)*)])?
                $field_vis:vis $field_name:ident : $field_type:ty,
                $(transform = $transform:expr,)?
                default = $default:expr
            )*$(,)*
        }
    ) => {
        $(#[doc = $struct_d])* // Apply struct documentation
        $(#[deprecated($($struct_depr)*)])? // Apply struct deprecation
        $(#[allow($($struct_de)*)])?
        #[derive(Debug, Clone, PartialEq)]
        $vis struct $struct_name {
            $(
                $(#[doc = $d])* // Apply field documentation
                $(#[deprecated($($field_depr)*)])? // Apply field deprecation
                $(#[allow($($field_de)*)])?
                $field_vis $field_name: $field_type,
            )*
        }

        impl $crate::common::config::ConfigField for $struct_name {
            fn set(&mut self, key: &str, value: &str) -> $crate::common::error::Result<()> {
                let (key, rem) = key.split_once('.').unwrap_or((key, ""));
                match key {
                    $(
                        stringify!($field_name) => {
                            // Safely apply deprecated attribute if present
                            // $(#[allow(deprecated)])?
                            {
                                $(let value = $transform(value);)? // Apply transformation if specified
                                let ret = self.$field_name.set(rem, value.as_ref());

                                ret
                            }
                        },
                    )*
                    _ => return $crate::common::error::_config_err!(
                        "Config value \"{}\" not found on {}", key, stringify!($struct_name)
                    )
                }
            }

            fn visit<V: $crate::common::config::Visit>(&self, v: &mut V, key_prefix: &str, _description: &'static str) {
                $(
                    let key = format!(concat!("{}.", stringify!($field_name)), key_prefix);
                    let desc = concat!($($d),*).trim();
                    self.$field_name.visit(v, key.as_str(), desc);
                )*
            }

            fn reset(&mut self, key: &str) -> $crate::common::error::Result<()> {
                let (key, rem) = key.split_once('.').unwrap_or((key, ""));
                match key {
                    $(
                        stringify!($field_name) => {
                                    {
                                if rem.is_empty() {
                                    let default_value: $field_type = $default;
                                    self.$field_name = default_value;
                                    Ok(())
                                } else {
                                    self.$field_name.reset(rem)
                                }
                            }
                        },
                    )*
                    _ => $crate::common::error::_config_err!(
                        "Config value \"{}\" not found on {}",
                        key,
                        stringify!($struct_name)
                    ),
                }
            }
        }
        impl Default for $struct_name {
            fn default() -> Self {
                Self {
                    $($field_name: $default),*
                }
            }
        }
    }
}

config_namespace! {
    /// Options related to catalog and directory scanning
    ///
    /// See also: [`SessionConfig`]
    pub struct CatalogOptions {
        /// Whether the default catalog and schema should be created automatically.
        pub create_default_catalog_and_schema: bool, default = true

        /// The default catalog name - this impacts what SQL queries use if not specified
        pub default_catalog: String, default = "teseladb".to_string()

        /// The default schema name - this impacts what SQL queries use if not specified
        pub default_schema: String, default = "public".to_string()

        /// Whether the tables of `information_schema` are there to be read.
        pub information_schema: bool, default = false

        /// When set together with `information_schema`, the `information_schema`
        /// of each catalog only describes the objects in that catalog. When not
        /// set, the `information_schema` of each catalog describes all catalogs.
        pub partition_information_schema: bool, default = false

        /// Location scanned to load tables for `default` schema
        pub location: Option<String>, default = None

        /// Type of `TableProvider` to use when loading `default` schema
        pub format: Option<String>, default = None

        /// Default value for `format.has_header` for `CREATE EXTERNAL TABLE`
        /// if not specified explicitly in the statement.
        pub has_header: bool, default = true

        /// Specifies whether newlines in (quoted) CSV values are supported.
        ///
        /// This is the default value for `format.newlines_in_values` for `CREATE EXTERNAL TABLE`
        /// if not specified explicitly in the statement.
        ///
        /// Parsing newlines in quoted values may be affected by execution behaviour such as
        /// parallel file scanning. Setting this to `true` ensures that newlines in values are
        /// parsed successfully, which may reduce performance.
        pub newlines_in_values: bool, default = false
    }
}

config_namespace! {
    /// Options related to SQL parser
    ///
    /// See also: [`SessionConfig`]
    pub struct SqlParserOptions {
        /// When set to true, SQL parser will parse float as decimal type
        pub parse_float_as_decimal: bool, default = false

        /// When set to true, SQL parser will normalize ident (convert ident to lowercase when not quoted).
        /// The node keeps the case of every name (025 FR-018), so it is false.
        pub enable_ident_normalization: bool, default = false

        /// When set to true, SQL parser will normalize options value (convert value to lowercase).
        /// Note that this option is ignored and will be removed in the future. All case-insensitive values
        /// are normalized automatically.
        pub enable_options_value_normalization: bool, default = false


        /// If true, permit lengths for `VARCHAR` such as `VARCHAR(20)`, but ignore the length. If
        /// false, error if a `VARCHAR` with a length is specified.
        pub support_varchar_with_length: bool, default = true

        /// If true, string types (VARCHAR, CHAR, Text, and String) are mapped to `Utf8View` during SQL planning.
        /// If false, they are mapped to `Utf8`.
        /// Default is true.
        pub map_string_types_to_utf8view: bool, default = true

        /// When set to true, the source locations relative to the original SQL
        /// query (i.e. `Span`) will be collected
        /// and recorded in the logical plan nodes.
        pub collect_spans: bool, default = false

        /// Specifies the recursion depth limit when parsing complex SQL Queries
        pub recursion_limit: ConfigNonZeroUsize, default = non_zero_usize_default(51)

        /// Specifies the default null ordering for query results. There are 4 options:
        /// - `nulls_max`: Nulls appear last in ascending order.
        /// - `nulls_min`: Nulls appear first in ascending order.
        /// - `nulls_first`: Nulls always be first in any order.
        /// - `nulls_last`: Nulls always be last in any order.
        pub default_null_ordering: String, default = "nulls_max".to_string()

        /// Disable this option to preserve explicit subquery ordering in the
        /// planned query.
        pub enable_subquery_sort_elimination: bool, default = true
    }
}

/// How the data an operator spills to disk is compressed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SpillCompression {
    /// Zstandard.
    Zstd,
    /// LZ4 in frames.
    Lz4Frame,
    /// No compression.
    #[default]
    Uncompressed,
}

impl FromStr for SpillCompression {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "zstd" => Ok(Self::Zstd),
            "lz4_frame" => Ok(Self::Lz4Frame),
            "uncompressed" | "" => Ok(Self::Uncompressed),
            other => Err(SqlError::Configuration(format!(
                "Invalid Spill file compression type: {other}. Expected one of: zstd, lz4_frame, uncompressed"
            ))),
        }
    }
}

impl ConfigField for SpillCompression {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, _: &str, value: &str) -> Result<()> {
        *self = SpillCompression::from_str(value)?;
        Ok(())
    }
}

impl Display for SpillCompression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let str = match self {
            Self::Zstd => "zstd",
            Self::Lz4Frame => "lz4_frame",
            Self::Uncompressed => "uncompressed",
        };
        write!(f, "{str}")
    }
}

/// A `usize` configuration value that rejects zero when set from strings.
///
/// Use this for options where zero is never a meaningful runtime value.
/// Invalid values return a configuration error through [`ConfigField`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigNonZeroUsize(NonZeroUsize);

/// Private helper for hard-coded defaults in `config_namespace!`, which cannot
/// use `?`. All external construction should use [`ConfigNonZeroUsize::try_new`].
const fn non_zero_usize_default(value: usize) -> ConfigNonZeroUsize {
    match NonZeroUsize::new(value) {
        Some(value) => ConfigNonZeroUsize(value),
        None => panic!("value must be greater than 0"),
    }
}

impl ConfigNonZeroUsize {
    /// Creates a [`ConfigNonZeroUsize`], returning a configuration error if
    /// `value` is zero.
    pub fn try_new(value: usize) -> Result<Self> {
        NonZeroUsize::new(value)
            .map(Self)
            .ok_or_else(|| _config_error!("value must be greater than 0"))
    }

    /// Returns the wrapped `usize`.
    pub const fn get(self) -> usize {
        self.0.get()
    }
}

impl From<ConfigNonZeroUsize> for usize {
    fn from(value: ConfigNonZeroUsize) -> Self {
        value.get()
    }
}

impl FromStr for ConfigNonZeroUsize {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_new(default_config_transform(s)?)
    }
}

impl ConfigField for ConfigNonZeroUsize {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if !key.is_empty() {
            return _config_err!(
                "Config field batch_size is a scalar ConfigNonZeroUsize and does not have nested field \"{}\"",
                key
            );
        }

        *self = ConfigNonZeroUsize::from_str(value)?;
        Ok(())
    }

    fn reset(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            Ok(())
        } else {
            _config_err!(
                "Config field batch_size is a scalar ConfigNonZeroUsize and does not have nested field \"{}\"",
                key
            )
        }
    }
}

impl Display for ConfigNonZeroUsize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.get())
    }
}

/// A `usize` configuration value that rejects 0 and 1 when set from strings.
///
/// Use this for options whose consumer divides the value in half to size an
/// internal buffer (e.g. a bounded channel capacity): values below 2 would
/// round down to a zero-capacity buffer and panic. Invalid values return a
/// configuration error through [`ConfigField`] instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigMinTwoUsize(usize);

/// Private helper for hard-coded defaults in `config_namespace!`, which cannot
/// use `?`. All external construction should use [`ConfigMinTwoUsize::try_new`].
const fn min_two_usize_default(value: usize) -> ConfigMinTwoUsize {
    if value >= 2 { ConfigMinTwoUsize(value) } else { panic!("value must be at least 2") }
}

impl ConfigMinTwoUsize {
    /// Creates a [`ConfigMinTwoUsize`], returning a configuration error if
    /// `value` is less than 2.
    pub fn try_new(value: usize) -> Result<Self> {
        if value >= 2 { Ok(Self(value)) } else { _config_err!("value must be at least 2") }
    }

    /// Returns the wrapped `usize`.
    pub const fn get(self) -> usize {
        self.0
    }
}

impl From<ConfigMinTwoUsize> for usize {
    fn from(value: ConfigMinTwoUsize) -> Self {
        value.get()
    }
}

impl FromStr for ConfigMinTwoUsize {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_new(default_config_transform(s)?)
    }
}

impl ConfigField for ConfigMinTwoUsize {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if !key.is_empty() {
            return _config_err!(
                "Config field max_buffered_batches_per_output_file is a scalar ConfigMinTwoUsize and does not have nested field \"{}\"",
                key
            );
        }

        *self = ConfigMinTwoUsize::from_str(value)?;
        Ok(())
    }

    fn reset(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            Ok(())
        } else {
            _config_err!(
                "Config field max_buffered_batches_per_output_file is a scalar ConfigMinTwoUsize and does not have nested field \"{}\"",
                key
            )
        }
    }
}

impl Display for ConfigMinTwoUsize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.get())
    }
}

/// Used for [`OptimizerOptions::default_filter_selectivity`] to represent
/// an integer percentage value, when valid values are 0 to 100 inclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConfigFilterSelectivity(u8);

/// Private helper for hard-coded defaults in `config_namespace!`, which cannot
/// use `?`. All external construction should use
/// [`ConfigFilterSelectivity::try_new`].
const fn filter_selectivity_default(value: u8) -> ConfigFilterSelectivity {
    if value <= 100 {
        ConfigFilterSelectivity(value)
    } else {
        panic!("value must be between 0 and 100")
    }
}

impl ConfigFilterSelectivity {
    fn try_from_i64(value: i64) -> Result<Self> {
        if (0..=100).contains(&value) {
            Ok(Self(value as u8))
        } else {
            _config_err!("value must be between 0 and 100, got {value}")
        }
    }

    /// Creates a [`ConfigFilterSelectivity`], returning a configuration error
    /// if `value` is greater than 100.
    pub fn try_new(value: u8) -> Result<Self> {
        Self::try_from_i64(i64::from(value))
    }

    /// Returns the wrapped `u8`.
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl From<ConfigFilterSelectivity> for u8 {
    fn from(value: ConfigFilterSelectivity) -> Self {
        value.get()
    }
}

impl FromStr for ConfigFilterSelectivity {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from_i64(default_config_transform::<i64>(s)?)
    }
}

impl ConfigField for ConfigFilterSelectivity {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if !key.is_empty() {
            return _config_err!(
                "Config field default_filter_selectivity is a scalar ConfigFilterSelectivity and does not have nested field \"{}\"",
                key
            );
        }

        *self = ConfigFilterSelectivity::from_str(value)?;
        Ok(())
    }

    fn reset(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            Ok(())
        } else {
            _config_err!(
                "Config field default_filter_selectivity is a scalar ConfigFilterSelectivity and does not have nested field \"{}\"",
                key
            )
        }
    }
}

impl Display for ConfigFilterSelectivity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.get())
    }
}

/// Policy for handling duplicate keys in Spark-compatible map-construction
/// functions (`map_from_arrays`, `map_from_entries`, `str_to_map`). Mirrors
/// Spark's [`spark.sql.mapKeyDedupPolicy`](https://github.com/apache/spark/blob/cf3a34e19dfcf70e2d679217ff1ba21302212472/sql/catalyst/src/main/scala/org/apache/spark/sql/internal/SQLConf.scala#L4961).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum MapKeyDedupPolicy {
    /// Raise `[DUPLICATED_MAP_KEY]` at runtime on any duplicate key.
    #[default]
    Exception,
    /// Keep the last occurrence of each duplicate key.
    LastWin,
}

impl FromStr for MapKeyDedupPolicy {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_uppercase().as_str() {
            "EXCEPTION" => Ok(Self::Exception),
            "LAST_WIN" => Ok(Self::LastWin),
            other => Err(SqlError::Configuration(format!(
                "Invalid MapKeyDedupPolicy: {other}. Expected one of: EXCEPTION, LAST_WIN"
            ))),
        }
    }
}

impl ConfigField for MapKeyDedupPolicy {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, _: &str, value: &str) -> Result<()> {
        *self = MapKeyDedupPolicy::from_str(value)?;
        Ok(())
    }
}

impl Display for MapKeyDedupPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let str = match self {
            Self::Exception => "EXCEPTION",
            Self::LastWin => "LAST_WIN",
        };
        write!(f, "{str}")
    }
}

/// The directory name Hive compliant writers use in place of a null partition value, and the
/// default for [`ExecutionOptions::listing_table_hive_default_partition_name`].
pub const HIVE_DEFAULT_PARTITION_NAME: &str = "__HIVE_DEFAULT_PARTITION__";

config_namespace! {
    /// Options related to query execution
    ///
    /// See also: [`SessionConfig`]
    pub struct ExecutionOptions {
        /// Default batch size while creating new batches, it's especially useful for
        /// buffer-in-memory batches since creating tiny batches would result in too much
        /// metadata memory consumption
        pub batch_size: ConfigNonZeroUsize, default = non_zero_usize_default(8192)

        /// A perfect hash join (see `HashJoinExec` for more details) will be considered
        /// if the range of keys (max - min) on the build side is < this threshold.
        /// This provides a fast path for joins with very small key ranges,
        /// bypassing the density check.
        ///
        /// Currently only supports cases where build_side.num_rows() < u32::MAX.
        /// Support for build_side.num_rows() >= u32::MAX will be added in the future.
        pub perfect_hash_join_small_build_threshold: usize, default = 1024

        /// The minimum required density of join keys on the build side to consider a
        /// perfect hash join (see `HashJoinExec` for more details). Density is calculated as:
        /// `(number of rows) / (max_key - min_key + 1)`.
        /// A perfect hash join may be used if the actual key density > this
        /// value.
        ///
        /// Currently only supports cases where build_side.num_rows() < u32::MAX.
        /// Support for build_side.num_rows() >= u32::MAX will be added in the future.
        pub perfect_hash_join_min_key_density: f64, default = 0.15

        /// When set to true, record batches will be examined between each operator and
        /// small batches will be coalesced into larger batches. This is helpful when there
        /// are highly selective filters or joins that could produce tiny output batches. The
        /// target batch size is determined by the configuration setting
        pub coalesce_batches: bool, default = true

        /// Has no effect after the table is created. Defaults to true.
        pub collect_statistics: bool, default = true

        /// Number of partitions for query execution. Increasing partitions can increase
        /// concurrency.
        ///
        /// Defaults to the number of CPU cores on the system
        pub target_partitions: usize, transform = ExecutionOptions::normalized_parallelism, default = get_available_parallelism()

        /// The default time zone
        ///
        /// Some functions, e.g. `now`, return timestamps in this time zone.
        /// This is also used to interpret timezone-naive timestamps in
        /// comparisons and subtraction with timezone-aware timestamps.
        pub time_zone: Option<ConfigTimeZone>, default = None

        /// Parquet options
        pub parquet: ParquetOptions, default = Default::default()

        /// Fan-out during initial physical planning.
        ///
        /// This is mostly use to plan `UNION` children in parallel.
        ///
        /// Defaults to the number of CPU cores on the system
        pub planning_concurrency: usize, transform = ExecutionOptions::normalized_parallelism, default = get_available_parallelism()

        /// When set to true, skips verifying that the schema produced by
        /// planning the input of `LogicalPlan::Aggregate` exactly matches the
        /// schema of the input plan.
        ///
        /// When set to false, if the schema does not match exactly
        /// (including nullability and metadata), a planning error will be raised.
        ///
        /// This is used to workaround bugs in the planner that are now caught by
        /// the new schema verification step.
        pub skip_physical_aggregate_schema_check: bool, default = false

        /// Whether aggregation uses the implementation from the major refactor
        /// completed in the 56.0.0 release. When set to `false`, aggregation
        /// falls back to the implementation used before 55.0.0.
        ///
        /// The fallback exists only as a workaround for bugs in the new
        /// implementation and will be removed, together with this option, after
        /// the 56.0.0 release.
        ///
        ///  for details.
        pub enable_migration_aggregate: bool, default = true

        /// Sets the compression codec used when spilling data to disk.
        ///
        /// Valid values are: uncompressed, lz4_frame, zstd. Note: lz4_frame offers faster
        /// (de)compression, but typically results in larger spill files. In contrast, zstd achieves
        /// higher compression ratios at the cost of slower (de)compression speed.
        pub spill_compression: SpillCompression, default = SpillCompression::Uncompressed

        /// Specifies the reserved memory for each spillable sort operation to
        /// facilitate an in-memory merge.
        ///
        /// When a sort operation spills to disk, the in-memory data must be
        /// sorted and merged before being written to a file. This setting reserves
        /// a specific amount of memory for that in-memory sort/merge process.
        ///
        /// Note: This setting is irrelevant if the sort operation cannot spill
        /// (i.e., if there's no `DiskManager` configured).
        pub sort_spill_reservation_bytes: usize, default = 10 * 1024 * 1024

        /// When sorting, below what size should data be concatenated
        /// and sorted in a single RecordBatch rather than sorted in
        /// batches and merged.
        pub sort_in_place_threshold_bytes: usize, default = 1024 * 1024

        /// Maximum buffer capacity (in bytes) per partition for BufferExec
        /// inserted during sort pushdown optimization.
        ///
        /// When PushdownSort eliminates a SortExec under SortPreservingMergeExec,
        /// a BufferExec is inserted to replace SortExec's buffering role. This
        /// prevents I/O stalls by allowing the scan to run ahead of the merge.
        ///
        /// This uses strictly less memory than the SortExec it replaces (which
        /// buffers the entire partition). The buffer respects the global memory
        /// pool limit. Setting this to a large value is safe — actual memory
        /// usage is bounded by partition size and global memory limits.
        pub sort_pushdown_buffer_capacity: usize, default = 1024 * 1024 * 1024

        /// Maximum size in bytes for individual spill files before rotating to a new file.
        ///
        /// When operators spill data to disk (e.g., RepartitionExec), they write
        /// multiple batches to the same file until this size limit is reached, then rotate
        /// to a new file. This reduces syscall overhead compared to one-file-per-batch
        /// while preventing files from growing too large.
        ///
        /// A larger value reduces file creation overhead but may hold more disk space.
        /// A smaller value creates more files but allows finer-grained space reclamation
        /// as files can be deleted once fully consumed.
        ///
        /// Now only `RepartitionExec` supports this spill file rotation feature, other spilling operators
        /// may create spill files larger than the limit.
        ///
        /// Default: 128 MB
        pub max_spill_file_size_bytes: ConfigNonZeroUsize, default = non_zero_usize_default(128 * 1024 * 1024)

        /// Enables the memory-limited fallback for `NestedLoopJoinExec` join
        /// types that emit unmatched left rows in the final output (LEFT, LEFT
        /// SEMI, LEFT ANTI, LEFT MARK, FULL) when the right side has multiple
        /// partitions.
        ///
        /// This fallback shares left-side state (the current left chunk, the
        /// visited bitmap and the probe-thread counter) across all right-side
        /// partitions, which assumes every partition runs in the same process.
        /// Distributed engines that execute each output partition as an
        /// independent task give each
        /// task its own copy
        /// of this state and poll only one partition, so the cross-partition
        /// counter never reaches zero and the fallback would stall. Such
        /// engines should set this to `false`: the coordinated fallback is then
        /// disabled for left-emitting multi-partition joins, which instead fail
        /// with a resource-exhaustion error under memory pressure rather than
        /// deadlocking. Single-partition and non-left-emitting joins are
        /// unaffected and always keep the fallback.
        pub enable_nlj_coordinated_fallback: bool, default = true

        /// Number of files to read in parallel when inferring schema and statistics
        pub meta_fetch_concurrency: ConfigNonZeroUsize, default = non_zero_usize_default(32)

        /// Guarantees a minimum level of output files running in parallel.
        /// RecordBatches will be distributed in round robin fashion to each
        /// parallel writer. Each writer is closed and a new file opened once
        /// soft_max_rows_per_output_file or soft_max_bytes_per_output_file is reached.
        pub minimum_parallel_output_files: ConfigNonZeroUsize, default = non_zero_usize_default(4)

        /// Target number of rows in output files when writing multiple.
        /// This is a soft max, so it can be exceeded slightly. There also
        /// will be one file smaller than the limit if the total
        /// number of rows written is not roughly divisible by the soft max
        pub soft_max_rows_per_output_file: ConfigNonZeroUsize, default = non_zero_usize_default(50000000)

        /// Target encoded size in bytes of output files when writing multiple.
        /// Writers asynchronously report the cumulative encoded size as they
        /// process RecordBatches. The final file size may exceed this limit due
        /// to batches buffered before the limit is observed, the size of a batch,
        /// and file metadata written when the file is finalized.
        pub soft_max_bytes_per_output_file: ConfigNonZeroUsize, default = non_zero_usize_default(4294967295)

        /// This is the maximum number of RecordBatches buffered
        /// for each output file being worked. Higher values can potentially
        /// give faster write performance at the cost of higher peak
        /// memory consumption.
        ///
        /// This budget is split evenly between two independent points in the
        /// write pipeline (see the demuxer diagram in #7791): how many files
        /// can be in flight from the demuxer to a writer task, and how many
        /// RecordBatches are buffered for a single file's writer. Must be at
        /// least 2 so each half gets at least 1 unit of buffering - 0 or 1
        /// would leave one side with a zero-capacity channel and panic at
        /// write time.
        pub max_buffered_batches_per_output_file: ConfigMinTwoUsize, default = min_two_usize_default(2)

        /// Should sub directories be ignored when scanning directories for data
        /// files. Defaults to true (ignores subdirectories), consistent with
        /// Hive. Note that this setting does not affect reading partitioned
        /// tables (e.g. `/table/year=2021/month=01/data.parquet`).
        pub listing_table_ignore_subdirectory: bool, default = true

        /// Should a `ListingTable` created through the `ListingTableFactory` infer table
        /// partitions from Hive compliant directories. Defaults to true (partition columns are
        /// inferred and will be represented in the table schema).
        pub listing_table_factory_infer_partitions: bool, default = true

        /// The directory name Hive compliant writers use in place of a null partition
        /// value, e.g. `/table/date=__HIVE_DEFAULT_PARTITION__/data.parquet`. Partition
        /// values equal to this name are read as NULL, as Hive, Spark and Impala do, and
        /// partitioned writes reject them. Corresponds to Hive's
        /// `hive.exec.default.partition.name`. Set this to the empty string to read and
        /// write such values as the literal directory name instead.
        pub listing_table_hive_default_partition_name: String, default = HIVE_DEFAULT_PARTITION_NAME.to_string()

        /// Whether a common table expression may name itself.
        pub enable_recursive_ctes: bool, default = true

        /// Attempt to eliminate sorts by packing & sorting files with non-overlapping
        /// statistics into the same file groups.
        /// Currently experimental
        pub split_file_groups_by_statistics: bool, default = false

        /// Whether the columns a writer partitions by stay in what it writes.
        pub keep_partition_by_columns: bool, default = false

        /// Whether a reader that ran out of files takes those another has not started.
        pub enable_file_stream_work_stealing: bool, default = true

        /// Aggregation ratio (number of distinct groups / number of input rows)
        /// threshold for skipping partial aggregation. If the value is greater
        /// then partial aggregation will skip aggregation for further input
        pub skip_partial_aggregation_probe_ratio_threshold: f64, default = 0.8

        /// Number of input rows partial aggregation partition should process, before
        /// aggregation ratio check and trying to switch to skipping aggregation mode
        pub skip_partial_aggregation_probe_rows_threshold: usize, default = 100_000

        /// By default, only exact row numbers (not estimates) are used for this decision. Setting
        /// this flag to `true` will likely produce better plans. if the source of statistics is
        /// accurate. We plan to make this the default in the future.
        pub use_row_number_estimates_to_optimize_partitioning: bool, default = false

        /// Enforcing batch size in joins can reduce memory usage when joining large tables with a
        /// highly-selective join filter, but is also slightly slower. Note: this option currently
        /// only applies to the symmetric hash join.
        pub enforce_batch_size_in_joins: bool, default = false

        /// This affects the size of the data chunks that are uploaded to remote object stores (e.g.
        /// AWS S3). If very large (>= 100 GiB) output files are being written, it may be necessary
        /// to increase this size to avoid errors from the remote end point.
        pub objectstore_writer_buffer_size: usize, default = 10 * 1024 * 1024

        /// Whether to enable ANSI SQL mode.
        ///
        /// The flag is experimental and relevant only Spark built-in functions
        ///
        /// When `enable_ansi_mode` is set to `true`, the query engine follows ANSI SQL
        /// semantics for expressions, casting, and error handling. This means:
        /// - **Strict type coercion rules:** implicit casts between incompatible types are disallowed.
        /// - **Standard SQL arithmetic behavior:** operations such as division by zero,
        ///   numeric overflow, or invalid casts raise runtime errors rather than returning
        ///   `NULL` or adjusted values.
        /// - **Consistent ANSI behavior** for string concatenation, comparisons, and `NULL` handling.
        ///
        /// When `enable_ansi_mode` is `false` (the default), the engine uses a more permissive,
        /// non-ANSI mode designed for user convenience and backward compatibility. In this mode:
        /// - Implicit casts between types are allowed (e.g., string to integer when possible).
        /// - Arithmetic operations are more lenient — for example, `abs()` on the minimum
        ///   representable integer value returns the input value instead of raising overflow.
        /// - Division by zero or invalid casts may return `NULL` instead of failing.
        ///
        /// # Default
        /// `false` — ANSI SQL mode is disabled by default.
        pub enable_ansi_mode: bool, default = false

        /// How many bytes to buffer in the probe side of hash joins while the build side is
        /// concurrently being built.
        ///
        /// Without this, hash joins will wait until the full materialization of the build side
        /// before polling the probe side. This is useful in scenarios where the query is not
        /// completely CPU bounded, allowing to do some early work concurrently and reducing the
        /// latency of the query.
        ///
        /// Note that when hash join buffering is enabled, the probe side will start eagerly
        /// polling data, not giving time for the producer side of dynamic filters to produce any
        /// meaningful predicate. Queries with dynamic filters might see performance degradation.
        ///
        /// Disabled by default, set to a number greater than 0 for enabling it.
        pub hash_join_buffering_capacity: usize, default = 0
    }
}

config_namespace! {
    /// Options for content-defined chunking (CDC) when writing parquet files.
    /// Mirrors `parquet::file::properties::CdcOptions`.
    ///
    /// Carried as a [`ParquetCdcOptions`] in [`ParquetOptions::content_defined_chunking`]
    /// with an explicit `enabled` flag, so it can be toggled with dotted config
    /// keys (`content_defined_chunking.enabled = true|false`) and the result is
    /// independent of the order in which the keys are set.
    pub struct ParquetCdcOptions {
        /// (writing) EXPERIMENTAL: Enable content-defined chunking (CDC) when writing
        /// parquet files. When enabled, parallel writing is automatically disabled
        /// since the chunker state must persist across row groups.
        pub enabled: bool, default = false

        /// Minimum chunk size in bytes. The rolling hash will not trigger a split
        /// until this many bytes have been accumulated. Default is 256 KiB.
        pub min_chunk_size: usize, default = 256 * 1024

        /// Maximum chunk size in bytes. A split is forced when the accumulated
        /// size exceeds this value. Default is 1 MiB.
        pub max_chunk_size: usize, default = 1024 * 1024

        /// Normalization level. Increasing this improves deduplication ratio
        /// but increases fragmentation. Recommended range is [-3, 3], default is 0.
        pub norm_level: i32, default = 0
    }
}

impl ParquetCdcOptions {
    /// Returns enabled CDC options with the default chunking parameters.
    ///
    /// Shorthand for `ParquetCdcOptions { enabled: true, ..Default::default() }`;
    /// combine with struct-update syntax to override parameters, e.g.
    /// `ParquetCdcOptions { min_chunk_size: 4096, ..ParquetCdcOptions::enabled() }`.
    pub fn enabled() -> Self {
        Self { enabled: true, ..Default::default() }
    }

    /// Returns disabled CDC options (equivalent to [`ParquetCdcOptions::default`]).
    pub fn disabled() -> Self {
        Self::default()
    }
}

/// Target maximum size of a Parquet row group in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaxRowGroupBytes(usize);

impl MaxRowGroupBytes {
    /// Creates a `MaxRowGroupBytes`, rejecting zero.
    pub fn try_new(value: usize) -> Result<Self> {
        if value == 0 {
            return Err(SqlError::Configuration(
                "max_row_group_bytes must be greater than 0".to_string(),
            ));
        }
        Ok(Self(value))
    }

    /// Returns the configured byte limit.
    pub fn get(&self) -> usize {
        self.0
    }
}

impl FromStr for MaxRowGroupBytes {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let value = s.parse::<usize>().map_err(|_| {
            SqlError::Configuration(format!(
                "Invalid max_row_group_bytes: '{s}'. Expected a positive integer."
            ))
        })?;
        Self::try_new(value)
    }
}

impl Display for MaxRowGroupBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// `ConfigField` for `Option<MaxRowGroupBytes>`. A custom impl (rather than the
/// blanket `Option<F>` one) so an invalid value is rejected without leaving the
/// option in an invalid intermediate state on error. `MaxRowGroupBytes`
/// deliberately does not implement `Default`, so the blanket impl does not apply.
impl ConfigField for Option<MaxRowGroupBytes> {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        match self {
            Some(s) => v.some(key, s, description),
            None => v.none(key, description),
        }
    }

    fn set(&mut self, _key: &str, value: &str) -> Result<()> {
        *self = Some(MaxRowGroupBytes::from_str(value)?);
        Ok(())
    }

    fn reset(&mut self, _key: &str) -> Result<()> {
        *self = None;
        Ok(())
    }
}

config_namespace! {
    /// Options for reading and writing parquet files
    ///
    /// See also: [`SessionConfig`]
    pub struct ParquetOptions {
        // The following options affect reading parquet files

        /// (reading) If true, reads the Parquet data page level metadata (the
        /// Page Index), if present, to reduce the I/O and number of
        /// rows decoded.
        pub enable_page_index: bool, default = true

        /// (reading) If true, the parquet reader attempts to skip entire row groups based
        /// on the predicate in the query and the metadata (min/max values) stored in
        /// the parquet file
        pub pruning: bool, default = true

        /// (reading) If true, the parquet reader skip the optional embedded metadata that may be in
        /// the file Schema. This setting can help avoid schema conflicts when querying
        /// multiple parquet files with schemas containing compatible types but different metadata.
        /// Arrow extension types (the `ARROW:extension:name` and `ARROW:extension:metadata`
        /// field metadata) are kept, because they are part of the type of a column
        pub skip_metadata: bool, default = true

        /// (reading) If specified, the parquet reader will try and fetch the last `size_hint`
        /// bytes of the parquet file optimistically. If not specified, two reads are required:
        /// One read to fetch the 8-byte parquet footer and
        /// another to fetch the metadata length encoded in the footer
        /// Default setting to 512 KiB, which should be sufficient for most parquet files,
        /// it can reduce one I/O operation per parquet file. If the metadata is larger than
        /// the hint, two reads will still be performed.
        pub metadata_size_hint: Option<usize>, default = Some(512 * 1024)

        /// (reading) If true, filter expressions are be applied during the parquet decoding operation to
        /// reduce the number of rows decoded. This optimization is sometimes called "late materialization".
        pub pushdown_filters: bool, default = false

        /// (reading) If true, filter expressions evaluated during the parquet decoding operation
        /// will be reordered heuristically to minimize the cost of evaluation. If false,
        /// the filters are applied in the same order as written in the query
        pub reorder_filters: bool, default = false

        /// (reading) Force the use of RowSelections for filter results, when
        /// pushdown_filters is enabled. If false, the reader will automatically
        /// choose between a RowSelection and a Bitmap based on the number and
        /// pattern of selected rows.
        pub force_filter_selections: bool, default = false

        /// (reading) If true, parquet reader will read columns of `Utf8/Utf8Large` with `Utf8View`,
        /// and `Binary/BinaryLarge` with `BinaryView`.
        ///
        /// The parquet reader is optimized for reading `Utf8View` and `BinaryView`,
        /// so such queries are significantly faster than reading `Utf8`/`Binary`
        /// and then casting to the view types.
        pub schema_force_view_types: bool, default = true

        /// (reading) If true, parquet reader will read columns of
        /// `Binary/LargeBinary` with `Utf8`, and `BinaryView` with `Utf8View`.
        ///
        /// Parquet files generated by some legacy writers do not correctly set
        /// the UTF8 flag for strings, causing string columns to be loaded as
        /// BLOB instead.
        ///
        /// The parquet reader has special optimizations for `Utf8` validation,
        /// so reading such columns as strings is significantly faster than
        /// reading them as binary and then casting to string.
        pub binary_as_string: bool, default = false

        /// (reading) If set, parquet reader will read columns of
        /// physical type int96 as originating from this resolution instead of
        /// nanosecond. Valid values are: ns, us, ms, and s. This is useful for
        /// reading data from systems like Spark which store microsecond
        /// resolution timestamps in an int96, allowing them to write values with
        /// a larger date range than 64-bit timestamps with nanosecond resolution.
        pub coerce_int96: Option<DFTimeUnit>, default = None

        /// (reading) Optional timezone applied to INT96 columns when `coerce_int96`
        /// is set. When `Some`, INT96 columns coerce to
        /// `Timestamp(<coerce_int96>, Some(<tz>))` instead of the default
        /// `Timestamp(<coerce_int96>, None)`. Spark and other systems write INT96
        /// values as UTC-adjusted instants, so callers that need the resulting
        /// Arrow type to be timezone-aware (e.g. for Spark `TimestampType`
        /// semantics) should set this to `"UTC"`. No effect when `coerce_int96`
        /// is `None`, but the value is still validated when it is set.
        pub coerce_int96_tz: Option<ConfigTimeZone>, default = None

        /// (reading) Use any available bloom filters when reading parquet files
        pub bloom_filter_on_read: bool, default = true

        /// (reading) The maximum predicate cache size, in bytes. When
        /// `pushdown_filters` is enabled, sets the maximum memory used to cache
        /// the results of predicate evaluation between filter evaluation and
        /// output generation. Decreasing this value will reduce memory usage,
        /// but may increase IO and CPU usage. None means use the default
        /// parquet reader setting. 0 means no caching.
        pub max_predicate_cache_size: Option<usize>, default = None

        /// Maximum number of input values in an `IN (...)` list eligible for
        /// min/max pruning. Lists above this cap, or a cap of 0, skip this
        /// rewrite; other predicates and Bloom-filter pruning remain available.
        ///
        /// Within the cap, nonempty lists of at most 20 values use the existing
        /// per-value rewrite. Larger literal lists use a compact representation
        /// when the column type is string, variable-length binary, integer,
        /// decimal, date, time, timestamp, or duration. This applies to both `IN`
        /// and `NOT IN`, including lists with NULL members. `NOT IN` with NULL and
        /// all-NULL `IN` lists cannot match any rows. Compact lists containing NULL
        /// do not use the fully-matched-row-group optimization. Floating-point and
        /// other lists retain the existing per-value rewrite, so raising the cap
        /// can make those predicates expensive to build and evaluate.
        ///
        /// Defaults to 20.
        pub max_in_list_size: usize, default = 20

        /// (reading) If true, top-level string and binary Parquet columns with
        /// dictionary pages are inferred and scanned as
        /// `Dictionary<Int32, Utf8>` / `Dictionary<Int32, Binary>` instead of
        /// their plain value type.
        ///
        /// Tables with a user-supplied schema are not promoted because the Parquet footer is not
        /// read at DDL time, so dictionary pages cannot be detected per column.
        pub enable_rle_to_dictionary: bool, default = false

        /// (reading) Which byte range of a split file reads each row group.
        /// `start_offset` picks the range containing the row group's start.
        /// `midpoint` picks the range containing its midpoint, as Spark does,
        /// which spreads large row groups more evenly across ranges.
        pub row_group_range_assignment: RowGroupRangeAssignment, default = RowGroupRangeAssignment::StartOffset

        // The following options affect writing to parquet files
        // and map to parquet::file::properties::WriterProperties

        /// (writing) Sets best effort maximum size of data page in bytes
        pub data_pagesize_limit: usize, default = 1024 * 1024

        /// (writing) Sets write_batch_size in rows
        pub write_batch_size: usize, default = 1024

        /// (writing) Sets parquet writer version
        /// valid values are "1.0" and "2.0"
        pub writer_version: DFParquetWriterVersion, default = DFParquetWriterVersion::default()

        /// (writing) Skip encoding the embedded arrow metadata in the KV_meta
        ///
        /// This is analogous to the `ArrowWriterOptions::with_skip_arrow_metadata`.
        /// Refer to <https://docs.rs/parquet/53.3.0/parquet/arrow/arrow_writer/struct.ArrowWriterOptions.html#method.with_skip_arrow_metadata>
        pub skip_arrow_metadata: bool, default = false

        /// (writing) Sets default parquet compression codec.
        /// Valid values are: uncompressed, snappy, gzip(level),
        /// brotli(level), lz4, zstd(level), and lz4_raw.
        /// These values are not case sensitive. If NULL, uses
        /// default parquet writer setting
        ///
        /// Note that this default setting is not the same as
        /// the default parquet writer setting.
        pub compression: Option<DFParquetCompression>, default = Some(DFParquetCompression::Zstd(3))

        /// (writing) Sets if dictionary encoding is enabled. If NULL, uses
        /// default parquet writer setting
        pub dictionary_enabled: Option<bool>, default = Some(true)

        /// (writing) Sets best effort maximum dictionary page size, in bytes
        pub dictionary_page_size_limit: usize, default = 1024 * 1024

        /// (writing) Sets if statistics are enabled for any column
        /// Valid values are: "none", "chunk", and "page"
        /// These values are not case sensitive. If NULL, uses
        /// default parquet writer setting
        pub statistics_enabled: Option<DFParquetStatistics>, default = Some(DFParquetStatistics::Page)

        /// (writing) Target maximum number of rows in each row group (defaults to 1M
        /// rows). Writing larger row groups requires more memory to write, but
        /// can get better compression and be faster to read. When
        /// `max_row_group_bytes` is also set, the writer flushes a row group when
        /// either limit is reached, whichever comes first.
        pub max_row_group_size: usize, default =  1024 * 1024

        /// (writing) Target maximum size of each row group in bytes. When set,
        /// the writer flushes whenever either this limit or `max_row_group_size`
        /// is reached, whichever comes first. Useful for bounding writer memory
        /// on wide schemas where a row-count limit can map to very different
        /// byte sizes. Matches the behavior of `parquet.block.size` in
        /// parquet-mr. If `None` (the default), only the row-count limit
        /// applies. Currently only honored when `allow_single_file_parallelism`
        /// is `false`; by default the parallel file writer ignores this limit.
        pub max_row_group_bytes: Option<MaxRowGroupBytes>, default = None

        /// (writing) Sets "created by" property
        pub created_by: String, default = concat!("teseladb version ", env!("CARGO_PKG_VERSION")).into()

        /// (writing) Sets column index truncate length
        pub column_index_truncate_length: Option<usize>, default = Some(64)

        /// (writing) Sets statistics truncate length. If NULL, uses
        /// default parquet writer setting
        pub statistics_truncate_length: Option<usize>, default = Some(64)

        /// (writing) Sets best effort maximum number of rows in data page
        pub data_page_row_count_limit: usize, default = 20_000

        /// (writing)  Sets default encoding for any column.
        /// Valid values are: plain, plain_dictionary, rle,
        /// bit_packed, delta_binary_packed, delta_length_byte_array,
        /// delta_byte_array, rle_dictionary, byte_stream_split, and alp.
        /// These values are not case sensitive. If NULL, uses
        /// default parquet writer setting
        pub encoding: Option<DFParquetEncoding>, default = None

        /// (writing) Write bloom filters for all columns when creating parquet files
        pub bloom_filter_on_write: bool, default = false

        /// (writing) Sets bloom filter false positive probability. If NULL, uses
        /// default parquet writer setting
        pub bloom_filter_fpp: Option<f64>, default = None

        /// (writing) Sets bloom filter number of distinct values. If NULL, uses
        /// default parquet writer setting
        pub bloom_filter_ndv: Option<u64>, default = None

        /// (writing) Write the number of distinct values (NDV) for each column
        /// in row group statistics when creating parquet files. Enabling this
        /// improves NDV-based query optimizations at the cost of hashing every
        /// non-null value during write.
        pub write_row_group_number_distinct_values: bool, default = false

        /// Each column in each row group in each output file are serialized in parallel leveraging
        /// a maximum possible core count of n_files\*n_row_groups\*n_columns.
        pub allow_single_file_parallelism: bool, default = true

        /// (writing) By default parallel parquet writer is tuned for minimum
        /// memory usage in a streaming execution plan. You may see
        /// a performance benefit when writing large parquet files
        /// by increasing maximum_parallel_row_group_writers and
        /// maximum_buffered_record_batches_per_stream if your system
        /// has idle cores and can tolerate additional memory usage.
        /// Boosting these values is likely worthwhile when
        /// writing out already in-memory data, such as from a cached
        /// data frame.
        pub maximum_parallel_row_group_writers: usize, default = 1

        /// (writing) By default parallel parquet writer is tuned for minimum
        /// memory usage in a streaming execution plan. You may see
        /// a performance benefit when writing large parquet files
        /// by increasing maximum_parallel_row_group_writers and
        /// maximum_buffered_record_batches_per_stream if your system
        /// has idle cores and can tolerate additional memory usage.
        /// Boosting these values is likely worthwhile when
        /// writing out already in-memory data, such as from a cached
        /// data frame.
        pub maximum_buffered_record_batches_per_stream: usize, default = 2

        /// (writing) EXPERIMENTAL: Content-defined chunking (CDC) options when writing
        /// parquet files. Disabled by default; toggle with
        /// `content_defined_chunking.enabled = true|false`. The chunking parameters live
        /// under the same prefix (e.g. `content_defined_chunking.min_chunk_size`). When
        /// enabled, parallel writing is automatically disabled since the chunker state
        /// must persist across row groups. Mirrors
        /// `parquet::file::properties::WriterProperties::content_defined_chunking`.
        pub content_defined_chunking: ParquetCdcOptions, default = Default::default()
    }
}

config_namespace! {
    /// Options for configuring Parquet Modular Encryption
    ///
    /// To use Parquet encryption, you must enable the `parquet_encryption` feature flag, as it is not activated by default.
    pub struct ParquetEncryptionOptions {
        /// Optional file decryption properties
        pub file_decryption: Option<ConfigFileDecryptionProperties>, default = None

        /// Optional file encryption properties
        pub file_encryption: Option<ConfigFileEncryptionProperties>, default = None

        /// Identifier for the encryption factory to use to create file encryption and decryption properties.
        /// Encryption factories can be registered in the runtime environment with
        /// `RuntimeEnv::register_parquet_encryption_factory`.
        pub factory_id: Option<String>, default = None

        /// Any encryption factory specific options
        pub factory_options: EncryptionFactoryOptions, default = EncryptionFactoryOptions::default()
    }
}

impl ParquetEncryptionOptions {
    /// Specify the encryption factory to use for Parquet modular encryption, along with its configuration
    pub fn configure_factory(&mut self, factory_id: &str, config: &impl ExtensionOptions) {
        self.factory_id = Some(factory_id.to_owned());
        self.factory_options.options.clear();
        for entry in config.entries() {
            if let Some(value) = entry.value {
                self.factory_options.options.insert(entry.key, value);
            }
        }
    }
}

config_namespace! {
    /// Options related to query optimization
    ///
    /// See also: [`SessionConfig`]
    pub struct OptimizerOptions {
        /// When set to true, the optimizer will push a limit operation into
        /// grouped aggregations which have no aggregate expressions, as a soft limit,
        /// emitting groups once the limit is reached, before all rows in the group are read.
        pub enable_distinct_aggregation_soft_limit: bool, default = true

        /// When set to true, the physical plan optimizer will try to add round robin
        /// repartitioning to increase parallelism to leverage more CPU cores
        pub enable_round_robin_repartition: bool, default = true

        /// When set to true, the optimizer will attempt to perform limit operations
        /// during aggregations, if possible
        pub enable_topk_aggregation: bool, default = true

        /// When set to true, the optimizer will attempt to push limit operations
        /// past window functions, if possible
        pub enable_window_limits: bool, default = true

        /// When set to true, the optimizer will replace
        /// Filter(rn<=K) → Window(ROW_NUMBER) → Sort patterns with a
        /// PartitionedTopKExec that maintains per-partition heaps, avoiding
        /// a full sort of the input.
        /// When the window partition key has low cardinality, enabling this optimization
        /// can improve performance. However, for high cardinality keys, it may
        /// cause regressions in both memory usage and runtime.
        pub enable_window_topn: bool, default = false

        /// When set to true, the optimizer will push TopK (Sort with fetch)
        /// below hash repartition when the partition key is a prefix of the
        /// sort key, reducing data volume before the shuffle.
        pub enable_topk_repartition: bool, default = true

        /// When set to true, the optimizer will attempt to push down TopK dynamic filters
        /// into the file scan phase.
        pub enable_topk_dynamic_filter_pushdown: bool, default = true

        /// When set to true, uncorrelated scalar subqueries are
        /// left in the logical plan and executed by `ScalarSubqueryExec` during
        /// physical execution. When set to false, all scalar subqueries
        /// (including uncorrelated ones) are rewritten to left joins by the
        /// `ScalarSubqueryToJoin` optimizer rule.
        ///
        /// Note disabling this option is not recommended. It restores pre behavior, which silently
        /// produces incorrect results for multi-row subqueries and does not support scalar
        /// subqueries in ORDER BY / JOIN ON / aggregate-function arguments.
        pub enable_physical_uncorrelated_scalar_subquery: bool, default = true

        /// When set to true, the optimizer will attempt to push down Join dynamic filters
        /// into the file scan phase.
        pub enable_join_dynamic_filter_pushdown: bool, default = true

        /// When set to true, the optimizer will attempt to push down Aggregate dynamic filters
        /// into the file scan phase.
        pub enable_aggregate_dynamic_filter_pushdown: bool, default = true

        /// When set to true attempts to push down dynamic filters generated by operators (TopK, Join & Aggregate) into the file scan phase.
        /// For example, for a query such as `SELECT * FROM t ORDER BY timestamp DESC LIMIT 10`, the optimizer
        /// will attempt to push down the current top 10 timestamps that the TopK operator references into the file scans.
        /// This means that if we already have 10 timestamps in the year 2025
        /// any files that only have timestamps in the year 2024 can be skipped / pruned at various stages in the scan.
        /// The config will suppress `enable_join_dynamic_filter_pushdown`, `enable_topk_dynamic_filter_pushdown` & `enable_aggregate_dynamic_filter_pushdown`
        /// So if you disable `enable_topk_dynamic_filter_pushdown`, then enable `enable_dynamic_filter_pushdown`, the `enable_topk_dynamic_filter_pushdown` will be overridden.
        pub enable_dynamic_filter_pushdown: bool, default = true

        /// When set to true, the optimizer will insert filters before a join between
        /// a nullable and non-nullable column to filter out nulls on the nullable side. This
        /// filter can add additional overhead when the file format does not fully support
        /// predicate push down.
        pub filter_null_join_keys: bool, default = false

        /// Whether the rows of an aggregation are spread over the partitions by their group.
        pub repartition_aggregations: bool, default = true

        /// Minimum total file size in bytes for file-group byte-range
        /// splitting to fire. Files (or merged file groups) smaller than this
        /// stay as one partition. Lower values produce more, smaller
        /// partitions — better at filling `target_partitions` worth of cores
        /// when files are modestly sized, at the cost of slightly more
        /// per-partition open / metadata-load overhead.
        pub repartition_file_min_size: usize, default = 1024 * 1024

        /// Whether the rows of a join are spread over the partitions by their key.
        pub repartition_joins: bool, default = true

        /// This is not typical in stream processing. Additionally, without proper design for long
        /// runner execution, all types of joins may encounter out-of-memory errors.
        pub allow_symmetric_joins_without_pruning: bool, default = true

        /// When set to `true`, datasource partitions will be repartitioned to achieve maximum parallelism.
        /// This applies to both in-memory partitions and FileSource's file groups (1 group is 1 partition).
        ///
        /// For FileSources, only Parquet and CSV formats are currently supported.
        ///
        /// If set to `true` for a FileSource, all files will be repartitioned evenly (i.e., a single large file
        /// might be partitioned into smaller chunks) for parallel scanning.
        /// If set to `false` for a FileSource, different files will be read in parallel, but repartitioning won't
        /// happen within a single file.
        ///
        /// If set to `true` for an in-memory source, all memtable's partitions will have their batches
        /// repartitioned evenly to the desired number of `target_partitions`. Repartitioning can change
        /// the total number of partitions and batches per partition, but does not slice the initial
        /// record tables provided to the MemTable on creation.
        pub repartition_file_scans: bool, default = true

        /// Minimum number of distinct partition values required to group files by their
        /// Hive partition column values (enabling output partitioning declaration).
        ///
        /// How the option is used:
        ///     - preserve_file_partitions=0: Disable it.
        ///     - preserve_file_partitions=1: Always enable it.
        ///     - preserve_file_partitions=N, actual file partitions=M: Only enable when M >= N.
        ///     This threshold preserves I/O parallelism when file partitioning is below it.
        ///
        /// Note: This may reduce parallelism, rooting from the I/O level, if the number of distinct
        /// partitions is less than the target_partitions.
        pub preserve_file_partitions: usize, default = 0

        /// Whether the rows of a window are spread over the partitions by what it partitions by.
        pub repartition_windows: bool, default = true

        /// With this flag is enabled, plans in the form below
        ///
        /// ```text
        ///      "SortExec: [a@0 ASC]",
        ///      "  CoalescePartitionsExec",
        ///      "    RepartitionExec: partitioning=RoundRobinBatch(8), input_partitions=1",
        /// ```
        /// would turn into the plan below which performs better in multithreaded environments
        ///
        /// ```text
        ///      "SortPreservingMergeExec: [a@0 ASC]",
        ///      "  SortExec: [a@0 ASC]",
        ///      "    RepartitionExec: partitioning=RoundRobinBatch(8), input_partitions=1",
        /// ```
        pub repartition_sorts: bool, default = true

        /// Partition count threshold for subset satisfaction optimization.
        ///
        /// Set to 0 to always repartition (disable subset satisfaction optimization).
        /// Set to a high value to always use subset satisfaction.
        ///
        /// Example (subset_repartition_threshold = 4):
        /// ```text
        ///     Hash([a]) satisfies Hash([a, b]) because (Hash([a, b]) is subset of Hash([a])
        ///
        ///     If current partitions (3) < threshold (4), repartition:
        ///     AggregateExec: mode=FinalPartitioned, gby=[a, b], aggr=[SUM(x)]
        ///       RepartitionExec: partitioning=Hash([a, b], 8), input_partitions=3
        ///         AggregateExec: mode=Partial, gby=[a, b], aggr=[SUM(x)]
        ///           DataSourceExec: file_groups={...}, output_partitioning=Hash([a], 3)
        ///
        ///     If current partitions (8) >= threshold (4), use subset satisfaction:
        ///     AggregateExec: mode=SinglePartitioned, gby=[a, b], aggr=[SUM(x)]
        ///       DataSourceExec: file_groups={...}, output_partitioning=Hash([a], 8)
        /// ```
        pub subset_repartition_threshold: usize, default = 4

        /// Whether an order the rows already have is kept, rather than spread and sorted again.
        pub prefer_existing_sort: bool, default = false

        /// When set to true, the logical plan optimizer will produce warning
        /// messages if any optimization rules produce errors and then proceed to the next
        /// rule. When set to false, any rules that produce errors will cause the query to fail
        pub skip_failed_rules: bool, default = false

        /// The logical optimizer applies rules in order for up to `max_passes` passes,
        /// stopping early if a pass leaves the plan unchanged or repeats an earlier plan.
        /// The physical optimizer always runs in one pass.
        pub max_passes: usize, default = 3

        /// When set to true, the physical plan optimizer will run a top down
        /// process to reorder the join keys
        pub top_down_join_key_reordering: bool, default = true

        /// When set to true, the physical plan optimizer may swap join inputs
        /// based on statistics. When set to false, statistics-driven join
        /// input reordering is disabled and the original join order in the
        /// query is used.
        pub join_reordering: bool, default = true

        /// (Deprecated) Ignored: the physical plan optimizer always consults the
        /// session's pluggable `StatisticsRegistry` (register providers on the
        /// `SessionState`; with none it is a no-op).
        pub use_statistics_registry: bool, default = false

        /// When set to true, the physical plan optimizer will prefer HashJoin over SortMergeJoin.
        /// HashJoin can work more efficiently than SortMergeJoin but consumes more memory
        pub prefer_hash_join: bool, default = true

        /// When set to true, piecewise merge join is enabled. PiecewiseMergeJoin is currently
        /// experimental. Physical planner will opt for PiecewiseMergeJoin when there is only
        /// one range filter.
        pub enable_piecewise_merge_join: bool, default = false

        /// The maximum estimated size in bytes for one input side of a HashJoin
        /// will be collected into a single partition
        pub hash_join_single_partition_threshold: usize, default = 4 * 1024 * 1024

        /// The maximum estimated size in rows for one input side of a HashJoin
        /// will be collected into a single partition
        pub hash_join_single_partition_threshold_rows: usize, default = 1024 * 128

        /// Maximum size in bytes for the build side of a hash join to be pushed down as an InList expression for dynamic filtering.
        /// Build sides larger than this will use hash table lookups instead.
        /// Set to 0 to always use hash table lookups.
        ///
        /// InList pushdown can be more efficient for small build sides because it can result in
        /// better statistics pruning as well as use any bloom filters present on the scan side.
        /// InList expressions are also more transparent and easier to serialize over the network in
        /// distributed uses. On the other hand InList pushdown requires making a copy of the data
        /// and thus adds some overhead to the build side and uses more memory.
        ///
        /// This setting is per-partition, so we may end up using `hash_join_inlist_pushdown_max_size` * `target_partitions` memory.
        ///
        /// The default is 128kB per partition.
        /// This should allow point lookup joins (e.g. joining on a unique primary key) to use InList pushdown in most cases
        /// but avoids excessive memory usage or overhead for larger joins.
        pub hash_join_inlist_pushdown_max_size: usize, default = 128 * 1024

        /// Maximum number of distinct values (rows) in the build side of a hash join to be pushed down as an InList expression for dynamic filtering.
        /// Build sides with more rows than this will use hash table lookups instead.
        /// Set to 0 to always use hash table lookups.
        ///
        /// This provides an additional limit beyond `hash_join_inlist_pushdown_max_size` to prevent
        /// very large IN lists that might not provide much benefit over hash table lookups.
        ///
        /// This uses the deduplicated row count once the build side has been evaluated.
        ///
        /// The default is 150 values per partition.
        pub hash_join_inlist_pushdown_max_distinct_values: usize, default = 150

        /// The default filter selectivity used by Filter Statistics
        /// when an exact selectivity cannot be determined. Valid values are
        /// between 0 (no selectivity) and 100 (all rows are selected).
        pub default_filter_selectivity: ConfigFilterSelectivity, default = filter_selectivity_default(20)

        /// When set to true, the optimizer will not attempt to convert Union to Interleave
        pub prefer_existing_union: bool, default = false

        /// When set to true, if the returned type is a view type
        /// then the output will be coerced to a non-view.
        /// Coerces `Utf8View` to `LargeUtf8`, and `BinaryView` to `LargeBinary`.
        pub expand_views_at_output: bool, default = false

        /// Enable sort pushdown optimization.
        /// When enabled, attempts to push sort requirements down to data sources
        /// that can natively handle them (e.g., by reversing file/row group read order).
        ///
        /// Returns **inexact ordering**: Sort operator is kept for correctness,
        /// but optimized input enables early termination for TopK queries (ORDER BY ... LIMIT N),
        /// providing significant speedup.
        ///
        /// Memory: No additional overhead (only changes read order).
        ///
        /// Future: Will add option to detect perfectly sorted data and eliminate Sort completely.
        ///
        /// Default: true
        pub enable_sort_pushdown: bool, default = true

        /// When set to true, the optimizer will extract leaf expressions
        /// (such as `get_field`) from filter/sort/join nodes into projections
        /// closer to the leaf table scans, and push those projections down
        /// towards the leaf nodes.
        pub enable_leaf_expression_pushdown: bool, default = true

        /// When set to true, the logical optimizer will rewrite `UNION DISTINCT` branches that
        /// read from the same source and differ only by filter predicates into a single branch
        /// with a combined filter. This optimization is conservative and only applies when the
        /// branches share the same source and compatible wrapper nodes such as identical
        /// projections or aliases.
        pub enable_unions_to_filter: bool, default = false
    }
}

config_namespace! {
    /// Options controlling explain output
    ///
    /// See also: [`SessionConfig`]
    pub struct ExplainOptions {
        /// When set to true, the explain statement will only print logical plans
        pub logical_plan_only: bool, default = false

        /// When set to true, the explain statement will only print physical plans
        pub physical_plan_only: bool, default = false

        /// When set to true, the explain statement will print operator statistics
        /// for physical plans
        pub show_statistics: bool, default = false

        /// When set to true, the explain statement will print the partition sizes
        pub show_sizes: bool, default = true

        /// When set to true, the explain statement will print schema information
        pub show_schema: bool, default = false

        /// Display format of explain. Default is "indent".
        /// When set to "tree", it will print the plan in a tree-rendered format.
        pub format: ExplainFormat, default = ExplainFormat::Indent

        /// (format=tree only) Maximum total width of the rendered tree.
        /// When set to 0, the tree will have no width limit.
        pub tree_maximum_render_width: usize, default = 240

        /// Verbosity level for "EXPLAIN ANALYZE". Default is "dev"
        /// "summary" shows common metrics for high-level insights.
        /// "dev" provides deep operator-level introspection for developers.
        pub analyze_level: MetricType, default = MetricType::Dev

        /// Which metric categories to include in "EXPLAIN ANALYZE" output.
        /// Comma-separated list of: "rows", "bytes", "timing", "uncategorized".
        /// Use "none" to show plan structure only, or "all" (default) to show everything.
        /// Metrics without a declared category are treated as "uncategorized".
        pub analyze_categories: ExplainAnalyzeCategories, default = ExplainAnalyzeCategories::All
    }
}

impl ExecutionOptions {
    /// Returns the correct parallelism based on the provided `value`.
    /// If `value` is `"0"`, returns the default available parallelism, computed with
    /// `get_available_parallelism`. Otherwise, returns `value`.
    fn normalized_parallelism(value: &str) -> String {
        if value.parse::<usize>() == Ok(0) {
            get_available_parallelism().to_string()
        } else {
            value.to_owned()
        }
    }
}

/// Format used to display `Duration` values in query output. Mirrors
/// [`teseladb_columns::util::display::DurationFormat`].
///
/// See [`FormatOptions::duration_format`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ConfigDurationFormat {
    /// Format durations in a human readable form, e.g. `1h2m3s450ms`.
    #[default]
    Pretty,
    /// Format durations as an ISO 8601 duration string, e.g. `PT1H2M3.45S`.
    Iso8601,
}

impl FromStr for ConfigDurationFormat {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "pretty" => Ok(Self::Pretty),
            "iso8601" => Ok(Self::Iso8601),
            _ => _config_err!("Invalid duration format: {s}. Valid values are pretty or iso8601"),
        }
    }
}

impl ConfigField for ConfigDurationFormat {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, _: &str, value: &str) -> Result<()> {
        *self = ConfigDurationFormat::from_str(value)?;
        Ok(())
    }
}

impl Display for ConfigDurationFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let str = match self {
            Self::Pretty => "pretty",
            Self::Iso8601 => "iso8601",
        };
        write!(f, "{str}")
    }
}

impl From<ConfigDurationFormat> for teseladb_columns::util::display::DurationFormat {
    fn from(value: ConfigDurationFormat) -> Self {
        match value {
            ConfigDurationFormat::Pretty => teseladb_columns::util::display::DurationFormat::Pretty,
            ConfigDurationFormat::Iso8601 => {
                teseladb_columns::util::display::DurationFormat::ISO8601
            }
        }
    }
}

/// A time zone that is known to parse as an Arrow
/// [`Tz`](teseladb_columns::array::timezone::Tz), used for
/// [`ExecutionOptions::time_zone`].
///
/// The value is kept as it was written, so `+08` stays `+08` rather than
/// being normalized to `+08:00`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigTimeZone(String);

impl ConfigTimeZone {
    /// Returns the time zone as it was written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for ConfigTimeZone {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.parse::<teseladb_columns::array::timezone::Tz>() {
            Ok(_) => Ok(Self(s.to_string())),
            Err(_) => _config_err!(
                "Invalid time zone: {s}. Valid values are UTC offsets such as +08:00 or IANA time zone names such as Asia/Taipei"
            ),
        }
    }
}

impl Display for ConfigTimeZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `ConfigField` for `Option<ConfigTimeZone>` parses before assigning so an
/// invalid value leaves the current setting unchanged.
impl ConfigField for Option<ConfigTimeZone> {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        match self {
            Some(time_zone) => v.some(key, time_zone, description),
            None => v.none(key, description),
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if !key.is_empty() {
            return _config_err!(
                "Config field is a scalar Option<ConfigTimeZone> and does not have nested field \"{}\"",
                key
            );
        }

        *self = Some(ConfigTimeZone::from_str(value)?);
        Ok(())
    }

    fn reset(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            *self = None;
            Ok(())
        } else {
            _config_err!(
                "Config field is a scalar Option<ConfigTimeZone> and does not have nested field \"{}\"",
                key
            )
        }
    }
}

config_namespace! {
    /// Options controlling the format of output when printing record batches
    /// Copies [`teseladb_columns::util::display::FormatOptions`]
    pub struct FormatOptions {
        /// If set to `true` any formatting errors will be written to the output
        /// instead of being converted into a [`std::fmt::Error`]
        pub safe: bool, default = true
        /// Format string for nulls
        pub null: String, default = "".into()
        /// Date format for date arrays
        pub date_format: Option<String>, default = Some("%Y-%m-%d".to_string())
        /// Format for DateTime arrays
        pub datetime_format: Option<String>, default = Some("%Y-%m-%dT%H:%M:%S%.f".to_string())
        /// Timestamp format for timestamp arrays
        pub timestamp_format: Option<String>, default = Some("%Y-%m-%dT%H:%M:%S%.f".to_string())
        /// Timestamp format for timestamp with timezone arrays. When `None`, ISO 8601 format is used.
        pub timestamp_tz_format: Option<String>, default = None
        /// Time format for time arrays
        pub time_format: Option<String>, default = Some("%H:%M:%S%.f".to_string())
        /// Duration format. Can be either `"pretty"` or `"ISO8601"`
        pub duration_format: ConfigDurationFormat, default = ConfigDurationFormat::Pretty
        /// Show types in visual representation batches
        pub types_info: bool, default = false
    }
}

impl<'a> TryFrom<&'a FormatOptions> for teseladb_columns::util::display::FormatOptions<'a> {
    type Error = SqlError;
    fn try_from(options: &'a FormatOptions) -> Result<Self> {
        for (name, format) in [
            ("date_format", options.date_format.as_deref()),
            ("datetime_format", options.datetime_format.as_deref()),
            ("timestamp_format", options.timestamp_format.as_deref()),
            ("timestamp_tz_format", options.timestamp_tz_format.as_deref()),
            ("time_format", options.time_format.as_deref()),
        ] {
            if let Some(format) = format {
                let items = teseladb_columns::time::format::StrftimeItems::new(format)
                    .parse()
                    .map_err(|error| {
                        SqlError::Configuration(format!("Invalid teseladb.format.{name}: {error}"))
                    })?;

                // Parsing validates directives, but some directives require fields
                // that are absent from a particular temporal type (for example,
                // `%H` for a date). Chrono reports those errors while formatting.
                let mut rendered = String::new();
                let result = match name {
                    "date_format" => teseladb_columns::time::NaiveDate::from_ymd_opt(2001, 2, 3)
                        .expect("valid sample date")
                        .format_with_items(items.iter())
                        .write_to(&mut rendered),
                    "datetime_format" | "timestamp_format" => {
                        teseladb_columns::time::NaiveDate::from_ymd_opt(2001, 2, 3)
                            .expect("valid sample date")
                            .and_hms_opt(4, 5, 6)
                            .expect("valid sample time")
                            .format_with_items(items.iter())
                            .write_to(&mut rendered)
                    }
                    "timestamp_tz_format" => {
                        teseladb_columns::time::DateTime::from_timestamp(981_173_106, 0)
                            .expect("valid sample timestamp")
                            .format_with_items(items.iter())
                            .write_to(&mut rendered)
                    }
                    "time_format" => teseladb_columns::time::NaiveTime::from_hms_opt(4, 5, 6)
                        .expect("valid sample time")
                        .format_with_items(items.iter())
                        .write_to(&mut rendered),
                    _ => unreachable!("all temporal format names are handled above"),
                };
                if result.is_err() {
                    return Err(SqlError::Configuration(format!(
                        "Invalid teseladb.format.{name}: format is incompatible with its temporal type"
                    )));
                }
            }
        }

        Ok(Self::new()
            .with_display_error(options.safe)
            .with_null(&options.null)
            .with_date_format(options.date_format.as_deref())
            .with_datetime_format(options.datetime_format.as_deref())
            .with_timestamp_format(options.timestamp_format.as_deref())
            .with_timestamp_tz_format(options.timestamp_tz_format.as_deref())
            .with_time_format(options.time_format.as_deref())
            .with_duration_format(options.duration_format.into())
            .with_types_info(options.types_info))
    }
}

config_namespace! {
    /// Keys here mirror their `spark.sql.*` equivalents.
    pub struct SparkOptions {
        /// Policy for handling duplicate keys in Spark-compatible map-construction
        /// functions (`map_from_arrays`, `map_from_entries`, `str_to_map`).
        ///
        /// Mirrors Spark's
        /// [`spark.sql.mapKeyDedupPolicy`](https://github.com/apache/spark/blob/cf3a34e19dfcf70e2d679217ff1ba21302212472/sql/catalyst/src/main/scala/org/apache/spark/sql/internal/SQLConf.scala#L4961):
        /// - `EXCEPTION` (default): raise `[DUPLICATED_MAP_KEY]` at runtime on any duplicate key.
        /// - `LAST_WIN`: keep the last occurrence of each duplicate key.
        ///
        /// Values are case-insensitive.
        pub map_key_dedup_policy: MapKeyDedupPolicy, default = MapKeyDedupPolicy::Exception
    }
}

/// A key value pair, with a corresponding description
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct ConfigEntry {
    /// A unique string to identify this config value
    pub key: String,

    /// The value if any
    pub value: Option<String>,

    /// A description of this configuration entry
    pub description: &'static str,
}

/// Configuration options struct, able to store both built-in configuration and custom options
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct ConfigOptions {
    /// Catalog options
    pub catalog: CatalogOptions,
    /// Execution options
    pub execution: ExecutionOptions,
    /// Optimizer options
    pub optimizer: OptimizerOptions,
    /// SQL parser options
    pub sql_parser: SqlParserOptions,
    /// Explain options
    pub explain: ExplainOptions,
    /// Optional extensions registered using [`Extensions::insert`]
    pub extensions: Extensions,
    /// Formatting options when printing batches
    pub format: FormatOptions,
    /// Spark-compatibility options
    pub spark: SparkOptions,
}

impl ConfigField for ConfigOptions {
    fn visit<V: Visit>(&self, v: &mut V, _key_prefix: &str, _description: &'static str) {
        self.catalog.visit(v, "teseladb.catalog", "");
        self.execution.visit(v, "teseladb.execution", "");
        self.optimizer.visit(v, "teseladb.optimizer", "");
        self.explain.visit(v, "teseladb.explain", "");
        self.sql_parser.visit(v, "teseladb.sql_parser", "");
        self.format.visit(v, "teseladb.format", "");
        self.spark.visit(v, "teseladb.spark", "");
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        // Extensions are handled in the public `ConfigOptions::set`
        let (key, rem) = key.split_once('.').unwrap_or((key, ""));
        match key {
            "catalog" => self.catalog.set(rem, value),
            "execution" => self.execution.set(rem, value),
            "optimizer" => self.optimizer.set(rem, value),
            "explain" => self.explain.set(rem, value),
            "sql_parser" => self.sql_parser.set(rem, value),
            "format" => self.format.set(rem, value),
            "spark" => self.spark.set(rem, value),
            _ => _config_err!("Config value \"{key}\" not found on ConfigOptions"),
        }
    }

    /// Reset a configuration option back to its default value
    fn reset(&mut self, key: &str) -> Result<()> {
        let Some((prefix, rest)) = key.split_once('.') else {
            return _config_err!("could not find config namespace for key \"{key}\"");
        };

        if prefix != "teseladb" {
            return _config_err!("Could not find config namespace \"{prefix}\"");
        }

        let (section, rem) = rest.split_once('.').unwrap_or((rest, ""));
        if rem.is_empty() {
            return _config_err!("could not find config field for key \"{key}\"");
        }

        match section {
            "catalog" => self.catalog.reset(rem),
            "execution" => self.execution.reset(rem),
            "optimizer" => {
                if rem == "enable_dynamic_filter_pushdown" {
                    let defaults = OptimizerOptions::default();
                    self.optimizer.enable_dynamic_filter_pushdown =
                        defaults.enable_dynamic_filter_pushdown;
                    self.optimizer.enable_topk_dynamic_filter_pushdown =
                        defaults.enable_topk_dynamic_filter_pushdown;
                    self.optimizer.enable_join_dynamic_filter_pushdown =
                        defaults.enable_join_dynamic_filter_pushdown;
                    Ok(())
                } else {
                    self.optimizer.reset(rem)
                }
            }
            "explain" => self.explain.reset(rem),
            "sql_parser" => self.sql_parser.reset(rem),
            "format" => self.format.reset(rem),
            "spark" => self.spark.reset(rem),
            other => _config_err!("Config value \"{other}\" not found on ConfigOptions"),
        }
    }
}

impl ConfigOptions {
    /// Creates a new [`ConfigOptions`] with default values
    pub fn new() -> Self {
        Self::default()
    }

    /// Set extensions to provided value
    pub fn with_extensions(mut self, extensions: Extensions) -> Self {
        self.extensions = extensions;
        self
    }

    /// Set a configuration option
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let Some((prefix, inner_key)) = key.split_once('.') else {
            return _config_err!("could not find config namespace for key \"{key}\"");
        };

        if prefix == "teseladb" {
            if inner_key == "optimizer.enable_dynamic_filter_pushdown" {
                let bool_value = value.parse::<bool>().map_err(|e| {
                    SqlError::Configuration(format!("Failed to parse '{value}' as bool: {e}",))
                })?;

                {
                    self.optimizer.enable_dynamic_filter_pushdown = bool_value;
                    self.optimizer.enable_topk_dynamic_filter_pushdown = bool_value;
                    self.optimizer.enable_join_dynamic_filter_pushdown = bool_value;
                    self.optimizer.enable_aggregate_dynamic_filter_pushdown = bool_value;
                }
                return Ok(());
            }
            return ConfigField::set(self, inner_key, value)
                .map_err(|e| e.context(format!("Error setting config {key}")));
        }

        let Some(e) = self.extensions.0.get_mut(prefix) else {
            return _config_err!("Could not find config namespace \"{prefix}\"");
        };
        e.0.set(inner_key, value)
    }

    /// Create new ConfigOptions struct, taking values from a string hash map.
    ///
    /// Only the built-in configurations will be extracted from the hash map
    /// and other key value pairs will be ignored.
    pub fn from_string_hash_map(settings: &HashMap<String, String>) -> Result<Self> {
        struct Visitor(Vec<String>);

        impl Visit for Visitor {
            fn some<V: Display>(&mut self, key: &str, _: V, _: &'static str) {
                self.0.push(key.to_string())
            }

            fn none(&mut self, key: &str, _: &'static str) {
                self.0.push(key.to_string())
            }
        }

        let mut keys = Visitor(vec![]);
        let mut ret = Self::default();
        ret.visit(&mut keys, "teseladb", "");

        for key in keys.0 {
            if let Some(var) = settings.get(&key) {
                ret.set(&key, var)?;
            }
        }

        Ok(ret)
    }

    /// Returns the [`ConfigEntry`] stored within this [`ConfigOptions`]
    pub fn entries(&self) -> Vec<ConfigEntry> {
        struct Visitor(Vec<ConfigEntry>);

        impl Visit for Visitor {
            fn some<V: Display>(&mut self, key: &str, value: V, description: &'static str) {
                self.0.push(ConfigEntry {
                    key: key.to_string(),
                    value: Some(value.to_string()),
                    description,
                })
            }

            fn none(&mut self, key: &str, description: &'static str) {
                self.0.push(ConfigEntry { key: key.to_string(), value: None, description })
            }
        }

        let mut v = Visitor(vec![]);
        self.visit(&mut v, "teseladb", "");

        v.0.extend(self.extensions.0.values().flat_map(|e| e.0.entries()));
        v.0
    }

    /// Generate documentation that can be included in the user guide
    pub fn generate_config_markdown() -> String {
        use std::fmt::Write as _;

        let mut s = Self::default();

        // Normalize for display
        s.execution.target_partitions = 0;
        s.execution.planning_concurrency = 0;

        let mut docs = "| key | default | description |\n".to_string();
        docs += "|-----|---------|-------------|\n";
        let mut entries = s.entries();
        entries.sort_unstable_by(|a, b| a.key.cmp(&b.key));

        for entry in s.entries() {
            let _ = writeln!(
                &mut docs,
                "| {} | {} | {} |",
                entry.key,
                display_default(entry.value.as_deref()),
                entry.description
            );
        }
        docs
    }
}

/// Renders a default value for the generated documentation table.
///
/// Values containing `_` or `*` are shown as code, since markdown would otherwise read them
/// as formatting: a default of `__HIVE_DEFAULT_PARTITION__` renders as bold text.
fn display_default(value: Option<&str>) -> Cow<'_, str> {
    match value {
        None => Cow::Borrowed("NULL"),
        Some(value) if value.contains(['_', '*']) => Cow::Owned(format!("`{value}`")),
        Some(value) => Cow::Borrowed(value),
    }
}

/// This mechanism can be used to pass configuration to user defined functions
/// or optimizer passes
///
/// # Example
/// ```
/// use teseladb_sqlplan::common::{config::ConfigExtension, config::ConfigOptions};
/// use teseladb_sqlplan::extensions_options;
/// // Define a new configuration struct using the `extensions_options` macro
/// extensions_options! {
///    /// My own config options.
///    pub struct MyConfig {
///        /// Should "foo" be replaced by "bar"?
///        pub foo_to_bar: bool, default = true
///
///        /// How many "baz" should be created?
///        pub baz_count: usize, default = 1337
///    }
/// }
///
/// impl ConfigExtension for MyConfig {
///     const PREFIX: &'static str = "my_config";
/// }
///
/// // set up config struct and register extension
/// let mut config = ConfigOptions::default();
/// config.extensions.insert(MyConfig::default());
///
/// // overwrite config default
/// config.set("my_config.baz_count", "42").unwrap();
///
/// // check config state
/// let my_config = config.extensions.get::<MyConfig>().unwrap();
/// assert!(my_config.foo_to_bar,);
/// assert_eq!(my_config.baz_count, 42,);
/// ```
///
/// # Note:
/// Unfortunately associated constants are not currently object-safe, and so this
/// extends the object-safe [`ExtensionOptions`]
pub trait ConfigExtension: ExtensionOptions {
    /// Configuration namespace prefix to use
    ///
    /// All values under this will be prefixed with `$PREFIX + "."`
    const PREFIX: &'static str;
}

/// An object-safe API for storing arbitrary configuration.
///
/// See [`ConfigExtension`] for user defined configuration
pub trait ExtensionOptions: fmt::Debug + 'static {
    /// Return `self` as [`Any`]
    ///
    /// This is needed until trait upcasting is stabilized
    fn as_any(&self) -> &dyn Any;

    /// Return `self` as [`Any`]
    ///
    /// This is needed until trait upcasting is stabilized
    fn as_any_mut(&mut self) -> &mut dyn Any;

    /// Return a deep clone of this [`ExtensionOptions`]
    ///
    /// It is important this does not share mutable state to avoid consistency issues
    /// with configuration changing whilst queries are executing
    fn cloned(&self) -> Box<dyn ExtensionOptions>;

    /// Set the given `key`, `value` pair
    fn set(&mut self, key: &str, value: &str) -> Result<()>;

    /// Returns the [`ConfigEntry`] stored in this [`ExtensionOptions`]
    fn entries(&self) -> Vec<ConfigEntry>;
}

/// A type-safe container for [`ConfigExtension`]
#[derive(Debug, Default, Clone)]
pub struct Extensions(BTreeMap<&'static str, ExtensionBox>);

impl Extensions {
    /// Create a new, empty [`Extensions`]
    pub fn new() -> Self {
        Self(BTreeMap::new())
    }

    /// Registers a [`ConfigExtension`] with this [`ConfigOptions`]
    pub fn insert<T: ConfigExtension>(&mut self, extension: T) {
        assert_ne!(T::PREFIX, "teseladb");
        let e = ExtensionBox(Box::new(extension));
        self.0.insert(T::PREFIX, e);
    }

    /// Retrieves the extension of the given type if any
    pub fn get<T: ConfigExtension>(&self) -> Option<&T> {
        self.0.get(T::PREFIX)?.0.as_any().downcast_ref()
    }

    /// Retrieves the extension of the given type if any
    pub fn get_mut<T: ConfigExtension>(&mut self) -> Option<&mut T> {
        let e = self.0.get_mut(T::PREFIX)?;
        e.0.as_any_mut().downcast_mut()
    }

    /// Iterates all the config extension entries yielding their prefix and their
    /// [ExtensionOptions] implementation.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &Box<dyn ExtensionOptions>)> {
        self.0.iter().map(|(k, v)| (*k, &v.0))
    }
}

#[derive(Debug)]
struct ExtensionBox(Box<dyn ExtensionOptions>);

impl Clone for ExtensionBox {
    fn clone(&self) -> Self {
        Self(self.0.cloned())
    }
}

/// A trait implemented by `config_namespace` and for field types that provides
/// the ability to walk and mutate the configuration tree
pub trait ConfigField {
    /// Shows a visitor each option under `key`, with its description.
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str);

    /// Gives the option under `key` a value read from text.
    fn set(&mut self, key: &str, value: &str) -> Result<()>;

    /// Puts the option under `key` back to its default.
    fn reset(&mut self, key: &str) -> Result<()> {
        _config_err!("Reset is not supported for this config field, key: {}", key)
    }
}

impl<F: ConfigField + Default> ConfigField for Option<F> {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        match self {
            Some(s) => s.visit(v, key, description),
            None => v.none(key, description),
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        self.get_or_insert_with(Default::default).set(key, value)
    }

    fn reset(&mut self, key: &str) -> Result<()> {
        if key.is_empty() {
            *self = Default::default();
            Ok(())
        } else {
            self.get_or_insert_with(Default::default).reset(key)
        }
    }
}

/// Default transformation to parse a [`ConfigField`] for a string.
///
/// This uses [`FromStr`] to parse the data.
pub fn default_config_transform<T>(input: &str) -> Result<T>
where
    T: FromStr,
    <T as FromStr>::Err: Error + 'static,
{
    input.parse().map_err(|e| {
        SqlError::Context(
            format!("Error parsing '{}' as {}", input, std::any::type_name::<T>()),
            Box::new(SqlError::External(Box::new(e))),
        )
    })
}

/// Macro that generates [`ConfigField`] for a given type.
///
/// # Usage
/// This always requires [`Display`] to be implemented for the given type.
///
/// There are two ways to invoke this macro. The first one uses
/// [`default_config_transform`]/[`FromStr`] to parse the data:
///
/// ```text
/// config_field(MyType);
/// ```
///
/// Note that the parsing error MUST implement [`std::error::Error`]!
///
/// Or you can specify how you want to parse an [`str`] into the type:
///
/// ```text
/// fn parse_it(s: &str) -> Result<MyType> {
///     ...
/// }
///
/// config_field(
///     MyType,
///     value => parse_it(value)
/// );
/// ```
#[macro_export]
macro_rules! config_field {
    ($t:ty) => {
        config_field!($t, value => $crate::common::config::default_config_transform(value)?);
    };

    ($t:ty, $arg:ident => $transform:expr) => {
        impl $crate::common::config::ConfigField for $t {
            fn visit<V: $crate::common::config::Visit>(&self, v: &mut V, key: &str, description: &'static str) {
                v.some(key, self, description)
            }

            fn set(&mut self, _: &str, $arg: &str) -> $crate::common::error::Result<()> {
                *self = $transform;
                Ok(())
            }

            fn reset(&mut self, key: &str) -> $crate::common::error::Result<()> {
                if key.is_empty() {
                    *self = <$t as Default>::default();
                    Ok(())
                } else {
                    $crate::common::error::_config_err!(
                        "Config field is a scalar {} and does not have nested field \"{}\"",
                        stringify!($t),
                        key
                    )
                }
            }
        }
    };
}

config_field!(String);
config_field!(bool, value => default_config_transform(value.to_lowercase().as_str())?);
config_field!(usize);
config_field!(f64);
config_field!(u64);
config_field!(u32);
config_field!(i32);

impl ConfigField for u8 {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        if value.is_empty() {
            return Err(SqlError::Configuration(format!("Input string for {key} key is empty")));
        }
        // Check if the string is a valid number
        if let Ok(num) = value.parse::<u8>() {
            // TODO: Let's decide how we treat the numerical strings.
            *self = num;
        } else {
            let bytes = value.as_bytes();
            // Check if the first character is ASCII (single byte)
            if bytes.len() > 1 || !value.chars().next().unwrap().is_ascii() {
                return Err(SqlError::Configuration(format!(
                    "Error parsing {value} as u8. Non-ASCII string provided"
                )));
            }
            *self = bytes[0];
        }
        Ok(())
    }
}

impl ConfigField for CompressionTypeVariant {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, _: &str, value: &str) -> Result<()> {
        *self = CompressionTypeVariant::from_str(value)?;
        Ok(())
    }
}

impl ConfigField for CsvQuoteStyle {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, _: &str, value: &str) -> Result<()> {
        *self = CsvQuoteStyle::from_str(value)?;
        Ok(())
    }
}

/// An implementation trait used to recursively walk configuration
pub trait Visit {
    /// An option that has a value.
    fn some<V: Display>(&mut self, key: &str, value: V, description: &'static str);

    /// An option that has no value.
    fn none(&mut self, key: &str, description: &'static str);
}

/// Convenience macro to create [`ExtensionsOptions`].
///
/// The created structure implements the following traits:
///
/// - [`Clone`]
/// - [`Debug`]
/// - [`Default`]
/// - [`ExtensionOptions`]
///
/// # Usage
/// The syntax is:
///
/// ```text
/// extensions_options! {
///      /// Struct docs (optional).
///     [<vis>] struct <StructName> {
///         /// Field docs (optional)
///         [<vis>] <field_name>: <field_type>, default = <default_value>
///
///         ... more fields
///     }
/// }
/// ```
///
/// The placeholders are:
/// - `[<vis>]`: Optional visibility modifier like `pub` or `pub(crate)`.
/// - `<StructName>`: Struct name like `MyStruct`.
/// - `<field_name>`: Field name like `my_field`.
/// - `<field_type>`: Field type like `u8`.
/// - `<default_value>`: Default value matching the field type like `42`.
///
/// # Example
/// See also a full example on the [`ConfigExtension`] documentation
///
/// ```
/// use teseladb_sqlplan::extensions_options;
///
/// extensions_options! {
///     /// My own config options.
///     pub struct MyConfig {
///         /// Should "foo" be replaced by "bar"?
///         pub foo_to_bar: bool, default = true
///
///         /// How many "baz" should be created?
///         pub baz_count: usize, default = 1337
///     }
/// }
/// ```
///
/// [`Debug`]: std::fmt::Debug
/// [`ExtensionsOptions`]: crate::common::config::ExtensionOptions
#[macro_export]
macro_rules! extensions_options {
    (
     $(#[doc = $struct_d:tt])*
     $vis:vis struct $struct_name:ident {
        $(
        $(#[doc = $d:tt])*
        $field_vis:vis $field_name:ident : $field_type:ty, default = $default:expr
        )*$(,)*
    }
    ) => {
        $(#[doc = $struct_d])*
        #[derive(Debug, Clone)]
        #[non_exhaustive]
        $vis struct $struct_name{
            $(
            $(#[doc = $d])*
            $field_vis $field_name : $field_type,
            )*
        }

        impl Default for $struct_name {
            fn default() -> Self {
                Self {
                    $($field_name: $default),*
                }
            }
        }

        impl $crate::common::config::ExtensionOptions for $struct_name {
            fn as_any(&self) -> &dyn ::std::any::Any {
                self
            }

            fn as_any_mut(&mut self) -> &mut dyn ::std::any::Any {
                self
            }

            fn cloned(&self) -> Box<dyn $crate::common::config::ExtensionOptions> {
                Box::new(self.clone())
            }

            fn set(&mut self, key: &str, value: &str) -> $crate::common::error::Result<()> {
                $crate::common::config::ConfigField::set(self, key, value)
            }

            fn entries(&self) -> Vec<$crate::common::config::ConfigEntry> {
                struct Visitor(Vec<$crate::common::config::ConfigEntry>);

                impl $crate::common::config::Visit for Visitor {
                    fn some<V: std::fmt::Display>(
                        &mut self,
                        key: &str,
                        value: V,
                        description: &'static str,
                    ) {
                        self.0.push($crate::common::config::ConfigEntry {
                            key: key.to_string(),
                            value: Some(value.to_string()),
                            description,
                        })
                    }

                    fn none(&mut self, key: &str, description: &'static str) {
                        self.0.push($crate::common::config::ConfigEntry {
                            key: key.to_string(),
                            value: None,
                            description,
                        })
                    }
                }

                let mut v = Visitor(vec![]);
                // The prefix is not used for extensions.
                // The description is generated in ConfigField::visit.
                // We can just pass empty strings here.
                $crate::common::config::ConfigField::visit(self, &mut v, "", "");
                v.0
            }
        }

        impl $crate::common::config::ConfigField for $struct_name {
            fn set(&mut self, key: &str, value: &str) -> $crate::common::error::Result<()> {
                let (key, rem) = key.split_once('.').unwrap_or((key, ""));
                match key {
                    $(
                        stringify!($field_name) => {
                            // Safely apply deprecated attribute if present
                            // $(#[allow(deprecated)])?
                            {
                                            self.$field_name.set(rem, value.as_ref())
                            }
                        },
                    )*
                    _ => return $crate::common::error::_config_err!(
                        "Config value \"{}\" not found on {}", key, stringify!($struct_name)
                    )
                }
            }

            fn visit<V: $crate::common::config::Visit>(&self, v: &mut V, _key_prefix: &str, _description: &'static str) {
                $(
                    let key = stringify!($field_name).to_string();
                    let desc = concat!($($d),*).trim();
                    self.$field_name.visit(v, key.as_str(), desc);
                )*
            }
        }
    }
}

/// These file types have special built in behavior for configuration.
/// Use TableOptions::Extensions for configuring other file types.
#[derive(Debug, Clone)]
pub enum ConfigFileType {
    /// Comma-separated values.
    CSV,
    /// JSON, one value on each line.
    JSON,
    /// The format of interchange of the columns.
    ARROW,
}

/// Represents the configuration options available for handling different table formats within a data processing application.
/// This struct encompasses options for various file formats including CSV, Parquet, and JSON, allowing for flexible configuration
/// of parsing and writing behaviors specific to each format. Additionally, it supports extending functionality through custom extensions.
#[derive(Debug, Clone, Default)]
pub struct TableOptions {
    /// Configuration options for CSV file handling. This includes settings like the delimiter,
    /// quote character, and whether the first row is considered as headers.
    pub csv: CsvOptions,

    /// Configuration options for Parquet file handling. This includes settings for compression,
    /// encoding, and other Parquet-specific file characteristics.
    pub parquet: TableParquetOptions,

    /// Configuration options for JSON file handling.
    pub json: JsonOptions,

    /// Configuration options for Arrow IPC file handling. This includes settings for the
    /// compression codec used for record batches written to disk.
    pub arrow: ArrowOptions,

    /// The current file format that the table operations should assume. This option allows
    /// for dynamic switching between the supported file types (e.g., CSV, Parquet, JSON).
    pub current_format: Option<ConfigFileType>,

    /// Optional extensions that can be used to extend or customize the behavior of the table
    /// options. Extensions can be registered using `Extensions::insert` and might include
    /// custom file handling logic, additional configuration parameters, or other enhancements.
    pub extensions: Extensions,
}

impl ConfigField for TableOptions {
    /// Visits configuration settings for the current file format, or all formats if none is selected.
    ///
    /// This method adapts the behavior based on whether a file format is currently selected in `current_format`.
    /// If a format is selected, it visits only the settings relevant to that format. Otherwise,
    /// it visits all available format settings.
    fn visit<V: Visit>(&self, v: &mut V, _key_prefix: &str, _description: &'static str) {
        if let Some(file_type) = &self.current_format {
            match file_type {
                ConfigFileType::CSV => self.csv.visit(v, "format", ""),
                ConfigFileType::JSON => self.json.visit(v, "format", ""),
                ConfigFileType::ARROW => self.arrow.visit(v, "format", ""),
            }
        } else {
            self.csv.visit(v, "csv", "");
            self.parquet.visit(v, "parquet", "");
            self.json.visit(v, "json", "");
            self.arrow.visit(v, "arrow", "");
        }
    }

    /// Sets a configuration value for a specific key within `TableOptions`.
    ///
    /// This method delegates setting configuration values to the specific file format configurations,
    /// based on the current format selected. If no format is selected, it returns an error.
    ///
    /// # Parameters
    ///
    /// * `key`: The configuration key specifying which setting to adjust, prefixed with the format (e.g., "format.delimiter")
    ///   for CSV format.
    /// * `value`: The value to set for the specified configuration key.
    ///
    /// # Returns
    ///
    /// A result indicating success or an error if the key is not recognized, if a format is not specified,
    /// or if setting the configuration value fails for the specific format.
    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        // Extensions are handled in the public `ConfigOptions::set`
        let (key, rem) = key.split_once('.').unwrap_or((key, ""));
        match key {
            "format" => {
                let Some(format) = &self.current_format else {
                    return _config_err!("Specify a format for TableOptions");
                };
                match format {
                    ConfigFileType::CSV => self.csv.set(rem, value),
                    ConfigFileType::JSON => self.json.set(rem, value),
                    ConfigFileType::ARROW => self.arrow.set(rem, value),
                }
            }
            _ => _config_err!("Config value \"{key}\" not found on TableOptions"),
        }
    }
}

impl TableOptions {
    /// Constructs a new instance of `TableOptions` with default settings.
    ///
    /// # Returns
    ///
    /// A new `TableOptions` instance with default configuration values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a new `TableOptions` instance initialized with settings from a given session config.
    ///
    /// # Parameters
    ///
    /// * `config`: A reference to the session `ConfigOptions` from which to derive initial settings.
    ///
    /// # Returns
    ///
    /// A new `TableOptions` instance with settings applied from the session config.
    pub fn default_from_session_config(config: &ConfigOptions) -> Self {
        let initial = TableOptions::default();
        initial.combine_with_session_config(config)
    }

    /// Updates the current `TableOptions` with settings from a given session config.
    ///
    /// # Parameters
    ///
    /// * `config`: A reference to the session `ConfigOptions` whose settings are to be applied.
    ///
    /// # Returns
    ///
    /// A new `TableOptions` instance with updated settings from the session config.
    #[must_use = "this method returns a new instance"]
    pub fn combine_with_session_config(&self, config: &ConfigOptions) -> Self {
        let mut clone = self.clone();
        clone.parquet.global = config.execution.parquet.clone();
        clone
    }

    /// Sets the file format for the table.
    ///
    /// # Parameters
    ///
    /// * `format`: The file format to use (e.g., CSV, Parquet).
    pub fn set_config_format(&mut self, format: ConfigFileType) {
        self.current_format = Some(format);
    }

    /// Sets the extensions for this `TableOptions` instance.
    ///
    /// # Parameters
    ///
    /// * `extensions`: The `Extensions` instance to set.
    ///
    /// # Returns
    ///
    /// A new `TableOptions` instance with the specified extensions applied.
    pub fn with_extensions(mut self, extensions: Extensions) -> Self {
        self.extensions = extensions;
        self
    }

    /// Sets a specific configuration option.
    ///
    /// # Parameters
    ///
    /// * `key`: The configuration key (e.g., "format.delimiter").
    /// * `value`: The value to set for the specified key.
    ///
    /// # Returns
    ///
    /// A result indicating success or failure in setting the configuration option.
    pub fn set(&mut self, key: &str, value: &str) -> Result<()> {
        let Some((prefix, _)) = key.split_once('.') else {
            return _config_err!("could not find config namespace for key \"{key}\"");
        };

        if prefix == "format" {
            return ConfigField::set(self, key, value);
        }

        if prefix == "execution" {
            return Ok(());
        }

        let Some(e) = self.extensions.0.get_mut(prefix) else {
            return _config_err!("Could not find config namespace \"{prefix}\"");
        };
        e.0.set(key, value)
    }

    /// Initializes a new `TableOptions` from a hash map of string settings.
    ///
    /// # Parameters
    ///
    /// * `settings`: A hash map where each key-value pair represents a configuration setting.
    ///
    /// # Returns
    ///
    /// A result containing the new `TableOptions` instance or an error if any setting could not be applied.
    pub fn from_string_hash_map(settings: &HashMap<String, String>) -> Result<Self> {
        let mut ret = Self::default();
        for (k, v) in settings {
            ret.set(k, v)?;
        }

        Ok(ret)
    }

    /// Modifies the current `TableOptions` instance with settings from a hash map.
    ///
    /// # Parameters
    ///
    /// * `settings`: A hash map where each key-value pair represents a configuration setting.
    ///
    /// # Returns
    ///
    /// A result indicating success or failure in applying the settings.
    pub fn alter_with_string_hash_map(&mut self, settings: &HashMap<String, String>) -> Result<()> {
        for (k, v) in settings {
            self.set(k, v)?;
        }
        Ok(())
    }

    /// Retrieves all configuration entries from this `TableOptions`.
    ///
    /// # Returns
    ///
    /// A vector of `ConfigEntry` instances, representing all the configuration options within this `TableOptions`.
    pub fn entries(&self) -> Vec<ConfigEntry> {
        struct Visitor(Vec<ConfigEntry>);

        impl Visit for Visitor {
            fn some<V: Display>(&mut self, key: &str, value: V, description: &'static str) {
                self.0.push(ConfigEntry {
                    key: key.to_string(),
                    value: Some(value.to_string()),
                    description,
                })
            }

            fn none(&mut self, key: &str, description: &'static str) {
                self.0.push(ConfigEntry { key: key.to_string(), value: None, description })
            }
        }

        let mut v = Visitor(vec![]);
        self.visit(&mut v, "format", "");

        v.0.extend(self.extensions.0.values().flat_map(|e| e.0.entries()));
        v.0
    }
}

/// Options that control how Parquet files are read, including global options
/// that apply to all columns and optional column-specific overrides
///
/// Closely tied to `ParquetWriterOptions` (see `crate::common::file_options::parquet_writer::ParquetWriterOptions` when the "parquet" feature is enabled).
/// Properties not included in [`TableParquetOptions`] may not be configurable at the external API
/// (e.g. sorting_columns).
#[derive(Clone, Default, Debug, PartialEq)]
pub struct TableParquetOptions {
    /// Global Parquet options that propagates to all columns.
    pub global: ParquetOptions,
    /// Column specific options. Default usage is parquet.XX::column.
    pub column_specific_options: HashMap<String, ParquetColumnOptions>,
    /// Additional file-level metadata to include. Inserted into the key_value_metadata
    /// for the written [`FileMetaData`](https://docs.rs/parquet/latest/parquet/file/metadata/struct.FileMetaData.html).
    ///
    /// Multiple entries are permitted
    /// ```sql
    /// OPTIONS (
    ///    'format.metadata::key1' '',
    ///    'format.metadata::key2' 'value',
    ///    'format.metadata::key3' 'value has spaces',
    ///    'format.metadata::key4' 'value has special chars :: :',
    ///    'format.metadata::key_dupe' 'original will be overwritten',
    ///    'format.metadata::key_dupe' 'final'
    /// )
    /// ```
    pub key_value_metadata: HashMap<String, Option<String>>,
    /// Options for configuring Parquet modular encryption
    ///
    /// To use Parquet encryption, you must enable the `parquet_encryption` feature flag, as it is
    /// not activated by default.
    /// ```sql
    /// OPTIONS (
    ///    'format.crypto.file_encryption.encrypt_footer' 'true',
    ///    'format.crypto.file_encryption.footer_key_as_hex' '30313233343536373839303132333435',  -- b"0123456789012345" */
    ///    'format.crypto.file_encryption.column_key_as_hex::double_field' '31323334353637383930313233343530', -- b"1234567890123450"
    ///    'format.crypto.file_encryption.column_key_as_hex::float_field' '31323334353637383930313233343531', -- b"1234567890123451"
    ///     -- Same for decryption
    ///    'format.crypto.file_decryption.footer_key_as_hex' '30313233343536373839303132333435', -- b"0123456789012345"
    ///    'format.crypto.file_decryption.column_key_as_hex::double_field' '31323334353637383930313233343530', -- b"1234567890123450"
    ///    'format.crypto.file_decryption.column_key_as_hex::float_field' '31323334353637383930313233343531', -- b"1234567890123451"
    /// )
    /// ```
    /// Note that keys must be provided as in hex format since these are binary strings.
    pub crypto: ParquetEncryptionOptions,
}

impl TableParquetOptions {
    /// Return new default TableParquetOptions
    pub fn new() -> Self {
        Self::default()
    }

    /// Set whether the encoding of the arrow metadata should occur
    /// during the writing of parquet.
    ///
    /// Default is to encode the arrow schema in the file kv_metadata.
    pub fn with_skip_arrow_metadata(self, skip: bool) -> Self {
        Self { global: ParquetOptions { skip_arrow_metadata: skip, ..self.global }, ..self }
    }

    /// Retrieves all configuration entries from this `TableParquetOptions`.
    ///
    /// # Returns
    ///
    /// A vector of `ConfigEntry` instances, representing all the configuration options within this
    pub fn entries(self: &TableParquetOptions) -> Vec<ConfigEntry> {
        struct Visitor(Vec<ConfigEntry>);

        impl Visit for Visitor {
            fn some<V: Display>(&mut self, key: &str, value: V, description: &'static str) {
                self.0.push(ConfigEntry {
                    key: key[1..].to_string(),
                    value: Some(value.to_string()),
                    description,
                })
            }

            fn none(&mut self, key: &str, description: &'static str) {
                self.0.push(ConfigEntry { key: key[1..].to_string(), value: None, description })
            }
        }

        let mut v = Visitor(vec![]);
        self.visit(&mut v, "", "");

        v.0
    }
}

impl ConfigField for TableParquetOptions {
    fn visit<V: Visit>(&self, v: &mut V, key_prefix: &str, description: &'static str) {
        self.global.visit(v, key_prefix, description);
        self.column_specific_options.visit(v, key_prefix, description);
        self.crypto.visit(v, &format!("{key_prefix}.crypto"), description);
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        // Determine if the key is a global, metadata, or column-specific setting
        if key.starts_with("metadata::") {
            let k = match key.split("::").collect::<Vec<_>>()[..] {
                [_meta] | [_meta, ""] => {
                    return _config_err!(
                        "Invalid metadata key provided, missing key in metadata::<key>"
                    );
                }
                [_meta, k] => k.into(),
                _ => {
                    return _config_err!(
                        "Invalid metadata key provided, found too many '::' in \"{key}\""
                    );
                }
            };
            self.key_value_metadata.insert(k, Some(value.into()));
            Ok(())
        } else if let Some(crypto_feature) = key.strip_prefix("crypto.") {
            self.crypto.set(crypto_feature, value)
        } else if key.contains("::") {
            self.column_specific_options.set(key, value)
        } else {
            self.global.set(key, value)
        }
    }
}

macro_rules! config_namespace_with_hashmap {
    (
     $(#[doc = $struct_d:tt])*
     $(#[deprecated($($struct_depr:tt)*)])?  // Optional struct-level deprecated attribute
     $vis:vis struct $struct_name:ident {
        $(
        $(#[doc = $d:tt])*
        $(#[deprecated($($field_depr:tt)*)])? // Optional field-level deprecated attribute
        $field_vis:vis $field_name:ident : $field_type:ty, $(transform = $transform:expr,)? default = $default:expr
        )*$(,)*
    }
    ) => {

        $(#[doc = $struct_d])*
        $(#[deprecated($($struct_depr)*)])?  // Apply struct deprecation
        #[derive(Debug, Clone, PartialEq)]
        $vis struct $struct_name{
            $(
            $(#[doc = $d])*
            $(#[deprecated($($field_depr)*)])? // Apply field deprecation
            $field_vis $field_name : $field_type,
            )*
        }

        impl ConfigField for $struct_name {
            fn set(&mut self, key: &str, value: &str) -> Result<()> {
                let (key, rem) = key.split_once('.').unwrap_or((key, ""));
                match key {
                    $(
                       stringify!($field_name) => {
                           // Handle deprecated fields
                           $(let value = $transform(value);)?
                           self.$field_name.set(rem, value.as_ref())
                       },
                    )*
                    _ => _config_err!(
                        "Config value \"{}\" not found on {}", key, stringify!($struct_name)
                    )
                }
            }

            fn visit<V: Visit>(&self, v: &mut V, key_prefix: &str, _description: &'static str) {
                $(
                let key = format!(concat!("{}.", stringify!($field_name)), key_prefix);
                let desc = concat!($($d),*).trim();
                // Handle deprecated fields
                self.$field_name.visit(v, key.as_str(), desc);
                )*
            }
        }

        impl Default for $struct_name {
            fn default() -> Self {
                Self {
                    $($field_name: $default),*
                }
            }
        }

        impl ConfigField for HashMap<String,$struct_name> {
            fn set(&mut self, key: &str, value: &str) -> Result<()> {
                let parts: Vec<&str> = key.splitn(2, "::").collect();
                match parts.as_slice() {
                    [inner_key, hashmap_key] => {
                        // Get or create the struct for the specified key
                        let inner_value = self
                            .entry((*hashmap_key).to_owned())
                            .or_insert_with($struct_name::default);

                        inner_value.set(inner_key, value)
                    }
                    _ => _config_err!("Unrecognized key '{key}'."),
                }
            }

            fn visit<V: Visit>(&self, v: &mut V, key_prefix: &str, _description: &'static str) {
                for (column_name, col_options) in self {
                    $(
                    let key = format!("{}.{field}::{}", key_prefix, column_name, field = stringify!($field_name));
                    let desc = concat!($($d),*).trim();
                    col_options.$field_name.visit(v, key.as_str(), desc);
                    )*
                }
            }
        }
    }
}

config_namespace_with_hashmap! {
    /// Options controlling parquet format for individual columns.
    ///
    /// See [`ParquetOptions`] for more details
    pub struct ParquetColumnOptions {
        /// Sets if bloom filter is enabled for the column path.
        pub bloom_filter_enabled: Option<bool>, default = None

        /// Sets encoding for the column path.
        /// Valid values are: plain, plain_dictionary, rle,
        /// bit_packed, delta_binary_packed, delta_length_byte_array,
        /// delta_byte_array, rle_dictionary, byte_stream_split, and alp.
        /// These values are not case-sensitive. If NULL, uses
        /// default parquet options
        pub encoding: Option<String>, default = None

        /// Sets if dictionary encoding is enabled for the column path. If NULL, uses
        /// default parquet options
        pub dictionary_enabled: Option<bool>, default = None

        /// Sets default parquet compression codec for the column path.
        /// Valid values are: uncompressed, snappy, gzip(level),
        /// brotli(level), lz4, zstd(level), and lz4_raw.
        /// These values are not case-sensitive. If NULL, uses
        /// default parquet options
        pub compression: Option<String>, transform = str::to_lowercase, default = None

        /// Sets if statistics are enabled for the column
        /// Valid values are: "none", "chunk", and "page"
        /// These values are not case sensitive. If NULL, uses
        /// default parquet options
        pub statistics_enabled: Option<String>, default = None

        /// Sets bloom filter false positive probability for the column path. If NULL, uses
        /// default parquet options
        pub bloom_filter_fpp: Option<f64>, default = None

        /// Sets bloom filter number of distinct values. If NULL, uses
        /// default parquet options
        pub bloom_filter_ndv: Option<u64>, default = None
    }
}

/// The properties a file is encrypted with, as options.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigFileEncryptionProperties {
    /// Should the parquet footer be encrypted
    /// default is true
    pub encrypt_footer: bool,
    /// Key to use for the parquet footer encoded in hex format
    pub footer_key_as_hex: String,
    /// Metadata information for footer key
    pub footer_key_metadata_as_hex: String,
    /// HashMap of column names --> (key in hex format, metadata)
    pub column_encryption_properties: HashMap<String, ColumnEncryptionProperties>,
    /// AAD prefix string uniquely identifies the file and prevents file swapping
    pub aad_prefix_as_hex: String,
    /// If true, store the AAD prefix in the file
    /// default is false
    pub store_aad_prefix: bool,
}

// Setup to match EncryptionPropertiesBuilder::new()
impl Default for ConfigFileEncryptionProperties {
    fn default() -> Self {
        ConfigFileEncryptionProperties {
            encrypt_footer: true,
            footer_key_as_hex: String::new(),
            footer_key_metadata_as_hex: String::new(),
            column_encryption_properties: Default::default(),
            aad_prefix_as_hex: String::new(),
            store_aad_prefix: false,
        }
    }
}

config_namespace_with_hashmap! {
    /// The key a column is encrypted with, as options.
    pub struct ColumnEncryptionProperties {
        /// Per column encryption key
        pub column_key_as_hex: String, default = "".to_string()
        /// Per column encryption key metadata
        pub column_metadata_as_hex: Option<String>, default = None
    }
}

impl ConfigField for ConfigFileEncryptionProperties {
    fn visit<V: Visit>(&self, v: &mut V, key_prefix: &str, _description: &'static str) {
        let key = format!("{key_prefix}.encrypt_footer");
        let desc = "Encrypt the footer";
        self.encrypt_footer.visit(v, key.as_str(), desc);

        let key = format!("{key_prefix}.footer_key_as_hex");
        let desc = "Key to use for the parquet footer";
        self.footer_key_as_hex.visit(v, key.as_str(), desc);

        let key = format!("{key_prefix}.footer_key_metadata_as_hex");
        let desc = "Metadata to use for the parquet footer";
        self.footer_key_metadata_as_hex.visit(v, key.as_str(), desc);

        self.column_encryption_properties.visit(v, key_prefix, desc);

        let key = format!("{key_prefix}.aad_prefix_as_hex");
        let desc = "AAD prefix to use";
        self.aad_prefix_as_hex.visit(v, key.as_str(), desc);

        let key = format!("{key_prefix}.store_aad_prefix");
        let desc = "If true, store the AAD prefix";
        self.store_aad_prefix.visit(v, key.as_str(), desc);

        self.aad_prefix_as_hex.visit(v, key.as_str(), desc);
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        // Any hex encoded values must be pre-encoded using
        // hex::encode() before calling set.

        if key.contains("::") {
            // Handle any column specific properties
            return self.column_encryption_properties.set(key, value);
        }

        let (key, rem) = key.split_once('.').unwrap_or((key, ""));
        match key {
            "encrypt_footer" => self.encrypt_footer.set(rem, value.as_ref()),
            "footer_key_as_hex" => self.footer_key_as_hex.set(rem, value.as_ref()),
            "footer_key_metadata_as_hex" => {
                self.footer_key_metadata_as_hex.set(rem, value.as_ref())
            }
            "aad_prefix_as_hex" => self.aad_prefix_as_hex.set(rem, value.as_ref()),
            "store_aad_prefix" => self.store_aad_prefix.set(rem, value.as_ref()),
            _ => {
                _config_err!("Config value \"{}\" not found on ConfigFileEncryptionProperties", key)
            }
        }
    }
}

/// The properties a file is decrypted with, as options.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigFileDecryptionProperties {
    /// Binary string to use for the parquet footer encoded in hex format
    pub footer_key_as_hex: String,
    /// HashMap of column names --> key in hex format
    pub column_decryption_properties: HashMap<String, ColumnDecryptionProperties>,
    /// AAD prefix string uniquely identifies the file and prevents file swapping
    pub aad_prefix_as_hex: String,
    /// If true, then verify signature for files with plaintext footers.
    /// default = true
    pub footer_signature_verification: bool,
}

config_namespace_with_hashmap! {
    /// The key a column is decrypted with, as options.
    pub struct ColumnDecryptionProperties {
        /// Per column encryption key
        pub column_key_as_hex: String, default = "".to_string()
    }
}

// Setup to match DecryptionPropertiesBuilder::new()
impl Default for ConfigFileDecryptionProperties {
    fn default() -> Self {
        ConfigFileDecryptionProperties {
            footer_key_as_hex: String::new(),
            column_decryption_properties: Default::default(),
            aad_prefix_as_hex: String::new(),
            footer_signature_verification: true,
        }
    }
}

impl ConfigField for ConfigFileDecryptionProperties {
    fn visit<V: Visit>(&self, v: &mut V, key_prefix: &str, _description: &'static str) {
        let key = format!("{key_prefix}.footer_key_as_hex");
        let desc = "Key to use for the parquet footer";
        self.footer_key_as_hex.visit(v, key.as_str(), desc);

        let key = format!("{key_prefix}.aad_prefix_as_hex");
        let desc = "AAD prefix to use";
        self.aad_prefix_as_hex.visit(v, key.as_str(), desc);

        let key = format!("{key_prefix}.footer_signature_verification");
        let desc = "If true, verify the footer signature";
        self.footer_signature_verification.visit(v, key.as_str(), desc);

        self.column_decryption_properties.visit(v, key_prefix, desc);
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        // Any hex encoded values must be pre-encoded using
        // hex::encode() before calling set.

        if key.contains("::") {
            // Handle any column specific properties
            return self.column_decryption_properties.set(key, value);
        }

        let (key, rem) = key.split_once('.').unwrap_or((key, ""));
        match key {
            "footer_key_as_hex" => self.footer_key_as_hex.set(rem, value.as_ref()),
            "aad_prefix_as_hex" => self.aad_prefix_as_hex.set(rem, value.as_ref()),
            "footer_signature_verification" => {
                self.footer_signature_verification.set(rem, value.as_ref())
            }
            _ => {
                _config_err!("Config value \"{}\" not found on ConfigFileDecryptionProperties", key)
            }
        }
    }
}

/// Holds implementation-specific options for an encryption factory
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EncryptionFactoryOptions {
    /// The options of the factory, by name.
    pub options: HashMap<String, String>,
}

impl ConfigField for EncryptionFactoryOptions {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, _description: &'static str) {
        for (option_key, option_value) in &self.options {
            v.some(
                &format!("{key}.{option_key}"),
                option_value,
                "Encryption factory specific option",
            );
        }
    }

    fn set(&mut self, key: &str, value: &str) -> Result<()> {
        self.options.insert(key.to_owned(), value.to_owned());
        Ok(())
    }
}

impl EncryptionFactoryOptions {
    /// Convert these encryption factory options to an [`ExtensionOptions`] instance.
    pub fn to_extension_options<T: ExtensionOptions + Default>(&self) -> Result<T> {
        let mut options = T::default();
        for (key, value) in &self.options {
            options.set(key, value)?;
        }
        Ok(options)
    }
}

/// Compression codec used for the record batch bodies of Arrow IPC files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrowIpcCompression {
    /// No compression
    Uncompressed,
    /// LZ4 (frame format)
    Lz4Frame,
    /// Zstd
    Zstd,
}

impl FromStr for ArrowIpcCompression {
    type Err = SqlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.replace('\'', "").to_ascii_lowercase().as_str() {
            "uncompressed" | "" => Ok(Self::Uncompressed),
            "lz4_frame" => Ok(Self::Lz4Frame),
            "zstd" => Ok(Self::Zstd),
            other => Err(SqlError::Configuration(format!(
                "Invalid Arrow IPC compression type: {other}. \
                Expected one of: uncompressed, lz4_frame, zstd"
            ))),
        }
    }
}

impl Display for ArrowIpcCompression {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let str = match self {
            Self::Uncompressed => "uncompressed",
            Self::Lz4Frame => "lz4_frame",
            Self::Zstd => "zstd",
        };
        write!(f, "{str}")
    }
}

impl ConfigField for ArrowIpcCompression {
    fn visit<V: Visit>(&self, v: &mut V, key: &str, description: &'static str) {
        v.some(key, self, description)
    }

    fn set(&mut self, _: &str, value: &str) -> Result<()> {
        *self = ArrowIpcCompression::from_str(value)?;
        Ok(())
    }
}

config_namespace! {
    /// Options controlling Arrow IPC format
    pub struct ArrowOptions {
        /// Compression codec used for the record batch bodies of Arrow IPC files.
        /// One of: "uncompressed", "lz4_frame", "zstd"
        pub compression: ArrowIpcCompression, default = ArrowIpcCompression::Lz4Frame
        /// Compression level to use with the "zstd" codec. Not supported by "lz4_frame"
        /// or "uncompressed". If not specified, the default zstd compression level is used.
        pub compression_level: Option<i32>, default = None
        /// Byte alignment to pad buffers to when writing Arrow IPC files.
        /// Must be one of 8, 16, 32, or 64.
        pub alignment: usize, default = 64
    }
}

config_namespace! {
    /// Options controlling CSV format
    pub struct CsvOptions {
        /// Specifies whether there is a CSV header (i.e. the first line
        /// consists of is column names). The value `None` indicates that
        /// the configuration should be consulted.
        pub has_header: Option<bool>, default = None
        /// The byte between two values.
        pub delimiter: u8, default = b','
        /// The byte a value is quoted with.
        pub quote: u8, default = b'"'
        /// The byte that ends a row, when it is not the end of a line.
        pub terminator: Option<u8>, default = None
        /// The byte that takes its meaning from the one after it.
        pub escape: Option<u8>, default = None
        /// Whether a quote inside a quoted value is written twice.
        pub double_quote: Option<bool>, default = None
        /// Quote style for CSV writing.
        /// One of: "Always", "Necessary", "NonNumeric", "Never"
        pub quote_style: CsvQuoteStyle, default = CsvQuoteStyle::Necessary
        /// Whether to ignore leading whitespace in string values when writing CSV.
        /// Defaults to `false` when `None`.
        pub ignore_leading_whitespace: Option<bool>, default = None
        /// Whether to ignore trailing whitespace in string values when writing CSV.
        /// Defaults to `false` when `None`.
        pub ignore_trailing_whitespace: Option<bool>, default = None
        /// Specifies whether newlines in (quoted) values are supported.
        ///
        /// Parsing newlines in quoted values may be affected by execution behaviour such as
        /// parallel file scanning. Setting this to `true` ensures that newlines in values are
        /// parsed successfully, which may reduce performance.
        ///
        /// The default behaviour depends.catalog.newlines_in_values` setting.
        pub newlines_in_values: Option<bool>, default = None
        /// How the file is compressed.
        pub compression: CompressionTypeVariant, default = CompressionTypeVariant::UNCOMPRESSED
        /// Compression level for the output file. The valid range depends on the
        /// compression algorithm:
        /// - ZSTD: 1 to 22 (default: 3)
        /// - GZIP: 0 to 9 (default: 6)
        /// - BZIP2: 0 to 9 (default: 6)
        /// - XZ: 0 to 9 (default: 6)
        /// If not specified, the default level for the compression algorithm is used.
        pub compression_level: Option<u32>, default = None
        /// How many rows are read to tell the types of the columns.
        pub schema_infer_max_rec: Option<usize>, default = None
        /// The pattern dates are written with.
        pub date_format: Option<String>, default = None
        /// The pattern dates with a time are written with.
        pub datetime_format: Option<String>, default = None
        /// The pattern instants are written with.
        pub timestamp_format: Option<String>, default = None
        /// The pattern instants with a zone are written with.
        pub timestamp_tz_format: Option<String>, default = None
        /// The pattern times of day are written with.
        pub time_format: Option<String>, default = None
        // The output format for Nulls in the CSV writer.
        /// The text a null is written as.
        pub null_value: Option<String>, default = None
        // The input regex for Nulls when loading CSVs.
        /// The pattern of the texts that are read as null.
        pub null_regex: Option<String>, default = None
        /// The byte a line starts with to be passed over.
        pub comment: Option<u8>, default = None
        /// Whether to allow truncated rows when parsing, both within a single file and across files.
        ///
        /// When set to false (default), reading a single CSV file which has rows of different lengths will
        /// error; if reading multiple CSV files with different number of columns, it will also fail.
        ///
        /// When set to true, reading a single CSV file with rows of different lengths will pad the truncated
        /// rows with null values for the missing columns; if reading multiple CSV files with different number
        /// of columns, it creates a union schema containing all columns found across the files, and will
        /// pad any files missing columns with null values for their rows.
        pub truncated_rows: Option<bool>, default = None
    }
}

impl CsvOptions {
    /// Set a limit in terms of records to scan to infer the schema
    /// - default to `DEFAULT_SCHEMA_INFER_MAX_RECORD`
    pub fn with_compression(mut self, compression_type_variant: CompressionTypeVariant) -> Self {
        self.compression = compression_type_variant;
        self
    }

    /// Set a limit in terms of records to scan to infer the schema
    /// - default to `DEFAULT_SCHEMA_INFER_MAX_RECORD`
    pub fn with_schema_infer_max_rec(mut self, max_rec: usize) -> Self {
        self.schema_infer_max_rec = Some(max_rec);
        self
    }

    /// Set true to indicate that the first line is a header.
    /// - default to true
    pub fn with_has_header(mut self, has_header: bool) -> Self {
        self.has_header = Some(has_header);
        self
    }

    /// Returns true if the first line is a header. If format options does not
    /// specify whether there is a header, returns `None` (indicating that the
    /// configuration should be consulted).
    pub fn has_header(&self) -> Option<bool> {
        self.has_header
    }

    /// The character separating values within a row.
    /// - default to ','
    pub fn with_delimiter(mut self, delimiter: u8) -> Self {
        self.delimiter = delimiter;
        self
    }

    /// The quote character in a row.
    /// - default to '"'
    pub fn with_quote(mut self, quote: u8) -> Self {
        self.quote = quote;
        self
    }

    /// The character that terminates a row.
    /// - default to None (CRLF)
    pub fn with_terminator(mut self, terminator: Option<u8>) -> Self {
        self.terminator = terminator;
        self
    }

    /// The escape character in a row.
    /// - default is None
    pub fn with_escape(mut self, escape: Option<u8>) -> Self {
        self.escape = escape;
        self
    }

    /// Set true to indicate that the CSV quotes should be doubled.
    /// - default to true
    pub fn with_double_quote(mut self, double_quote: bool) -> Self {
        self.double_quote = Some(double_quote);
        self
    }

    /// Set the quote style for CSV writing.
    pub fn with_quote_style(mut self, quote_style: CsvQuoteStyle) -> Self {
        self.quote_style = quote_style;
        self
    }

    /// Set whether to ignore leading whitespace in string values when writing CSV.
    pub fn with_ignore_leading_whitespace(mut self, ignore_leading_whitespace: bool) -> Self {
        self.ignore_leading_whitespace = Some(ignore_leading_whitespace);
        self
    }

    /// Set whether to ignore trailing whitespace in string values when writing CSV.
    pub fn with_ignore_trailing_whitespace(mut self, ignore_trailing_whitespace: bool) -> Self {
        self.ignore_trailing_whitespace = Some(ignore_trailing_whitespace);
        self
    }

    /// Specifies whether newlines in (quoted) values are supported.
    ///
    /// Parsing newlines in quoted values may be affected by execution behaviour such as
    /// parallel file scanning. Setting this to `true` ensures that newlines in values are
    /// parsed successfully, which may reduce performance.
    ///
    /// The default behaviour depends.catalog.newlines_in_values` setting.
    pub fn with_newlines_in_values(mut self, newlines_in_values: bool) -> Self {
        self.newlines_in_values = Some(newlines_in_values);
        self
    }

    /// Set a `CompressionTypeVariant` of CSV
    /// - defaults to `CompressionTypeVariant::UNCOMPRESSED`
    pub fn with_file_compression_type(mut self, compression: CompressionTypeVariant) -> Self {
        self.compression = compression;
        self
    }

    /// Whether to allow truncated rows when parsing.
    /// By default this is set to false and will error if the CSV rows have different lengths.
    /// When set to true then it will allow records with less than the expected number of columns and fill the missing columns with nulls.
    /// If the record’s schema is not nullable, then it will still return an error.
    pub fn with_truncated_rows(mut self, allow: bool) -> Self {
        self.truncated_rows = Some(allow);
        self
    }

    /// Set the compression level for the output file.
    /// The valid range depends on the compression algorithm.
    /// If not specified, the default level for the algorithm is used.
    pub fn with_compression_level(mut self, level: u32) -> Self {
        self.compression_level = Some(level);
        self
    }

    /// The delimiter character.
    pub fn delimiter(&self) -> u8 {
        self.delimiter
    }

    /// The quote character.
    pub fn quote(&self) -> u8 {
        self.quote
    }

    /// The terminator character.
    pub fn terminator(&self) -> Option<u8> {
        self.terminator
    }

    /// The escape character.
    pub fn escape(&self) -> Option<u8> {
        self.escape
    }
}

config_namespace! {
    /// Options controlling JSON format
    pub struct JsonOptions {
        /// How the file is compressed.
        pub compression: CompressionTypeVariant, default = CompressionTypeVariant::UNCOMPRESSED
        /// Compression level for the output file. The valid range depends on the
        /// compression algorithm:
        /// - ZSTD: 1 to 22 (default: 3)
        /// - GZIP: 0 to 9 (default: 6)
        /// - BZIP2: 0 to 9 (default: 6)
        /// - XZ: 0 to 9 (default: 6)
        /// If not specified, the default level for the compression algorithm is used.
        pub compression_level: Option<u32>, default = None
        /// How many rows are read to tell the types of the columns.
        pub schema_infer_max_rec: Option<usize>, default = None
       /// The JSON format to use when reading files.
       ///
       /// When `true` (default), expects newline-delimited JSON (NDJSON):
       /// ```text
       /// {"key1": 1, "key2": "val"}
       /// {"key1": 2, "key2": "vals"}
       /// ```
       ///
       /// When `false`, expects JSON array format:
       /// ```text
       /// [
       ///   {"key1": 1, "key2": "val"},
       ///   {"key1": 2, "key2": "vals"}
       /// ]
       /// ```
       pub newline_delimited: bool, default = true
    }
}

/// A format of output that is not one of the built-in ones.
pub trait OutputFormatExt: Display {}

/// The format rows are written in, with its options.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputFormat {
    /// Comma-separated values.
    CSV(CsvOptions),
    /// JSON, one value on each line.
    JSON(JsonOptions),
    /// Avro.
    AVRO,
    /// The format of interchange of the columns.
    ARROW(ArrowOptions),
}

impl Display for OutputFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let out = match self {
            OutputFormat::CSV(_) => "csv",
            OutputFormat::JSON(_) => "json",
            OutputFormat::AVRO => "avro",
            OutputFormat::ARROW(_) => "arrow",
        };
        write!(f, "{out}")
    }
}

#[cfg(test)]
mod tests {
    use crate::assert_contains;
    use crate::common::config::{
        ConfigEntry, ConfigExtension, ConfigField, ConfigFileType, ExtensionOptions, Extensions,
        TableOptions,
    };

    #[test]
    fn invalid_temporal_format_is_rejected_before_rendering() {
        use crate::common::config::FormatOptions;

        let invalid_options = [
            (
                "date_format",
                FormatOptions { date_format: Some("%".to_owned()), ..Default::default() },
            ),
            (
                "datetime_format",
                FormatOptions { datetime_format: Some("%".to_owned()), ..Default::default() },
            ),
            (
                "timestamp_format",
                FormatOptions { timestamp_format: Some("%".to_owned()), ..Default::default() },
            ),
            (
                "timestamp_tz_format",
                FormatOptions { timestamp_tz_format: Some("%".to_owned()), ..Default::default() },
            ),
            (
                "time_format",
                FormatOptions { time_format: Some("%".to_owned()), ..Default::default() },
            ),
        ];

        for (name, options) in invalid_options {
            let error = teseladb_columns::util::display::FormatOptions::try_from(&options)
                .expect_err("invalid format strings must be rejected before rendering");
            assert!(
                error.to_string().contains(&format!("teseladb.format.{name}")),
                "unexpected validation error: {error}"
            );
        }

        let incompatible_options = [
            (
                "time_format",
                FormatOptions { time_format: Some("%Y".to_owned()), ..Default::default() },
            ),
            (
                "date_format",
                FormatOptions { date_format: Some("%H".to_owned()), ..Default::default() },
            ),
            (
                "timestamp_format",
                FormatOptions { timestamp_format: Some("%+".to_owned()), ..Default::default() },
            ),
        ];

        for (name, options) in incompatible_options {
            let error = teseladb_columns::util::display::FormatOptions::try_from(&options)
                .expect_err("type-incompatible formats must be rejected before rendering");
            assert!(
                error.to_string().contains(&format!("teseladb.format.{name}")),
                "unexpected validation error: {error}"
            );
        }

        teseladb_columns::util::display::FormatOptions::try_from(&FormatOptions::default())
            .expect("the default temporal formats must remain valid");

        let options =
            FormatOptions { timestamp_tz_format: Some("%+".to_owned()), ..Default::default() };
        let options: teseladb_columns::util::display::FormatOptions =
            (&options).try_into().expect("the timezone-aware ISO 8601 format must be valid");
        let schema = teseladb_columns::datatypes::Schema::new(vec![
            teseladb_columns::datatypes::Field::new(
                "timestamp",
                teseladb_columns::datatypes::DataType::Timestamp(
                    teseladb_columns::datatypes::TimeUnit::Nanosecond,
                    Some("UTC".into()),
                ),
                false,
            ),
        ]);
        let batch = teseladb_columns::record_batch::RecordBatch::try_new(
            std::rc::Rc::new(schema),
            vec![std::rc::Rc::new(
                teseladb_columns::array::TimestampNanosecondArray::from(vec![0])
                    .with_timezone("UTC"),
            )],
        )
        .expect("valid timestamp batch");
        let formatted =
            teseladb_columns::util::pretty::pretty_format_batches_with_options(&[batch], &options)
                .expect("valid timezone-aware format must render")
                .to_string();
        assert!(
            formatted.contains("1970-01-01T00:00:00+00:00"),
            "unexpected formatted output: {formatted}"
        );
    }
    use std::any::Any;
    use std::collections::HashMap;

    #[derive(Default, Debug, Clone)]
    pub struct TestExtensionConfig {
        /// Should "foo" be replaced by "bar"?
        pub properties: HashMap<String, String>,
    }

    impl ExtensionOptions for TestExtensionConfig {
        fn as_any(&self) -> &dyn Any {
            self
        }

        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }

        fn cloned(&self) -> Box<dyn ExtensionOptions> {
            Box::new(self.clone())
        }

        fn set(&mut self, key: &str, value: &str) -> crate::common::Result<()> {
            let (key, rem) = key.split_once('.').unwrap_or((key, ""));
            assert_eq!(key, "test");
            self.properties.insert(rem.to_owned(), value.to_owned());
            Ok(())
        }

        fn entries(&self) -> Vec<ConfigEntry> {
            self.properties
                .iter()
                .map(|(k, v)| ConfigEntry { key: k.into(), value: Some(v.into()), description: "" })
                .collect()
        }
    }

    impl ConfigExtension for TestExtensionConfig {
        const PREFIX: &'static str = "test";
    }

    #[test]
    fn create_table_config() {
        let mut extension = Extensions::new();
        extension.insert(TestExtensionConfig::default());
        let table_config = TableOptions::new().with_extensions(extension);
        let kafka_config = table_config.extensions.get::<TestExtensionConfig>();
        assert!(kafka_config.is_some())
    }

    #[test]
    fn alter_test_extension_config() {
        let mut extension = Extensions::new();
        extension.insert(TestExtensionConfig::default());
        let mut table_config = TableOptions::new().with_extensions(extension);
        table_config.set_config_format(ConfigFileType::CSV);
        table_config.set("format.delimiter", ";").unwrap();
        assert_eq!(table_config.csv.delimiter, b';');
        table_config.set("test.bootstrap.servers", "asd").unwrap();
        let kafka_config = table_config.extensions.get::<TestExtensionConfig>().unwrap();
        assert_eq!(kafka_config.properties.get("bootstrap.servers").unwrap(), "asd");
    }

    #[test]
    fn iter_test_extension_config() {
        let mut extension = Extensions::new();
        extension.insert(TestExtensionConfig::default());
        let table_config = TableOptions::new().with_extensions(extension);
        let extensions = table_config.extensions.iter().collect::<Vec<_>>();
        assert_eq!(extensions.len(), 1);
        assert_eq!(extensions[0].0, TestExtensionConfig::PREFIX);
    }

    #[test]
    fn csv_u8_table_options() {
        let mut table_config = TableOptions::new();
        table_config.set_config_format(ConfigFileType::CSV);
        table_config.set("format.delimiter", ";").unwrap();
        assert_eq!(table_config.csv.delimiter as char, ';');
        table_config.set("format.escape", "\"").unwrap();
        assert_eq!(table_config.csv.escape.unwrap() as char, '"');
        table_config.set("format.escape", "\'").unwrap();
        assert_eq!(table_config.csv.escape.unwrap() as char, '\'');
    }

    #[test]
    fn reset_nested_scalar_reports_helpful_error() {
        let mut value = true;
        let err = <bool as ConfigField>::reset(&mut value, "nested").unwrap_err();
        let message = err.to_string();
        assert!(
            message.starts_with(
                "Invalid or Unsupported Configuration: Config field is a scalar bool and does not have nested field \"nested\""
            ),
            "unexpected error message: {message}"
        );
    }

    #[test]
    fn test_execution_time_zone_validation() {
        use crate::common::config::ConfigOptions;

        const KEY: &str = "teseladb.execution.time_zone";
        let mut config = ConfigOptions::default();
        assert_eq!(config.execution.time_zone, None);

        // Valid values are kept exactly as written.
        for value in ["+08:00", "-08:00", "+0800", "+08", "UTC", "Asia/Taipei"] {
            config.set(KEY, value).unwrap();
            assert_eq!(config.execution.time_zone.as_ref().map(|tz| tz.as_str()), Some(value));
        }

        // A rejected value leaves the previous one in place.
        for value in ["+08:00:00", "08:00", "08", "Asia/Taipei2", "AEST", ""] {
            let err = config.set(KEY, value).unwrap_err();
            assert_contains!(err.to_string(), format!("Invalid time zone: {value}."));
            assert_eq!(
                config.execution.time_zone.as_ref().map(|tz| tz.as_str()),
                Some("Asia/Taipei")
            );
        }

        // An invalid update of an unset value leaves it unset.
        config.reset(KEY).unwrap();
        assert_eq!(config.execution.time_zone, None);
        assert!(config.set(KEY, "Asia/Taipei2").is_err());
        assert_eq!(config.execution.time_zone, None);

        // The option has no nested fields.
        config.set(KEY, "UTC").unwrap();
        assert!(config.set(&format!("{KEY}.typo"), "UTC").is_err());
        assert!(config.reset(&format!("{KEY}.typo")).is_err());
        assert_eq!(config.execution.time_zone.as_ref().map(|tz| tz.as_str()), Some("UTC"));
    }

    #[test]
    fn test_parquet_coerce_int96_tz_validation() {
        use crate::common::config::ConfigOptions;

        const KEY: &str = "teseladb.execution.parquet.coerce_int96_tz";
        let mut config = ConfigOptions::default();
        let tz = |config: &ConfigOptions| {
            config.execution.parquet.coerce_int96_tz.as_ref().map(|tz| tz.to_string())
        };
        assert_eq!(tz(&config), None);

        // Valid values are kept exactly as written, with or without coerce_int96.
        for value in ["UTC", "America/Los_Angeles", "+08:00", "-0530", "+08"] {
            config.set(KEY, value).unwrap();
            assert_eq!(tz(&config).as_deref(), Some(value));
        }

        // A rejected value leaves the previous one in place.
        for value in ["Not/A_Timezone", "utc", "08:00", ""] {
            let err = config.set(KEY, value).unwrap_err();
            assert_contains!(err.to_string(), format!("Invalid time zone: {value}."));
            assert_eq!(tz(&config).as_deref(), Some("+08"));
        }

        // Reset restores None, and an invalid update leaves it unset.
        config.reset(KEY).unwrap();
        assert_eq!(tz(&config), None);
        assert!(config.set(KEY, "Not/A_Timezone").is_err());
        assert_eq!(tz(&config), None);

        // The option has no nested fields.
        config.set(KEY, "UTC").unwrap();
        assert!(config.set(&format!("{KEY}.typo"), "UTC").is_err());
        assert!(config.reset(&format!("{KEY}.typo")).is_err());
        assert_eq!(tz(&config).as_deref(), Some("UTC"));
    }

    #[test]
    fn max_row_group_bytes_rejects_zero() {
        use crate::common::config::MaxRowGroupBytes;
        use std::str::FromStr;

        assert!(MaxRowGroupBytes::try_new(0).is_err());
        assert!(MaxRowGroupBytes::from_str("0").is_err());
        assert!(MaxRowGroupBytes::from_str("not_a_number").is_err());
        assert_eq!(MaxRowGroupBytes::try_new(128).unwrap().get(), 128);
        assert_eq!(MaxRowGroupBytes::from_str("128").unwrap().get(), 128);
    }

    #[test]
    fn parquet_max_row_group_bytes_config_set_rejects_zero() {
        use crate::common::config::ConfigOptions;

        let mut options = ConfigOptions::new();
        options.set("teseladb.execution.parquet.max_row_group_bytes", "1024").unwrap();
        assert_eq!(options.execution.parquet.max_row_group_bytes.map(|v| v.get()), Some(1024));

        // Zero is rejected at set time, leaving the previous value unchanged.
        assert!(options.set("teseladb.execution.parquet.max_row_group_bytes", "0").is_err());
        assert_eq!(options.execution.parquet.max_row_group_bytes.map(|v| v.get()), Some(1024));
    }
}
