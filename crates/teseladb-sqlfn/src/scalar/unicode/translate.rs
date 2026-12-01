// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use teseladb_columns::array::{Array, ArrayRef, AsArray, GenericStringArray, StringArrayType};
use teseladb_columns::buffer::NullBuffer;
use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::HashMap;
use teseladb_sqlplan::common::utils::offset_span_len;

use super::common::try_as_scalar_str;
use crate::scalar::strings::{
    BulkNullStringArrayBuilder, GenericStringArrayBuilder, StringViewArrayBuilder, StringWriter,
};
use crate::scalar::utils::make_scalar_function;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::TypeSignature::Exact;
use teseladb_sqlplan::expr::{
    ColumnarValue, Documentation, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility,
};

/// The SQL function `translate`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct TranslateFunc {
    signature: Signature,
}

impl TranslateFunc {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("String Functions"), "Performs character-wise substitution based on a mapping.".to_string(), "translate(str, from, to)".to_string())
                .with_sql_example(r#"```sql
> select translate('twice', 'wic', 'her');
+--------------------------------------------------+
| translate(Utf8("twice"),Utf8("wic"),Utf8("her")) |
+--------------------------------------------------+
| there                                            |
+--------------------------------------------------+
```"#)
                .with_standard_argument("str", Some("String"))
                .with_argument("from", "The characters to be replaced.")
                .with_argument("to", "The characters to replace them with. Each character in **from** that is found in **str** is replaced by the character at the same index in **to**. Any characters in **from** that don't have a corresponding character in **to** are removed. If a character appears more than once in **from**, the first occurrence determines the mapping.")
                .build()
        })
    }
}

impl Default for TranslateFunc {
    fn default() -> Self {
        Self::new()
    }
}

impl TranslateFunc {
    /// Makes it with its signature.
    pub fn new() -> Self {
        use DataType::*;
        Self {
            signature: Signature::one_of(
                vec![
                    Exact(vec![Utf8View, Utf8, Utf8]),
                    Exact(vec![Utf8, Utf8, Utf8]),
                    Exact(vec![LargeUtf8, Utf8, Utf8]),
                ],
                Volatility::Immutable,
            ),
        }
    }
}

impl ScalarUDFImpl for TranslateFunc {
    fn name(&self) -> &str {
        "translate"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        // When from and to are scalars, pre-build the translation map once
        if let (Some(from_str), Some(to_str)) =
            (try_as_scalar_str(&args.args[1]), try_as_scalar_str(&args.args[2]))
        {
            let table = build_translate_table(from_str, to_str);

            let string_array = args.args[0].to_array_of_size(args.number_rows)?;
            let len = string_array.len();

            let result = match string_array.data_type() {
                DataType::Utf8View => {
                    let arr = string_array.as_string_view();
                    let builder = StringViewArrayBuilder::with_capacity(len);
                    translate_with_table(&arr, &table, builder)
                }
                DataType::Utf8 => {
                    let arr = string_array.as_string::<i32>();
                    let builder = GenericStringArrayBuilder::<i32>::with_capacity(
                        len,
                        offset_span_len(arr.offsets()),
                    );
                    translate_with_table(&arr, &table, builder)
                }
                DataType::LargeUtf8 => {
                    let arr = string_array.as_string::<i64>();
                    let builder = GenericStringArrayBuilder::<i64>::with_capacity(
                        len,
                        offset_span_len(arr.offsets()),
                    );
                    translate_with_table(&arr, &table, builder)
                }
                other => {
                    return exec_err!("Unsupported data type {other:?} for function translate");
                }
            }?;

            return Ok(ColumnarValue::Array(result));
        }

        make_scalar_function(invoke_translate, vec![])(&args.args)
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }
}

fn invoke_translate(args: &[ArrayRef]) -> Result<ArrayRef> {
    let len = args[0].len();
    match args[0].data_type() {
        DataType::Utf8View => {
            let string_array = args[0].as_string_view();
            let from_array = args[1].as_string::<i32>();
            let to_array = args[2].as_string::<i32>();
            let builder = StringViewArrayBuilder::with_capacity(len);
            translate(&string_array, from_array, to_array, builder)
        }
        DataType::Utf8 => {
            let string_array = args[0].as_string::<i32>();
            let from_array = args[1].as_string::<i32>();
            let to_array = args[2].as_string::<i32>();
            let builder = GenericStringArrayBuilder::<i32>::with_capacity(
                len,
                offset_span_len(string_array.offsets()),
            );
            translate(&string_array, from_array, to_array, builder)
        }
        DataType::LargeUtf8 => {
            let string_array = args[0].as_string::<i64>();
            let from_array = args[1].as_string::<i32>();
            let to_array = args[2].as_string::<i32>();
            let builder = GenericStringArrayBuilder::<i64>::with_capacity(
                len,
                offset_span_len(string_array.offsets()),
            );
            translate(&string_array, from_array, to_array, builder)
        }
        other => {
            exec_err!("Unsupported data type {other:?} for function translate")
        }
    }
}

/// Replaces each character in string that matches a character in the from set
/// with the corresponding character in the to set. If from is longer than to,
/// occurrences of the extra characters in from are deleted.
///
/// translate('12345', '143', 'ax') = 'a2x5'
fn translate<'a, S, O>(
    string_array: &S,
    from_array: &GenericStringArray<i32>,
    to_array: &GenericStringArray<i32>,
    mut builder: O,
) -> Result<ArrayRef>
where
    S: StringArrayType<'a>,
    O: BulkNullStringArrayBuilder,
{
    let mut from_map: HashMap<char, Option<char>> = HashMap::default();
    let len = string_array.len();
    let nulls =
        NullBuffer::union_many([string_array.nulls(), from_array.nulls(), to_array.nulls()]);

    if let Some(nulls_ref) = nulls.as_ref() {
        for i in 0..len {
            if nulls_ref.is_null(i) {
                builder.append_placeholder();
                continue;
            }

            let string = string_array.value(i);
            let from = from_array.value(i);
            let to = to_array.value(i);
            append_translated_row(&mut builder, string, from, to, &mut from_map);
        }
    } else {
        for i in 0..len {
            let string = string_array.value(i);
            let from = from_array.value(i);
            let to = to_array.value(i);
            append_translated_row(&mut builder, string, from, to, &mut from_map);
        }
    }

    builder.finish(nulls)
}

#[inline]
fn append_translated_row<B: BulkNullStringArrayBuilder>(
    builder: &mut B,
    string: &str,
    from: &str,
    to: &str,
    from_map: &mut HashMap<char, Option<char>>,
) {
    if let Some(ascii_table) = build_ascii_translate_table(from, to) {
        append_translated_ascii(builder, string, &ascii_table);
        return;
    }

    from_map.clear();
    let mut to_iter = to.chars();
    for c in from.chars() {
        let replacement = to_iter.next();
        from_map.entry(c).or_insert(replacement);
    }

    builder.append_with(|w| write_translated_chars(w, string, from_map));
}

#[inline]
fn write_translated_chars<W: StringWriter>(
    w: &mut W,
    input: &str,
    from_map: &HashMap<char, Option<char>>,
) {
    for c in input.chars() {
        match from_map.get(&c) {
            Some(Some(r)) => w.write_char(*r),
            Some(None) => {} // delete: `from` had no corresponding `to` char
            None => w.write_char(c),
        }
    }
}

/// Sentinel value in the ASCII translate table indicating the character should
/// be deleted (the `from` character has no corresponding `to` character).  Any
/// value > 127 works since valid ASCII is 0–127.
const ASCII_DELETE: u8 = 0xFF;

/// Lookup table for ASCII-only translation. Entries 0..128 map input bytes to
/// replacement bytes, or `ASCII_DELETE` if the character should be deleted.
/// Entries 128..256 map to themselves so non-ASCII bytes pass through
/// unchanged.
#[derive(Debug)]
struct AsciiTranslateTable {
    map: [u8; 256],
    has_delete: bool,
}

/// We use a byte-indexed table when both `from` and `to` strings are ASCII,
/// otherwise a char-indexed map where `None` means delete.
enum TranslateTable {
    Byte(AsciiTranslateTable),
    Char(HashMap<char, Option<char>>),
}

#[inline]
fn build_translate_table(from: &str, to: &str) -> TranslateTable {
    if let Some(ascii) = build_ascii_translate_table(from, to) {
        return TranslateTable::Byte(ascii);
    }
    let mut from_map: HashMap<char, Option<char>> = HashMap::with_capacity_and_hasher(
        from.len(),
        teseladb_sqlplan::common::DefaultHashBuilder::default(),
    );
    let mut to_iter = to.chars();
    for c in from.chars() {
        let replacement = to_iter.next();
        from_map.entry(c).or_insert(replacement);
    }
    TranslateTable::Char(from_map)
}

/// Returns `None` if either string contains non-ASCII characters.
fn build_ascii_translate_table(from: &str, to: &str) -> Option<AsciiTranslateTable> {
    if !from.is_ascii() || !to.is_ascii() {
        return None;
    }

    let to_bytes = to.as_bytes();
    let mut map = std::array::from_fn::<u8, 256, _>(|i| i as u8);
    let mut seen = [false; 128];
    let mut has_delete = false;

    for (i, from_byte) in from.bytes().enumerate() {
        let idx = from_byte as usize;
        if !seen[idx] {
            seen[idx] = true;
            if i < to_bytes.len() {
                map[idx] = to_bytes[i];
            } else {
                map[idx] = ASCII_DELETE;
                has_delete = true;
            }
        }
    }

    Some(AsciiTranslateTable { map, has_delete })
}

#[inline]
fn append_translated_ascii<B: BulkNullStringArrayBuilder>(
    builder: &mut B,
    input: &str,
    table: &AsciiTranslateTable,
) {
    // Fast path: equal-length byte-to-byte map when no deletions.
    if !table.has_delete {
        {
            builder.append_byte_map(input.as_bytes(), |b| table.map[b as usize]);
        }
    } else {
        builder.append_with(|w| write_translated_ascii(w, input, table));
    }
}

#[inline]
fn write_translated_ascii<W: StringWriter>(w: &mut W, input: &str, table: &AsciiTranslateTable) {
    let bytes = input.as_bytes();
    let mut copy_start = 0;

    for (i, &b) in bytes.iter().enumerate() {
        let mapped = table.map[b as usize];
        if mapped == b {
            continue;
        }

        if copy_start < i {
            w.write_str(&input[copy_start..i]);
        }
        if mapped != ASCII_DELETE {
            w.write_char(mapped as char);
        }
        copy_start = i + 1;
    }

    if copy_start < input.len() {
        w.write_str(&input[copy_start..]);
    }
}

fn translate_with_table<'a, S, O>(
    string_array: &S,
    table: &TranslateTable,
    mut builder: O,
) -> Result<ArrayRef>
where
    S: StringArrayType<'a>,
    O: BulkNullStringArrayBuilder,
{
    let len = string_array.len();
    let nulls = string_array.nulls().cloned();

    if let Some(nulls_ref) = nulls.as_ref() {
        for i in 0..len {
            if nulls_ref.is_null(i) {
                builder.append_placeholder();
                continue;
            }

            let s = string_array.value(i);
            apply_translate_table(&mut builder, s, table);
        }
    } else {
        for i in 0..len {
            let s = string_array.value(i);
            apply_translate_table(&mut builder, s, table);
        }
    }

    builder.finish(nulls)
}

#[inline]
fn apply_translate_table<B: BulkNullStringArrayBuilder>(
    builder: &mut B,
    input: &str,
    table: &TranslateTable,
) {
    match table {
        TranslateTable::Byte(t) => append_translated_ascii(builder, input, t),
        TranslateTable::Char(m) => builder.append_with(|w| write_translated_chars(w, input, m)),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{Array, ArrayRef, StringArray, StringViewArray};
    use teseladb_columns::datatypes::DataType::{Utf8, Utf8View};

    use teseladb_sqlplan::common::{Result, ScalarValue};
    use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDFImpl};

    use crate::scalar::unicode::translate::TranslateFunc;
    use crate::scalar::utils::test::{sliced_byte_array, test_function};

    #[test]
    fn test_functions() -> Result<()> {
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::from("12345")),
                ColumnarValue::Scalar(ScalarValue::from("143")),
                ColumnarValue::Scalar(ScalarValue::from("ax"))
            ],
            Ok(Some("a2x5")),
            &str,
            Utf8,
            StringArray
        );
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::Utf8(None)),
                ColumnarValue::Scalar(ScalarValue::from("143")),
                ColumnarValue::Scalar(ScalarValue::from("ax"))
            ],
            Ok(None),
            &str,
            Utf8,
            StringArray
        );
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::from("12345")),
                ColumnarValue::Scalar(ScalarValue::Utf8(None)),
                ColumnarValue::Scalar(ScalarValue::from("ax"))
            ],
            Ok(None),
            &str,
            Utf8,
            StringArray
        );
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::from("12345")),
                ColumnarValue::Scalar(ScalarValue::from("143")),
                ColumnarValue::Scalar(ScalarValue::Utf8(None))
            ],
            Ok(None),
            &str,
            Utf8,
            StringArray
        );
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::from("abcabc")),
                ColumnarValue::Scalar(ScalarValue::from("aa")),
                ColumnarValue::Scalar(ScalarValue::from("de"))
            ],
            Ok(Some("dbcdbc")),
            &str,
            Utf8,
            StringArray
        );
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::from("é2íñ5")),
                ColumnarValue::Scalar(ScalarValue::from("éñí")),
                ColumnarValue::Scalar(ScalarValue::from("óü")),
            ],
            Ok(Some("ó2ü5")),
            &str,
            Utf8,
            StringArray
        );
        // Non-ASCII input with ASCII scalar from/to.
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::from("café")),
                ColumnarValue::Scalar(ScalarValue::from("ae")),
                ColumnarValue::Scalar(ScalarValue::from("AE"))
            ],
            Ok(Some("cAfé")),
            &str,
            Utf8,
            StringArray
        );
        // Utf8View input should produce Utf8View output
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::Utf8View(Some("12345".into()))),
                ColumnarValue::Scalar(ScalarValue::from("143")),
                ColumnarValue::Scalar(ScalarValue::from("ax"))
            ],
            Ok(Some("a2x5")),
            &str,
            Utf8View,
            StringViewArray
        );
        // Null Utf8View input
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::Utf8View(None)),
                ColumnarValue::Scalar(ScalarValue::from("143")),
                ColumnarValue::Scalar(ScalarValue::from("ax"))
            ],
            Ok(None),
            &str,
            Utf8View,
            StringViewArray
        );
        // Non-ASCII Utf8View input
        test_function!(
            TranslateFunc::new(),
            vec![
                ColumnarValue::Scalar(ScalarValue::Utf8View(Some("é2íñ5".into()))),
                ColumnarValue::Scalar(ScalarValue::from("éñí")),
                ColumnarValue::Scalar(ScalarValue::from("óü"))
            ],
            Ok(Some("ó2ü5")),
            &str,
            Utf8View,
            StringViewArray
        );

        Ok(())
    }

    #[test]
    fn test_array_args_with_nulls() -> Result<()> {
        let string_array =
            Rc::new(StringArray::from(vec![Some("café!"), Some("abc"), Some("abc")])) as ArrayRef;
        let from_array = Rc::new(StringArray::from(vec![Some("!"), Some("a"), None])) as ArrayRef;
        let to_array = Rc::new(StringArray::from(vec![Some(""), Some("x"), Some("y")])) as ArrayRef;

        let result = super::invoke_translate(&[string_array, from_array, to_array])?;
        let result = result.as_any().downcast_ref::<StringArray>().unwrap();

        assert_eq!(result.len(), 3);
        assert_eq!(result.value(0), "café");
        assert_eq!(result.value(1), "xbc");
        assert!(result.is_null(2));

        Ok(())
    }

    #[test]
    fn test_sliced_capacity() -> Result<()> {
        use teseladb_columns::datatypes::Field;
        use teseladb_sqlplan::expr::ScalarFunctionArgs;
        for data_type in [Utf8, teseladb_columns::datatypes::DataType::LargeUtf8] {
            let input = sliced_byte_array(&[Some("aé,b"), None], &data_type)?;
            for len in [0, 2] {
                for scalar in [false, true] {
                    let parameter = |s| {
                        if scalar {
                            ColumnarValue::Scalar(ScalarValue::from(s))
                        } else {
                            ColumnarValue::Array(Rc::new(StringArray::from(vec![s; len])))
                        }
                    };
                    let result = TranslateFunc::new()
                        .invoke_with_args(ScalarFunctionArgs {
                            args: vec![
                                ColumnarValue::Array(input.slice(0, len)),
                                parameter("a"),
                                parameter("z"),
                            ],
                            arg_fields: vec![
                                Field::new("input", data_type.clone(), true).into(),
                                Field::new("from", Utf8, false).into(),
                                Field::new("to", Utf8, false).into(),
                            ],
                            number_rows: len,
                            return_field: Field::new("result", data_type.clone(), true).into(),
                            config_options: Default::default(),
                        })?
                        .into_array(len)?;
                    assert_eq!(result.len(), len);
                    assert!(result.get_buffer_memory_size() < 1024);
                }
            }
        }
        Ok(())
    }
}
