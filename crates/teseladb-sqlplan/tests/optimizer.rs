//! The rules that rewrite a plan (025 FR-009): a statement planned, analysed and optimized end to end, and the
//! physical expressions the node gives the rules to fold constants with.

use std::fmt;
use std::rc::Rc;
use teseladb_sqlplan::common::HashMap;

use teseladb_columns::array::RecordBatch;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{DFSchema, Result, ScalarValue, SqlError, TableReference};
use teseladb_sqlplan::expr::execution_props::ExecutionProps;
use teseladb_sqlplan::expr::logical_plan::builder::table_source;
use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
use teseladb_sqlplan::expr::planner::ContextProvider;
use teseladb_sqlplan::expr::{
    AggregateUDF, BinaryExpr, ColumnarValue, Expr, HigherOrderUDF, LogicalPlan, Operator,
    ScalarUDF, TableSource, WindowUDF,
};
use teseladb_sqlplan::optimizer::evaluator::set_physical_expr_creator;
use teseladb_sqlplan::optimizer::{Analyzer, Optimizer, OptimizerConfig, OptimizerContext};
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
use teseladb_sqlplan::sql::planner::SqlToRel;

struct Catalogue {
    tables: HashMap<&'static str, Rc<dyn TableSource>>,
    options: ConfigOptions,
}

impl Catalogue {
    fn new() -> Self {
        let orders = Schema::new(vec![
            Field::new("id", DataType::Int64, false),
            Field::new("total", DataType::Float64, true),
            Field::new("city", DataType::Utf8, true),
        ]);
        let lines = Schema::new(vec![
            Field::new("order_id", DataType::Int64, false),
            Field::new("qty", DataType::Int64, true),
        ]);
        let tables = <HashMap<_, _>>::from_iter([
            ("orders", table_source(&orders)),
            ("lines", table_source(&lines)),
        ]);
        Self { tables, options: ConfigOptions::default() }
    }
}

impl ContextProvider for Catalogue {
    fn get_table_source(&self, name: TableReference) -> Result<Rc<dyn TableSource>> {
        self.tables
            .get(name.table())
            .cloned()
            .ok_or_else(|| SqlError::Plan(format!("table '{name}' not found")))
    }

    fn get_function_meta(&self, _name: &str) -> Option<Rc<ScalarUDF>> {
        None
    }

    fn get_higher_order_meta(&self, _name: &str) -> Option<Rc<HigherOrderUDF>> {
        None
    }

    fn get_aggregate_meta(&self, _name: &str) -> Option<Rc<AggregateUDF>> {
        None
    }

    fn get_window_meta(&self, _name: &str) -> Option<Rc<WindowUDF>> {
        None
    }

    fn get_variable_type(&self, _variable_names: &[String]) -> Option<DataType> {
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

/// The text of the optimized plan of a statement.
fn optimized(sql: &str) -> Result<String> {
    let statement = Parser::parse_sql(&Dialect, sql)?.remove(0);
    let catalogue = Catalogue::new();
    let plan: LogicalPlan = SqlToRel::new(&catalogue).sql_statement_to_plan(statement)?;
    let config = OptimizerContext::new().with_skip_failing_rules(false);
    let plan = Analyzer::new().execute_and_check(plan, &config.options(), |_, _| {})?;
    let plan = Optimizer::new().optimize(plan, &config, |_, _| {})?;
    Ok(plan.display_indent().to_string())
}

/// What the execution gives the rules, reduced to what these tests need: the sum of two `Int64` literals.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Sum(i64, i64);

impl fmt::Display for Sum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} + {}", self.0, self.1)
    }
}

impl PhysicalExpr for Sum {
    fn return_field(&self, _input_schema: &Schema) -> Result<FieldRef> {
        Ok(Rc::new(Field::new("sum", DataType::Int64, false)))
    }

    fn evaluate(&self, _batch: &RecordBatch) -> Result<ColumnarValue> {
        Ok(ColumnarValue::Scalar(ScalarValue::Int64(Some(self.0 + self.1))))
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![]
    }

    fn with_new_children(
        self: Rc<Self>,
        _children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(self)
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

fn sums(
    expr: &Expr,
    _schema: &DFSchema,
    _props: &ExecutionProps,
    _context: &PhysicalPlanningContext,
) -> Result<Rc<dyn PhysicalExpr>> {
    let literal = |e: &Expr| match e {
        Expr::Literal(ScalarValue::Int64(Some(v)), _) => Some(*v),
        _ => None,
    };
    match expr {
        Expr::BinaryExpr(BinaryExpr { left, op: Operator::Plus, right }) => {
            match (literal(left), literal(right)) {
                (Some(l), Some(r)) => Ok(Rc::new(Sum(l, r))),
                _ => Err(SqlError::NotImplemented(format!("{expr}"))),
            }
        }
        _ => Err(SqlError::NotImplemented(format!("{expr}"))),
    }
}

#[test]
fn a_statement_is_planned_analysed_and_optimized() -> Result<()> {
    // The source takes the whole filter, and without physical expressions the constant keeps its cast.
    assert_eq!(
        optimized("SELECT id FROM orders WHERE total > 10 AND city = 'Madrid'")?,
        "TableScan: orders projection=[id], full_filters=[orders.total > CAST(Int64(10) AS Float64), orders.city = Utf8(\"Madrid\")]"
    );
    // A filter over a join goes down to the side it reads, and the join becomes an inner one on its keys.
    let joined = optimized(
        "SELECT o.id, l.qty FROM orders AS o, lines AS l WHERE o.id = l.order_id AND l.qty > 2",
    )?;
    assert!(joined.contains("Inner Join: o.id = l.order_id"), "{joined}");
    assert!(joined.contains("full_filters=[lines.qty > Int64(2)]"), "{joined}");
    Ok(())
}

#[test]
fn constants_are_folded_with_the_physical_expressions_the_node_gives() -> Result<()> {
    // A thread without them keeps a constant expression as it is written.
    let previous = set_physical_expr_creator(None);
    let kept = optimized("SELECT id FROM orders WHERE id = 1 + 2")?;
    assert!(kept.contains("Int64(1) + Int64(2)"), "{kept}");

    set_physical_expr_creator(Some(sums));
    let folded = optimized("SELECT id FROM orders WHERE id = 1 + 2")?;
    assert!(folded.contains("orders.id = Int64(3)"), "{folded}");

    set_physical_expr_creator(previous);
    Ok(())
}

#[test]
fn a_thread_without_physical_expressions_evaluates_nothing_and_says_why() {
    use teseladb_sqlplan::optimizer::evaluator::{can_evaluate, create_physical_expr};
    // A thread of its own, which no other test gave a creator.
    std::thread::spawn(|| {
        assert!(!can_evaluate());
        let expr = teseladb_sqlplan::expr::lit(1_i64);
        let schema = teseladb_sqlplan::common::DFSchema::empty();
        let props = teseladb_sqlplan::expr::execution_props::ExecutionProps::new();
        let context =
            teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext::default();
        let refused = create_physical_expr(&expr, &schema, &props, &context);
        assert!(refused.is_err());
        // Giving one returns the one it had, none here, and the thread can evaluate from then on.
        assert!(set_physical_expr_creator(Some(sums)).is_none());
        assert!(can_evaluate());
        assert!(set_physical_expr_creator(None).is_some());
        assert!(!can_evaluate());
    })
    .join()
    .expect("the case");
}

#[test]
fn a_plan_too_tall_to_optimize_is_refused_before_the_rules_walk_it() {
    let tables: String =
        (1..2_000).map(|n| format!(" JOIN orders AS t{n} ON t0.id = t{n}.id")).collect();
    let sql = format!("SELECT t0.id FROM orders AS t0{tables}");
    // Planned where the node plans: on the stack of the analysis.
    let work = std::thread::Builder::new()
        .stack_size(teseladb_sqlparse::depth::STACK_BYTES)
        .spawn(move || optimized(&sql).map_err(|error| error.to_string()));
    let refused = work.expect("a thread").join().expect("no overflow").expect_err("too tall");
    assert!(refused.contains("RecursionLimitExceeded"), "{refused}");
}
