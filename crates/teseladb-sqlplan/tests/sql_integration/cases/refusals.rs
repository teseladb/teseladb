// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! What the planner refuses, each with the reason the original gives (025 T043, T212): clauses of a function call
//! it does not take, casts with a format, malformed escapes, time zones that are no expression it knows, and
//! the shapes of tuples, structs and subscripts it does not plan.

use crate::logical_plan;

/// Plans each statement and returns those whose error does not hold the expected text, with what came instead.
fn mismatches(cases: &[(&str, &str)]) -> Vec<String> {
    cases
        .iter()
        .filter_map(|(sql, expected)| match logical_plan(sql) {
            Ok(plan) => Some(format!("{sql}: planned\n{plan}")),
            Err(e) if e.to_string().contains(expected) => None,
            Err(e) => Some(format!("{sql}: {e}")),
        })
        .collect()
}

#[test]
fn clauses_a_function_call_does_not_take_are_refused_by_name() {
    let cases = [
        ("SELECT max(age) IGNORE NULLS FROM person", "NULLS are not permitted for max"),
        ("SELECT max(age ON OVERFLOW ERROR) FROM person", "ON OVERFLOW not supported"),
        ("SELECT max(age NULL ON NULL) FROM person", "JSON NULL clause not supported"),
    ];
    let wrong = mismatches(&cases);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn literals_and_intervals_the_planner_does_not_plan_are_refused_with_their_reason() {
    let cases = [
        ("SELECT [1, 2]", "Could not plan array literal"),
        ("SELECT N'abc'", "Unsupported Value"),
        ("SELECT B'01'", "Unsupported Value"),
        ("SELECT INTERVAL '1' DAY (2)", "leading_precision"),
        ("SELECT INTERVAL '1-2' YEAR TO MONTH", "last_field"),
        ("SELECT INTERVAL age DAY FROM person", "Unsupported interval argument"),
        ("SELECT INTERVAL NOT 1 DAY", "Unsupported SQL unary operator in interval"),
    ];
    let wrong = mismatches(&cases);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn intervals_written_with_a_sign_and_dollar_quoted_texts_are_planned() {
    for sql in [
        "SELECT INTERVAL -'1 day'",
        "SELECT INTERVAL - 1 DAY",
        "SELECT INTERVAL + 1 DAY",
        "SELECT $$dollar quoted$$",
    ] {
        let plan = logical_plan(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        assert!(!plan.schema().fields().is_empty(), "{sql}");
    }
    let plan = logical_plan("SELECT $$dollar quoted$$").expect("planned");
    assert!(plan.to_string().contains("Utf8(\"dollar quoted\")"), "{plan}");
}

#[test]
fn expressions_the_planner_does_not_plan_are_refused_with_their_reason() {
    let cases = [
        ("SELECT CAST(age AS VARCHAR FORMAT 'x') FROM person", "CAST with format is not supported"),
        (
            "SELECT TRY_CAST(age AS VARCHAR FORMAT 'x') FROM person",
            "CAST with format is not supported",
        ),
        ("SELECT first_name LIKE 'a' ESCAPE 'ab' FROM person", "Invalid escape character in LIKE"),
        (
            "SELECT first_name SIMILAR TO 'a' ESCAPE 'ab' FROM person",
            "Invalid escape character in SIMILAR TO",
        ),
        ("SELECT first_name LIKE ANY ('a', 'b') FROM person", "ANY in LIKE expression"),
        ("SELECT birth_date AT TIME ZONE age FROM person", "Unsupported ast node in sqltorel"),
        (
            "SELECT (age + 1, 2) FROM person",
            "Only identifiers and literals are supported in tuples",
        ),
        ("SELECT STRUCT<a INT>(1) FROM person", "Struct fields are not supported yet"),
    ];
    let wrong = mismatches(&cases);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
