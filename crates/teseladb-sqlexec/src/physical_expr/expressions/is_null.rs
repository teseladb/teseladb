// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! IS NULL expression

use crate::physical_expr::PhysicalExpr;
use std::hash::Hash;
use std::rc::Rc;
use teseladb_columns::{
    datatypes::{DataType, Schema},
    record_batch::RecordBatch,
};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::ColumnarValue;

/// IS NULL expression
#[derive(Debug, Eq)]
pub struct IsNullExpr {
    /// Input expression
    arg: Rc<dyn PhysicalExpr>,
}

// Manually derive PartialEq and Hash to work around https://github.com/rust-lang/rust/issues/78808
impl PartialEq for IsNullExpr {
    fn eq(&self, other: &Self) -> bool {
        self.arg.eq(&other.arg)
    }
}

impl Hash for IsNullExpr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.arg.hash(state);
    }
}

impl IsNullExpr {
    /// Create new not expression
    pub fn new(arg: Rc<dyn PhysicalExpr>) -> Self {
        Self { arg }
    }

    /// Get the input expression
    pub fn arg(&self) -> &Rc<dyn PhysicalExpr> {
        &self.arg
    }
}

impl std::fmt::Display for IsNullExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} IS NULL", self.arg)
    }
}

impl PhysicalExpr for IsNullExpr {
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(DataType::Boolean)
    }

    fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
        Ok(false)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        let arg = self.arg.evaluate(batch)?;
        match arg {
            ColumnarValue::Array(array) => {
                Ok(ColumnarValue::Array(Rc::new(teseladb_columns::compute::is_null(&array)?)))
            }
            ColumnarValue::Scalar(scalar) => {
                Ok(ColumnarValue::Scalar(ScalarValue::Boolean(Some(scalar.is_null()))))
            }
        }
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![&self.arg]
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(Rc::new(IsNullExpr::new(Rc::clone(&children[0]))))
    }

    fn fmt_sql(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.arg.fmt_sql(f)?;
        write!(f, " IS NULL")
    }
}

/// Create an IS NULL expression
pub fn is_null(arg: Rc<dyn PhysicalExpr>) -> Result<Rc<dyn PhysicalExpr>> {
    Ok(Rc::new(IsNullExpr::new(arg)))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::physical_expr::expressions::col;
    use teseladb_columns::array::{
        Array, BooleanArray, Float64Array, Int32Array, StringArray, UnionArray,
    };
    use teseladb_columns::buffer::ScalarBuffer;
    use teseladb_columns::datatypes::*;
    use teseladb_sqlplan::common::cast::as_boolean_array;
    use teseladb_sqlplan::physical_common::physical_expr::fmt_sql;

    #[test]
    fn is_null_op() -> Result<()> {
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, true)]);
        let a = StringArray::from(vec![Some("foo"), None]);

        // expression: "a is null"
        let expr = is_null(col("a", &schema)?).unwrap();
        let batch = RecordBatch::try_new(Rc::new(schema), vec![Rc::new(a)])?;

        let result = expr
            .evaluate(&batch)?
            .into_array(batch.num_rows())
            .expect("Failed to convert to array");
        let result = as_boolean_array(&result).expect("failed to downcast to BooleanArray");

        let expected = &BooleanArray::from(vec![false, true]);

        assert_eq!(expected, result);

        Ok(())
    }

    fn union_fields() -> UnionFields {
        [
            (0, Rc::new(Field::new("A", DataType::Int32, true))),
            (1, Rc::new(Field::new("B", DataType::Float64, true))),
            (2, Rc::new(Field::new("C", DataType::Utf8, true))),
        ]
        .into_iter()
        .collect()
    }

    #[test]
    fn sparse_union_is_null() {
        // union of [{A=1}, {A=}, {B=1.1}, {B=1.2}, {B=}, {C=}, {C="a"}]
        let int_array = Int32Array::from(vec![Some(1), None, None, None, None, None, None]);
        let float_array =
            Float64Array::from(vec![None, None, Some(1.1), Some(1.2), None, None, None]);
        let str_array = StringArray::from(vec![None, None, None, None, None, None, Some("a")]);
        let type_ids = [0, 0, 1, 1, 1, 2, 2].into_iter().collect::<ScalarBuffer<i8>>();

        let children =
            vec![Rc::new(int_array) as Rc<dyn Array>, Rc::new(float_array), Rc::new(str_array)];

        let array = UnionArray::try_new(union_fields(), type_ids, None, children).unwrap();

        let result = teseladb_columns::compute::is_null(&array).unwrap();

        let expected = &BooleanArray::from(vec![false, true, false, false, true, true, false]);
        assert_eq!(expected, &result);
    }

    #[test]
    fn dense_union_is_null() {
        // union of [{A=1}, {A=}, {B=3.2}, {B=}, {C="a"}, {C=}]
        let int_array = Int32Array::from(vec![Some(1), None]);
        let float_array = Float64Array::from(vec![Some(3.2), None]);
        let str_array = StringArray::from(vec![Some("a"), None]);
        let type_ids = [0, 0, 1, 1, 2, 2].into_iter().collect::<ScalarBuffer<i8>>();
        let offsets = [0, 1, 0, 1, 0, 1].into_iter().collect::<ScalarBuffer<i32>>();

        let children =
            vec![Rc::new(int_array) as Rc<dyn Array>, Rc::new(float_array), Rc::new(str_array)];

        let array = UnionArray::try_new(union_fields(), type_ids, Some(offsets), children).unwrap();

        let result = teseladb_columns::compute::is_null(&array).unwrap();

        let expected = &BooleanArray::from(vec![false, true, false, true, false, true]);
        assert_eq!(expected, &result);
    }

    #[test]
    fn test_fmt_sql() -> Result<()> {
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, true)]);

        // expression: "a is null"
        let expr = is_null(col("a", &schema)?).unwrap();
        let display_string = expr.to_string();
        assert_eq!(display_string, "a@0 IS NULL");
        let sql_string = fmt_sql(expr.as_ref()).to_string();
        assert_eq!(sql_string, "a IS NULL");

        Ok(())
    }

    #[test]
    fn is_null_hashes_like_its_argument() -> Result<()> {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, true)]);
        let expr = IsNullExpr::new(col("a", &schema)?);
        let same = IsNullExpr::new(col("a", &schema)?);
        assert!(expr == same);
        assert_eq!(hasher.hash_one(&expr), hasher.hash_one(&same));
        Ok(())
    }
}
