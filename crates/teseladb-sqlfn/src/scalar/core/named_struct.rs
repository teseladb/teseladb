// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use super::getfield::GetFieldFunc;
use std::rc::Rc;
use teseladb_columns::array::StructArray;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Fields};
use teseladb_sqlplan::common::HashSet;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF,
    StructFieldMapping,
};
use teseladb_sqlplan::expr::{ScalarUDFImpl, Signature, Volatility};
use teseladb_sqlplan::{exec_err, internal_err};

/// The SQL function `named_struct`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct NamedStructFunc {
    signature: Signature,
}

impl NamedStructFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Struct Functions"), "Returns an Arrow struct using the specified name and input expressions pairs.
For information on comparing and ordering struct values (including `NULL` handling),
see [Comparison and Ordering](struct_coercion.md#comparison-and-ordering).".to_string(), "named_struct(expression1_name, expression1_input[, ..., expression_n_name, expression_n_input])".to_string())
                .with_sql_example(r#"
For example, this query converts two columns `a` and `b` to a single column with
a struct type of fields `field_a` and `field_b`:
```sql
> select * from t;
+---+---+
| a | b |
+---+---+
| 1 | 2 |
| 3 | 4 |
+---+---+
> select named_struct('field_a', a, 'field_b', b) from t;
+-------------------------------------------------------+
| named_struct(Utf8("field_a"),t.a,Utf8("field_b"),t.b) |
+-------------------------------------------------------+
| {field_a: 1, field_b: 2}                              |
| {field_a: 3, field_b: 4}                              |
+-------------------------------------------------------+
```"#)
                .with_argument("expression_n_name", "Name of the column field. Must be a constant string.")
                .with_argument("expression_n_input", "Expression to include in the output struct. Can be a constant, column, or function, and any combination of arithmetic or string operators.")
                .build()
        })
    }
}

impl Default for NamedStructFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl NamedStructFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self { signature: Signature::variadic_any(Volatility::Immutable) }
    }
}

impl ScalarUDFImpl for NamedStructFunc {
    fn name(&self) -> &str {
        "named_struct"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        internal_err!("named_struct: return_type called instead of return_field_from_args")
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        // do not accept 0 arguments.
        if args.scalar_arguments.is_empty() {
            return exec_err!(
                "named_struct requires at least one pair of arguments, got 0 instead"
            );
        }

        if !args.scalar_arguments.len().is_multiple_of(2) {
            return exec_err!(
                "named_struct requires an even number of arguments, got {} instead",
                args.scalar_arguments.len()
            );
        }

        let names = args
            .scalar_arguments
            .iter()
            .enumerate()
            .step_by(2)
            .map(|(i, sv)| {
                sv.and_then(|sv| sv.try_as_str().flatten().filter(|s| !s.is_empty()))
                .map_or_else(
                    ||
                        exec_err!(
                    "{} requires {i}-th (0-indexed) field name as non-empty constant string",
                    self.name()
                ),
                Ok
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let types =
            args.arg_fields.iter().skip(1).step_by(2).map(|f| f.data_type()).collect::<Vec<_>>();

        let return_fields = names
            .into_iter()
            .zip(types)
            .map(|(name, data_type)| Ok(Field::new(name, data_type.to_owned(), true)))
            .collect::<Result<Vec<Field>>>()?;

        // The constructed struct row is never NULL: `invoke_with_args` builds
        // the `StructArray` without a null buffer, so the output field is
        // non-nullable and `named_struct(...) IS NOT NULL` folds to `true`.
        Ok(Field::new(self.name(), DataType::Struct(Fields::from(return_fields)), false).into())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let DataType::Struct(fields) = args.return_type() else {
            return internal_err!("incorrect named_struct return type");
        };

        assert_eq!(
            fields.len(),
            args.args.len() / 2,
            "return type field count != argument count / 2"
        );

        let values: Vec<ColumnarValue> =
            args.args.as_chunks::<2>().0.iter().map(|[_name, value]| value.clone()).collect();
        let arrays = ColumnarValue::values_to_arrays(&values)?;
        Ok(ColumnarValue::Array(Rc::new(StructArray::new(fields.clone(), arrays, None))))
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }

    fn struct_field_mapping(
        &self,
        literal_args: &[Option<ScalarValue>],
    ) -> Option<StructFieldMapping> {
        if literal_args.is_empty() || !literal_args.len().is_multiple_of(2) {
            return None;
        }

        let mut fields = Vec::with_capacity(literal_args.len() / 2);
        let mut names = <HashSet<_>>::default();
        for (i, chunk) in literal_args.chunks(2).enumerate() {
            match chunk {
                [Some(ScalarValue::Utf8(Some(name))), _] => {
                    // Field access resolves only the first occurrence of a name.
                    if !names.insert(name) {
                        return None;
                    }
                    fields.push((
                        vec![ScalarValue::Utf8(Some(name.clone()))],
                        i * 2 + 1, // index of the value argument
                    ));
                }
                _ => return None,
            }
        }

        Some(StructFieldMapping {
            field_accessor: Rc::new(ScalarUDF::from(GetFieldFunc::new())),
            fields,
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn name(text: &str) -> Option<ScalarValue> {
        Some(ScalarValue::Utf8(Some(text.to_string())))
    }

    #[test]
    fn the_fields_of_a_named_struct_map_to_its_value_arguments() {
        let function = NamedStructFunc::new();
        let mapping = function
            .struct_field_mapping(&[name("a"), None, name("b"), Some(ScalarValue::Int64(Some(1)))])
            .expect("two named fields");
        assert_eq!(mapping.field_accessor.name(), "get_field");
        assert_eq!(
            mapping.fields,
            vec![(vec![name("a").unwrap()], 1), (vec![name("b").unwrap()], 3)]
        );
    }

    #[test]
    fn a_named_struct_without_pairs_of_distinct_literal_names_maps_nothing() {
        let function = NamedStructFunc::new();
        assert!(function.struct_field_mapping(&[]).is_none());
        assert!(function.struct_field_mapping(&[name("a")]).is_none());
        assert!(function.struct_field_mapping(&[name("a"), None, name("a"), None]).is_none());
        assert!(function.struct_field_mapping(&[None, None]).is_none());
    }
}
