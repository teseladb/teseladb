// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Schemas of the `information_schema` tables and of the `SHOW` statements' answers. The rows are the node's:
//! `teseladb_sql::introspection` builds the catalogue tables (025 T178), so the original's row builders are not
//! here.

use teseladb_columns::datatypes::{DataType, Field, Schema};

/// Returns the Arrow schema of `information_schema.tables` rows.
///
/// Columns are based on.
pub fn tables_schema() -> Schema {
    Schema::new(vec![
        Field::new("table_catalog", DataType::Utf8, false),
        Field::new("table_schema", DataType::Utf8, false),
        Field::new("table_name", DataType::Utf8, false),
        Field::new("table_type", DataType::Utf8, false),
    ])
}

/// Returns the Arrow schema of `information_schema.views` rows.
///
/// Columns are based on.
pub fn views_schema() -> Schema {
    Schema::new(vec![
        Field::new("table_catalog", DataType::Utf8, false),
        Field::new("table_schema", DataType::Utf8, false),
        Field::new("table_name", DataType::Utf8, false),
        Field::new("definition", DataType::Utf8, true),
    ])
}

/// Which subset of the `information_schema.columns` columns to produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColumnsDetail {
    /// `column_name`, `data_type` and `is_nullable`, as output by `DESCRIBE`.
    Describe,
    /// [`Self::Describe`] plus the table's catalog, schema and name, as output
    /// by `SHOW COLUMNS`.
    Basic,
    /// All columns, as output by `SHOW FULL COLUMNS` and `information_schema.columns`.
    Full,
}

/// Returns the Arrow schema of `information_schema.columns` rows at the
/// given [`ColumnsDetail`] level.
///
/// The `Full` columns are based on
pub fn columns_schema(detail: ColumnsDetail) -> Schema {
    match detail {
        ColumnsDetail::Describe => Schema::new(vec![
            Field::new("column_name", DataType::Utf8, false),
            Field::new("data_type", DataType::Utf8, false),
            Field::new("is_nullable", DataType::Utf8, false),
        ]),
        ColumnsDetail::Basic => Schema::new(vec![
            Field::new("table_catalog", DataType::Utf8, false),
            Field::new("table_schema", DataType::Utf8, false),
            Field::new("table_name", DataType::Utf8, false),
            Field::new("column_name", DataType::Utf8, false),
            Field::new("data_type", DataType::Utf8, false),
            Field::new("is_nullable", DataType::Utf8, false),
        ]),
        ColumnsDetail::Full => Schema::new(vec![
            Field::new("table_catalog", DataType::Utf8, false),
            Field::new("table_schema", DataType::Utf8, false),
            Field::new("table_name", DataType::Utf8, false),
            Field::new("column_name", DataType::Utf8, false),
            Field::new("ordinal_position", DataType::UInt64, false),
            Field::new("column_default", DataType::Utf8, true),
            Field::new("is_nullable", DataType::Utf8, false),
            Field::new("data_type", DataType::Utf8, false),
            Field::new("character_maximum_length", DataType::UInt64, true),
            Field::new("character_octet_length", DataType::UInt64, true),
            Field::new("numeric_precision", DataType::UInt64, true),
            Field::new("numeric_precision_radix", DataType::UInt64, true),
            Field::new("numeric_scale", DataType::UInt64, true),
            Field::new("datetime_precision", DataType::UInt64, true),
            Field::new("interval_type", DataType::Utf8, true),
        ]),
    }
}

/// Returns the Arrow schema of `information_schema.df_settings` rows.
/// The `description` column is only included when `verbose` is set.
pub fn df_settings_schema(verbose: bool) -> Schema {
    let mut fields =
        vec![Field::new("name", DataType::Utf8, false), Field::new("value", DataType::Utf8, true)];
    if verbose {
        fields.push(Field::new("description", DataType::Utf8, true));
    }
    Schema::new(fields)
}

/// Returns the Arrow schema of `SHOW FUNCTIONS` output, with one row per function signature:
///
/// - `function_name`
/// - `return_type`
/// - `parameters`: parameter names, in order
/// - `parameter_types`: parameter types, in order
/// - `function_type`: `SCALAR`, `AGGREGATE`, `WINDOW` or `TABLE`
/// - `description` and `syntax_example`: from the function's documentation
///
/// Unlike the other schemas in this module, this does not correspond to an
/// `information_schema` table.
pub fn show_functions_schema() -> Schema {
    Schema::new(vec![
        Field::new("function_name", DataType::Utf8, false),
        Field::new("return_type", DataType::Utf8, true),
        Field::new("parameters", DataType::new_list(DataType::Utf8, true), true),
        Field::new("parameter_types", DataType::new_list(DataType::Utf8, true), true),
        Field::new("function_type", DataType::Utf8, true),
        Field::new("description", DataType::Utf8, true),
        Field::new("syntax_example", DataType::Utf8, true),
    ])
}
