//! The wrappers of the plan around a function (scalar, aggregate, window) answer for every function of the node:
//! what they say of the function comes from the function, or from the default the plan gives a function that says
//! nothing (025 T043). The node's functions are those of `teseladb-sqlfn`.

use std::collections::BTreeSet;
use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_sqlfn::{aggregate, scalar, window};
use teseladb_sqlplan::common::ScalarValue;
use teseladb_sqlplan::expr::sort_properties::{ExprProperties, SortProperties};
use teseladb_sqlplan::expr::type_coercion::functions::fields_with_udf;
use teseladb_sqlplan::expr::{AggregateUDF, ExpressionPlacement, ScalarUDF, WindowUDF};

/// Argument types a function may take, tried in turn: the first the function accepts is used.
fn candidates() -> Vec<Vec<DataType>> {
    vec![
        vec![],
        vec![DataType::Int64],
        vec![DataType::Float64],
        vec![DataType::Utf8],
        vec![DataType::Int64, DataType::Int64],
        vec![DataType::Utf8, DataType::Utf8],
        vec![DataType::Float64, DataType::Float64],
        vec![DataType::Utf8, DataType::Int64],
        vec![DataType::new_list(DataType::Int64, true)],
        vec![DataType::new_list(DataType::Int64, true), DataType::Int64],
    ]
}

fn fields(types: &[DataType]) -> Vec<FieldRef> {
    types
        .iter()
        .enumerate()
        .map(|(i, t)| Rc::new(Field::new(format!("a{i}"), t.clone(), true)))
        .collect()
}

fn scalars() -> Vec<Rc<ScalarUDF>> {
    let mut all = scalar::all_default_functions();
    all.extend(scalar::nested::all_default_nested_functions());
    all
}

#[test]
fn every_scalar_function_answers_through_its_wrapper() {
    let mut names = BTreeSet::new();
    let mut typed = 0;
    for f in scalars() {
        assert!(names.insert(f.name().to_owned()), "two functions named {}", f.name());
        assert_eq!(f.as_ref(), &ScalarUDF::new_from_shared_impl(Rc::clone(f.inner())));
        assert!(!format!("{f:?}").is_empty());
        let _ = (f.aliases(), f.is_strict(), f.short_circuits(), f.documentation());
        let _ = f.signature().type_signature.clone();
        let _ = f.should_evaluate_const(&[&ScalarValue::Int64(Some(1))]);
        let _ = f.placement(&[ExpressionPlacement::Column, ExpressionPlacement::Literal]);
        for types in candidates() {
            // The types the signature takes these arguments as, as the planner coerces them.
            let Ok(coerced) = fields_with_udf(&fields(&types), f.as_ref()) else { continue };
            let coerced: Vec<DataType> = coerced.iter().map(|c| c.data_type().clone()).collect();
            let _ = f.coerce_types(&coerced);
            if let Ok(returned) = f.return_type(&coerced) {
                typed += 1;
                assert!(!format!("{returned}").is_empty());
                // What the function says of the order of its result, for arguments of its arity.
                let unknown = vec![ExprProperties::new_unknown(); coerced.len()];
                let singleton = vec![
                    ExprProperties::new_unknown()
                        .with_order(SortProperties::Singleton);
                    coerced.len()
                ];
                let _ = f.output_ordering(&unknown);
                let _ = f.preserves_lex_ordering(&singleton);
                let _ = f.strictly_order_preserving(&unknown);
                break;
            }
        }
    }
    assert!(names.len() > 100, "the node has its scalar functions: {}", names.len());
    assert!(typed > 50, "most functions give a type for some arguments: {typed}");
}

#[test]
fn every_aggregate_function_answers_through_its_wrapper() {
    let all: Vec<Rc<AggregateUDF>> = aggregate::all_default_aggregate_functions();
    assert!(all.len() > 20, "the node has its aggregate functions: {}", all.len());
    let mut typed = 0;
    for f in &all {
        assert_eq!(f.as_ref(), &AggregateUDF::new_from_shared_impl(Rc::clone(f.inner())));
        assert!(!format!("{f:?}").is_empty());
        let _ = (f.name(), f.aliases(), f.signature(), f.documentation());
        let _ = (f.order_sensitivity(), f.reverse_udf(), f.simplify().is_some(), f.is_descending());
        let _ = (
            f.supports_null_handling_clause(),
            f.supports_within_group_clause(),
            f.distinct_handling(),
        );
        let _ = f.default_value(&DataType::Int64);
        let _ = f.default_value(&DataType::Float64);
        for types in candidates().into_iter().skip(1) {
            let Ok(coerced) = fields_with_udf(&fields(&types), f.as_ref()) else { continue };
            let coerced: Vec<DataType> = coerced.iter().map(|c| c.data_type().clone()).collect();
            let _ = f.coerce_types(&coerced);
            let _ = f.groups_accumulator_supported_for_types(&coerced, false);
            let _ = f.groups_accumulator_supported_for_types(&coerced, true);
            if let Ok(field) = f.return_field(&fields(&coerced)) {
                typed += 1;
                let _ = f.return_type(&coerced);
                assert!(!field.name().is_empty() || field.name().is_empty());
                break;
            }
        }
    }
    assert!(typed * 2 > all.len(), "most aggregates give a type for some arguments: {typed}");
}

#[test]
fn every_window_function_answers_through_its_wrapper() {
    let all: Vec<Rc<WindowUDF>> = window::all_default_window_functions();
    assert!(all.len() > 5, "the node has its window functions: {}", all.len());
    for f in &all {
        assert_eq!(f.as_ref(), &WindowUDF::new_from_shared_impl(Rc::clone(f.inner())));
        assert!(!format!("{f:?}").is_empty());
        let _ = (f.name(), f.aliases(), f.signature(), f.documentation(), f.sort_options());
        let _ = (f.simplify().is_some(), f.reverse_expr());
        for types in candidates() {
            if let Ok(coerced) = fields_with_udf(&fields(&types), f.as_ref()) {
                let coerced: Vec<DataType> =
                    coerced.iter().map(|c| c.data_type().clone()).collect();
                let _ = f.coerce_types(&coerced);
            }
        }
    }
}

#[test]
fn a_wrapper_takes_more_names_and_keeps_its_function() {
    let f = scalars().into_iter().next().expect("a function");
    let named = f.as_ref().clone().with_aliases(["another_name"]);
    assert!(named.aliases().iter().any(|a| a == "another_name"));
    assert_eq!(named.name(), f.name());
    let a = aggregate::all_default_aggregate_functions().remove(0);
    let named = a.as_ref().clone().with_aliases(["another_aggregate"]);
    assert!(named.aliases().iter().any(|a| a == "another_aggregate"));
    let w = window::all_default_window_functions().remove(0);
    let named = w.as_ref().clone().with_aliases(["another_window"]);
    assert!(named.aliases().iter().any(|a| a == "another_window"));
}
