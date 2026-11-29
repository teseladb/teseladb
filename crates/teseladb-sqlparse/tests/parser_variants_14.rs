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

//! Test SQL syntax, specific to [teseladb_sqlparse::dialect::Dialect].

use teseladb_sqlparse::dialect::Dialect;
use test_utils::TestedDialects;

mod test_utils;

fn dialects() -> TestedDialects {
    TestedDialects::new(vec![Dialect])
}

#[test]
fn parse_create_table_multiset() {
    dialects().verified_stmt("CREATE MULTISET TABLE foo (id INT)");
    dialects().verified_stmt("CREATE SET TABLE foo (id INT)");
}

#[test]
fn parse_create_table_volatile() {
    dialects().verified_stmt("CREATE VOLATILE TABLE foo (id INT)");
    dialects().verified_stmt("CREATE MULTISET VOLATILE TABLE foo (id INT)");
}

#[test]
fn parse_create_table_as_with_data() {
    dialects().verified_stmt("CREATE TABLE foo AS (SELECT 1 AS a) WITH DATA");
    dialects().verified_stmt("CREATE TABLE foo AS (SELECT 1 AS a) WITH NO DATA");
    dialects().verified_stmt("CREATE TABLE foo AS (SELECT 1 AS a) WITH DATA AND STATISTICS");
    dialects().verified_stmt("CREATE TABLE foo AS (SELECT 1 AS a) WITH DATA AND NO STATISTICS");
    dialects().verified_stmt("CREATE TABLE foo AS (SELECT 1 AS a) WITH NO DATA AND STATISTICS");
    dialects().verified_stmt("CREATE TABLE foo AS (SELECT 1 AS a) WITH NO DATA AND NO STATISTICS");
}
