// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

//! Arrow Extension Type Support for Parquet
//!
//! This module contains mapping code to map Parquet [`LogicalType`]s to/from
//! Arrow [`ExtensionType`]s.
//!
//! Extension types are represented using the metadata from Arrow [`Field`]s
//! with the key "ARROW:extension:name".
//!
//! Extension types are represented using the metadata from Arrow [`Field`]s
//! with the key "ARROW:extension:name".
//!
//! [`ExtensionType`]: teseladb_columns::schema::extension::ExtensionType

use crate::format::basic::LogicalType;
use crate::format::errors::ParquetError;
use crate::format::schema::types::Type;
use teseladb_columns::schema::Field;

/// Adds extension type metadata, if necessary, based on the Parquet field's
/// [`LogicalType`]
///
/// Some Parquet logical types, such as Variant, do not map directly to an
/// Arrow DataType, and instead are represented by an Arrow ExtensionType.
/// Extension types are attached to Arrow Fields via metadata.
pub(crate) fn try_add_extension_type(
    arrow_field: Field,
    parquet_type: &Type,
) -> Result<Field, ParquetError> {
    // The canonical extension types (variant, UUID, JSON, geometry) are not read into extension types:
    // their columns keep the type of their storage.
    let _ = parquet_type;
    Ok(arrow_field)
}

/// Returns true if [`try_add_extension_type`] would add an extension type
/// to the specified Parquet field.
///
/// This is used to preallocate the metadata hashmap size
pub(crate) fn has_extension_type(parquet_type: &Type) -> bool {
    let _ = parquet_type;
    false
}

pub(crate) fn logical_type_for_struct(_field: &Field) -> Option<LogicalType> {
    None
}

pub(crate) fn logical_type_for_fixed_size_binary(_field: &Field) -> Option<LogicalType> {
    None
}

pub(crate) fn logical_type_for_string(_field: &Field) -> Option<LogicalType> {
    Some(LogicalType::String)
}

/// The logical type of a binary column: `BSON` when its field's metadata asks for it
/// ([`PARQUET_LOGICAL_TYPE_META_KEY`](crate::format::arrow::PARQUET_LOGICAL_TYPE_META_KEY)), else none.
pub(crate) fn logical_type_for_binary(field: &Field) -> Option<LogicalType> {
    let asked = field.metadata().get(crate::format::arrow::PARQUET_LOGICAL_TYPE_META_KEY)?;
    (asked == crate::format::arrow::BSON_LOGICAL_TYPE).then_some(LogicalType::Bson)
}

pub(crate) fn logical_type_for_binary_view(_field: &Field) -> Option<LogicalType> {
    None
}
