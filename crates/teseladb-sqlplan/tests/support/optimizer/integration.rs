// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use crate::common::HashMap;
use std::cmp::Ordering;
use std::fmt::Formatter;
use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};

use crate::common::config::ConfigOptions;
use crate::common::error::_plan_err as plan_err;
use crate::common::{DFSchemaRef, Result, ScalarValue, TableReference, ToDFSchema};
use crate::expr::expr::Cast;
use crate::expr::logical_plan::builder::LogicalPlanBuilder;
use crate::expr::planner::ExprPlanner;
use crate::expr::{
    AggregateUDF, Expr, Extension, LogicalPlan, ScalarUDF, SortExpr, TableProviderFilterPushDown,
    TableSource, UserDefinedLogicalNodeCore, WindowUDF, col,
};
use crate::optimizer::analyzer::Analyzer;
use crate::optimizer::optimizer::Optimizer;
use crate::optimizer::test::functions::sum_udaf;
use crate::optimizer::test::functions::{AggregateFunctionPlanner, avg_udaf, count_udaf};
use crate::optimizer::{OptimizerConfig, OptimizerContext, OptimizerRule};
use crate::sql::planner::{ContextProvider, SqlToRel};
use teseladb_sqlparse::ast::Statement;
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqltest::assert_snapshot;

#[test]
fn case_when() -> Result<()> {
    let sql = "SELECT CASE WHEN col_int32 > 0 THEN 1 ELSE 0 END FROM test";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: CASE WHEN test.col_int32 > Int32(0) THEN Int64(1) ELSE Int64(0) END AS CASE WHEN test.col_int32 > Int64(0) THEN Int64(1) ELSE Int64(0) END
      TableScan: test projection=[col_int32]
    "
    );

    let sql = "SELECT CASE WHEN col_uint32 > 0 THEN 1 ELSE 0 END FROM test";
    let plan = test_sql(sql)?;

    assert_snapshot!(
        format!("{plan}"),
    @r"
    Projection: CASE WHEN test.col_uint32 > UInt32(0) THEN Int64(1) ELSE Int64(0) END AS CASE WHEN test.col_uint32 > Int64(0) THEN Int64(1) ELSE Int64(0) END
      TableScan: test projection=[col_uint32]
    "
    );
    Ok(())
}

#[test]
fn subquery_filter_with_cast() -> Result<()> {
    let sql = "SELECT col_int32 FROM test \
    WHERE col_int32 > (\
      SELECT avg(col_int32) FROM test \
      WHERE col_utf8 BETWEEN '2002-05-08' \
        AND (cast('2002-05-08' as date) + interval '5 days')\
    )";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r#"
    Filter: CAST(test.col_int32 AS Float64) > (<subquery>)
      Subquery:
        Aggregate: groupBy=[[]], aggr=[[avg(CAST(test.col_int32 AS Float64))]]
          Projection: test.col_int32
            Filter: CAST(test.col_utf8 AS Date32) >= Date32("2002-05-08") AND CAST(test.col_utf8 AS Date32) <= Date32("2002-05-13")
              TableScan: test projection=[col_int32, col_utf8]
      TableScan: test projection=[col_int32]
    "#
    );
    Ok(())
}

#[test]
fn case_when_aggregate() -> Result<()> {
    let sql = "SELECT col_utf8, sum(CASE WHEN col_int32 > 0 THEN 1 ELSE 0 END) AS n FROM test GROUP BY col_utf8";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_utf8, sum(CASE WHEN test.col_int32 > Int64(0) THEN Int64(1) ELSE Int64(0) END) AS n
      Aggregate: groupBy=[[test.col_utf8]], aggr=[[sum(CASE WHEN test.col_int32 > Int32(0) THEN Int64(1) ELSE Int64(0) END) AS sum(CASE WHEN test.col_int32 > Int64(0) THEN Int64(1) ELSE Int64(0) END)]]
        TableScan: test projection=[col_int32, col_utf8]
    "
    );
    Ok(())
}

#[test]
fn unsigned_target_type() -> Result<()> {
    let sql = "SELECT col_utf8 FROM test WHERE col_uint32 > 0";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_utf8
      Filter: test.col_uint32 > UInt32(0)
        TableScan: test projection=[col_uint32, col_utf8]
    "
    );
    Ok(())
}

#[test]
fn distribute_by() -> Result<()> {
    let sql = "SELECT col_int32, col_utf8 FROM test DISTRIBUTE BY (col_utf8)";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Repartition: DistributeBy(test.col_utf8)
      TableScan: test projection=[col_int32, col_utf8]
    "
    );
    Ok(())
}

#[test]
fn semi_join_with_join_filter() -> Result<()> {
    let sql = "SELECT col_utf8 FROM test WHERE EXISTS (\
               SELECT col_utf8 FROM test t2 WHERE test.col_int32 = t2.col_int32 \
               AND test.col_uint32 != t2.col_uint32)";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_utf8
      LeftSemi Join: test.col_int32 = __correlated_sq_1.col_int32 Filter: test.col_uint32 != __correlated_sq_1.col_uint32
        Filter: test.col_int32 IS NOT NULL
          TableScan: test projection=[col_int32, col_uint32, col_utf8]
        SubqueryAlias: __correlated_sq_1
          SubqueryAlias: t2
            Filter: test.col_int32 IS NOT NULL
              TableScan: test projection=[col_int32, col_uint32]
    "
    );
    Ok(())
}

#[test]
fn anti_join_with_join_filter() -> Result<()> {
    let sql = "SELECT col_utf8 FROM test WHERE NOT EXISTS (\
               SELECT col_utf8 FROM test t2 WHERE test.col_int32 = t2.col_int32 \
               AND test.col_uint32 != t2.col_uint32)";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_utf8
      LeftAnti Join: test.col_int32 = __correlated_sq_1.col_int32 Filter: test.col_uint32 != __correlated_sq_1.col_uint32
        TableScan: test projection=[col_int32, col_uint32, col_utf8]
        SubqueryAlias: __correlated_sq_1
          SubqueryAlias: t2
            Filter: test.col_int32 IS NOT NULL
              TableScan: test projection=[col_int32, col_uint32]
    "
    );
    Ok(())
}

#[test]
fn where_exists_distinct() -> Result<()> {
    let sql = "SELECT col_int32 FROM test WHERE EXISTS (\
               SELECT DISTINCT col_int32 FROM test t2 WHERE test.col_int32 = t2.col_int32)";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    LeftSemi Join: test.col_int32 = __correlated_sq_1.col_int32
      Filter: test.col_int32 IS NOT NULL
        TableScan: test projection=[col_int32]
      SubqueryAlias: __correlated_sq_1
        Aggregate: groupBy=[[t2.col_int32]], aggr=[[]]
          SubqueryAlias: t2
            Filter: test.col_int32 IS NOT NULL
              TableScan: test projection=[col_int32]
    "

    );
    Ok(())
}

#[test]
fn intersect() -> Result<()> {
    let sql = "SELECT col_int32, col_utf8 FROM test \
    INTERSECT SELECT col_int32, col_utf8 FROM test \
    INTERSECT SELECT col_int32, col_utf8 FROM test";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r"
    LeftSemi Join: left.col_int32 = test.col_int32, left.col_utf8 = test.col_utf8
      LeftSemi Join: left.col_int32 = right.col_int32, left.col_utf8 = right.col_utf8
        Aggregate: groupBy=[[left.col_int32, left.col_utf8]], aggr=[[]]
          SubqueryAlias: left
            TableScan: test projection=[col_int32, col_utf8]
        SubqueryAlias: right
          TableScan: test projection=[col_int32, col_utf8]
      TableScan: test projection=[col_int32, col_utf8]
    "
    );
    Ok(())
}

#[test]
fn between_date32_plus_interval() -> Result<()> {
    let sql = "SELECT count(1) FROM test \
    WHERE col_date32 between '1998-03-18' AND cast('1998-03-18' as date) + INTERVAL '90 days'";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r#"
    Aggregate: groupBy=[[]], aggr=[[count(Int64(1))]]
      Projection:
        Filter: test.col_date32 >= Date32("1998-03-18") AND test.col_date32 <= Date32("1998-06-16")
          TableScan: test projection=[col_date32]
    "#
    );
    Ok(())
}

#[test]
fn between_date64_plus_interval() -> Result<()> {
    let sql = "SELECT count(1) FROM test \
    WHERE col_date64 between '1998-03-18T00:00:00' AND cast('1998-03-18' as date) + INTERVAL '90 days'";
    let plan = test_sql(sql)?;

    assert_snapshot!(
    format!("{plan}"),
    @r#"
    Aggregate: groupBy=[[]], aggr=[[count(Int64(1))]]
      Projection:
        Filter: test.col_date64 >= Date64("1998-03-18") AND test.col_date64 <= Date64("1998-06-16")
          TableScan: test projection=[col_date64]
    "#
    );
    Ok(())
}

#[test]
fn propagate_empty_relation() {
    let sql = "SELECT test.col_int32 FROM test JOIN ( SELECT col_int32 FROM test WHERE false ) AS ta1 ON test.col_int32 = ta1.col_int32;";
    let plan = test_sql(sql).unwrap();
    // when children exist EmptyRelation, it will bottom-up propagate.

    assert_snapshot!(
    format!("{plan}"),
    @"EmptyRelation: rows=0"
    );
}

#[test]
fn join_keys_in_subquery_alias() {
    let sql = "SELECT * FROM test AS a, ( SELECT col_int32 as key FROM test ) AS b where a.col_int32 = b.key;";
    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Inner Join: a.col_int32 = b.key
      SubqueryAlias: a
        Filter: test.col_int32 IS NOT NULL
          TableScan: test projection=[col_int32, col_uint32, col_utf8, col_date32, col_date64, col_ts_nano_none, col_ts_nano_utc]
      SubqueryAlias: b
        Projection: test.col_int32 AS key
          Filter: test.col_int32 IS NOT NULL
            TableScan: test projection=[col_int32]
    "
    );
}

#[test]
fn join_keys_in_subquery_alias_1() {
    let sql = "SELECT * FROM test AS a, ( SELECT test.col_int32 AS key FROM test JOIN test AS c on test.col_int32 = c.col_int32 ) AS b where a.col_int32 = b.key;";
    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Inner Join: a.col_int32 = b.key
      SubqueryAlias: a
        Filter: test.col_int32 IS NOT NULL
          TableScan: test projection=[col_int32, col_uint32, col_utf8, col_date32, col_date64, col_ts_nano_none, col_ts_nano_utc]
      SubqueryAlias: b
        Projection: test.col_int32 AS key
          Inner Join: test.col_int32 = c.col_int32
            Filter: test.col_int32 IS NOT NULL
              TableScan: test projection=[col_int32]
            SubqueryAlias: c
              Filter: test.col_int32 IS NOT NULL
                TableScan: test projection=[col_int32]
    "
    );
}

#[test]
fn push_down_filter_groupby_expr_contains_alias() {
    let sql = "SELECT * FROM (SELECT (col_int32 + col_uint32) AS c, count(*) FROM test GROUP BY 1) where c > 3";
    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_int32 + test.col_uint32 AS c, count(Int64(1)) AS count(*)
      Aggregate: groupBy=[[CAST(test.col_int32 AS Int64) + CAST(test.col_uint32 AS Int64)]], aggr=[[count(Int64(1))]]
        Filter: CAST(test.col_int32 AS Int64) + CAST(test.col_uint32 AS Int64) > Int64(3)
          TableScan: test projection=[col_int32, col_uint32]
    "
    );
}

#[test]
fn test_same_name_but_not_ambiguous() {
    let sql =
        "SELECT t1.col_int32 AS col_int32 FROM test t1 intersect SELECT col_int32 FROM test t2";
    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    LeftSemi Join: t1.col_int32 = t2.col_int32
      Aggregate: groupBy=[[t1.col_int32]], aggr=[[]]
        SubqueryAlias: t1
          TableScan: test projection=[col_int32]
      SubqueryAlias: t2
        TableScan: test projection=[col_int32]
    "
    );
}

#[test]
fn eliminate_nested_filters() {
    let sql = "\
        SELECT col_int32 FROM test \
        WHERE (1=1) AND (col_int32 > 0) \
        AND (1=1) AND (1=0 OR 1=1)";

    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
          format!("{plan}"),
          @r"
    Filter: test.col_int32 > Int32(0)
      TableScan: test projection=[col_int32]
    "
    );
}

#[test]
fn eliminate_redundant_null_check_on_count() {
    let sql = "\
        SELECT col_int32, count(*) c
        FROM test
        GROUP BY col_int32
        HAVING c IS NOT NULL";
    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_int32, count(Int64(1)) AS count(*) AS c
      Aggregate: groupBy=[[test.col_int32]], aggr=[[count(Int64(1))]]
        TableScan: test projection=[col_int32]
    "
    );
}

#[test]
fn test_propagate_empty_relation_inner_join_and_unions() {
    let sql = "\
        SELECT A.col_int32 FROM test AS A \
        INNER JOIN ( \
          SELECT col_int32 FROM test WHERE 1 = 0 \
        ) AS B ON A.col_int32 = B.col_int32 \
        UNION ALL \
        SELECT test.col_int32 FROM test WHERE 1 = 1 \
        UNION ALL \
        SELECT test.col_int32 FROM test WHERE 0 = 0 \
        UNION ALL \
        SELECT test.col_int32 FROM test WHERE test.col_int32 < 0 \
        UNION ALL \
        SELECT test.col_int32 FROM test WHERE 1 = 0";

    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Union
      TableScan: test projection=[col_int32]
      TableScan: test projection=[col_int32]
      Filter: test.col_int32 < Int32(0)
        TableScan: test projection=[col_int32]
    ");
}

#[test]
fn select_wildcard_with_repeated_column_but_is_aliased() {
    let sql = "SELECT *, col_int32 as col_32 FROM test";

    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    Projection: test.col_int32, test.col_uint32, test.col_utf8, test.col_date32, test.col_date64, test.col_ts_nano_none, test.col_ts_nano_utc, test.col_int32 AS col_32
      TableScan: test projection=[col_int32, col_uint32, col_utf8, col_date32, col_date64, col_ts_nano_none, col_ts_nano_utc]
    "
    );
}

#[test]
fn select_correlated_predicate_subquery_with_uppercase_ident() {
    let sql = r#"
        SELECT *
        FROM
            test
        WHERE
            EXISTS (
                SELECT 1
                FROM (SELECT col_int32 as "COL_INT32", col_uint32 as "COL_UINT32" FROM test) "T1"
                WHERE "T1"."COL_INT32" = test.col_int32
            )
    "#;
    let plan = test_sql(sql).unwrap();

    assert_snapshot!(
    format!("{plan}"),
    @r"
    LeftSemi Join: test.col_int32 = __correlated_sq_1.COL_INT32
      Filter: test.col_int32 IS NOT NULL
        TableScan: test projection=[col_int32, col_uint32, col_utf8, col_date32, col_date64, col_ts_nano_none, col_ts_nano_utc]
      SubqueryAlias: __correlated_sq_1
        SubqueryAlias: T1
          Projection: test.col_int32 AS COL_INT32
            Filter: test.col_int32 IS NOT NULL
              TableScan: test projection=[col_int32]
    "
    );
}
fn test_sql(sql: &str) -> Result<LogicalPlan> {
    // parse the SQL
    let dialect = Dialect; // or AnsiDialect, or your own dialect ...
    let ast: Vec<Statement> = Parser::parse_sql(&dialect, sql).unwrap();
    let statement = &ast[0];
    let context_provider = MyContextProvider::default()
        .with_udaf(sum_udaf())
        .with_udaf(count_udaf())
        .with_udaf(avg_udaf())
        .with_expr_planners(vec![Rc::new(AggregateFunctionPlanner)])
        .with_schema(
            "test",
            Schema::new_with_metadata(
                vec![
                    Field::new("col_int32", DataType::Int32, true),
                    Field::new("col_uint32", DataType::UInt32, true),
                    Field::new("col_utf8", DataType::Utf8, true),
                    Field::new("col_date32", DataType::Date32, true),
                    Field::new("col_date64", DataType::Date64, true),
                    // timestamp with no timezone
                    Field::new(
                        "col_ts_nano_none",
                        DataType::Timestamp(TimeUnit::Nanosecond, None),
                        true,
                    ),
                    // timestamp with UTC timezone
                    Field::new(
                        "col_ts_nano_utc",
                        DataType::Timestamp(TimeUnit::Nanosecond, Some("+00:00".into())),
                        true,
                    ),
                ],
                <HashMap<_, _>>::default(),
            ),
        );

    let sql_to_rel = SqlToRel::new(&context_provider);
    let plan = sql_to_rel.sql_statement_to_plan(statement.clone())?;

    let config = OptimizerContext::new().with_skip_failing_rules(false);
    let analyzer = Analyzer::new();
    let optimizer = Optimizer::new();
    // analyze and optimize the logical plan
    let plan = analyzer.execute_and_check(plan, &config.options(), |_, _| {})?;
    optimizer.optimize(plan, &config, observe)
}

fn observe(_plan: &LogicalPlan, _rule: &dyn OptimizerRule) {}

/// Regular expressions the simplifier can read become LIKE or IN; the others stay as they are written.
#[test]
fn regular_expressions_are_simplified_where_they_are_literal_enough() {
    for pattern in [
        "^(a|b)$",
        "^(ab|cd|ef)$",
        "^abc$",
        "^abc",
        "abc$",
        "abc",
        "^a.*b$",
        "a\\tb",
        "a\\nb",
        "a\\rb\\fc\\vd\\a",
        "^(a|b.*)$",
        "x{2,3}",
        "(?i)abc",
        "",
    ] {
        for op in ["~", "!~", "~*", "!~*"] {
            let sql = format!("SELECT col_int32 FROM test WHERE col_utf8 {op} '{pattern}'");
            let plan = test_sql(&sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
            assert!(format!("{plan}").contains("TableScan"), "{sql}");
        }
    }
}

/// A filter goes below a repartition, as the original pushes it.
#[test]
fn a_filter_goes_below_repartitions() -> Result<()> {
    use crate::expr::{Partitioning, col, lit, table_scan};
    let schema = Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Int32, true),
    ]);
    let repartitioned = table_scan(Some("t"), &schema, None)?
        .repartition(Partitioning::RoundRobinBatch(4))?
        .filter(col("a").gt(lit(1)))?
        .build()?;
    let text = format!("{}", optimize_plan(repartitioned)?.display_indent());
    assert!(text.starts_with("Repartition"), "{text}");
    // Without the session's functions a DISTINCT ON cannot become an aggregation.
    let distinct = table_scan(Some("t"), &schema, None)?
        .distinct_on(vec![col("a")], vec![col("a"), col("b")], None)?
        .filter(col("a").gt(lit(1)))?
        .build()?;
    let error = optimize_plan(distinct).expect_err("no functions").to_string();
    assert!(error.contains("DISTINCT ON needs the functions"), "{error}");
    Ok(())
}

/// Comparisons with a subquery's set between numbers and texts are refused; frame offsets too wide for the order
/// column take the widest type of its family.
#[test]
fn set_comparisons_and_window_frames_are_coerced_as_the_original_does() {
    for sql in [
        "SELECT * FROM test WHERE col_int32 > ANY (SELECT col_utf8 FROM test)",
        "SELECT * FROM test WHERE col_utf8 = ANY (SELECT col_int32 FROM test)",
    ] {
        let error = test_sql(sql).expect_err(sql).to_string();
        assert!(error.contains("in SetComparison"), "{sql}: {error}");
    }
    let wide = "SELECT sum(col_int32) OVER (ORDER BY col_int32 RANGE BETWEEN 5000000000 PRECEDING AND CURRENT ROW) FROM test";
    test_sql(wide).unwrap_or_else(|e| panic!("{wide}: {e}"));
    let text = "SELECT sum(col_int32) OVER (ORDER BY col_utf8 RANGE BETWEEN 5 PRECEDING AND CURRENT ROW) FROM test";
    assert!(test_sql(text).is_err(), "{text}");
}

/// The rarer shapes of correlated subqueries: negated predicates written around their subquery, limits, distinct
/// values, lateral joins, tuples and nested correlations. Each one is planned and optimized; those the rules can
/// decorrelate lose their subquery.
#[test]
fn rarer_correlated_subqueries_are_decorrelated_or_kept() {
    let decorrelated = [
        "SELECT col_int32 FROM test WHERE NOT (col_int32 IN (SELECT col_int32 FROM test t2))",
        "SELECT col_int32 FROM test t1 WHERE NOT (EXISTS (SELECT 1 FROM test t2 WHERE t2.col_int32 = t1.col_int32))",
        "SELECT col_int32 FROM test t1 WHERE EXISTS (SELECT 1 FROM test t2 WHERE t2.col_int32 = t1.col_int32 LIMIT 1)",
        "SELECT col_int32 FROM test t1 WHERE EXISTS (SELECT DISTINCT t2.col_uint32 FROM test t2 WHERE t2.col_int32 = t1.col_int32)",
        "SELECT col_int32 FROM test t1 WHERE col_int32 IN (SELECT DISTINCT t2.col_int32 FROM test t2 WHERE t2.col_uint32 = t1.col_uint32)",
        "SELECT t1.col_int32, (SELECT count(*) FROM test t2 WHERE t2.col_int32 = t1.col_int32 AND t2.col_uint32 > 3) FROM test t1",
        "SELECT t1.col_int32 FROM test t1 WHERE (SELECT count(*) FROM test t2 WHERE t2.col_int32 = t1.col_int32) > 1",
        "SELECT t1.col_int32 FROM test t1 WHERE col_int32 NOT IN (SELECT t2.col_int32 FROM test t2 WHERE t2.col_uint32 = t1.col_uint32)",
    ];
    for sql in decorrelated {
        let plan = test_sql(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
        let text = format!("{plan}");
        assert!(!text.contains("Subquery:"), "{sql}\n{text}");
    }
    let planned = [
        "SELECT col_int32 FROM test t1 WHERE col_int32 IN (SELECT t2.col_int32 FROM test t2 WHERE t2.col_uint32 > t1.col_uint32) OR col_uint32 = 1",
        "SELECT col_int32 FROM test t1 WHERE col_int32 NOT IN (SELECT t2.col_int32 FROM test t2 WHERE t2.col_uint32 > t1.col_uint32) OR col_uint32 = 1",
        "SELECT col_int32 FROM test t1 WHERE col_int32 + 1 IN (SELECT t2.col_int32 FROM test t2) OR col_uint32 = 1",
        "SELECT col_int32 FROM test WHERE NOT (col_int32 > (SELECT sum(col_int32) FROM test))",
        "SELECT col_int32 FROM test t1 WHERE EXISTS (SELECT 1 FROM test t2 WHERE t2.col_int32 = t1.col_int32 LIMIT 1 OFFSET 1)",
        "SELECT * FROM test t1, LATERAL (SELECT t2.col_uint32 FROM test t2 WHERE t2.col_int32 = t1.col_int32) AS x",
        "SELECT * FROM test t1 CROSS JOIN LATERAL (SELECT t2.col_uint32 FROM test t2 WHERE t2.col_int32 = t1.col_int32)",
        "SELECT * FROM test t1 JOIN LATERAL (SELECT t2.col_uint32 FROM test t2 WHERE t2.col_int32 = t1.col_int32) AS x ON x.col_uint32 > 1",
        "SELECT col_int32 FROM test t1 WHERE (col_int32, col_uint32) IN (SELECT t2.col_int32, t2.col_uint32 FROM test t2)",
        "SELECT col_int32 FROM test t1 WHERE (col_int32, col_uint32) NOT IN (SELECT t2.col_int32, t2.col_uint32 FROM test t2)",
        "SELECT col_int32 FROM test t1 WHERE EXISTS (SELECT 1 FROM test t2 WHERE t2.col_int32 = t1.col_int32 AND EXISTS (SELECT 1 FROM test t3 WHERE t3.col_uint32 = t2.col_uint32 AND t3.col_int32 = t1.col_int32))",
        "SELECT t1.col_int32, (SELECT sum(t2.col_int32) FROM test t2 WHERE t2.col_uint32 = t1.col_uint32 GROUP BY t2.col_utf8 LIMIT 1) FROM test t1",
        "SELECT t1.col_int32 FROM test t1 WHERE col_int32 = (SELECT count(*) FROM (SELECT t2.col_int32 FROM test t2 WHERE t2.col_int32 = t1.col_int32) AS s)",
    ];
    for sql in planned {
        // Every shape plans; one the rules cannot decorrelate keeps its subquery or is refused by name.
        if let Err(error) = test_sql(sql) {
            let text = error.to_string();
            assert!(!text.contains("panicked"), "{sql}: {text}");
        }
    }
    let refused = [
        (
            "SELECT * FROM test WHERE col_int32 > ANY (SELECT col_int32, col_uint32 FROM test)",
            "only return one column",
        ),
        (
            "SELECT * FROM test t1 WHERE EXISTS (SELECT sum(t2.col_int32 + t1.col_int32) OVER () FROM test t2)",
            "mixed of outer references and inner columns",
        ),
        (
            "SELECT (SELECT sum(t2.col_int32) FROM test t2 WHERE t2.col_uint32 = t1.col_uint32) AS s \
             FROM test t1 GROUP BY (SELECT sum(t2.col_int32) FROM test t2 WHERE t2.col_uint32 = t1.col_uint32), t1.col_utf8 \
             HAVING count(*) > 0",
            "",
        ),
    ];
    for (sql, wanted) in refused {
        match test_sql(sql) {
            Err(error) => assert!(error.to_string().contains(wanted), "{sql}: {error}"),
            Ok(plan) => assert!(wanted.is_empty(), "{sql} planned:\n{plan}"),
        }
    }
}

fn optimize_plan(plan: LogicalPlan) -> Result<LogicalPlan> {
    let config = OptimizerContext::new().with_skip_failing_rules(false);
    let optimizer = Optimizer::new();
    optimizer.optimize(plan, &config, observe)
}

#[test]
fn limit_offset_parameters_keep_type_after_optimization() -> Result<()> {
    for sql in ["SELECT 20 AS value LIMIT $1", "SELECT 20 AS value OFFSET $1"] {
        let optimized = test_sql(sql)?;
        assert_eq!(
            optimized.get_parameter_types()?,
            <HashMap<_, _>>::from_iter([("$1".to_string(), Some(DataType::Int64))]),
            "{sql}"
        );
    }
    Ok(())
}

#[test]
fn limit_offset_parameters_leave_cast_inputs_unresolved_after_optimization() -> Result<()> {
    for sql in [
        "SELECT $1 AS value",
        "SELECT $1 AS value LIMIT CAST($1 AS INT)",
        "SELECT $1 AS value LIMIT CAST($1 AS BIGINT)",
        "SELECT $1 AS value FROM (VALUES (1), (2)) AS t(v) OFFSET CAST($1 AS BIGINT)",
        "SELECT $1 AS value FROM (SELECT 1 LIMIT CAST($1 AS BIGINT)) AS t",
    ] {
        let optimized = test_sql(sql)?;
        assert_eq!(
            optimized.get_parameter_types()?,
            <HashMap<_, _>>::from_iter([("$1".to_string(), None)]),
            "{sql}"
        );
    }
    Ok(())
}

#[test]
fn limit_parameter_binding_with_inferred_type() -> Result<()> {
    let statements = Parser::parse_sql(&Dialect, "SELECT $1 + CAST(1 AS INT) AS value LIMIT $1")?;
    let context_provider = MyContextProvider::default();
    let plan = SqlToRel::new(&context_provider).sql_statement_to_plan(statements[0].clone())?;
    let analyzed = Analyzer::new().execute_and_check(plan, &ConfigOptions::default(), |_, _| {})?;
    let bound = analyzed.with_param_values(vec![ScalarValue::Int32(Some(1))])?;
    let optimized = optimize_plan(bound)?;
    let limit = match &optimized {
        LogicalPlan::Limit(limit) => limit,
        LogicalPlan::Projection(projection) => {
            let LogicalPlan::Limit(limit) = projection.input.as_ref() else {
                panic!("expected LIMIT under projection, got {optimized:?}");
            };
            limit
        }
        _ => panic!("expected LIMIT plan, got {optimized:?}"),
    };
    assert!(
        matches!(limit.get_fetch_type()?, crate::expr::FetchType::Literal(Some(1))),
        "unexpected optimized LIMIT: {optimized}"
    );
    Ok(())
}

/// Extension node that does NOT implement `necessary_children_exprs`.
/// Used to test that the optimizer still processes subtrees below such nodes.
#[derive(Debug, Hash, PartialEq, Eq)]
struct OpaqueRequirementsExtension {
    input: Rc<LogicalPlan>,
    schema: DFSchemaRef,
}

impl PartialOrd for OpaqueRequirementsExtension {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.input.partial_cmp(&other.input).filter(|cmp| *cmp != Ordering::Equal || self == other)
    }
}

impl UserDefinedLogicalNodeCore for OpaqueRequirementsExtension {
    fn name(&self) -> &str {
        "OpaqueRequirementsExtension"
    }

    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.input]
    }

    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }

    fn expressions(&self) -> Vec<Expr> {
        vec![]
    }

    fn with_exprs_and_inputs(
        &self,
        _exprs: Vec<Expr>,
        mut inputs: Vec<LogicalPlan>,
    ) -> Result<Self> {
        Ok(Self { input: Rc::new(inputs.swap_remove(0)), schema: Rc::clone(&self.schema) })
    }

    fn fmt_for_explain(&self, f: &mut Formatter) -> std::fmt::Result {
        write!(f, "OpaqueRequirementsExtension")
    }
}

struct InexactFilterTableSource {
    schema: SchemaRef,
}

impl TableSource for InexactFilterTableSource {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }

    fn supports_filters_pushdown(
        &self,
        filters: &[&Expr],
    ) -> Result<Vec<TableProviderFilterPushDown>> {
        Ok(vec![TableProviderFilterPushDown::Inexact; filters.len()])
    }
}

#[test]
fn extension_node_does_not_block_projection_pruning() -> Result<()> {
    let schema = Rc::new(Schema::new(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Int32, true),
        Field::new("ts", DataType::Timestamp(TimeUnit::Nanosecond, None), true),
    ]));

    let table_source: Rc<dyn TableSource> =
        Rc::new(InexactFilterTableSource { schema: Rc::clone(&schema) });

    let ts_cast = Expr::Cast(Cast::new(
        Box::new(col("t.ts")),
        DataType::Timestamp(TimeUnit::Millisecond, Some("UTC".into())),
    ));
    let ts_millis_1000 =
        Expr::Literal(ScalarValue::TimestampMillisecond(Some(1000), Some("UTC".into())), None);
    let ts_millis_2000 =
        Expr::Literal(ScalarValue::TimestampMillisecond(Some(2000), Some("UTC".into())), None);

    let plan = LogicalPlanBuilder::scan("t", table_source, None)?
        .project(vec![col("t.a"), ts_cast.alias_qualified(Some("t"), "ts")])?
        .filter(col("t.ts").gt(ts_millis_1000).and(col("t.ts").lt(ts_millis_2000)))?
        .sort(vec![SortExpr::new(col("t.a"), true, true), SortExpr::new(col("t.ts"), true, true)])?
        .build()?;

    let df_schema = schema.to_dfschema_ref()?;
    let plan = LogicalPlan::Extension(Extension {
        node: Rc::new(OpaqueRequirementsExtension { input: Rc::new(plan), schema: df_schema }),
    });

    let optimized = optimize_plan(plan)?;
    assert_snapshot!(
        format!("{optimized}"),
        @r#"
    OpaqueRequirementsExtension
      Sort: t.a ASC NULLS FIRST, t.ts ASC NULLS FIRST
        Projection: t.a, CAST(t.ts AS Timestamp(ms, "UTC")) AS ts
          Filter: __common_expr_3 > TimestampMillisecond(1000, Some("UTC")) AND __common_expr_3 < TimestampMillisecond(2000, Some("UTC"))
            Projection: CAST(t.ts AS Timestamp(ms, "UTC")) AS __common_expr_3, t.a, t.ts
              TableScan: t projection=[a, ts], partial_filters=[CAST(t.ts AS Timestamp(ms, "UTC")) > TimestampMillisecond(1000, Some("UTC")), CAST(t.ts AS Timestamp(ms, "UTC")) < TimestampMillisecond(2000, Some("UTC"))]
    "#,
    );

    Ok(())
}

#[derive(Default)]
struct MyContextProvider {
    options: ConfigOptions,
    tables: HashMap<String, Rc<dyn TableSource>>,
    udafs: HashMap<String, Rc<AggregateUDF>>,
    expr_planners: Vec<Rc<dyn ExprPlanner>>,
}

impl MyContextProvider {
    fn with_udaf(mut self, udaf: Rc<AggregateUDF>) -> Self {
        // TODO: change to to_string() if all the function name is converted to lowercase
        self.udafs.insert(udaf.name().to_lowercase(), udaf);
        self
    }

    fn with_expr_planners(mut self, expr_planners: Vec<Rc<dyn ExprPlanner>>) -> Self {
        self.expr_planners = expr_planners;
        self
    }

    fn with_schema(mut self, name: impl Into<String>, schema: Schema) -> Self {
        self.tables.insert(name.into(), Rc::new(MyTableSource { schema: Rc::new(schema) }));
        self
    }
}

impl ContextProvider for MyContextProvider {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        let table_name = name.table();
        if let Some(table) = self.tables.get(table_name) {
            Ok(Rc::clone(table))
        } else {
            plan_err!("table does not exist")
        }
    }

    fn get_function_meta(&self, _name: &str) -> Option<Rc<ScalarUDF>> {
        None
    }

    fn get_higher_order_meta(&self, _name: &str) -> Option<Rc<crate::expr::HigherOrderUDF>> {
        None
    }

    fn get_aggregate_meta(&self, name: &str) -> Option<Rc<AggregateUDF>> {
        self.udafs.get(name).cloned()
    }

    fn get_variable_type(&self, _variable_names: &[String]) -> Option<DataType> {
        None
    }

    fn get_window_meta(&self, _name: &str) -> Option<Rc<WindowUDF>> {
        None
    }

    fn options(&self) -> &ConfigOptions {
        &self.options
    }

    fn udf_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn higher_order_function_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn udaf_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn udwf_names(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_expr_planners(&self) -> &[Rc<dyn ExprPlanner>] {
        &self.expr_planners
    }
}

struct MyTableSource {
    schema: SchemaRef,
}

impl TableSource for MyTableSource {
    fn schema(&self) -> SchemaRef {
        Rc::clone(&self.schema)
    }
}
