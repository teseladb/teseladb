// Licensed to the Apache Software Foundation (ASF) under one
// or more contributor license agreements.  See the NOTICE file
// distributed with this work for additional information
// regarding copyright ownership.  The ASF licenses this file
// to you under the Apache License, Version 2.0 (the
// "License"); you may not use this file except in compliance
// with the License.  You may obtain a copy of the License at
//
//   http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing,
// software distributed under the License is distributed on an
// "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
// KIND, either express or implied.  See the License for the
// specific language governing permissions and limitations
// under the License.

//! Tests of the analyser on syntax beyond the standard one that it reads.

#![warn(clippy::all)]

use teseladb_sqlparse::ast::*;
use teseladb_sqlparse::dialect::Dialect;
use test_utils::*;

#[macro_use]
mod test_utils;

fn dialect() -> TestedDialects {
    TestedDialects::new(vec![Dialect])
}

// --------------------------------
// CREATE TABLE USING
// --------------------------------

// --------------------------------
// INSERT INTO
// --------------------------------

// --------------------------------
// Lambda expressions
// --------------------------------

#[test]
fn test_lambda_single_param() {
    dialect().verified_stmt("SELECT filter(arr, x -> x > 2) FROM t");
}

#[test]
fn test_lambda_two_params() {
    dialect().verified_stmt("SELECT filter(arr, (x, i) -> i > 0) FROM t");
}

#[test]
fn test_lambda_transform() {
    dialect().verified_stmt("SELECT transform(arr, x -> x * 2) FROM t");
}

/// The lambda argument of `f(arr, <lambda>)`.
fn lambda_argument(sql: &str) -> LambdaFunction {
    let call = match dialect().verified_expr(sql) {
        Expr::Function(call) => call,
        other => panic!("{sql} is no function call: {other:?}"),
    };
    let FunctionArguments::List(list) = call.args else {
        panic!("{sql} has no list of arguments");
    };
    match list.args.into_iter().nth(1) {
        Some(FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Lambda(lambda)))) => lambda,
        other => panic!("the second argument of {sql} is no lambda: {other:?}"),
    }
}

#[test]
fn a_word_and_an_arrow_in_an_argument_start_a_lambda_whose_body_is_the_whole_expression() {
    let lambda = lambda_argument("f(arr, x -> x > 2)");
    assert_eq!(
        lambda.params,
        OneOrManyWithParens::One(LambdaFunctionParameter {
            name: Ident::new("x"),
            data_type: None
        })
    );
    assert!(matches!(*lambda.body, Expr::BinaryOp { op: BinaryOperator::Gt, .. }));
}

#[test]
fn parenthesized_parameters_make_a_lambda_of_several_parameters() {
    let lambda = lambda_argument("f(arr, (x, i) -> i > 0)");
    let names: Vec<&str> = lambda.params.iter().map(|p| p.name.value.as_str()).collect();
    assert_eq!(names, ["x", "i"]);
    assert!(matches!(lambda.params, OneOrManyWithParens::Many(_)));
}

#[test]
fn a_typed_parameter_keeps_its_type() {
    let lambda = lambda_argument("f(arr, x INT -> x + 1)");
    assert_eq!(lambda.params[0].data_type, Some(DataType::Int(None)));
}

#[test]
fn a_parenthesized_argument_that_is_no_lambda_stays_an_expression() {
    dialect().verified_expr("f(arr, (x))");
    dialect().verified_expr("f(arr, (x, i))");
    dialect().verified_expr("f(arr, (x + 1) * 2)");
}

#[test]
fn nested_lambdas_parse_inside_the_body_of_a_lambda() {
    let lambda = lambda_argument("f(arr, a -> g(a, b -> b * 2))");
    let Expr::Function(inner) = *lambda.body else { panic!("the body is no call") };
    let FunctionArguments::List(list) = inner.args else { panic!("no list of arguments") };
    assert!(matches!(&list.args[1], FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Lambda(_)))));
}

#[test]
fn the_body_of_a_lambda_may_start_another_lambda() {
    let lambda = lambda_argument("f(arr, v -> w -> w + 1)");
    let Expr::Lambda(inner) = *lambda.body else { panic!("the body is no lambda") };
    assert_eq!(inner.params[0].name, Ident::new("w"));
    assert!(matches!(*inner.body, Expr::BinaryOp { op: BinaryOperator::Plus, .. }));
}

#[test]
fn a_lambda_without_parameters_is_an_error_of_the_expression_it_falls_back_to() {
    let error = teseladb_sqlparse::parser::Parser::parse_sql(
        &Dialect,
        "SELECT array_transform([1], () -> 1)",
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "sql parser error: Expected: an expression, found: ) at Line: 1, Column: 30"
    );
}

#[test]
fn a_chain_of_lambdas_deeper_than_the_limit_is_refused_without_recursing_without_end() {
    let chain: String = (0..5_000).map(|i| format!("p{i} -> ")).collect();
    let sql = format!("SELECT f(arr, {chain}1)");
    let error = teseladb_sqlparse::parser::Parser::parse_sql(&Dialect, &sql).unwrap_err();
    assert_eq!(error, teseladb_sqlparse::parser::ParserError::RecursionLimitExceeded);
}

#[test]
fn outside_a_function_argument_the_arrow_is_still_the_json_operator() {
    assert!(matches!(
        dialect().verified_expr("a -> 'k'"),
        Expr::BinaryOp { op: BinaryOperator::Arrow, .. }
    ));
}

// --------------------------------
// DIV integer division
// --------------------------------

// --------------------------------
// Struct support
// --------------------------------

#[test]
fn test_named_struct() {
    dialect().verified_stmt("SELECT named_struct('x', a, 'y', b, 'z', c) FROM t");
}

#[test]
fn test_struct_function() {
    // Parses as a STRUCT literal; round-trips with uppercase STRUCT keyword
    dialect()
        .one_statement_parses_to("SELECT struct(a, b, c) FROM t", "SELECT STRUCT(a, b, c) FROM t");
}

// --------------------------------
// Aggregate FILTER
// --------------------------------

#[test]
fn test_aggregate_filter() {
    dialect().verified_stmt(
        "SELECT COUNT(*) FILTER (WHERE i > 0), SUM(val) FILTER (WHERE val IS NOT NULL) FROM t",
    );
}

#[test]
fn test_aggregate_filter_with_group_by() {
    dialect().verified_stmt(
        "SELECT grp, SUM(i) FILTER (WHERE flag = true) FROM t GROUP BY grp ORDER BY grp",
    );
}

// --------------------------------
// Window functions with IGNORE NULLS
// --------------------------------

#[test]
fn test_lag_ignore_nulls() {
    dialect().verified_stmt("SELECT LAG(val) IGNORE NULLS OVER (ORDER BY id) AS lag_val FROM t");
}

#[test]
fn test_lead_ignore_nulls() {
    dialect().verified_stmt(
        "SELECT LEAD(val) IGNORE NULLS OVER (PARTITION BY grp ORDER BY id) AS lead_val FROM t",
    );
}

#[test]
fn test_lag_with_offset_and_default() {
    dialect().verified_stmt("SELECT LAG(val, 2, -1) OVER (ORDER BY id) AS lag_val FROM t");
}

// --------------------------------
// CASE WHEN
// --------------------------------

#[test]
fn test_case_when() {
    dialect().verified_stmt(
        "SELECT CASE WHEN i = 1 THEN 'one' WHEN i = 2 THEN 'two' ELSE 'other' END FROM t",
    );
}

#[test]
fn test_case_value() {
    dialect().verified_stmt("SELECT CASE i WHEN 1 THEN 'one' WHEN 2 THEN 'two' END FROM t");
}

// --------------------------------
// CAST expressions
// --------------------------------

#[test]
fn test_cast_basic_types() {
    // cast() lower-case round-trips as CAST() upper-case
    dialect().one_statement_parses_to(
        "SELECT cast(i AS BIGINT), cast(i AS DOUBLE), cast(i AS STRING) FROM t",
        "SELECT CAST(i AS BIGINT), CAST(i AS DOUBLE), CAST(i AS STRING) FROM t",
    );
}

#[test]
fn test_cast_to_timestamp() {
    dialect().one_statement_parses_to(
        "SELECT cast('2020-01-01' AS TIMESTAMP)",
        "SELECT CAST('2020-01-01' AS TIMESTAMP)",
    );
    dialect().one_statement_parses_to(
        "SELECT cast('2020-01-01T12:34:56' AS TIMESTAMP)",
        "SELECT CAST('2020-01-01T12:34:56' AS TIMESTAMP)",
    );
}

#[test]
fn test_cast_special_float_values() {
    dialect().one_statement_parses_to(
        "SELECT cast('NaN' AS FLOAT), cast('Infinity' AS DOUBLE)",
        "SELECT CAST('NaN' AS FLOAT), CAST('Infinity' AS DOUBLE)",
    );
}

// --------------------------------
// Aggregate functions
// --------------------------------

#[test]
fn test_count_aggregate() {
    dialect().verified_stmt("SELECT count(*), count(i), count(s) FROM t");
    dialect().verified_stmt("SELECT grp, count(*), count(i) FROM t GROUP BY grp ORDER BY grp");
}

#[test]
fn test_sum_avg() {
    dialect().verified_stmt("SELECT avg(i), avg(l), avg(f), avg(d) FROM t");
}

#[test]
fn test_bit_aggregates() {
    dialect().verified_stmt("SELECT bit_and(i), bit_or(i), bit_xor(i) FROM t");
}

// --------------------------------
// Arithmetic
// --------------------------------

#[test]
fn test_arithmetic_operators() {
    dialect().verified_stmt("SELECT a + b, a - b, a * b, a / b, a % b FROM t");
}

#[test]
fn test_unary_negative() {
    dialect().verified_stmt("SELECT negative(col1), -(col1) FROM t");
}

// --------------------------------
// String operations
// --------------------------------

#[test]
fn test_like_pattern() {
    dialect().verified_stmt("SELECT s FROM t WHERE s LIKE 'foo%'");
}

#[test]
fn test_substring() {
    dialect().one_statement_parses_to(
        "SELECT substring(s, 1, 3) FROM t",
        "SELECT SUBSTRING(s, 1, 3) FROM t",
    );
}

#[test]
fn test_pipe_operator() {
    dialect().verified_stmt("SELECT * FROM t |> WHERE x > 1 |> SELECT x AS y |> ORDER BY y");
}
