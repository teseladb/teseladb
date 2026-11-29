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

#[macro_use]
mod test_utils;

use teseladb_sqlparse::tokenizer::Span;
use test_utils::*;

use teseladb_sqlparse::ast::*;
use teseladb_sqlparse::dialect::Dialect;

#[test]
fn test_double_quotes_over_db_schema_table_name() {
    let select =
        dialect().verified_only_select("SELECT \"col1\" FROM \"test_schema\".\"test_table\"");
    assert_eq!(
        select.projection[0],
        SelectItem::UnnamedExpr(Expr::Identifier(Ident {
            value: "col1".to_string(),
            quote_style: Some('"'),
            span: Span::empty(),
        })),
    );
    assert_eq!(
        select.from[0],
        TableWithJoins {
            relation: table_from_name(ObjectName::from(vec![
                Ident {
                    value: "test_schema".to_string(),
                    quote_style: Some('"'),
                    span: Span::empty(),
                },
                Ident {
                    value: "test_table".to_string(),
                    quote_style: Some('"'),
                    span: Span::empty(),
                }
            ])),
            joins: vec![],
        }
    );
}

fn dialect() -> TestedDialects {
    TestedDialects::new(vec![Dialect])
}

fn dialects() -> TestedDialects {
    TestedDialects::new(vec![Dialect])
}

#[test]
fn test_sharp() {
    let sql = "SELECT #_of_values";
    let select = dialect().verified_only_select(sql);
    assert_eq!(
        SelectItem::UnnamedExpr(Expr::Identifier(Ident::new("#_of_values"))),
        select.projection[0]
    );
}

#[test]
fn test_parse_select_numbered_columns() {
    // An alias starting with a number
    dialects().verified_stmt(r#"SELECT 1 AS "1" FROM a"#);
    dialects().verified_stmt(r#"SELECT 1 AS "1abc" FROM a"#);
}

#[test]
fn parse_extract_single_quotes() {
    let sql = "SELECT EXTRACT('month' FROM my_timestamp) FROM my_table";
    dialect().verified_stmt(sql);
}

#[test]
fn test_null_treatment_inside_and_outside_window_function() {
    dialect().verified_stmt("SELECT FIRST_VALUE(1 IGNORE NULLS) OVER () FROM (SELECT 1) t");
    dialect().verified_stmt("SELECT FIRST_VALUE(1) IGNORE NULLS OVER () FROM (SELECT 1) t");
}
