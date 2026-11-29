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

#![warn(clippy::all)]
//! The parser based on the generic dialect is also tested (on the inputs it can handle).

#[macro_use]
mod test_utils;

use test_utils::*;

use teseladb_sqlparse::ast::*;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::ParserOptions;

#[test]
fn double_equality_operator() {
    let input = "SELECT a==b FROM t";
    let expected = "SELECT a = b FROM t";
    let _ = dialects().one_statement_parses_to(input, expected);
}

#[test]
fn parse_single_quoted_identified() {
    dialect().verified_only_select("SELECT 't'.*, t.'x' FROM 't'");
    // TODO: add support for select 't'.x
}

#[test]
fn parse_substring() {
    // Supports the SUBSTRING function since v3.34, but does not support the SQL standard
    // SUBSTRING(expr FROM start FOR length) syntax.
    dialect().verified_only_select("SELECT SUBSTRING('FILEDB', 3, 4)");
    dialect().verified_only_select("SELECT SUBSTR('FILEDB', 3, 4)");
    dialect().verified_only_select("SELECT SUBSTRING('FILEDB', 3)");
    dialect().verified_only_select("SELECT SUBSTR('FILEDB', 3)");
}

#[test]
fn parse_window_function_with_filter() {
    for func_name in ["row_number", "rank", "max", "count", "user_defined_function"] {
        let sql = format!("SELECT {func_name}(x) FILTER (WHERE y) OVER () FROM t");
        let select = dialect().verified_only_select(&sql);
        assert_eq!(select.to_string(), sql);
        assert_eq!(
            select.projection,
            vec![SelectItem::UnnamedExpr(Expr::Function(Function {
                name: ObjectName::from(vec![Ident::new(func_name)]),
                uses_odbc_syntax: false,
                parameters: FunctionArguments::None,
                args: FunctionArguments::List(FunctionArgumentList {
                    duplicate_treatment: None,
                    args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(Expr::Identifier(
                        Ident::new("x")
                    )))],
                    clauses: vec![],
                }),
                null_treatment: None,
                over: Some(WindowType::WindowSpec(WindowSpec {
                    window_name: None,
                    partition_by: vec![],
                    order_by: vec![],
                    window_frame: None,
                })),
                filter: Some(Box::new(Expr::Identifier(Ident::new("y")))),
                within_group: vec![],
            }))]
        );
    }
}

#[test]
fn invalid_empty_list() {
    let sql = "SELECT * FROM t1 WHERE a IN (,,)";
    let with_trailing_commas =
        dialect_with_options(ParserOptions::new().with_trailing_commas(true));
    assert_eq!(
        "sql parser error: Expected: an expression, found: ,",
        with_trailing_commas.parse_sql_statements(sql).unwrap_err().to_string()
    );
}

#[test]
fn parse_start_transaction_with_modifier() {
    dialects().verified_stmt("BEGIN DEFERRED TRANSACTION");
    dialects().verified_stmt("BEGIN IMMEDIATE TRANSACTION");
    dialects().verified_stmt("BEGIN EXCLUSIVE TRANSACTION");
    dialects().verified_stmt("BEGIN DEFERRED");
    dialects().verified_stmt("BEGIN IMMEDIATE");
    dialects().verified_stmt("BEGIN EXCLUSIVE");
}

fn dialect() -> TestedDialects {
    TestedDialects::new(vec![Dialect])
}

fn dialect_with_options(options: ParserOptions) -> TestedDialects {
    TestedDialects::new_with_options(vec![Dialect], options)
}

fn dialects() -> TestedDialects {
    TestedDialects::new(vec![Dialect])
}
