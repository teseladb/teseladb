// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::scalar::utils::{
    make_scalar_function, transform_leaf_type_preserving_encoding, utf8_to_int_type,
};
use std::rc::Rc;
use teseladb_columns::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, OffsetSizeTrait, PrimitiveArray, StringArrayType,
};
use teseladb_columns::datatypes::{ArrowNativeType, DataType, Int32Type, Int64Type};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::types::{NativeType, logical_string};
use teseladb_sqlplan::expr::{
    Coercion, ColumnarValue, Documentation, EncodingPreservation, ScalarFunctionArgs,
    ScalarUDFImpl, Signature, TypeSignatureClass, Volatility,
};

/// The SQL function `character_length`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct CharacterLengthFunc {
    signature: Signature,
    aliases: Vec<String>,
}

impl CharacterLengthFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(
                crate::doc::section("String Functions"),
                "Returns the number of characters in a string.".to_string(),
                "character_length(str)".to_string(),
            )
            .with_sql_example(
                r#"```sql
> select character_length('Ångström');
+------------------------------------+
| character_length(Utf8("Ångström")) |
+------------------------------------+
| 8                                  |
+------------------------------------+
```"#,
            )
            .with_standard_argument("str", Some("String"))
            .with_related_udf("bit_length")
            .with_related_udf("octet_length")
            .build()
        })
    }
}

impl Default for CharacterLengthFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl CharacterLengthFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        Self {
            signature: Signature::coercible(
                vec![
                    Coercion::new_implicit(
                        TypeSignatureClass::Native(logical_string()),
                        vec![TypeSignatureClass::Any],
                        NativeType::String,
                    )
                    .with_encoding_preservation(EncodingPreservation::dictionary()),
                ],
                Volatility::Immutable,
            ),
            aliases: vec![String::from("length"), String::from("char_length")],
        }
    }
}

impl ScalarUDFImpl for CharacterLengthFunc {
    fn name(&self) -> &str {
        "character_length"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        transform_leaf_type_preserving_encoding(&arg_types[0], &|data_type| {
            utf8_to_int_type(data_type, "character_length")
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        make_scalar_function(character_length, vec![])(&args.args)
    }

    fn aliases(&self) -> &[String] {
        &self.aliases
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

/// Returns number of characters in the string.
/// character_length('josé') = 4
/// The implementation counts UTF-8 code points to count the number of characters
fn character_length(args: &[ArrayRef]) -> Result<ArrayRef> {
    match args[0].data_type() {
        DataType::Utf8 => {
            let string_array = args[0].as_string::<i32>();
            character_length_general::<Int32Type, _>(&string_array)
        }
        DataType::LargeUtf8 => {
            let string_array = args[0].as_string::<i64>();
            character_length_general::<Int64Type, _>(&string_array)
        }
        DataType::Utf8View => {
            let string_array = args[0].as_string_view();
            character_length_general::<Int32Type, _>(&string_array)
        }
        DataType::Dictionary(_, _) => {
            let dictionary = args[0].as_any_dictionary();
            let converted = character_length(&[Rc::clone(dictionary.values())])?;
            Ok(dictionary.with_values(converted))
        }
        _ => unreachable!("CharacterLengthFunc"),
    }
}

fn character_length_general<'a, T, V>(array: &V) -> Result<ArrayRef>
where
    T: ArrowPrimitiveType,
    T::Native: OffsetSizeTrait,
    V: StringArrayType<'a>,
{
    // String characters are variable length encoded in UTF-8, counting the
    // number of chars requires expensive decoding, however checking if the
    // string is ASCII only is relatively cheap.
    // If strings are ASCII only, count bytes instead.
    let is_array_ascii_only = array.is_ascii();
    let nulls = array.nulls().cloned();
    let array = {
        if is_array_ascii_only {
            let values: Vec<_> = (0..array.len())
                .map(|i| {
                    // Safety: we are iterating with array.len() so the index is always valid
                    let value = array.value(i);
                    T::Native::usize_as(value.len())
                })
                .collect();
            PrimitiveArray::<T>::new(values.into(), nulls)
        } else {
            let values: Vec<_> = (0..array.len())
                .map(|i| {
                    // Safety: we are iterating with array.len() so the index is always valid
                    if array.is_null(i) {
                        T::default_value()
                    } else {
                        let value = array.value(i);
                        if value.is_empty() {
                            T::default_value()
                        } else if value.is_ascii() {
                            T::Native::usize_as(value.len())
                        } else {
                            T::Native::usize_as(value.chars().count())
                        }
                    }
                })
                .collect();
            PrimitiveArray::<T>::new(values.into(), nulls)
        }
    };

    Ok(Rc::new(array))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use crate::scalar::unicode::character_length::CharacterLengthFunc;
    use crate::scalar::utils::test::test_function;
    use teseladb_columns::array::{Array, Int32Array, Int64Array};
    use teseladb_columns::datatypes::DataType::{Int32, Int64};
    use teseladb_sqlplan::common::{Result, ScalarValue};
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

    macro_rules! test_character_length {
        ($INPUT:expr, $EXPECTED:expr) => {
            test_function!(
                CharacterLengthFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::Utf8($INPUT))],
                $EXPECTED,
                i32,
                Int32,
                Int32Array
            );

            test_function!(
                CharacterLengthFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::LargeUtf8($INPUT))],
                $EXPECTED,
                i64,
                Int64,
                Int64Array
            );

            test_function!(
                CharacterLengthFunc::new(),
                vec![ColumnarValue::Scalar(ScalarValue::Utf8View($INPUT))],
                $EXPECTED,
                i32,
                Int32,
                Int32Array
            );
        };
    }

    #[test]
    fn test_functions() -> Result<()> {
        {
            test_character_length!(Some(String::from("chars")), Ok(Some(5)));
            test_character_length!(Some(String::from("josé")), Ok(Some(4)));
            // test long strings (more than 12 bytes for StringView)
            test_character_length!(Some(String::from("joséjoséjoséjosé")), Ok(Some(16)));
            test_character_length!(Some(String::from("")), Ok(Some(0)));
            test_character_length!(None, Ok(None));
        }

        Ok(())
    }
}
