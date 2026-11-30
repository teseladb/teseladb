// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! UnKnownColumn expression

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::physical_expr::PhysicalExpr;

use teseladb_columns::{
    datatypes::{DataType, Schema},
    record_batch::RecordBatch,
};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::internal_err;

use teseladb_sqlplan::expr::ColumnarValue;

#[derive(Debug, Clone, Eq)]
/// A column the plan names and the input does not have; evaluating it fails.
pub struct UnKnownColumn {
    name: String,
}

impl UnKnownColumn {
    /// Create a new unknown column expression
    pub fn new(name: &str) -> Self {
        Self { name: name.to_owned() }
    }

    /// Get the column name
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl std::fmt::Display for UnKnownColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.name)
    }
}

impl PhysicalExpr for UnKnownColumn {
    /// Get the data type of this expression, given the schema of the input
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(DataType::Null)
    }

    /// Decide whether this expression is nullable, given the schema of the input
    fn nullable(&self, _input_schema: &Schema) -> Result<bool> {
        Ok(true)
    }

    /// Evaluate the expression
    fn evaluate(&self, _batch: &RecordBatch) -> Result<ColumnarValue> {
        internal_err!("UnKnownColumn::evaluate() should not be called")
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
        std::fmt::Display::fmt(self, f)
    }
}

impl Hash for UnKnownColumn {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl PartialEq for UnKnownColumn {
    fn eq(&self, _other: &Self) -> bool {
        // UnknownColumn is not a valid expression, so it should not be equal to any other expression.
        false
    }
}
