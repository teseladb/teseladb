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

#[test]
fn test_insert_values() {
    dialect().verified_stmt(
        "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c'), (NULL, 'd'), (1, NULL), (NULL, NULL)",
    );
}

#[test]
fn test_insert_values_multiline() {
    // Multi-line whitespace is normalized to single-line on round-trip
    dialect().one_statement_parses_to(
        "INSERT INTO t VALUES\n  (1, 10, 'a'),\n  (2, 20, 'a'),\n  (3, 30, 'b')",
        "INSERT INTO t VALUES (1, 10, 'a'), (2, 20, 'a'), (3, 30, 'b')",
    );
}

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
