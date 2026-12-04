// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::scalar::utils::{
    make_scalar_function, transform_leaf_type_preserving_encoding, utf8_to_int_type,
};
use std::rc::Rc;
use teseladb_columns::array::{
    Array, ArrayRef, ArrowPrimitiveType, AsArray, GenericStringArray, OffsetSizeTrait,
    PrimitiveArray, StringArrayType,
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
            match ascii_lengths::<i32, Int32Type>(string_array) {
                Some(lengths) => Ok(Rc::new(lengths)),
                None => character_length_general::<Int32Type, _>(&string_array),
            }
        }
        DataType::LargeUtf8 => {
            let string_array = args[0].as_string::<i64>();
            match ascii_lengths::<i64, Int64Type>(string_array) {
                Some(lengths) => Ok(Rc::new(lengths)),
                None => character_length_general::<Int64Type, _>(&string_array),
            }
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

#[cfg(test)]
thread_local! {
    /// The texts this thread's lengths read one by one ([`read_one`]).
    static READ_ONE_BY_ONE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts, in the tests, the texts whose length was found by reading each.
#[inline]
fn read_one(_texts: usize) {
    #[cfg(test)]
    READ_ONE_BY_ONE.with(|texts| texts.set(texts.get() + _texts as u64));
}

/// The lengths of the texts of `array` when they are all ASCII: a character is then a byte, and the bytes of a
/// text are those from where it starts to where the next one does, read from the offsets alone, a subtraction a
/// text. Each text was made a string to ask for its length: 16 % of the CPU of a statement that takes the length
/// of a text of ten million rows, a nanosecond a row (025 campaign, profiled pass `o9-all`). `None` when a text
/// has a character of more than a byte.
fn ascii_lengths<O, T>(array: &GenericStringArray<O>) -> Option<PrimitiveArray<T>>
where
    O: OffsetSizeTrait,
    T: ArrowPrimitiveType<Native = O>,
{
    if !array.is_ascii() {
        return None;
    }
    let lengths: Vec<O> = array
        .value_offsets()
        .windows(2)
        .map(|pair| O::usize_as(pair[1].as_usize() - pair[0].as_usize()))
        .collect();
    Some(PrimitiveArray::<T>::new(lengths.into(), array.nulls().cloned()))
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
    read_one(array.len());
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

    /// The lengths of a column of ASCII texts are read from where each text starts and ends, and no text is read:
    /// whole or cut from a longer column, with nulls and empty texts. A column with a character of more than a
    /// byte has each of its texts read, and gives its characters.
    #[test]
    fn the_lengths_of_ascii_texts_are_read_from_their_offsets() {
        use std::rc::Rc;

        use teseladb_columns::array::{ArrayRef, LargeStringArray, StringArray};

        use super::{READ_ONE_BY_ONE, character_length};

        let texts = [Some("desktop"), None, Some(""), Some("tv"), Some("mobile"), Some("a")];
        let wanted = [Some(7), None, Some(0), Some(2), Some(6), Some(1)];
        let lengths = |column: ArrayRef| -> (Vec<Option<i64>>, u64) {
            READ_ONE_BY_ONE.with(|texts| texts.set(0));
            let out = character_length(&[column]).expect("lengths");
            let read = READ_ONE_BY_ONE.with(std::cell::Cell::get);
            let values = match out.as_any().downcast_ref::<Int32Array>() {
                Some(small) => small.iter().map(|length| length.map(i64::from)).collect(),
                None => {
                    out.as_any().downcast_ref::<Int64Array>().expect("lengths").iter().collect()
                }
            };
            (values, read)
        };
        let small: ArrayRef = Rc::new(StringArray::from(texts.to_vec()));
        let large: ArrayRef = Rc::new(LargeStringArray::from(texts.to_vec()));
        for column in [small, large] {
            assert_eq!(lengths(Rc::clone(&column)), (wanted.to_vec(), 0));
            // The rows 1 to 4 of the column: the offsets of a part start where the part does.
            assert_eq!(lengths(column.slice(1, 4)), (wanted[1..5].to_vec(), 0));
        }
        let accented: ArrayRef = Rc::new(StringArray::from(vec![Some("josé"), None, Some("tv")]));
        assert_eq!(lengths(accented), (vec![Some(4), None, Some(2)], 3));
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
