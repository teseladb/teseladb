// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::fmt;
use std::hash::Hash;
use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;

use teseladb_columns::array::{ArrayRef, LargeStringArray, StringArray, StringViewArray};
use teseladb_columns::datatypes::{DataType, FieldRef};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::exec_err;
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::physical_common::physical_expr::fmt_sql;

/// The regular expression a `SIMILAR TO` pattern means.
pub fn sql_similar_to_regex(pattern: &str) -> String {
    let mut result = String::with_capacity(pattern.len() + 10);
    result.push_str("^(?:");
    let mut in_bracket = false;
    for ch in pattern.chars() {
        match (ch, in_bracket) {
            ('%', false) => result.push_str("(?s:.*)"),
            ('_', false) => result.push_str("(?s:.)"),
            ('[', false) => {
                result.push('[');
                in_bracket = true;
            }
            (']', true) => {
                result.push(']');
                in_bracket = false;
            }
            // `. ^ $` are SQL literals but regex metachars when not inside a
            // bracket expression; `\` is a regex escape character in all
            // positions, so it always needs escaping.
            ('.' | '^' | '$', false) | ('\\', _) => {
                result.push('\\');
                result.push(ch);
            }
            (c, _) => result.push(c),
        }
    }
    result.push_str(")$");
    result
}

#[derive(Debug, Eq)]
/// The pattern of a `SIMILAR TO`, turned into a regular expression when it is evaluated.
pub struct SqlSimilarToPattern {
    expr: Rc<dyn PhysicalExpr>,
}

// Manually derive PartialEq and Hash to work around https://github.com/rust-lang/rust/issues/78808
impl PartialEq for SqlSimilarToPattern {
    fn eq(&self, other: &Self) -> bool {
        self.expr.eq(&other.expr)
    }
}

impl Hash for SqlSimilarToPattern {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.expr.hash(state);
    }
}

impl SqlSimilarToPattern {
    /// The pattern given by an expression.
    pub fn new(expr: Rc<dyn PhysicalExpr>) -> Self {
        Self { expr }
    }

    /// The expression that gives the pattern.
    pub fn expr(&self) -> &Rc<dyn PhysicalExpr> {
        &self.expr
    }
}

impl fmt::Display for SqlSimilarToPattern {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "sql_similar_to_regex({})", self.expr)
    }
}

impl PhysicalExpr for SqlSimilarToPattern {
    fn data_type(&self, input_schema: &teseladb_columns::datatypes::Schema) -> Result<DataType> {
        self.expr.data_type(input_schema)
    }

    fn nullable(&self, input_schema: &teseladb_columns::datatypes::Schema) -> Result<bool> {
        self.expr.nullable(input_schema)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        match self.expr.evaluate(batch)? {
            ColumnarValue::Array(array) => translate_array(&array),
            ColumnarValue::Scalar(scalar) => Ok(ColumnarValue::Scalar(translate_scalar(&scalar)?)),
        }
    }

    fn return_field(&self, input_schema: &teseladb_columns::datatypes::Schema) -> Result<FieldRef> {
        self.expr.return_field(input_schema)
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![&self.expr]
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(Rc::new(SqlSimilarToPattern::new(Rc::clone(&children[0]))))
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sql_similar_to_regex({})", fmt_sql(self.expr.as_ref()))
    }
}

pub(crate) fn translate_scalar(scalar: &ScalarValue) -> Result<ScalarValue> {
    match scalar {
        ScalarValue::Utf8(Some(s)) => Ok(ScalarValue::Utf8(Some(sql_similar_to_regex(s)))),
        ScalarValue::LargeUtf8(Some(s)) => {
            Ok(ScalarValue::LargeUtf8(Some(sql_similar_to_regex(s))))
        }
        ScalarValue::Utf8View(Some(s)) => Ok(ScalarValue::Utf8View(Some(sql_similar_to_regex(s)))),
        // A NULL pattern makes the whole predicate NULL, but the string variant
        // still has to survive the translation: the regex kernel dispatches on
        // the left-hand type and downcasts the pattern to the same array type.
        ScalarValue::Utf8(None) => Ok(ScalarValue::Utf8(None)),
        ScalarValue::LargeUtf8(None) => Ok(ScalarValue::LargeUtf8(None)),
        ScalarValue::Utf8View(None) => Ok(ScalarValue::Utf8View(None)),
        ScalarValue::Null => Ok(ScalarValue::Utf8(None)),
        other => exec_err!("SIMILAR TO pattern must be a string type, got {other:?}"),
    }
}

fn translate_array(array: &ArrayRef) -> Result<ColumnarValue> {
    match array.data_type() {
        DataType::Utf8 => {
            let arr = array.as_any().downcast_ref::<StringArray>().unwrap();
            let translated: StringArray =
                arr.iter().map(|opt| opt.map(sql_similar_to_regex)).collect();
            Ok(ColumnarValue::Array(Rc::new(translated)))
        }
        DataType::LargeUtf8 => {
            let arr = array.as_any().downcast_ref::<LargeStringArray>().unwrap();
            let translated: LargeStringArray =
                arr.iter().map(|opt| opt.map(sql_similar_to_regex)).collect();
            Ok(ColumnarValue::Array(Rc::new(translated)))
        }
        DataType::Utf8View => {
            let arr = array.as_any().downcast_ref::<StringViewArray>().unwrap();
            let translated: StringViewArray =
                arr.iter().map(|opt| opt.map(sql_similar_to_regex)).collect();
            Ok(ColumnarValue::Array(Rc::new(translated)))
        }
        other => exec_err!("SIMILAR TO pattern must be a string type, got {other:?}"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::physical_expr::expressions::{col, lit};
    use teseladb_columns::array::StringArray;
    use teseladb_columns::datatypes::{DataType, Field, Schema};
    use teseladb_sqlplan::common::cast::as_string_array;

    #[test]
    fn test_translate_scalar() -> Result<()> {
        assert_eq!(
            translate_scalar(&ScalarValue::Utf8(Some("a%".to_string())))?,
            ScalarValue::Utf8(Some(r"^(?:a(?s:.*))$".to_string()))
        );
        assert_eq!(
            translate_scalar(&ScalarValue::Utf8(Some("a.b".to_string())))?,
            ScalarValue::Utf8(Some(r"^(?:a\.b)$".to_string()))
        );
        assert!(translate_scalar(&ScalarValue::Null).is_ok(), "NULL pattern should pass through");
        assert_eq!(translate_scalar(&ScalarValue::Null).unwrap(), ScalarValue::Utf8(None));
        // A NULL pattern keeps its string variant: the regex kernel dispatches
        // on the left-hand type and downcasts the pattern to the same type.
        assert_eq!(translate_scalar(&ScalarValue::LargeUtf8(None))?, ScalarValue::LargeUtf8(None));
        assert_eq!(translate_scalar(&ScalarValue::Utf8View(None))?, ScalarValue::Utf8View(None));
        // Non-`Utf8` patterns keep their variant when translated too.
        assert_eq!(
            translate_scalar(&ScalarValue::LargeUtf8(Some("a%".to_string())))?,
            ScalarValue::LargeUtf8(Some(r"^(?:a(?s:.*))$".to_string()))
        );
        assert_eq!(
            translate_scalar(&ScalarValue::Utf8View(Some("a%".to_string())))?,
            ScalarValue::Utf8View(Some(r"^(?:a(?s:.*))$".to_string()))
        );
        assert!(translate_scalar(&ScalarValue::Int32(Some(1))).is_err());
        Ok(())
    }

    #[test]
    fn test_translate_array() -> Result<()> {
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, false)]);
        let input = StringArray::from(vec!["a%", "a.b", "a_b"]);
        let expr = SqlSimilarToPattern::new(col("a", &schema)?);
        let batch = RecordBatch::try_new(Rc::new(schema), vec![Rc::new(input)])?;
        let result = expr.evaluate(&batch)?.into_array(batch.num_rows())?;
        let result = as_string_array(&result)?;
        assert_eq!(result.value(0), r"^(?:a(?s:.*))$");
        assert_eq!(result.value(1), r"^(?:a\.b)$");
        assert_eq!(result.value(2), r"^(?:a(?s:.)b)$");
        Ok(())
    }

    #[test]
    fn test_display_and_sql() -> Result<()> {
        let expr = SqlSimilarToPattern::new(lit("a%"));
        assert_eq!("sql_similar_to_regex(a%)", format!("{expr}"));
        assert_eq!("sql_similar_to_regex(a%)", fmt_sql(&expr).to_string());
        Ok(())
    }

    #[test]
    fn large_and_view_pattern_columns_keep_their_type() -> Result<()> {
        let large: ArrayRef = Rc::new(LargeStringArray::from(vec![Some("a_"), None]));
        let view: ArrayRef = Rc::new(StringViewArray::from(vec![Some("a_"), None]));
        for (values, expected) in [
            (
                large,
                Rc::new(LargeStringArray::from(vec![Some(r"^(?:a(?s:.))$"), None])) as ArrayRef,
            ),
            (view, Rc::new(StringViewArray::from(vec![Some(r"^(?:a(?s:.))$"), None])) as ArrayRef),
        ] {
            let schema = Schema::new(vec![Field::new("p", values.data_type().clone(), true)]);
            let expr = SqlSimilarToPattern::new(col("p", &schema)?);
            let batch = RecordBatch::try_new(Rc::new(schema), vec![values])?;
            let ColumnarValue::Array(translated) = expr.evaluate(&batch)? else {
                panic!("a column of patterns gives a column");
            };
            assert_eq!(translated.as_ref(), expected.as_ref());
        }

        let numbers = Schema::new(vec![Field::new("n", DataType::Int32, true)]);
        let expr = SqlSimilarToPattern::new(col("n", &numbers)?);
        let batch = RecordBatch::try_new(
            Rc::new(numbers),
            vec![Rc::new(teseladb_columns::array::Int32Array::from(vec![1])) as ArrayRef],
        )?;
        let err = expr.evaluate(&batch).unwrap_err();
        assert!(err.to_string().contains("SIMILAR TO pattern must be a string type, got Int32"));
        Ok(())
    }

    #[test]
    fn brackets_keep_their_metacharacters_and_backslashes_are_escaped() {
        assert_eq!(sql_similar_to_regex("[.^$]%"), r"^(?:[.^$](?s:.*))$");
        assert_eq!(sql_similar_to_regex(r"a\b^$"), r"^(?:a\\b\^\$)$");
    }

    #[test]
    fn patterns_follow_their_expression() -> Result<()> {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, true)]);
        let pattern = SqlSimilarToPattern::new(lit("a%"));
        assert!(pattern == SqlSimilarToPattern::new(lit("a%")));
        assert!(pattern != SqlSimilarToPattern::new(lit("b%")));
        assert_eq!(hasher.hash_one(&pattern), hasher.hash_one(SqlSimilarToPattern::new(lit("a%"))));
        assert!(pattern.expr().eq(&lit("a%")));
        assert_eq!(pattern.return_field(&schema)?.data_type(), &DataType::Utf8);
        assert_eq!(pattern.children().len(), 1);

        let renewed = Rc::new(pattern).with_new_children(vec![lit("b%")])?;
        assert_eq!(renewed.to_string(), "sql_similar_to_regex(b%)");
        Ok(())
    }
}
