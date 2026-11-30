// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

// Make sure fast / cheap clones on Rc are explicit:
#![deny(clippy::clone_on_ref_ptr)]
#![cfg_attr(test, allow(clippy::needless_pass_by_value))]

mod column;
mod dfschema;
mod functional_dependencies;
mod join_type;
mod param_value;
mod partitioning;
mod schema_reference;
mod table_reference;
mod unnest;

/// The generator of the names a plan gives to what it creates.
pub mod alias;
pub mod cast;
pub mod config;
pub mod cse;
pub mod datatype;
/// What a statement is told about itself: errors, warnings and where they point.
pub mod diagnostic;
pub mod display;
pub mod encryption;
pub mod error;
pub mod extensions;
pub mod file_options;
pub mod float_semantics;
/// How values are shown and how `EXPLAIN` is asked to show a plan.
pub mod format;
pub mod hash_utils;
pub mod heap_size;
/// A value with the metadata of its field.
pub mod metadata;
/// Casts between structs, field by field.
pub mod nested_struct;
mod null_equality;
/// The choices a Parquet file is written with, as options.
pub mod parquet_config;
pub mod parsers;
/// Statistics by which whole containers of rows are discarded before they are read.
pub mod pruning;
pub mod rounding;
pub mod scalar;
/// The places of the text of a statement a part of the plan came from.
pub mod spans;
pub mod stats;
/// What the tests of the plan share: batches as text and arrays from literals.
pub mod test_util;
pub mod tree_node;
/// The logical types: what a value means, apart from how its column stores it.
pub mod types;
pub mod utils;

/// Reexport arrow crate
pub use column::Column;
pub use dfschema::{DFSchema, DFSchemaRef, ExprSchema, SchemaExt, ToDFSchema, qualified_name};
pub use diagnostic::Diagnostic;
pub use display::human_readable::{
    human_readable_count, human_readable_duration, human_readable_size, units,
};
pub use error::{
    Result, SchemaError, SharedResult, SqlError, field_not_found, unqualified_field_not_found,
};
pub use file_options::file_type::{
    DEFAULT_ARROW_EXTENSION, DEFAULT_AVRO_EXTENSION, DEFAULT_CSV_EXTENSION, DEFAULT_JSON_EXTENSION,
    DEFAULT_PARQUET_EXTENSION, GetExt,
};
pub use functional_dependencies::{
    Constraint, Constraints, Dependency, FunctionalDependence, FunctionalDependencies,
    aggregate_functional_dependencies, get_required_group_by_exprs_indices,
    get_required_sort_exprs_indices, get_target_functional_dependencies,
};
pub use join_type::{JoinConstraint, JoinSide, JoinType};
pub use nested_struct::cast_column;
pub use null_equality::NullEquality;
pub use param_value::ParamValues;
pub use partitioning::{SplitPoint, validate_range_split_points};
pub use scalar::{ScalarType, ScalarValue};
pub use schema_reference::SchemaReference;
pub use spans::{Location, Span, Spans};
pub use stats::{ColumnStatistics, Statistics};
pub use table_reference::{ResolvedTableReference, TableReference};
pub use unnest::{NullHandling, RecursionUnnestOption, UnnestOptions};
pub use utils::project_schema;

// These are hidden from docs purely to avoid polluting the public view of what this crate exports.
// These are just re-exports of macros by the same name, which gets around the 'cannot refer to
// macro-expanded macro_export macros by their full path' error.
// The design to get around this comes from this comment:
// https://github.com/rust-lang/rust/pull/52234#issuecomment-976702997
#[doc(hidden)]
pub use error::{
    _config_error, _exec_error, _ffi_error, _internal_error, _not_impl_error, _plan_error,
    _resources_error, _substrait_error,
};

mod hasher;
pub mod iter;
pub mod ordered;
pub use hasher::DefaultHashBuilder;

// The HashMap and HashSet implementations that should be used as the uniform defaults
/// The map of the plan: the standard one with the hasher of the node.
pub type HashMap<K, V, S = DefaultHashBuilder> = std::collections::HashMap<K, V, S>;
/// The set of the plan: the standard one with the hasher of the node.
pub type HashSet<T, S = DefaultHashBuilder> = std::collections::HashSet<T, S>;
/// The entry of a map of the plan.
pub mod hash_map {
    pub use std::collections::hash_map::Entry;
}

/// Downcast an Arrow Array to a concrete type, return an `SqlError::Internal` if the cast is not
/// possible. In normal usage the downcast should always succeed.
///
/// Example: `let array = downcast_value!(values, Int32Array)`
#[macro_export]
macro_rules! downcast_value {
    ($Value: expr, $Type: ident) => {{
        use $crate::common::__private::DowncastArrayHelper;
        $Value.downcast_array_helper::<$Type>()?
    }};
    ($Value: expr, $Type: ident, $T: tt) => {{
        use $crate::common::__private::DowncastArrayHelper;
        $Value.downcast_array_helper::<$Type<$T>>()?
    }};
}

// Not public API.
#[doc(hidden)]
pub mod __private {
    use crate::common::Result;
    use crate::common::error::_internal_error;
    use std::any::{Any, type_name};
    use teseladb_columns::array::Array;

    #[doc(hidden)]
    pub trait DowncastArrayHelper {
        fn downcast_array_helper<U: Any>(&self) -> Result<&U>;
    }

    impl<T: Array + ?Sized> DowncastArrayHelper for T {
        fn downcast_array_helper<U: Any>(&self) -> Result<&U> {
            self.as_any().downcast_ref().ok_or_else(|| {
                let actual_type = self.data_type();
                let desired_type_name = type_name::<U>();
                _internal_error!(
                    "could not cast array of type {} to {}",
                    actual_type,
                    desired_type_name
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::any::{type_name, type_name_of_val};
    use std::rc::Rc;
    use teseladb_columns::array::{ArrayRef, Int32Array, UInt64Array};

    #[test]
    fn test_downcast_value() -> crate::common::Result<()> {
        let boxed: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 3]));
        let array = downcast_value!(&boxed, Int32Array);
        assert_eq!(type_name_of_val(&array), type_name::<&Int32Array>());

        let expected: Int32Array = vec![1, 2, 3].into_iter().map(Some).collect();
        assert_eq!(array, &expected);
        Ok(())
    }

    #[test]
    fn test_downcast_value_err_message() {
        let boxed: ArrayRef = Rc::new(Int32Array::from(vec![1, 2, 3]));
        let error: crate::common::SqlError = (|| {
            downcast_value!(&boxed, UInt64Array);
            Ok(())
        })()
        .err()
        .unwrap();

        assert_starts_with(
            error.to_string(),
            "Internal error: could not cast array of type Int32 to teseladb_columns::array::kinds::primitive_array::PrimitiveArray<teseladb_columns::array::types::UInt64Type>",
        );
    }

    // `err.to_string()` depends on backtrace being present (may have backtrace appended)
    // `err.strip_backtrace()` also depends on backtrace being present (may have "This was likely caused by ..." stripped)
    fn assert_starts_with(actual: impl AsRef<str>, expected_prefix: impl AsRef<str>) {
        let actual = actual.as_ref();
        let expected_prefix = expected_prefix.as_ref();
        assert!(
            actual.starts_with(expected_prefix),
            "Expected '{actual}' to start with '{expected_prefix}'"
        );
    }
}
