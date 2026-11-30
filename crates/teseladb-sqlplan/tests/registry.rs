//! The function registry kept in memory: a function is found by its name once registered, registering a name
//! again gives back the function it replaces, an unknown name is a planning error, and a registry that keeps
//! only the lookups refuses to register or deregister anything.

use std::rc::Rc;
use teseladb_sqlplan::common::HashSet;

use teseladb_columns::datatypes::DataType;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::planner::ExprPlanner;
use teseladb_sqlplan::expr::registry::{FunctionRegistry, MemoryFunctionRegistry};
use teseladb_sqlplan::expr::{
    AggregateUDF, ColumnarValue, HigherOrderUDF, ScalarUDF, Volatility, WindowUDF, create_udaf,
    create_udf, create_udwf,
};
use teseladb_sqlplan::not_impl_err;

fn scalar(name: &str) -> Rc<ScalarUDF> {
    Rc::new(create_udf(
        name,
        vec![DataType::Int64],
        DataType::Int64,
        Volatility::Immutable,
        Rc::new(|_| Ok(ColumnarValue::Scalar(ScalarValue::Int64(Some(1))))),
    ))
}

fn aggregate(name: &str) -> Rc<AggregateUDF> {
    Rc::new(create_udaf(
        name,
        vec![DataType::Int64],
        Rc::new(DataType::Int64),
        Volatility::Immutable,
        Rc::new(|_| not_impl_err!("never run")),
        Rc::new(vec![DataType::Int64]),
    ))
}

fn window(name: &str) -> Rc<WindowUDF> {
    Rc::new(create_udwf(
        name,
        DataType::Int64,
        Rc::new(DataType::Int64),
        Volatility::Immutable,
        Rc::new(|| not_impl_err!("never run")),
    ))
}

fn names(set: HashSet<String>) -> Vec<String> {
    let mut names: Vec<String> = set.into_iter().collect();
    names.sort();
    names
}

#[test]
fn a_registered_function_is_found_by_its_name() {
    let mut registry = MemoryFunctionRegistry::new();
    assert!(registry.register_udf(scalar("f")).unwrap().is_none());
    assert!(registry.register_udaf(aggregate("g")).unwrap().is_none());
    assert!(registry.register_udwf(window("w")).unwrap().is_none());
    assert_eq!(registry.udf("f").unwrap().name(), "f");
    assert_eq!(registry.udaf("g").unwrap().name(), "g");
    assert_eq!(registry.udwf("w").unwrap().name(), "w");
    assert_eq!(names(registry.udfs()), ["f"]);
    assert_eq!(names(registry.udafs()), ["g"]);
    assert_eq!(names(registry.udwfs()), ["w"]);
    assert!(registry.expr_planners().is_empty());
}

#[test]
fn registering_a_name_again_gives_back_the_function_it_replaces() {
    let mut registry = MemoryFunctionRegistry::new();
    let first = scalar("f");
    registry.register_udf(Rc::clone(&first)).unwrap();
    let replaced = registry.register_udf(scalar("f")).unwrap().expect("the first one");
    assert!(Rc::ptr_eq(&replaced, &first));
    registry.register_udaf(aggregate("g")).unwrap();
    assert!(registry.register_udaf(aggregate("g")).unwrap().is_some());
    registry.register_udwf(window("w")).unwrap();
    assert!(registry.register_udwf(window("w")).unwrap().is_some());
}

#[test]
fn an_unknown_name_is_a_planning_error() {
    let registry = MemoryFunctionRegistry::new();
    for (error, text) in [
        (registry.udf("nope").unwrap_err(), "Function nope not found"),
        (registry.udaf("nope").unwrap_err(), "Aggregate Function nope not found"),
        (registry.udwf("nope").unwrap_err(), "Window Function nope not found"),
    ] {
        assert!(error.to_string().contains(text), "{error}");
    }
}

/// A registry that answers lookups and has nothing to register.
struct ReadOnly;

impl FunctionRegistry for ReadOnly {
    fn udfs(&self) -> HashSet<String> {
        <HashSet<_>>::default()
    }
    fn higher_order_function_names(&self) -> HashSet<String> {
        <HashSet<_>>::default()
    }
    fn higher_order_function(&self, name: &str) -> Result<Rc<HigherOrderUDF>> {
        not_impl_err!("{name}")
    }
    fn udafs(&self) -> HashSet<String> {
        <HashSet<_>>::default()
    }
    fn udwfs(&self) -> HashSet<String> {
        <HashSet<_>>::default()
    }
    fn udf(&self, name: &str) -> Result<Rc<ScalarUDF>> {
        not_impl_err!("{name}")
    }
    fn udaf(&self, name: &str) -> Result<Rc<AggregateUDF>> {
        not_impl_err!("{name}")
    }
    fn udwf(&self, name: &str) -> Result<Rc<WindowUDF>> {
        not_impl_err!("{name}")
    }
    fn expr_planners(&self) -> Vec<Rc<dyn ExprPlanner>> {
        Vec::new()
    }
}

#[test]
fn a_registry_that_only_looks_up_refuses_every_change() {
    let mut registry = ReadOnly;
    let refusals = [
        registry.register_udf(scalar("f")).unwrap_err(),
        registry.register_udaf(aggregate("g")).unwrap_err(),
        registry.register_udwf(window("w")).unwrap_err(),
        registry.deregister_udf("f").unwrap_err(),
        registry.deregister_udaf("g").unwrap_err(),
        registry.deregister_udwf("w").unwrap_err(),
    ];
    for refusal in refusals {
        assert!(refusal.to_string().contains("This feature is not implemented"), "{refusal}");
    }
}
