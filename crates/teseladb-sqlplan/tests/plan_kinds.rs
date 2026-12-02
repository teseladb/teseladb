//! Every kind of node of the logical plan (025 T043, T212): how each one is written as the JSON of an EXPLAIN, as a
//! graph and as a tree; that each one is rebuilt equal from its own expressions and inputs; and the bounds on the
//! rows it gives, its skip and fetch, and its first output expression, as the original's plans answer them.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlplan::common::{
    Result, ScalarValue, Spans, SplitPoint, TableReference, UnnestOptions,
};
use teseladb_sqlplan::expr::information_schema::ColumnsDetail;
use teseladb_sqlplan::expr::logical_plan::{Aggregate, Filter, Union, Unnest, Window};
use teseladb_sqlplan::expr::{
    Deallocate, Execute, Expr, JoinType, LogicalPlan, LogicalPlanBuilder, MaterializedCte,
    MaterializedCteId, MaterializedCtePlan, MaterializedCteScan, Partitioning, RangePartitioning,
    ResetVariable, SetVariable, Statement, Subquery, TransactionAccessMode, TransactionConclusion,
    TransactionEnd, TransactionIsolationLevel, TransactionStart, col, lit, placeholder, table_scan,
};

fn two_ints() -> Schema {
    Schema::new(vec![
        Field::new("a", DataType::Int32, false),
        Field::new("b", DataType::Int32, true),
    ])
}

fn scan(name: &str) -> Result<LogicalPlanBuilder> {
    table_scan(Some(name), &two_ints(), None)
}

/// Six rows of two integers.
fn six_rows() -> Result<LogicalPlanBuilder> {
    LogicalPlanBuilder::values((1..=6).map(|i| vec![lit(i), lit(i * 10)]).collect())
}

fn statement(s: Statement) -> LogicalPlan {
    LogicalPlan::Statement(s)
}

/// A plan of each kind, with the text its JSON names it by.
fn plans() -> Result<Vec<(&'static str, LogicalPlan)>> {
    let range = RangePartitioning::try_new(
        vec![col("a").sort(true, false)],
        vec![SplitPoint::new(vec![ScalarValue::Int32(Some(10))])],
    )?;
    let body = scan("t")?.build()?;
    let id = MaterializedCteId::next();
    let cte_scan = LogicalPlan::MaterializedCte(MaterializedCtePlan::Scan(
        MaterializedCteScan::new(id, "c", Rc::clone(body.schema())),
    ));
    let cte = MaterializedCte::try_new(id, "c", Rc::new(body), Rc::new(cte_scan.clone()))?;
    let field = Rc::new(Field::new("$1", DataType::Int32, true));
    Ok(vec![
        ("EmptyRelation", LogicalPlanBuilder::empty(true).build()?),
        ("Values", six_rows()?.build()?),
        ("TableScan", scan("t")?.build()?),
        ("TableScan", table_scan(Some("cat.sch.t"), &two_ints(), None)?.build()?),
        ("Projection", scan("t")?.project(vec![col("b"), col("a")])?.build()?),
        ("Filter", scan("t")?.filter(col("a").gt(lit(1)))?.build()?),
        ("Sort", scan("t")?.sort_with_limit(vec![col("a").sort(true, false)], Some(2))?.build()?),
        ("Limit", scan("t")?.limit(2, Some(3))?.build()?),
        (
            "Join",
            scan("l")?
                .join_on(scan("r")?.build()?, JoinType::Left, vec![col("l.a").eq(col("r.a"))])?
                .build()?,
        ),
        (
            "AsOf Join",
            scan("l")?
                .asof_join_on(
                    scan("r")?.build()?,
                    Some(col("l.a").eq(col("r.a"))),
                    col("l.b").gt_eq(col("r.b")),
                )?
                .build()?,
        ),
        ("RoundRobinBatch", scan("t")?.repartition(Partitioning::RoundRobinBatch(4))?.build()?),
        ("Hash", scan("t")?.repartition(Partitioning::Hash(vec![col("a")], 3))?.build()?),
        ("Range", scan("t")?.repartition(Partitioning::Range(range))?.build()?),
        (
            "DistributeBy",
            scan("t")?.repartition(Partitioning::DistributeBy(vec![col("b")]))?.build()?,
        ),
        ("Subquery", scan("t")?.alias("s")?.build()?),
        ("DistinctAll", scan("t")?.distinct()?.build()?),
        (
            "DistinctOn",
            scan("t")?.distinct_on(vec![col("a")], vec![col("a"), col("b")], None)?.build()?,
        ),
        ("Union", scan("t")?.union(scan("u")?.build()?)?.build()?),
        ("Explain", scan("t")?.explain(false, false)?.build()?),
        ("Analyze", scan("t")?.explain(true, true)?.build()?),
        (
            "RecursiveQuery",
            scan("t")?.to_recursive_query("r".to_string(), scan("u")?.build()?, true)?.build()?,
        ),
        ("MaterializedCte", LogicalPlan::MaterializedCte(MaterializedCtePlan::Cte(cte))),
        ("MaterializedCteScan", cte_scan),
        ("Describe", LogicalPlanBuilder::describe(Rc::new(two_ints()))?.build()?),
        ("ShowTables", LogicalPlanBuilder::show_tables()?.build()?),
        (
            "DescribeTable",
            LogicalPlanBuilder::show_columns(TableReference::bare("t"), ColumnsDetail::Describe)?
                .build()?,
        ),
        (
            "ShowColumns",
            LogicalPlanBuilder::show_columns(TableReference::bare("t"), ColumnsDetail::Full)?
                .build()?,
        ),
        (
            "ShowCreateTable",
            LogicalPlanBuilder::show_create_table(TableReference::bare("t"))?.build()?,
        ),
        ("ShowVariables", LogicalPlanBuilder::show_variables(Some("x".into()), true)?.build()?),
        ("ShowVariables", LogicalPlanBuilder::show_variables(None, false)?.build()?),
        ("ShowFunctions", LogicalPlanBuilder::show_functions(Some("abs".into()))?.build()?),
        ("ShowFunctions", LogicalPlanBuilder::show_functions(None)?.build()?),
        (
            "TransactionStart",
            statement(Statement::TransactionStart(TransactionStart {
                access_mode: TransactionAccessMode::ReadOnly,
                isolation_level: TransactionIsolationLevel::Serializable,
            })),
        ),
        (
            "TransactionEnd",
            statement(Statement::TransactionEnd(TransactionEnd {
                conclusion: TransactionConclusion::Rollback,
                chain: true,
            })),
        ),
        (
            "SetVariable",
            statement(Statement::SetVariable(SetVariable {
                variable: "x".into(),
                value: "1".into(),
            })),
        ),
        (
            "ResetVariable",
            statement(Statement::ResetVariable(ResetVariable { variable: "x".into() })),
        ),
        ("Prepare", scan("t")?.prepare("q".into(), vec![field])?.build()?),
        (
            "Execute",
            statement(Statement::Execute(Execute { name: "q".into(), parameters: vec![lit(1)] })),
        ),
        ("Deallocate", statement(Statement::Deallocate(Deallocate { name: "q".into() }))),
        (
            "Subquery",
            LogicalPlan::Subquery(Subquery {
                subquery: Rc::new(scan("t")?.build()?),
                outer_ref_columns: vec![],
                spans: Spans::new(),
            }),
        ),
    ])
}

#[test]
fn each_kind_of_plan_is_written_as_json_a_graph_and_a_tree() -> Result<()> {
    for (name, plan) in plans()? {
        let json = plan.display_pg_json().to_string();
        assert!(json.contains(&format!("\"{name}")), "{name}: {json}");
        let graph = plan.display_graphviz().to_string();
        assert!(
            graph.starts_with("\n// Begin GraphViz Plan") && graph.contains("digraph"),
            "{graph}"
        );
        let tree = plan.display_indent_schema().to_string();
        assert!(!tree.is_empty(), "{name}");
        assert!(!plan.display().to_string().is_empty(), "{name}");
    }
    Ok(())
}

#[test]
fn the_json_of_a_plan_gives_the_details_of_each_node() -> Result<()> {
    let values = six_rows()?.build()?.display_pg_json().to_string();
    // Five rows at most, each value written as the literal it is.
    assert!(
        values.contains(
            "(Int32(1), Int32(10)), (Int32(2), Int32(20)), (Int32(3), Int32(30)), \
             (Int32(4), Int32(40)), (Int32(5), Int32(50))..."
        ),
        "{values}"
    );

    let full =
        table_scan(Some("cat.sch.t"), &two_ints(), None)?.build()?.display_pg_json().to_string();
    assert!(
        full.contains("\"Schema\": \"sch\"") && full.contains("\"Catalog\": \"cat\""),
        "{full}"
    );

    let limit = scan("t")?.limit(2, Some(3))?.build()?.display_pg_json().to_string();
    assert!(
        limit.contains("\"Skip\": \"Int64(2)\"") && limit.contains("\"Fetch\": \"Int64(3)\""),
        "{limit}"
    );

    let variables = LogicalPlanBuilder::show_variables(Some("x".into()), true)?
        .build()?
        .display_pg_json()
        .to_string();
    assert!(variables.contains("\"Variable\": \"x\""), "{variables}");
    let functions = LogicalPlanBuilder::show_functions(Some("abs".into()))?
        .build()?
        .display_pg_json()
        .to_string();
    assert!(functions.contains("\"Filter\": \"abs\""), "{functions}");

    let sorted = scan("t")?
        .distinct_on(
            vec![col("a")],
            vec![col("a"), col("b")],
            Some(vec![col("a").sort(false, true)]),
        )?
        .build()?
        .display_pg_json()
        .to_string();
    assert!(sorted.contains("\"Sort\""), "{sorted}");
    Ok(())
}

#[test]
fn each_kind_of_plan_is_rebuilt_equal_from_its_expressions_and_inputs() -> Result<()> {
    for (name, plan) in plans()? {
        let inputs = plan.inputs().into_iter().cloned().collect();
        let rebuilt = plan.with_new_exprs(plan.expressions(), inputs)?;
        assert_eq!(rebuilt, plan, "{name}");
        let recomputed = plan.clone().recompute_schema()?;
        assert_eq!(recomputed.schema(), plan.schema(), "{name}");
    }
    Ok(())
}

#[test]
fn a_plan_gives_at_most_and_at_least_the_rows_it_can() -> Result<()> {
    let six = || six_rows().and_then(LogicalPlanBuilder::build);
    let empty = || LogicalPlanBuilder::empty(false).build();
    let one = || LogicalPlanBuilder::empty(true).build();
    let bounds = |plan: &LogicalPlan| (plan.max_rows(), plan.min_rows());

    assert_eq!(bounds(&six()?), (Some(6), 6));
    assert_eq!(bounds(&one()?), (Some(1), 1));
    let sorted = LogicalPlanBuilder::from(six()?)
        .sort_with_limit(vec![col("column1").sort(true, false)], Some(2))?
        .build()?;
    assert_eq!(bounds(&sorted), (Some(2), 2));
    let sorted_all =
        LogicalPlanBuilder::from(six()?).sort(vec![col("column1").sort(true, false)])?.build()?;
    assert_eq!(bounds(&sorted_all), (Some(6), 6));
    let sorted_scan =
        scan("t")?.sort_with_limit(vec![col("a").sort(true, false)], Some(4))?.build()?;
    assert_eq!(bounds(&sorted_scan), (Some(4), 0));
    let sorted_unbounded = scan("t")?.sort(vec![col("a").sort(true, false)])?.build()?;
    assert_eq!(bounds(&sorted_unbounded), (None, 0));
    let limited = LogicalPlanBuilder::from(six()?).limit(2, Some(3))?.build()?;
    assert_eq!(bounds(&limited), (Some(3), 3));
    assert_eq!((limited.skip()?, limited.fetch()?), (Some(2), Some(3)));
    let unlimited = LogicalPlanBuilder::from(six()?).limit(0, None)?.build()?;
    assert_eq!((unlimited.skip()?, unlimited.fetch()?), (None, None));
    assert_eq!(unlimited.min_rows(), 6);

    let cross = LogicalPlanBuilder::from(six()?).cross_join(one()?)?.build()?;
    assert_eq!(bounds(&cross), (Some(6), 6));
    let left = LogicalPlanBuilder::from(six()?)
        .join_on(empty()?, JoinType::Left, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&left), (Some(6), 6));
    let right = LogicalPlanBuilder::from(empty()?)
        .join_on(six()?, JoinType::Right, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&right), (Some(6), 6));
    let full = LogicalPlanBuilder::from(six()?)
        .join_on(one()?, JoinType::Full, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&full), (Some(6), 6));
    let both_empty = LogicalPlanBuilder::from(empty()?)
        .join_on(empty()?, JoinType::Full, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&both_empty), (Some(0), 0));
    let semi = LogicalPlanBuilder::from(six()?)
        .join_on(one()?, JoinType::LeftSemi, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&semi), (Some(6), 0));
    let anti = LogicalPlanBuilder::from(one()?)
        .join_on(six()?, JoinType::RightAnti, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&anti), (Some(6), 0));
    let marked = LogicalPlanBuilder::from(six()?)
        .join_on(one()?, JoinType::LeftMark, vec![lit(true)])?
        .build()?;
    assert_eq!(bounds(&marked), (Some(6), 6));

    let row = LogicalPlanBuilder::values(vec![vec![lit(7), lit(70)]])?.build()?;
    let union = LogicalPlanBuilder::from(six()?).union(row)?.build()?;
    assert_eq!(bounds(&union), (Some(7), 7));
    let distinct = LogicalPlanBuilder::from(six()?).distinct()?.build()?;
    assert_eq!(bounds(&distinct), (Some(6), 1));
    let repartitioned =
        LogicalPlanBuilder::from(six()?).repartition(Partitioning::RoundRobinBatch(2))?.build()?;
    assert_eq!(bounds(&repartitioned), (Some(6), 6));
    let aliased = LogicalPlanBuilder::from(six()?).alias("v")?.build()?;
    assert_eq!(bounds(&aliased), (Some(6), 6));
    let grouped = LogicalPlanBuilder::from(six()?)
        .aggregate(vec![col("column1")], Vec::<Expr>::new())?
        .build()?;
    assert_eq!(bounds(&grouped), (Some(6), 0));
    let filtered = LogicalPlanBuilder::from(six()?).filter(col("column1").gt(lit(2)))?.build()?;
    assert_eq!(bounds(&filtered), (Some(6), 0));
    for (name, plan) in plans()? {
        if matches!(
            name,
            "Explain" | "Analyze" | "Describe" | "TransactionStart" | "MaterializedCte"
        ) {
            assert_eq!(bounds(&plan), (None, 0), "{name}");
        }
    }
    Ok(())
}

#[test]
fn the_first_output_expression_comes_from_the_node_that_makes_the_columns() -> Result<()> {
    let first = |plan: LogicalPlan| plan.head_output_expr();
    // A projection gives its first expression qualified by the table; a DISTINCT ON gives it as written.
    assert_eq!(first(scan("t")?.project(vec![col("b"), col("a")])?.build()?)?, Some(col("t.b")));
    let distinct_on =
        scan("t")?.distinct_on(vec![col("a")], vec![col("b"), col("a")], None)?.build()?;
    assert_eq!(first(distinct_on)?, Some(col("b")));
    let right = scan("l")?
        .join_on(
            scan("r")?.project(vec![col("b")])?.build()?,
            JoinType::RightSemi,
            vec![col("l.a").eq(col("r.b"))],
        )?
        .build()?;
    assert_eq!(first(right)?, Some(col("r.b")));
    let anti =
        scan("l")?.join_on(scan("r")?.build()?, JoinType::LeftAnti, vec![lit(true)])?.build()?;
    assert_eq!(first(anti)?, Some(col("l.a")));
    let asof =
        scan("l")?.asof_join_on(scan("r")?.build()?, None, col("l.b").lt(col("r.b")))?.build()?;
    assert_eq!(first(asof)?, Some(col("l.a")));
    let recursive =
        scan("t")?.to_recursive_query("r".into(), scan("u")?.build()?, false)?.build()?;
    assert_eq!(first(recursive)?, Some(col("t.a")));
    let repartitioned = scan("t")?.repartition(Partitioning::RoundRobinBatch(2))?.build()?;
    assert_eq!(first(repartitioned)?, Some(col("t.a")));
    for (name, plan) in plans()? {
        // The CTE gives what its continuation gives, here a scan of it, which names no expression.
        if matches!(
            name,
            "MaterializedCte"
                | "MaterializedCteScan"
                | "Values"
                | "Explain"
                | "ShowTables"
                | "Execute"
        ) {
            assert_eq!(first(plan)?, None, "{name}");
        }
    }
    Ok(())
}

#[test]
fn only_a_limit_skips_and_only_a_limit_a_sort_or_a_scan_fetches() -> Result<()> {
    for (name, plan) in plans()? {
        let expected = match name {
            "Limit" => (Some(2), Some(3)),
            "Sort" => (None, Some(2)),
            _ => (None, None),
        };
        assert_eq!((plan.skip()?, plan.fetch()?), expected, "{name}");
        // Every node answers its bounds; a recursive query, a subquery and an ASOF join know no greatest count.
        let _ = plan.min_rows();
        if matches!(plan, LogicalPlan::RecursiveQuery(_) | LogicalPlan::Subquery(_))
            || name == "AsOf Join"
        {
            assert_eq!(plan.max_rows(), None, "{name}");
        }
    }
    // A skip or fetch that is not a literal is not known until it is bound.
    let bound_later =
        scan("t")?.limit_by_expr(Some(placeholder("$1")), Some(placeholder("$2")))?.build()?;
    assert_eq!((bound_later.skip()?, bound_later.fetch()?), (None, None));
    assert_eq!(bound_later.max_rows(), None);
    let negative = scan("t")?.limit_by_expr(Some(lit(-1_i64)), None)?.build()?;
    assert!(negative.skip().is_err());
    Ok(())
}

#[test]
fn a_node_that_passes_its_rows_through_gives_its_input_first_expression() -> Result<()> {
    for (name, plan) in plans()? {
        let first = plan.head_output_expr()?;
        match (name, &plan) {
            ("Filter" | "Sort" | "Limit" | "DistinctAll", _) => {
                assert_eq!(first, Some(col("t.a")), "{name}");
            }
            (_, LogicalPlan::Subquery(_)) => assert_eq!(first, None, "{name}"),
            _ => {}
        }
        if let LogicalPlan::Distinct(distinct) = &plan {
            assert_eq!(distinct.input().schema().fields().len(), 2, "{name}");
            assert_eq!(plan.partial_cmp(&plan.clone()), Some(std::cmp::Ordering::Equal));
        }
    }
    Ok(())
}

#[test]
fn a_node_rebuilt_from_the_wrong_number_of_inputs_or_expressions_is_refused() -> Result<()> {
    for (name, plan) in plans()? {
        let inputs: Vec<LogicalPlan> = plan.inputs().into_iter().cloned().collect();
        match inputs.len() {
            // A union takes any number of inputs.
            _ if matches!(plan, LogicalPlan::Union(_)) => {}
            0 => {}
            1 => assert!(plan.with_new_exprs(plan.expressions(), vec![]).is_err(), "{name}"),
            _ => {
                let one = vec![inputs[0].clone()];
                assert!(plan.with_new_exprs(plan.expressions(), one).is_err(), "{name}");
            }
        }
        let expressions = plan.expressions();
        if matches!(plan, LogicalPlan::Limit(_) | LogicalPlan::AsOfJoin(_)) {
            let fewer = expressions[1..].to_vec();
            assert!(plan.with_new_exprs(fewer, inputs.clone()).is_err(), "{name}");
        }
        if matches!(plan, LogicalPlan::Filter(_)) {
            let two = vec![lit(true), lit(true)];
            assert!(plan.with_new_exprs(two, inputs.clone()).is_err(), "{name}");
        }
    }
    Ok(())
}

#[test]
fn nodes_whose_schema_does_not_match_their_parts_are_refused() -> Result<()> {
    let t = Rc::new(scan("t")?.build()?);
    let schema = Rc::clone(t.schema());
    // A window or an aggregate whose schema lacks the columns it makes.
    assert!(Window::try_new_with_schema(vec![lit(1)], Rc::clone(&t), Rc::clone(&schema)).is_err());
    assert!(Aggregate::try_new(Rc::clone(&t), vec![], vec![]).is_err());
    assert!(
        Aggregate::try_new_with_schema(Rc::clone(&t), vec![col("a")], vec![], Rc::clone(&schema))
            .is_err()
    );
    // A union of inputs with different numbers of columns.
    let one_column = Rc::new(scan("u")?.project(vec![col("a")])?.build()?);
    assert!(Union::try_new(vec![Rc::clone(&t), one_column]).is_err());
    // An unnest of nothing.
    assert!(Unnest::try_new(Rc::clone(&t), vec![], UnnestOptions::default()).is_err());
    // A filter takes a dictionary of booleans as its predicate.
    let dict = Schema::new(vec![Field::new(
        "d",
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Boolean)),
        true,
    )]);
    let input = Rc::new(table_scan(Some("d"), &dict, None)?.build()?);
    assert!(Filter::try_new(col("d"), input).is_ok());
    Ok(())
}

#[test]
fn each_kind_of_plan_is_walked_unchanged_through_its_children_and_expressions() -> Result<()> {
    use teseladb_sqlplan::common::tree_node::{Transformed, TreeNode};
    for (name, plan) in plans()? {
        let children = plan.clone().map_children(|child| Ok(Transformed::no(child)))?;
        assert!(!children.transformed, "{name}");
        assert_eq!(children.data, plan, "{name}");
        let expressions = plan.clone().map_expressions(|expr| Ok(Transformed::no(expr)))?;
        assert_eq!(expressions.data, plan, "{name}");
        let walked = plan.clone().transform_with_subqueries(|node| Ok(Transformed::no(node)))?;
        assert_eq!(walked.data, plan, "{name}");
    }
    Ok(())
}

#[test]
fn a_statement_is_named_and_written_by_its_kind() -> Result<()> {
    let texts: Vec<(String, String)> = plans()?
        .into_iter()
        .filter_map(|(_, plan)| match plan {
            LogicalPlan::Statement(s) => Some((s.name().to_string(), s.display().to_string())),
            _ => None,
        })
        .collect();
    let expected = [
        ("TransactionStart", "TransactionStart: ReadOnly Serializable"),
        ("TransactionEnd", "TransactionEnd: Rollback chain:=true"),
        ("SetVariable", "SetVariable: set \"x\" to \"1\""),
        ("ResetVariable", "ResetVariable: reset \"x\""),
        ("Prepare", "Prepare: \"q\" [Int32]"),
        ("Execute", "Execute: q params=[Int32(1)]"),
        ("Deallocate", "Deallocate: q"),
    ];
    assert_eq!(texts.len(), expected.len());
    for ((name, text), (want_name, want_text)) in texts.iter().zip(expected) {
        assert_eq!((name.as_str(), text.as_str()), (want_name, want_text));
    }
    Ok(())
}

#[test]
fn the_json_of_a_scan_names_its_filters_fetch_and_skip_and_a_limit_without_bounds_names_none()
-> Result<()> {
    use teseladb_sqlplan::expr::logical_plan::builder::table_scan_with_filter_and_fetch_and_skip;
    let scan = table_scan_with_filter_and_fetch_and_skip(
        Some("t"),
        &two_ints(),
        None,
        vec![col("a").gt(lit(1))],
        Some(5),
        Some(2),
    )?
    .build()?;
    let json = scan.display_pg_json().to_string();
    // The plain source takes the whole filter.
    for wanted in ["Full Filters", "\"Fetch\"", "\"Skip\""] {
        assert!(json.contains(wanted), "{wanted} in {json}");
    }
    let unbounded = scan_limit_json()?;
    assert!(!unbounded.contains("Fetch") && !unbounded.contains("Skip"), "{unbounded}");
    Ok(())
}

fn scan_limit_json() -> Result<String> {
    use teseladb_sqlplan::expr::logical_plan::Limit;
    let limit =
        LogicalPlan::Limit(Limit { skip: None, fetch: None, input: Rc::new(scan("t")?.build()?) });
    Ok(limit.display_pg_json().to_string())
}

#[test]
fn an_inner_join_with_a_condition_may_give_no_rows() -> Result<()> {
    let six = || six_rows().and_then(LogicalPlanBuilder::build);
    let filtered = LogicalPlanBuilder::from(six()?)
        .join_on(LogicalPlanBuilder::empty(true).build()?, JoinType::Inner, vec![lit(true)])?
        .build()?;
    assert_eq!(filtered.min_rows(), 0);
    let keyed = scan("l")?
        .join(scan("r")?.build()?, JoinType::Inner, (vec!["l.a"], vec!["r.a"]), None)?
        .build()?;
    assert_eq!(keyed.min_rows(), 0);
    Ok(())
}

#[test]
fn distinct_on_needs_its_expressions_at_the_start_of_the_order() -> Result<()> {
    let refused = scan("t")?
        .distinct_on(
            vec![col("a"), col("b")],
            vec![col("a")],
            Some(vec![col("a").sort(true, false)]),
        )
        .expect_err("more ON expressions than sort expressions");
    assert!(refused.to_string().contains("must match initial ORDER BY"), "{refused}");
    Ok(())
}

fn volatile() -> Expr {
    use teseladb_sqlplan::expr::create_udf;
    use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
    use teseladb_sqlplan::expr_common::signature::Volatility;
    let udf = create_udf(
        "roll",
        vec![],
        DataType::Int32,
        Volatility::Volatile,
        Rc::new(|_: &[ColumnarValue]| Ok(ColumnarValue::Scalar(ScalarValue::Int32(Some(4))))),
    );
    udf.call(vec![])
}

#[test]
fn an_asof_join_refuses_volatile_sides_and_keys_it_cannot_hash() -> Result<()> {
    let asof = |on: Option<Expr>, matching: Expr| {
        scan("l")?.asof_join_on(scan("r")?.build()?, on, matching).map(|_| ())
    };
    let message = |r: Result<()>| r.expect_err("refused").to_string();
    let deterministic = col("l.b").gt_eq(col("r.b"));
    assert!(
        message(asof(None, (col("l.b") + volatile()).gt_eq(col("r.b"))))
            .contains("MATCH_CONDITION must be deterministic")
    );
    assert!(
        message(asof(None, col("l.b").gt_eq(col("r.b") + volatile())))
            .contains("MATCH_CONDITION must be deterministic")
    );
    assert!(
        message(asof(Some((col("l.a") + volatile()).eq(col("r.a"))), deterministic.clone()))
            .contains("equality expressions must be deterministic")
    );
    assert!(
        message(asof(Some(col("l.a").eq(col("r.a") + volatile())), deterministic.clone()))
            .contains("equality expressions must be deterministic")
    );
    let views = Schema::new(vec![
        Field::new("b", DataType::Int32, true),
        Field::new(
            "v",
            DataType::ListView(Rc::new(Field::new_list_field(DataType::Int32, true))),
            true,
        ),
    ]);
    let unhashable = table_scan(Some("l"), &views, None)?.asof_join_on(
        table_scan(Some("r"), &views, None)?.build()?,
        Some(col("l.v").eq(col("r.v"))),
        deterministic,
    );
    assert!(message(unhashable.map(|_| ())).contains("unsupported hash type"));
    Ok(())
}

#[test]
fn a_union_by_name_takes_the_common_type_of_its_columns() -> Result<()> {
    let wide = Schema::new(vec![Field::new("a", DataType::Int64, false)]);
    let union = scan("t")?.union_by_name(table_scan(Some("u"), &wide, None)?.build()?)?.build()?;
    let a = union.schema().field_with_unqualified_name("a")?;
    assert_eq!(a.data_type(), &DataType::Int64);
    // A column only one side has is nullable.
    assert!(union.schema().field_with_unqualified_name("b")?.is_nullable());
    Ok(())
}

#[test]
fn the_grouping_id_is_the_smallest_integer_that_holds_its_bits() {
    assert_eq!(Aggregate::grouping_id_type(3, 0), DataType::UInt8);
    assert_eq!(Aggregate::grouping_id_type(12, 1), DataType::UInt16);
    assert_eq!(Aggregate::grouping_id_type(17, 0), DataType::UInt32);
    assert_eq!(Aggregate::grouping_id_type(30, 4), DataType::UInt64);
}
