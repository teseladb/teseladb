// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::common::error::Result;
use std::borrow::Cow;
use std::fmt::Debug;
use std::rc::Rc;
use teseladb_columns::array::Array;
use teseladb_columns::schema::DataType;
use teseladb_columns::util::display::{ArrayFormatter, FormatOptions};

/// A cheaply cloneable pointer to a [`DFExtensionType`].
pub type DFExtensionTypeRef = Rc<dyn DFExtensionType>;

/// While, in general, an extension type can support several different storage types, a specific
/// instance of it is always locked into just one exact storage type and metadata pairing.
///
/// This trait allows users to customize the behavior for certain types. Having this ability is
/// necessary because extension types affect how columns should be treated by the query engine. This
/// effect includes which operations are possible on a column and what are the expected results from
/// these operations. The extension type mechanism allows users to define how these operations apply
/// to a particular extension type.
///
/// For example, adding two values of [`Int64`](teseladb_columns::datatypes::DataType::Int64) is a sensible
/// thing to do. However, if the same column is annotated with an extension type like `custom.id`,
/// the correct interpretation of a column changes. Adding together two `custom.id` values, even
/// though they are stored as integers, may no longer make sense.
///
/// # Relation to Arrow's [`ExtensionType`](teseladb_columns::schema::extension::ExtensionType)
///
/// The purpose of Arrow's [`ExtensionType`](teseladb_columns::schema::extension::ExtensionType)
/// trait, for the time being, is to allow reading and writing extension type metadata in a
/// type-safe manner. The trait does not provide any customization options.
///
/// Furthermore, the current trait is not dyn-compatible, which we need for implementing extension
/// type registries. In the future, the two implementations may increasingly converge.
///
/// Another difference is that [`DFExtensionType`] represents a fully resolved extension type that
/// has a fixed storage type (i.e., [`DataType`]). This is different, which only stores the
/// extension type's metadata. This fixed storaga type is returned in
/// [`DFExtensionType::storage_type`].
///
/// # Examples
///
/// Examples for using the extension type machinery can be found examples directory.
pub trait DFExtensionType: Debug {
    /// Returns the underlying storage type.
    fn storage_type(&self) -> DataType;

    /// Returns the serialized metadata.
    fn serialize_metadata(&self) -> Option<String>;

    /// Returns the type's presentation label for schema introspection, such as
    /// `DESCRIBE`, `SHOW COLUMNS` and `information_schema.columns`.
    ///
    /// Names may borrow from this instance or be computed from its metadata.
    /// The label is not a unique type identifier or SQL syntax guaranteed to round-trip.
    /// If `None` is returned, the storage type is shown.
    fn display_name(&self) -> Option<Cow<'_, str>> {
        None
    }

    /// Returns an [`ArrayFormatter`] that can format values of this type.
    ///
    /// If `Ok(None)` is returned, the default implementation will be used.
    /// If an error is returned, there was an error creating the formatter.
    fn create_array_formatter<'fmt>(
        &self,
        _array: &'fmt dyn Array,
        _options: &FormatOptions<'fmt>,
    ) -> Result<Option<ArrayFormatter<'fmt>>> {
        Ok(None)
    }
}
