// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Physical lambda variable reference: [`LambdaVariable`]

use std::hash::Hash;
use std::rc::Rc;

use crate::physical_expr::physical_expr::PhysicalExpr;
use teseladb_columns::datatypes::FieldRef;
use teseladb_columns::{
    datatypes::{DataType, Schema},
    record_batch::RecordBatch,
};

use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::ColumnarValue;
use teseladb_sqlplan::{exec_err, internal_err};

/// Represents the lambda variable with a given index and field
#[derive(Debug, Clone)]
pub struct LambdaVariable {
    index: usize,
    field: FieldRef,
}

impl Eq for LambdaVariable {}

impl PartialEq for LambdaVariable {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.field == other.field
    }
}

impl Hash for LambdaVariable {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.index.hash(state);
        self.field.hash(state);
    }
}

impl LambdaVariable {
    /// Create a new lambda variable expression
    pub fn new(index: usize, field: FieldRef) -> Self {
        Self { index, field }
    }

    /// Get the variable's name
    pub fn name(&self) -> &str {
        self.field.name()
    }

    /// Get the variable's index
    pub fn index(&self) -> usize {
        self.index
    }

    /// Get the variable's field
    pub fn field(&self) -> &FieldRef {
        &self.field
    }
}

impl std::fmt::Display for LambdaVariable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}@{}", self.name(), self.index)
    }
}

impl PhysicalExpr for LambdaVariable {
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(self.field.data_type().clone())
    }

    fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
        Ok(self.field.is_nullable())
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        if self.index >= batch.num_columns() {
            return internal_err!(
                "PhysicalExpr LambdaVariable references column '{}' at index {} (zero-based) but batch only has {} columns: {:?}",
                self.name(),
                self.index,
                batch.num_columns(),
                batch.schema_ref().fields().iter().map(|f| f.name()).collect::<Vec<_>>()
            );
        }

        if self.field.as_ref() != batch.schema_ref().field(self.index) {
            return exec_err!(
                "Field of physical LambdaVariable with index {} doesn't match batch field during evaluation {} != {}",
                self.index,
                self.field,
                batch.schema_ref().field(self.index)
            );
        }

        Ok(ColumnarValue::Array(Rc::clone(batch.column(self.index))))
    }

    fn return_field(&self, _input_schema: &Schema) -> Result<FieldRef> {
        Ok(Rc::clone(&self.field))
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![]
    }

    fn with_new_children(
        self: Rc<Self>,
        _children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(self)
    }

    fn fmt_sql(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.name(), self.index)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use teseladb_columns::array::{ArrayRef, Int32Array};
    use teseladb_columns::datatypes::Field;

    fn field(name: &str, data_type: DataType) -> FieldRef {
        Rc::new(Field::new(name, data_type, true))
    }

    fn batch_of_v() -> RecordBatch {
        RecordBatch::try_new(
            Rc::new(Schema::new(vec![Field::new("v", DataType::Int32, true)])),
            vec![Rc::new(Int32Array::from(vec![1, 2])) as ArrayRef],
        )
        .unwrap()
    }

    #[test]
    fn a_variable_reads_its_column_when_the_field_matches() -> Result<()> {
        let v = LambdaVariable::new(0, field("v", DataType::Int32));
        let ColumnarValue::Array(values) = v.evaluate(&batch_of_v())? else {
            panic!("a variable is a column");
        };
        assert_eq!(values.as_ref(), &Int32Array::from(vec![1, 2]));
        assert_eq!(v.return_field(&Schema::empty())?, field("v", DataType::Int32));
        assert_eq!(
            teseladb_sqlplan::physical_common::physical_expr::fmt_sql(&v).to_string(),
            "v@0"
        );
        let renewed = Rc::new(v).with_new_children(vec![])?;
        assert_eq!(renewed.to_string(), "v@0");
        Ok(())
    }

    #[test]
    fn a_variable_past_the_columns_or_of_another_field_is_an_error() {
        let past = LambdaVariable::new(3, field("v", DataType::Int32));
        let err = past.evaluate(&batch_of_v()).unwrap_err();
        assert!(err.to_string().contains("at index 3 (zero-based) but batch only has 1 columns"));
        assert!(err.to_string().contains(r#"["v"]"#), "{err}");

        let other = LambdaVariable::new(0, field("v", DataType::Int64));
        let err = other.evaluate(&batch_of_v()).unwrap_err();
        assert!(err.to_string().contains("doesn't match batch field"), "{err}");
    }

    #[test]
    fn variables_are_equal_with_the_same_index_and_field() {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let v = LambdaVariable::new(0, field("v", DataType::Int32));
        assert!(v == LambdaVariable::new(0, field("v", DataType::Int32)));
        assert_eq!(
            hasher.hash_one(&v),
            hasher.hash_one(LambdaVariable::new(0, field("v", DataType::Int32)))
        );
        assert!(v != LambdaVariable::new(1, field("v", DataType::Int32)));
        assert!(v != LambdaVariable::new(0, field("w", DataType::Int32)));
    }
}
