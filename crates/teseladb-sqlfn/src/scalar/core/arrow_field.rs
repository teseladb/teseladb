// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::rc::Rc;
use teseladb_columns::array::{
    Array, BooleanArray, MapBuilder, MapFieldNames, StringArray, StringBuilder, StructArray,
};
use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_sqlplan::common::{Result, ScalarValue, utils::take_function_args};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};

/// The SQL function `arrow_field`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArrowFieldFunc {
    signature: Signature,
}

impl ArrowFieldFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Other Functions"), "Returns a struct containing the Arrow field information of the expression, including name, data type, nullability, and metadata.".to_string(), "arrow_field(expression)".to_string())
                .with_sql_example(r#"```sql
> select arrow_field(1);
+--------------------------------------------------------------+
| arrow_field(Int64(1))                                        |
+--------------------------------------------------------------+
| {name: lit, data_type: Int64, nullable: false, metadata: {}} |
+--------------------------------------------------------------+

> select arrow_field(1)['data_type'];
+-----------------------------------+
| arrow_field(Int64(1))[data_type]  |
+-----------------------------------+
| Int64                             |
+-----------------------------------+
```"#)
                .with_argument("expression", "Expression to evaluate. The expression can be a constant, column, or function, and any combination of operators.")
                .build()
        })
    }
}

impl Default for ArrowFieldFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrowFieldFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { signature: Signature::any(1, Volatility::Immutable) }
    }

    fn return_struct_type() -> DataType {
        DataType::Struct(Self::return_fields())
    }

    /// The fields of the struct it returns: name, data type, nullability and metadata.
    fn return_fields() -> Fields {
        Fields::from(vec![
            Field::new("name", DataType::Utf8, false),
            Field::new("data_type", DataType::Utf8, false),
            Field::new("nullable", DataType::Boolean, false),
            Field::new(
                "metadata",
                DataType::Map(
                    Rc::new(Field::new(
                        "entries",
                        DataType::Struct(Fields::from(vec![
                            Field::new("keys", DataType::Utf8, false),
                            Field::new("values", DataType::Utf8, true),
                        ])),
                        false,
                    )),
                    false,
                ),
                false,
            ),
        ])
    }
}

impl ScalarUDFImpl for ArrowFieldFunc {
    fn name(&self) -> &str {
        "arrow_field"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(Self::return_struct_type())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [field] = take_function_args(self.name(), args.arg_fields)?;

        // Build the name array
        let name_array = Rc::new(StringArray::from(vec![field.name().as_str()])) as Rc<dyn Array>;

        // Build the data_type array
        let data_type_str = field.data_type().to_string();
        let data_type_array =
            Rc::new(StringArray::from(vec![data_type_str.as_str()])) as Rc<dyn Array>;

        // Build the nullable array
        let nullable_array =
            Rc::new(BooleanArray::from(vec![field.is_nullable()])) as Rc<dyn Array>;

        // Build the metadata map array (same pattern as arrow_metadata.rs)
        let metadata = field.metadata();
        let map_field_names = MapFieldNames {
            entry: "entries".to_string(),
            key: "keys".to_string(),
            value: "values".to_string(),
        };
        let mut map_builder =
            MapBuilder::new(Some(map_field_names), StringBuilder::new(), StringBuilder::new());

        for (k, v) in metadata {
            map_builder.keys().append_value(k);
            map_builder.values().append_value(v);
        }
        map_builder.append(true)?;

        let metadata_array = Rc::new(map_builder.finish()) as Rc<dyn Array>;

        // Build the struct, of the type its return type names
        let struct_array = StructArray::new(
            Self::return_fields(),
            vec![name_array, data_type_array, nullable_array, metadata_array],
            None,
        );

        Ok(ColumnarValue::Scalar(ScalarValue::try_from_array(&struct_array, 0)?))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}
