// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::physical_expr::PhysicalExpr;
use std::hash::Hash;
use std::rc::Rc;
use teseladb_columns::datatypes::{DataType, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::assert_or_internal_err;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::{ColumnarValue, Operator};
use teseladb_sqlplan::physical_common::datum::apply_cmp;

// Like expression
#[derive(Debug, Eq)]
/// `LIKE` and `ILIKE`, with or without `NOT`, of an expression against a pattern.
pub struct LikeExpr {
    negated: bool,
    case_insensitive: bool,
    expr: Rc<dyn PhysicalExpr>,
    pattern: Rc<dyn PhysicalExpr>,
}

// Manually derive PartialEq and Hash to work around https://github.com/rust-lang/rust/issues/78808
impl PartialEq for LikeExpr {
    fn eq(&self, other: &Self) -> bool {
        self.negated == other.negated
            && self.case_insensitive == other.case_insensitive
            && self.expr.eq(&other.expr)
            && self.pattern.eq(&other.pattern)
    }
}

impl Hash for LikeExpr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.negated.hash(state);
        self.case_insensitive.hash(state);
        self.expr.hash(state);
        self.pattern.hash(state);
    }
}

impl LikeExpr {
    /// The match of `expr` against `pattern`, negated or not, with or without case.
    pub fn new(
        negated: bool,
        case_insensitive: bool,
        expr: Rc<dyn PhysicalExpr>,
        pattern: Rc<dyn PhysicalExpr>,
    ) -> Self {
        Self { negated, case_insensitive, expr, pattern }
    }

    /// Is negated
    pub fn negated(&self) -> bool {
        self.negated
    }

    /// Is case insensitive
    pub fn case_insensitive(&self) -> bool {
        self.case_insensitive
    }

    /// Input expression
    pub fn expr(&self) -> &Rc<dyn PhysicalExpr> {
        &self.expr
    }

    /// Pattern expression
    pub fn pattern(&self) -> &Rc<dyn PhysicalExpr> {
        &self.pattern
    }

    /// Operator name
    fn op_name(&self) -> &str {
        match (self.negated, self.case_insensitive) {
            (false, false) => "LIKE",
            (true, false) => "NOT LIKE",
            (false, true) => "ILIKE",
            (true, true) => "NOT ILIKE",
        }
    }
}

impl std::fmt::Display for LikeExpr {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} {} {}", self.expr, self.op_name(), self.pattern)
    }
}

impl PhysicalExpr for LikeExpr {
    fn data_type(&self, _input_schema: &Schema) -> Result<DataType> {
        Ok(DataType::Boolean)
    }

    fn nullable(&self, input_schema: &Schema) -> Result<bool> {
        Ok(self.expr.nullable(input_schema)? || self.pattern.nullable(input_schema)?)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        let lhs = self.expr.evaluate(batch)?;
        let rhs = self.pattern.evaluate(batch)?;
        match (self.negated, self.case_insensitive) {
            (false, false) => apply_cmp(Operator::LikeMatch, &lhs, &rhs),
            (false, true) => apply_cmp(Operator::ILikeMatch, &lhs, &rhs),
            (true, false) => apply_cmp(Operator::NotLikeMatch, &lhs, &rhs),
            (true, true) => apply_cmp(Operator::NotILikeMatch, &lhs, &rhs),
        }
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![&self.expr, &self.pattern]
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(Rc::new(LikeExpr::new(
            self.negated,
            self.case_insensitive,
            Rc::clone(&children[0]),
            Rc::clone(&children[1]),
        )))
    }

    fn fmt_sql(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.expr.fmt_sql(f)?;
        write!(f, " {} ", self.op_name())?;
        self.pattern.fmt_sql(f)
    }
}

/// used for optimize Dictionary like
fn can_like_type(from_type: &DataType) -> bool {
    match from_type {
        DataType::Dictionary(_, inner_type_from) => **inner_type_from == DataType::Utf8,
        _ => false,
    }
}

/// Create a like expression, erroring if the argument types are not compatible.
pub fn like(
    negated: bool,
    case_insensitive: bool,
    expr: Rc<dyn PhysicalExpr>,
    pattern: Rc<dyn PhysicalExpr>,
    input_schema: &Schema,
) -> Result<Rc<dyn PhysicalExpr>> {
    let expr_type = &expr.data_type(input_schema)?;
    let pattern_type = &pattern.data_type(input_schema)?;
    assert_or_internal_err!(
        expr_type.eq(pattern_type) || can_like_type(expr_type),
        "The type of {expr_type} AND {pattern_type} of like physical should be same"
    );
    Ok(Rc::new(LikeExpr::new(negated, case_insensitive, expr, pattern)))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod test {
    use super::*;
    use crate::physical_expr::expressions::col;
    use teseladb_columns::array::*;
    use teseladb_columns::datatypes::Field;
    use teseladb_sqlplan::common::cast::as_boolean_array;
    use teseladb_sqlplan::physical_common::physical_expr::fmt_sql;

    macro_rules! test_like {
        ($A_VEC:expr, $B_VEC:expr, $VEC:expr, $NULLABLE: expr, $NEGATED:expr, $CASE_INSENSITIVE:expr,) => {{
            let schema = Schema::new(vec![
                Field::new("a", DataType::Utf8, $NULLABLE),
                Field::new("b", DataType::Utf8, $NULLABLE),
            ]);
            let a = StringArray::from($A_VEC);
            let b = StringArray::from($B_VEC);

            let expression =
                like($NEGATED, $CASE_INSENSITIVE, col("a", &schema)?, col("b", &schema)?, &schema)?;
            let batch =
                RecordBatch::try_new(Rc::new(schema.clone()), vec![Rc::new(a), Rc::new(b)])?;

            // compute
            let result = expression
                .evaluate(&batch)?
                .into_array(batch.num_rows())
                .expect("Failed to convert to array");
            let result = as_boolean_array(&result).expect("failed to downcast to BooleanArray");
            let expected = &BooleanArray::from($VEC);
            assert_eq!(expected, result);
        }};
    }

    #[test]
    fn like_op() -> Result<()> {
        test_like!(
            vec!["hello world", "world"],
            vec!["%hello%", "%hello%"],
            vec![true, false],
            false,
            false,
            false,
        ); // like
        test_like!(
            vec![Some("hello world"), None, Some("world")],
            vec![Some("%hello%"), None, Some("%hello%")],
            vec![Some(false), None, Some(true)],
            true,
            true,
            false,
        ); // not like
        test_like!(
            vec!["hello world", "world"],
            vec!["%helLo%", "%helLo%"],
            vec![true, false],
            false,
            false,
            true,
        ); // ilike
        test_like!(
            vec![Some("hello world"), None, Some("world")],
            vec![Some("%helLo%"), None, Some("%helLo%")],
            vec![Some(false), None, Some(true)],
            true,
            true,
            true,
        ); // not ilike

        Ok(())
    }

    #[test]
    fn test_fmt_sql() -> Result<()> {
        let schema = Schema::new(vec![
            Field::new("a", DataType::Utf8, false),
            Field::new("b", DataType::Utf8, false),
        ]);

        let expr = like(false, false, col("a", &schema)?, col("b", &schema)?, &schema)?;

        // Display format
        let display_string = expr.to_string();
        assert_eq!(display_string, "a@0 LIKE b@1");

        // fmt_sql format
        let sql_string = fmt_sql(expr.as_ref()).to_string();
        assert_eq!(sql_string, "a LIKE b");

        Ok(())
    }

    fn two_texts_and_a_number() -> Schema {
        Schema::new(vec![
            Field::new("a", DataType::Utf8, false),
            Field::new("b", DataType::Utf8, false),
            Field::new("n", DataType::Int32, false),
            Field::new(
                "d",
                DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
                false,
            ),
        ])
    }

    #[test]
    fn like_needs_the_same_type_or_a_dictionary_of_text() -> Result<()> {
        let schema = two_texts_and_a_number();
        let err = like(false, false, col("n", &schema)?, col("b", &schema)?, &schema).unwrap_err();
        assert!(
            err.to_string().contains("The type of Int32 AND Utf8 of like physical should be same"),
            "{err}"
        );
        assert!(like(false, false, col("d", &schema)?, col("b", &schema)?, &schema).is_ok());
        Ok(())
    }

    #[test]
    fn like_expressions_are_equal_in_every_part_and_keep_their_flags_with_new_children()
    -> Result<()> {
        use std::hash::BuildHasher;
        let hasher = teseladb_hash::Keyed::new(0);
        let schema = two_texts_and_a_number();
        let (a, b) = (col("a", &schema)?, col("b", &schema)?);
        let make = |negated,
                    case_insensitive,
                    expr: &Rc<dyn PhysicalExpr>,
                    pattern: &Rc<dyn PhysicalExpr>| {
            LikeExpr::new(negated, case_insensitive, Rc::clone(expr), Rc::clone(pattern))
        };

        let base = make(false, false, &a, &b);
        assert!(base == make(false, false, &a, &b));
        assert_eq!(hasher.hash_one(&base), hasher.hash_one(make(false, false, &a, &b)));
        assert!(base != make(true, false, &a, &b));
        assert!(base != make(false, true, &a, &b));
        assert!(base != make(false, false, &b, &b));
        assert!(base != make(false, false, &a, &a));

        let flagged = Rc::new(make(true, true, &a, &b));
        assert_eq!(flagged.children().len(), 2);
        let swapped = flagged.with_new_children(vec![Rc::clone(&b), Rc::clone(&a)])?;
        assert_eq!(swapped.to_string(), "b@1 NOT ILIKE a@0");
        Ok(())
    }
}
