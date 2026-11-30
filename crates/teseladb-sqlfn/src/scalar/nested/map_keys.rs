// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! [`ScalarUDFImpl`] definitions for map_keys function.

use crate::scalar::nested::utils::{get_map_entry_field, make_scalar_function};
use std::rc::Rc;
use teseladb_columns::array::{Array, ArrayRef, ListArray};
use teseladb_columns::datatypes::{DataType, Field};
use teseladb_sqlplan::common::utils::take_function_args;
use teseladb_sqlplan::common::{Result, cast::as_map_array};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::{
    ArrayFunctionSignature, ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl,
    Signature, TypeSignature, Volatility,
};

make_udf_expr_and_func!(
    MapKeysFunc,
    map_keys,
    map,
    "Return a list of all keys in the map.",
    map_keys_udf
);

/// The SQL function `map_keys`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct MapKeysFunc {
    signature: Signature,
}

impl MapKeysFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Map Functions"), "Returns a list of all keys in the map.".to_string(), "map_keys(map)".to_string())
                .with_sql_example(r#"```sql
SELECT map_keys(MAP {'a': 1, 'b': NULL, 'c': 3});
----
[a, b, c]

SELECT map_keys(map([100, 5], [42, 43]));
----
[100, 5]
```"#)
                .with_argument("map", "Map expression. Can be a constant, column, or function, and any combination of map operators.")
                .build()
        })
    }
}

impl Default for MapKeysFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl MapKeysFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::new(
                TypeSignature::ArraySignature(ArrayFunctionSignature::MapArray),
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for MapKeysFunc {
    fn name(&self) -> &str {
        "map_keys"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        let [map_type] = take_function_args(self.name(), arg_types)?;
        let map_fields = get_map_entry_field(map_type)?;
        Ok(DataType::List(Rc::new(Field::new_list_field(
            map_fields.first().unwrap().data_type().clone(),
            true,
        ))))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(map_keys_inner)(&args.args)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn map_keys_inner(args: &[ArrayRef]) -> Result<ArrayRef> {
    let [map_arg] = take_function_args("map_keys", args)?;

    let map_array = match map_arg.data_type() {
        DataType::Map(_, _) => as_map_array(&map_arg)?,
        _ => return exec_err!("Argument for map_keys should be a map"),
    };

    Ok(Rc::new(ListArray::new(
        Rc::new(Field::new_list_field(map_array.key_type().clone(), true)),
        map_array.offsets().clone(),
        Rc::clone(map_array.keys()),
        map_array.nulls().cloned(),
    )))
}
