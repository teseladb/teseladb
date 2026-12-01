//! Logical expressions made physical directly (025 T043, T212): the truth tests of a condition, variables read from
//! their providers, a CASE over a value, and the expressions a physical plan cannot take refused with their reason —
//! as the original's planner of physical expressions makes or refuses them.

use std::rc::Rc;

use teseladb_columns::array::{Array, BooleanArray, Int32Array, RecordBatch};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlexec::physical_expr::create_physical_expr;
use teseladb_sqlplan::common::{DFSchema, HashMap, Result, ScalarValue, Spans};
use teseladb_sqlplan::expr::execution_props::ExecutionProps;
use teseladb_sqlplan::expr::expr::LambdaVariable;
use teseladb_sqlplan::expr::physical_planning_context::PhysicalPlanningContext;
use teseladb_sqlplan::expr::var_provider::{VarProvider, VarType};
use teseladb_sqlplan::expr::{Expr, Like, LogicalPlanBuilder, col, exists, lit, placeholder, when};

fn schema() -> Schema {
    Schema::new(vec![
        Field::new("f", DataType::Boolean, true),
        Field::new("n", DataType::Int32, true),
    ])
}

fn batch() -> RecordBatch {
    RecordBatch::try_new(
        Rc::new(schema()),
        vec![
            Rc::new(BooleanArray::from(vec![Some(true), Some(false), None])),
            Rc::new(Int32Array::from(vec![Some(1), Some(2), None])),
        ],
    )
    .expect("a batch")
}

fn make(
    expr: &Expr,
    props: &ExecutionProps,
) -> Result<Rc<dyn teseladb_sqlexec::physical_expr::PhysicalExpr>> {
    let schema = DFSchema::try_from(schema())?;
    create_physical_expr(expr, &schema, props, &PhysicalPlanningContext::default())
}

/// The value of `expr` in each row of [`batch`].
fn rows(expr: &Expr, props: &ExecutionProps) -> Vec<ScalarValue> {
    let physical = make(expr, props).unwrap_or_else(|e| panic!("{expr}: {e}"));
    let array = physical.evaluate(&batch()).expect("evaluated").into_array(3).expect("an array");
    (0..array.len()).map(|i| ScalarValue::try_from_array(&array, i).expect("a value")).collect()
}

fn flags(values: [bool; 3]) -> Vec<ScalarValue> {
    values.iter().map(|v| ScalarValue::Boolean(Some(*v))).collect()
}

#[test]
fn the_truth_tests_of_a_condition_never_give_null() {
    let props = ExecutionProps::new();
    let f = || col("f");
    assert_eq!(rows(&f().is_true(), &props), flags([true, false, false]));
    assert_eq!(rows(&f().is_not_true(), &props), flags([false, true, true]));
    assert_eq!(rows(&f().is_false(), &props), flags([false, true, false]));
    assert_eq!(rows(&f().is_not_false(), &props), flags([true, false, true]));
    assert_eq!(rows(&f().is_unknown(), &props), flags([false, false, true]));
    assert_eq!(rows(&f().is_not_unknown(), &props), flags([true, true, false]));
}

#[test]
fn a_case_over_a_value_compares_it_with_each_branch() {
    let props = ExecutionProps::new();
    let case = Expr::Case(teseladb_sqlplan::expr::Case {
        expr: Some(Box::new(col("n"))),
        when_then_expr: vec![(Box::new(lit(1)), Box::new(lit("one")))],
        else_expr: Some(Box::new(lit("other"))),
    });
    let utf8 = |s: Option<&str>| ScalarValue::Utf8(s.map(str::to_string));
    assert_eq!(rows(&case, &props), [utf8(Some("one")), utf8(Some("other")), utf8(Some("other"))]);
    let searched = when(col("n").gt(lit(1)), lit("big")).end().expect("a case");
    assert_eq!(rows(&searched, &props), [utf8(None), utf8(Some("big")), utf8(None)]);
}

#[derive(Debug)]
struct Variables;

impl VarProvider for Variables {
    fn get_value(&self, names: Vec<String>) -> Result<ScalarValue> {
        Ok(ScalarValue::Utf8(Some(names.join("."))))
    }

    fn get_type(&self, _: &[String]) -> Option<DataType> {
        Some(DataType::Utf8)
    }
}

fn variable(names: &[&str]) -> Expr {
    Expr::ScalarVariable(
        Rc::new(Field::new("v", DataType::Utf8, true)),
        names.iter().map(|n| n.to_string()).collect(),
    )
}

#[test]
fn a_variable_is_read_from_the_provider_of_its_kind() {
    let mut props = ExecutionProps::new();
    let none = make(&variable(&["@@version"]), &props).expect_err("no provider");
    assert!(none.to_string().contains("No system variable provider found"), "{none}");
    let none = make(&variable(&["@name"]), &props).expect_err("no provider");
    assert!(none.to_string().contains("No user defined variable provider found"), "{none}");

    let provider: Rc<dyn VarProvider> = Rc::new(Variables);
    props.var_providers = Some(<HashMap<_, _>>::from_iter([
        (VarType::System, Rc::clone(&provider)),
        (VarType::UserDefined, provider),
    ]));
    let text = |s: &str| ScalarValue::Utf8(Some(s.to_string()));
    assert_eq!(rows(&variable(&["@@version"]), &props), vec![text("@@version"); 3]);
    assert_eq!(rows(&variable(&["@name", "part"]), &props), vec![text("@name.part"); 3]);
}

#[test]
fn what_a_physical_plan_cannot_take_is_refused_with_its_reason() {
    let props = ExecutionProps::new();
    let refused = |expr: Expr, reason: &str| {
        let error = make(&expr, &props).expect_err(reason);
        assert!(error.to_string().contains(reason), "{expr}: {error}");
    };
    refused(placeholder("$1"), "Placeholder '$1' was not provided a value for execution.");
    let similar =
        Expr::SimilarTo(Like::new(false, Box::new(col("f")), Box::new(lit("a")), Some('!'), false));
    refused(similar, "SIMILAR TO does not support escape_char yet");
    let like =
        Expr::Like(Like::new(false, Box::new(col("f")), Box::new(lit("a")), Some('!'), false));
    refused(like, "LIKE does not support escape_char other than the backslash");
    let unresolved =
        Expr::LambdaVariable(LambdaVariable { name: "x".into(), field: None, spans: Spans::new() });
    refused(unresolved, "unresolved LambdaVariable x");
    let unbound = Expr::LambdaVariable(LambdaVariable {
        name: "x".into(),
        field: Some(Rc::new(Field::new("x", DataType::Int32, true))),
        spans: Spans::new(),
    });
    refused(unbound, "qualifier for lambda variable x not found");
    let empty = LogicalPlanBuilder::empty(true).build().expect("a plan");
    refused(exists(Rc::new(empty)), "does not support logical expression");
}
