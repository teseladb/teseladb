//! Statements whose relations, types and clauses the planner treats apart (025 T043, T212): relations planned by
//! extension planners and table functions, the SQL types a cast names, pipe operators, offset and limit written as
//! a pair, and what is refused with its reason — as the original's planner plans or refuses them.

use std::rc::Rc;
use std::str::FromStr;

use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlparse::ast::{Ident, ObjectName, TableFactor};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{DFSchema, HashMap, Result, SqlError, TableReference};
use teseladb_sqlplan::expr::logical_plan::builder::table_source;
use teseladb_sqlplan::expr::planner::{
    ContextProvider, PlannedRelation, RelationPlanner, RelationPlannerContext, RelationPlanning,
};
use teseladb_sqlplan::expr::{
    AggregateUDF, Expr, HigherOrderUDF, LogicalPlan, LogicalPlanBuilder, ScalarUDF, TableSource,
    WindowUDF, col,
};
use teseladb_sqlplan::sql::planner::{
    NullOrdering, ParserOptions, SqlToRel, object_name_to_table_reference,
};

/// Plans `numbers` itself, plans `wrapped` as the table `t` under a projection, and passes on every other relation.
#[derive(Debug)]
struct Numbers;

impl RelationPlanner for Numbers {
    fn plan_relation(
        &self,
        relation: TableFactor,
        context: &mut dyn RelationPlannerContext,
    ) -> Result<RelationPlanning> {
        let TableFactor::Table { name, alias, args: None, .. } = &relation else {
            return Ok(RelationPlanning::Original(Box::new(relation)));
        };
        let table = context.object_name_to_table_reference(name.clone())?;
        if context.get_cte(&table).is_some() {
            return Ok(RelationPlanning::Original(Box::new(relation)));
        }
        let plan = match table.table() {
            "numbers" => {
                let one = context.sql_to_expr(
                    teseladb_sqlparse::ast::Expr::value(
                        teseladb_sqlparse::ast::Value::Number("1".into(), false).with_empty_span(),
                    ),
                    &DFSchema::empty(),
                )?;
                let name = context.normalize_ident(Ident::new("n"));
                LogicalPlanBuilder::values(vec![vec![one]])?
                    .project(vec![col("column1").alias(name)])?
                    .build()?
            }
            "wrapped" => {
                let inner = TableFactor::Table {
                    name: ObjectName::from(vec![Ident::new("t")]),
                    alias: None,
                    args: None,
                    with_hints: vec![],
                    with_ordinality: false,
                    partitions: vec![],
                    json_path: None,
                    sample: None,
                };
                let input = context.plan(inner)?;
                let doubled = context.sql_expr_to_logical_expr(
                    Parser::new(&Dialect).try_with_sql("a * 2")?.parse_expr()?,
                    input.schema(),
                )?;
                assert!(
                    context.context_provider().options().sql_parser.map_string_types_to_utf8view
                );
                LogicalPlanBuilder::from(input).project(vec![doubled.alias("twice")])?.build()?
            }
            _ => return Ok(RelationPlanning::Original(Box::new(relation))),
        };
        Ok(RelationPlanning::Planned(Box::new(PlannedRelation::new(plan, alias.clone()))))
    }
}

/// Passes every relation on.
#[derive(Debug)]
struct Passes;

impl RelationPlanner for Passes {
    fn plan_relation(
        &self,
        relation: TableFactor,
        _: &mut dyn RelationPlannerContext,
    ) -> Result<RelationPlanning> {
        Ok(RelationPlanning::Original(Box::new(relation)))
    }
}

struct Catalogue {
    tables: HashMap<&'static str, Rc<dyn TableSource>>,
    options: ConfigOptions,
    relation_planners: Vec<Rc<dyn RelationPlanner>>,
}

impl Catalogue {
    fn new() -> Self {
        let t = Schema::new(vec![
            Field::new("a", DataType::Int32, false),
            Field::new("b", DataType::Utf8, true),
        ]);
        Self {
            tables: <HashMap<_, _>>::from_iter([("t", table_source(&t))]),
            options: ConfigOptions::default(),
            relation_planners: vec![Rc::new(Passes), Rc::new(Numbers)],
        }
    }
}

impl ContextProvider for Catalogue {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        self.tables
            .get(name.table())
            .cloned()
            .ok_or_else(|| SqlError::Plan(format!("table '{name}' not found")))
    }

    fn get_table_function_source(
        &self,
        name: &str,
        args: Vec<Expr>,
    ) -> Result<Rc<dyn TableSource>> {
        if name != "series" {
            return Err(SqlError::Plan(format!("no table function {name}")));
        }
        let fields = (0..args.len()).map(|i| Field::new(format!("v{i}"), DataType::Int64, true));
        Ok(table_source(&Schema::new(fields.collect::<Vec<_>>())))
    }

    fn get_relation_planners(&self) -> &[Rc<dyn RelationPlanner>] {
        &self.relation_planners
    }

    fn get_function_meta(&self, _: &str) -> Option<Rc<ScalarUDF>> {
        None
    }

    fn get_higher_order_meta(&self, _: &str) -> Option<Rc<HigherOrderUDF>> {
        None
    }

    fn get_aggregate_meta(&self, _: &str) -> Option<Rc<AggregateUDF>> {
        None
    }

    fn get_window_meta(&self, _: &str) -> Option<Rc<WindowUDF>> {
        None
    }

    fn get_variable_type(&self, _: &[String]) -> Option<DataType> {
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
}

fn plan_with(catalogue: &Catalogue, sql: &str) -> Result<LogicalPlan> {
    let statement = Parser::parse_sql(&Dialect, sql)?.remove(0);
    SqlToRel::new(catalogue).sql_statement_to_plan(statement)
}

fn plan(sql: &str) -> LogicalPlan {
    plan_with(&Catalogue::new(), sql).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn refused(sql: &str) -> String {
    match plan_with(&Catalogue::new(), sql) {
        Ok(plan) => panic!("{sql} was planned: {plan}"),
        Err(e) => e.to_string(),
    }
}

fn types(plan: &LogicalPlan) -> Vec<DataType> {
    plan.schema().fields().iter().map(|f| f.data_type().clone()).collect()
}

#[test]
fn extension_planners_plan_their_relations_and_pass_the_others_on() {
    let numbers = plan("SELECT n FROM numbers");
    assert_eq!(types(&numbers), [DataType::Int64]);
    let wrapped = plan("SELECT twice FROM wrapped AS w");
    assert_eq!(wrapped.schema().field(0).name(), "twice");
    assert_eq!(types(&wrapped), [DataType::Int64]);
    // A CTE of the same name is left to the planner of CTEs.
    let cte = plan("WITH numbers AS (SELECT 'x' AS n) SELECT n FROM numbers");
    assert_eq!(types(&cte), [DataType::Utf8]);
    // Tables reach the catalogue.
    assert_eq!(types(&plan("SELECT a FROM t")), [DataType::Int32]);
    assert!(refused("SELECT * FROM nowhere").contains("table 'nowhere' not found"));
}

#[test]
fn a_table_function_takes_its_arguments_as_expressions() {
    let series = plan("SELECT * FROM series(1, 2, 3)");
    assert_eq!(types(&series), vec![DataType::Int64; 3]);
    let named = refused("SELECT * FROM series(start => 1)");
    assert!(named.contains("Unsupported function argument type"), "{named}");
    assert!(refused("SELECT * FROM other(1)").contains("no table function other"));
}

#[test]
fn an_unnest_in_from_takes_lists_and_refuses_ordinality() {
    let unnested = plan("SELECT * FROM UNNEST(CAST(NULL AS INT[]))");
    assert_eq!(types(&unnested), [DataType::Int32]);
    let ordinality = refused("SELECT * FROM UNNEST(CAST(NULL AS INT[])) WITH ORDINALITY");
    assert!(ordinality.contains("UNNEST with ordinality is not supported yet"), "{ordinality}");
}

#[test]
fn offset_and_limit_written_as_a_pair_skip_and_fetch() {
    let limited = plan("SELECT a FROM t LIMIT 1, 2");
    let LogicalPlan::Limit(limit) = &limited else { panic!("a limit: {limited}") };
    assert_eq!(
        (limited.skip().expect("skip"), limited.fetch().expect("fetch")),
        (Some(1), Some(2))
    );
    assert!(limit.skip.is_some());
}

#[test]
fn set_operators_after_a_pipe_combine_the_queries_in_order() {
    let intersect = plan("SELECT * FROM t |> INTERSECT DISTINCT (SELECT a, b FROM t)");
    assert!(intersect.display_indent().to_string().contains("LeftSemi"), "{intersect}");
    let except = plan("SELECT * FROM t |> EXCEPT DISTINCT (SELECT a, b FROM t), (SELECT 1, 'x')");
    assert!(except.display_indent().to_string().contains("LeftAnti"), "{except}");
}

#[test]
fn cast_types_follow_the_options_and_unsupported_types_are_refused() {
    let cases = [
        (
            "CAST(a AS INT[3])",
            DataType::FixedSizeList(Rc::new(Field::new_list_field(DataType::Int32, true)), 3),
        ),
        (
            "CAST(a AS INTERVAL)",
            DataType::Interval(teseladb_columns::datatypes::IntervalUnit::MonthDayNano),
        ),
        ("CAST(a AS BYTEA)", DataType::Binary),
        ("CAST(a AS TIME)", DataType::Time64(teseladb_columns::datatypes::TimeUnit::Nanosecond)),
    ];
    for (cast, expected) in cases {
        assert_eq!(types(&plan(&format!("SELECT {cast} FROM t"))), [expected], "{cast}");
    }
    for (cast, reason) in [
        ("CAST(a AS INTERVAL DAY)", "Unsupported SQL type"),
        ("CAST(a AS TIME WITH TIME ZONE)", "Unsupported SQL type"),
        ("CAST(a AS DOUBLE(10, 2))", "precision/scale not supported"),
        ("CAST(a AS INT[99999999999])", "Array size must be a positive 32 bit integer"),
        ("CAST(a AS UUID)", "Unsupported SQL type"),
    ] {
        let message = refused(&format!("SELECT {cast} FROM t"));
        assert!(message.contains(reason), "{cast}: {message}");
    }

    let mut strict = Catalogue::new();
    strict.options.sql_parser.support_varchar_with_length = false;
    strict.options.sql_parser.map_string_types_to_utf8view = false;
    strict.options.execution.time_zone = Some("+02:00".parse().expect("a zone"));
    let error = plan_with(&strict, "SELECT CAST(b AS VARCHAR(3)) FROM t").expect_err("a length");
    assert!(error.to_string().contains("does not support Varchar with length"), "{error}");
    let text = plan_with(&strict, "SELECT CAST(b AS VARCHAR) AS v, CAST(b AS TEXT) AS w FROM t")
        .expect("texts");
    assert_eq!(types(&text), [DataType::Utf8, DataType::Utf8]);
    let zoned =
        plan_with(&strict, "SELECT CAST(a AS TIMESTAMP WITH TIME ZONE) FROM t").expect("zoned");
    assert_eq!(
        types(&zoned),
        [DataType::Timestamp(
            teseladb_columns::datatypes::TimeUnit::Nanosecond,
            Some("+02:00".into())
        )]
    );
}

#[test]
fn a_table_name_has_one_to_three_parts() {
    let name =
        |parts: &[&str]| ObjectName::from(parts.iter().map(|p| Ident::new(*p)).collect::<Vec<_>>());
    assert_eq!(
        object_name_to_table_reference(name(&["c", "s", "t"]), false).expect("three"),
        TableReference::full("c", "s", "t")
    );
    assert_eq!(
        object_name_to_table_reference(name(&["s", "T"]), true).expect("two"),
        TableReference::partial("s", "t")
    );
    let error =
        object_name_to_table_reference(name(&["a", "b", "c", "d"]), false).expect_err("four");
    assert!(
        error
            .to_string()
            .contains("Unsupported compound identifier 'a.b.c.d'. Expected 1, 2 or 3 parts, got 4"),
        "{error}"
    );
}

#[test]
fn parser_options_and_null_orderings_read_their_settings() {
    let options = ParserOptions::new()
        .with_parse_float_as_decimal(true)
        .with_enable_ident_normalization(true);
    assert!(options.parse_float_as_decimal && options.enable_ident_normalization);
    assert!(!ParserOptions::default().parse_float_as_decimal);
    let orders = [
        ("nulls_max", (false, true)),
        ("nulls_min", (true, false)),
        ("nulls_first", (true, true)),
        ("nulls_last", (false, false)),
    ];
    for (text, (asc, desc)) in orders {
        let ordering = NullOrdering::from_str(text).expect("an ordering");
        assert_eq!(
            (ordering.nulls_first(true), ordering.nulls_first(false)),
            (asc, desc),
            "{text}"
        );
    }
    let error = NullOrdering::from_str("sideways").expect_err("unknown");
    assert!(error.to_string().contains("Unknown null ordering"), "{error}");
    // An unknown text falls back to nulls_max.
    assert!(!NullOrdering::from("sideways").nulls_first(true));
}
