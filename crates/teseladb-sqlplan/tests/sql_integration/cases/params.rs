// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::logical_plan;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Metadata};
use teseladb_sqlplan::assert_contains;
use teseladb_sqlplan::common::HashMap;
use teseladb_sqlplan::common::{ParamValues, ScalarValue, metadata::ScalarAndMetadata};
use teseladb_sqltest::assert_snapshot;

pub struct ParameterTest<'a> {
    pub sql: &'a str,
    pub expected_types: Vec<(&'a str, Option<DataType>)>,
    pub param_values: Vec<ScalarValue>,
}

impl ParameterTest<'_> {
    pub fn run(&self) -> String {
        let plan = logical_plan(self.sql).unwrap();

        let actual_types = plan.get_parameter_types().unwrap();
        let expected_types: HashMap<String, Option<DataType>> =
            self.expected_types.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect();

        assert_eq!(actual_types, expected_types);

        let plan_with_params = plan.clone().with_param_values(self.param_values.clone()).unwrap();

        format!("** Initial Plan:\n{plan}\n** Final Plan:\n{plan_with_params}")
    }
}

pub struct ParameterTestWithMetadata<'a> {
    pub sql: &'a str,
    pub expected_types: Vec<(&'a str, Option<FieldRef>)>,
    pub param_values: Vec<ScalarAndMetadata>,
}

impl ParameterTestWithMetadata<'_> {
    pub fn run(&self) -> String {
        let plan = logical_plan(self.sql).unwrap();

        let actual_types = plan.get_parameter_fields().unwrap();
        let expected_types: HashMap<String, Option<FieldRef>> =
            self.expected_types.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect();

        assert_eq!(actual_types, expected_types);

        let plan_with_params =
            plan.clone().with_param_values(ParamValues::List(self.param_values.clone())).unwrap();

        format!("** Initial Plan:\n{plan}\n** Final Plan:\n{plan_with_params}")
    }
}

#[test]
fn test_prepare_statement_to_plan_panic_param_zero() {
    // param is zero following the $ sign
    // panic due to error returned from the parser
    let sql = "SELECT id, age  FROM person WHERE age = $0";

    assert_snapshot!(
        logical_plan(sql).unwrap_err().strip_backtrace(),
        @"Error during planning: Invalid placeholder, zero is not a valid index: $0"
    );
}

#[test]
fn test_prepare_statement_to_plan_panic_no_relation_and_constant_param() {
    let sql = "SELECT id + $1";

    let plan = logical_plan(sql).unwrap_err().strip_backtrace();
    assert_snapshot!(
        plan,
        @"Schema error: No field named id."
    );
}

#[test]
fn test_non_prepare_statement_should_infer_types() {
    // Non prepared statements (like SELECT) should also have their parameter types inferred
    let sql = "SELECT 1 + $1";
    let plan = logical_plan(sql).unwrap();
    let actual_types = plan.get_parameter_types().unwrap();
    let expected_types = <HashMap<_, _>>::from_iter([
        // constant 1 is inferred to be int64
        ("$1".to_string(), Some(DataType::Int64)),
    ]);
    assert_eq!(actual_types, expected_types);
}

#[test]
#[should_panic(
    expected = "Expected: [NOT] NULL | TRUE | FALSE | DISTINCT | [NOT] JSON [VALUE | SCALAR | ARRAY | OBJECT] [WITH | WITHOUT UNIQUE [KEYS]] | [form] NORMALIZED FROM after IS, found: $1"
)]
fn test_prepare_statement_to_plan_panic_is_param() {
    let sql = "SELECT id, age  FROM person WHERE age is $1";
    logical_plan(sql).unwrap();
}

#[test]
fn test_infer_types_from_join() {
    let test = ParameterTest {
        sql: "SELECT id, order_id FROM person JOIN orders ON id = customer_id and age = $1",
        expected_types: vec![("$1", Some(DataType::Int32))],
        param_values: vec![ScalarValue::Int32(Some(10))],
    };

    assert_snapshot!(
        test.run(),
        @r"
    ** Initial Plan:
    Projection: person.id, orders.order_id
      Inner Join:  Filter: person.id = orders.customer_id AND person.age = $1
        TableScan: person
        TableScan: orders
    ** Final Plan:
    Projection: person.id, orders.order_id
      Inner Join:  Filter: person.id = orders.customer_id AND person.age = Int32(10)
        TableScan: person
        TableScan: orders
    "
    );
}

#[test]
fn test_infer_types_from_predicate() {
    let test = ParameterTest {
        sql: "SELECT id, age FROM person WHERE age = $1",
        expected_types: vec![("$1", Some(DataType::Int32))],
        param_values: vec![ScalarValue::Int32(Some(10))],
    };

    assert_snapshot!(
        test.run(),
        @r"
    ** Initial Plan:
    Projection: person.id, person.age
      Filter: person.age = $1
        TableScan: person
    ** Final Plan:
    Projection: person.id, person.age
      Filter: person.age = Int32(10)
        TableScan: person
    "
    );
}

#[test]
fn test_infer_types_from_between_predicate() {
    let test = ParameterTest {
        sql: "SELECT id, age FROM person WHERE age BETWEEN $1 AND $2",
        expected_types: vec![("$1", Some(DataType::Int32)), ("$2", Some(DataType::Int32))],
        param_values: vec![ScalarValue::Int32(Some(10)), ScalarValue::Int32(Some(30))],
    };

    assert_snapshot!(
        test.run(),
        @r"
    ** Initial Plan:
    Projection: person.id, person.age
      Filter: person.age BETWEEN $1 AND $2
        TableScan: person
    ** Final Plan:
    Projection: person.id, person.age
      Filter: person.age BETWEEN Int32(10) AND Int32(30)
        TableScan: person
    "
    );
}

#[test]
fn test_infer_types_subquery() {
    let test = ParameterTest {
        sql: "SELECT id, age FROM person WHERE age = (select max(age) from person where id = $1)",
        expected_types: vec![("$1", Some(DataType::UInt32))],
        param_values: vec![ScalarValue::UInt32(Some(10))],
    };

    assert_snapshot!(
        test.run(),
        @r"
    ** Initial Plan:
    Projection: person.id, person.age
      Filter: person.age = (<subquery>)
        Subquery:
          Projection: max(person.age)
            Aggregate: groupBy=[[]], aggr=[[max(person.age)]]
              Filter: person.id = $1
                TableScan: person
        TableScan: person
    ** Final Plan:
    Projection: person.id, person.age
      Filter: person.age = (<subquery>)
        Subquery:
          Projection: max(person.age)
            Aggregate: groupBy=[[]], aggr=[[max(person.age)]]
              Filter: person.id = UInt32(10)
                TableScan: person
        TableScan: person
    "
    );
}

#[test]
fn test_limit_offset_parameters() {
    let mut plans = Vec::new();
    for sql in [
        "SELECT 20 AS value LIMIT $1",
        "SELECT 20 AS value OFFSET $1",
        "SELECT $1 AS value LIMIT $1",
        "SELECT $1 AS value FROM (VALUES (0), (0)) AS t(dummy) OFFSET $1",
        "SELECT value FROM (SELECT 20 AS value LIMIT $1) AS t",
        "SELECT (SELECT value FROM (VALUES (10), (20)) AS t(value) \
         ORDER BY value LIMIT $1) AS value",
        "SELECT 20 AS value WHERE EXISTS \
         (SELECT value FROM (VALUES (10), (20)) AS t(value) OFFSET $1)",
    ] {
        let test = ParameterTest {
            sql,
            expected_types: vec![("$1", Some(DataType::Int64))],
            param_values: vec![ScalarValue::Int64(Some(1))],
        };
        plans.push(format!("{sql}\n{}", test.run()));
    }

    let test = ParameterTest {
        sql: "SELECT $1 + CAST(1 AS INT) AS value \
              FROM (SELECT $1) AS t LIMIT $1",
        expected_types: vec![("$1", Some(DataType::Int32))],
        param_values: vec![ScalarValue::Int32(Some(1))],
    };
    plans.push(test.run());
    assert_snapshot!(
        plans.join("\n"),
        @r#"
        SELECT 20 AS value LIMIT $1
        ** Initial Plan:
        Limit: skip=0, fetch=$1
          Projection: Int64(20) AS value
            EmptyRelation: rows=1
        ** Final Plan:
        Limit: skip=0, fetch=1
          Projection: Int64(20) AS value
            EmptyRelation: rows=1
        SELECT 20 AS value OFFSET $1
        ** Initial Plan:
        Limit: skip=$1, fetch=None
          Projection: Int64(20) AS value
            EmptyRelation: rows=1
        ** Final Plan:
        Limit: skip=1, fetch=None
          Projection: Int64(20) AS value
            EmptyRelation: rows=1
        SELECT $1 AS value LIMIT $1
        ** Initial Plan:
        Limit: skip=0, fetch=$1
          Projection: $1 AS value
            EmptyRelation: rows=1
        ** Final Plan:
        Limit: skip=0, fetch=1
          Projection: Int64(1) AS value
            EmptyRelation: rows=1
        SELECT $1 AS value FROM (VALUES (0), (0)) AS t(dummy) OFFSET $1
        ** Initial Plan:
        Limit: skip=$1, fetch=None
          Projection: $1 AS value
            SubqueryAlias: t
              Projection: column1 AS dummy
                Values: (Int64(0)), (Int64(0))
        ** Final Plan:
        Limit: skip=1, fetch=None
          Projection: Int64(1) AS value
            SubqueryAlias: t
              Projection: column1 AS dummy
                Values: (Int64(0)), (Int64(0))
        SELECT value FROM (SELECT 20 AS value LIMIT $1) AS t
        ** Initial Plan:
        Projection: t.value
          SubqueryAlias: t
            Limit: skip=0, fetch=$1
              Projection: Int64(20) AS value
                EmptyRelation: rows=1
        ** Final Plan:
        Projection: t.value
          SubqueryAlias: t
            Limit: skip=0, fetch=1
              Projection: Int64(20) AS value
                EmptyRelation: rows=1
        SELECT (SELECT value FROM (VALUES (10), (20)) AS t(value) ORDER BY value LIMIT $1) AS value
        ** Initial Plan:
        Projection: (<subquery>) AS value
          Subquery:
            Limit: skip=0, fetch=$1
              Sort: t.value ASC NULLS LAST
                Projection: t.value
                  SubqueryAlias: t
                    Projection: column1 AS value
                      Values: (Int64(10)), (Int64(20))
          EmptyRelation: rows=1
        ** Final Plan:
        Projection: (<subquery>) AS value
          Subquery:
            Limit: skip=0, fetch=1
              Sort: t.value ASC NULLS LAST
                Projection: t.value
                  SubqueryAlias: t
                    Projection: column1 AS value
                      Values: (Int64(10)), (Int64(20))
          EmptyRelation: rows=1
        SELECT 20 AS value WHERE EXISTS (SELECT value FROM (VALUES (10), (20)) AS t(value) OFFSET $1)
        ** Initial Plan:
        Projection: Int64(20) AS value
          Filter: EXISTS (<subquery>)
            Subquery:
              Limit: skip=$1, fetch=None
                Projection: t.value
                  SubqueryAlias: t
                    Projection: column1 AS value
                      Values: (Int64(10)), (Int64(20))
            EmptyRelation: rows=1
        ** Final Plan:
        Projection: Int64(20) AS value
          Filter: EXISTS (<subquery>)
            Subquery:
              Limit: skip=1, fetch=None
                Projection: t.value
                  SubqueryAlias: t
                    Projection: column1 AS value
                      Values: (Int64(10)), (Int64(20))
            EmptyRelation: rows=1
        ** Initial Plan:
        Limit: skip=0, fetch=$1
          Projection: $1 + CAST(Int64(1) AS Int32) AS value
            SubqueryAlias: t
              Projection: $1
                EmptyRelation: rows=1
        ** Final Plan:
        Limit: skip=0, fetch=Int32(1)
          Projection: Int32(1) + CAST(Int64(1) AS Int32) AS value
            SubqueryAlias: t
              Projection: Int32(1) AS $1
                EmptyRelation: rows=1
        "#
    );
}

#[test]
fn test_limit_offset_parameters_leave_cast_inputs_unresolved() {
    let mut plans = Vec::new();
    for sql in [
        "SELECT $1 AS value",
        "SELECT $1 AS value LIMIT CAST($1 AS INT)",
        "SELECT $1 AS value LIMIT CAST($1 AS BIGINT)",
        "SELECT $1 AS value FROM (VALUES (1), (2)) AS t(v) \
         OFFSET CAST($1 AS BIGINT)",
        "SELECT $1 AS value FROM (SELECT 1 LIMIT CAST($1 AS BIGINT)) AS t",
    ] {
        let test = ParameterTest {
            sql,
            expected_types: vec![("$1", None)],
            param_values: vec![ScalarValue::from("1")],
        };
        plans.push(format!("{sql}\n{}", test.run()));
    }
    assert_snapshot!(
        plans.join("\n"),
        @r#"
        SELECT $1 AS value
        ** Initial Plan:
        Projection: $1 AS value
          EmptyRelation: rows=1
        ** Final Plan:
        Projection: Utf8("1") AS value
          EmptyRelation: rows=1
        SELECT $1 AS value LIMIT CAST($1 AS INT)
        ** Initial Plan:
        Limit: skip=0, fetch=CAST($1 AS Int32)
          Projection: $1 AS value
            EmptyRelation: rows=1
        ** Final Plan:
        Limit: skip=0, fetch=CAST(Utf8("1") AS Int32)
          Projection: Utf8("1") AS value
            EmptyRelation: rows=1
        SELECT $1 AS value LIMIT CAST($1 AS BIGINT)
        ** Initial Plan:
        Limit: skip=0, fetch=CAST($1 AS Int64)
          Projection: $1 AS value
            EmptyRelation: rows=1
        ** Final Plan:
        Limit: skip=0, fetch=CAST(Utf8("1") AS Int64)
          Projection: Utf8("1") AS value
            EmptyRelation: rows=1
        SELECT $1 AS value FROM (VALUES (1), (2)) AS t(v) OFFSET CAST($1 AS BIGINT)
        ** Initial Plan:
        Limit: skip=CAST($1 AS Int64), fetch=None
          Projection: $1 AS value
            SubqueryAlias: t
              Projection: column1 AS v
                Values: (Int64(1)), (Int64(2))
        ** Final Plan:
        Limit: skip=CAST(Utf8("1") AS Int64), fetch=None
          Projection: Utf8("1") AS value
            SubqueryAlias: t
              Projection: column1 AS v
                Values: (Int64(1)), (Int64(2))
        SELECT $1 AS value FROM (SELECT 1 LIMIT CAST($1 AS BIGINT)) AS t
        ** Initial Plan:
        Projection: $1 AS value
          SubqueryAlias: t
            Limit: skip=0, fetch=CAST($1 AS Int64)
              Projection: Int64(1)
                EmptyRelation: rows=1
        ** Final Plan:
        Projection: Utf8("1") AS value
          SubqueryAlias: t
            Limit: skip=0, fetch=CAST(Utf8("1") AS Int64)
              Projection: Int64(1)
                EmptyRelation: rows=1
        "#
    );
}

#[test]
fn test_limit_offset_parameters_keep_field_metadata() {
    let field = Field::new("value", DataType::Utf8, true)
        .with_metadata(Metadata::new().with("ARROW:extension:name", "example.string"));
    let mut plans = Vec::new();
    for clause in ["LIMIT", "OFFSET"] {
        let sql =
            format!("SELECT $1 AS value FROM string_with_extension WHERE value = $1 {clause} $1");
        let test = ParameterTestWithMetadata {
            sql: &sql,
            expected_types: vec![("$1", Some(field.clone().into()))],
            param_values: vec![ScalarAndMetadata::new(
                ScalarValue::from("1"),
                Some(field.metadata().into()),
            )],
        };
        plans.push(test.run());
    }
    assert_snapshot!(
        plans.join("\n"),
        @r#"
        ** Initial Plan:
        Limit: skip=0, fetch=$1
          Projection: $1 AS value
            Filter: string_with_extension.value = $1
              TableScan: string_with_extension
        ** Final Plan:
        Limit: skip=0, fetch=Utf8("1") FieldMetadata { inner: {"ARROW:extension:name": "example.string"} }
          Projection: Utf8("1") FieldMetadata { inner: {"ARROW:extension:name": "example.string"} } AS value
            Filter: string_with_extension.value = Utf8("1") FieldMetadata { inner: {"ARROW:extension:name": "example.string"} }
              TableScan: string_with_extension
        ** Initial Plan:
        Limit: skip=$1, fetch=None
          Projection: $1 AS value
            Filter: string_with_extension.value = $1
              TableScan: string_with_extension
        ** Final Plan:
        Limit: skip=Utf8("1") FieldMetadata { inner: {"ARROW:extension:name": "example.string"} }, fetch=None
          Projection: Utf8("1") FieldMetadata { inner: {"ARROW:extension:name": "example.string"} } AS value
            Filter: string_with_extension.value = Utf8("1") FieldMetadata { inner: {"ARROW:extension:name": "example.string"} }
              TableScan: string_with_extension
        "#
    );
}

#[test]
fn test_limit_offset_parameters_reject_type_conflicts() {
    let plan =
        logical_plan("SELECT $1 + CAST(1 AS INT) AS a, $1 + CAST(1 AS DOUBLE) AS b LIMIT $1")
            .unwrap();
    let error = plan.get_parameter_fields().expect_err("conflicting parameter types must fail");
    assert_contains!(error.to_string(), "Conflicting types for id $1");
}

#[test]
fn test_prepare_statement_unknown_list_param() {
    let sql = "SELECT id from person where id = $2";
    let plan = logical_plan(sql).unwrap();
    let param_values = ParamValues::List(vec![]);
    let err = plan.replace_params_with_values(&param_values).unwrap_err();
    assert_contains!(
        err.to_string(),
        "Error during planning: No value found for placeholder with id $2"
    );
}

#[test]
fn test_prepare_statement_unknown_hash_param() {
    let sql = "SELECT id from person where id = $bar";
    let plan = logical_plan(sql).unwrap();
    let param_values = ParamValues::Map(<HashMap<_, _>>::default());
    let err = plan.replace_params_with_values(&param_values).unwrap_err();
    assert_contains!(
        err.to_string(),
        "Error during planning: No value found for placeholder with name $bar"
    );
}

#[test]
fn test_prepare_statement_bad_list_idx() {
    let sql = "SELECT id from person where id = $foo";
    let plan = logical_plan(sql).unwrap();
    let param_values = ParamValues::List(vec![]);

    let err = plan.replace_params_with_values(&param_values).unwrap_err();
    assert_contains!(
        err.to_string(),
        "Error during planning: Failed to parse placeholder id: invalid digit found in string"
    );
}
