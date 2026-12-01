// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! Physical expression for uncorrelated scalar subqueries.

use std::fmt;
use std::hash::Hash;
use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::metadata::FieldMetadata;
use teseladb_sqlplan::expr::physical_planning_context::{ScalarSubqueryResults, SubqueryIndex};
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::expr_common::sort_properties::{ExprProperties, SortProperties};
use teseladb_sqlplan::internal_error;
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;

/// A physical expression whose value is provided by a scalar subquery.
///
/// Subquery execution is handled by `ScalarSubqueryExec`, which stores the
/// result in a shared [`ScalarSubqueryResults`] container. This expression
/// simply reads from that container at the appropriate index.
#[derive(Debug)]
pub struct ScalarSubqueryExpr {
    /// Output field of the scalar subquery, including Arrow extension metadata.
    field: FieldRef,
    /// Index of this subquery in the shared results container.
    index: SubqueryIndex,
    /// Shared results container populated by `ScalarSubqueryExec`.
    results: ScalarSubqueryResults,
}

impl ScalarSubqueryExpr {
    /// The value of a scalar subquery, read from the results of the subqueries of the statement once they ran.
    pub fn new(
        data_type: DataType,
        nullable: bool,
        index: SubqueryIndex,
        results: ScalarSubqueryResults,
    ) -> Self {
        Self::new_with_metadata(data_type, nullable, None, index, results)
    }

    /// Create a scalar subquery expression, preserving optional field metadata
    /// from the logical subquery output (for example Arrow extension type names).
    pub fn new_with_metadata(
        data_type: DataType,
        nullable: bool,
        metadata: Option<FieldMetadata>,
        index: SubqueryIndex,
        results: ScalarSubqueryResults,
    ) -> Self {
        let mut field = Field::new("scalar_subquery", data_type, nullable);
        if let Some(metadata) = metadata {
            field = metadata.add_to_field(field);
        }
        Self { field: Rc::new(field), index, results }
    }

    /// The results the value is read from.
    pub fn results(&self) -> &ScalarSubqueryResults {
        &self.results
    }

    /// Returns the index of this subquery in the shared results container.
    pub fn index(&self) -> SubqueryIndex {
        self.index
    }
}

impl fmt::Display for ScalarSubqueryExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.results.get(self.index) {
            Some(v) => write!(f, "scalar_subquery({v})"),
            None => write!(f, "scalar_subquery(<pending>)"),
        }
    }
}

// Two ScalarSubqueryExprs are considered the "same" if they refer to the
// same underlying shared results container and the same index within it.
impl Hash for ScalarSubqueryExpr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.results.hash(state);
        self.index.hash(state);
    }
}

impl PartialEq for ScalarSubqueryExpr {
    fn eq(&self, other: &Self) -> bool {
        self.results == other.results && self.index == other.index
    }
}

impl Eq for ScalarSubqueryExpr {}

impl PhysicalExpr for ScalarSubqueryExpr {
    fn return_field(&self, _input_schema: &Schema) -> Result<FieldRef> {
        Ok(Rc::clone(&self.field))
    }

    fn evaluate(&self, _batch: &RecordBatch) -> Result<ColumnarValue> {
        let value = self.results.get(self.index).ok_or_else(|| {
            internal_error!("ScalarSubqueryExpr evaluated before the subquery was executed")
        })?;
        Ok(ColumnarValue::Scalar(value))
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

    fn get_properties(&self, _children: &[ExprProperties]) -> Result<ExprProperties> {
        Ok(ExprProperties::new_unknown().with_order(SortProperties::Singleton))
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "(scalar subquery)")
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    use teseladb_columns::array::Int32Array;
    use teseladb_columns::datatypes::Field;
    use teseladb_sqlplan::common::ScalarValue;

    fn make_results(values: Vec<Option<ScalarValue>>) -> ScalarSubqueryResults {
        let results = ScalarSubqueryResults::new(values.len());
        for (index, value) in values.into_iter().enumerate() {
            if let Some(value) = value {
                results.set(SubqueryIndex::new(index), value).unwrap();
            }
        }
        results
    }

    #[test]
    fn test_evaluate_with_value() -> Result<()> {
        let schema = Schema::new(vec![Field::new("a", DataType::Int32, true)]);
        let a = Int32Array::from(vec![1, 2, 3]);
        let batch = RecordBatch::try_new(Rc::new(schema), vec![Rc::new(a)])?;

        let results = make_results(vec![Some(ScalarValue::Int32(Some(42)))]);
        let expr = ScalarSubqueryExpr::new(DataType::Int32, false, SubqueryIndex::new(0), results);

        let result = expr.evaluate(&batch)?;
        match result {
            ColumnarValue::Scalar(ScalarValue::Int32(Some(42))) => {}
            other => panic!("Expected Scalar(Int32(42)), got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn test_evaluate_before_populated() {
        let schema = Schema::new(vec![Field::new("a", DataType::Int32, true)]);
        let a = Int32Array::from(vec![1]);
        let batch = RecordBatch::try_new(Rc::new(schema), vec![Rc::new(a)]).unwrap();

        let results = ScalarSubqueryResults::new(1);
        let expr = ScalarSubqueryExpr::new(DataType::Int32, false, SubqueryIndex::new(0), results);

        let result = expr.evaluate(&batch);
        assert!(result.is_err());
    }

    #[test]
    fn test_identity_equality() {
        let results = make_results(vec![None, None]);

        let e1a =
            ScalarSubqueryExpr::new(DataType::Int32, false, SubqueryIndex::new(0), results.clone());
        let e1b =
            ScalarSubqueryExpr::new(DataType::Int32, false, SubqueryIndex::new(0), results.clone());
        let e2 =
            ScalarSubqueryExpr::new(DataType::Int32, false, SubqueryIndex::new(1), results.clone());

        // Same container + same index → equal
        assert_eq!(e1a, e1b);
        // Same container, different index → not equal
        assert_ne!(e1a, e2);

        // Different container, same index → not equal
        let other_results = make_results(vec![None]);
        let e3 =
            ScalarSubqueryExpr::new(DataType::Int32, false, SubqueryIndex::new(0), other_results);
        assert_ne!(e1a, e3);
    }

    #[test]
    fn return_field_preserves_extension_metadata() -> Result<()> {
        let metadata = FieldMetadata::from(std::collections::BTreeMap::from([(
            "ARROW:extension:name".to_string(),
            "example.extension".to_string(),
        )]));
        let expr = ScalarSubqueryExpr::new_with_metadata(
            DataType::Utf8,
            true,
            Some(metadata),
            SubqueryIndex::new(0),
            ScalarSubqueryResults::new(1),
        );

        let field = expr.return_field(&Schema::empty())?;
        assert_eq!(field.name(), "scalar_subquery");
        assert_eq!(field.data_type(), &DataType::Utf8);
        assert!(field.is_nullable());
        assert_eq!(
            field.metadata().get("ARROW:extension:name"),
            Some(&"example.extension".to_string())
        );
        Ok(())
    }

    #[test]
    fn a_subquery_shows_its_value_once_it_ran_and_stays_itself_with_new_children() -> Result<()> {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let results = ScalarSubqueryResults::new(1);
        let expr = Rc::new(ScalarSubqueryExpr::new(
            DataType::Int32,
            true,
            SubqueryIndex::new(0),
            results.clone(),
        ));
        assert_eq!(expr.to_string(), "scalar_subquery(<pending>)");
        assert_eq!(
            teseladb_sqlplan::physical_common::physical_expr::fmt_sql(expr.as_ref()).to_string(),
            "(scalar subquery)"
        );

        results.set(SubqueryIndex::new(0), ScalarValue::Int32(Some(7)))?;
        assert_eq!(expr.to_string(), "scalar_subquery(7)");
        assert_eq!(expr.results().get(expr.index()), Some(ScalarValue::Int32(Some(7))));
        assert_eq!(expr.index(), SubqueryIndex::new(0));

        let twin = ScalarSubqueryExpr::new(DataType::Int32, true, SubqueryIndex::new(0), results);
        assert_eq!(hasher.hash_one(expr.as_ref()), hasher.hash_one(&twin));

        let properties = expr.get_properties(&[])?;
        assert_eq!(properties.sort_properties, SortProperties::Singleton);

        let renewed = Rc::clone(&expr).with_new_children(vec![])?;
        assert_eq!(renewed.to_string(), "scalar_subquery(7)");
        assert!(renewed.children().is_empty());
        Ok(())
    }
}
