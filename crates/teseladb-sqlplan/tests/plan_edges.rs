//! The edges of the pieces the plan is made of (025 T043), as the original answers them: parameters and named
//! arguments that do not fit, the text of nullable logical types, names compared across their parts, a time zone
//! option put back, statistics of nulls, coercions told apart and the cached arrays past their bound.

use std::rc::Rc;

use teseladb_columns::array::Array;
use teseladb_columns::datatypes::Schema;
use teseladb_columns::datatypes::{DataType, Field, Fields};
use teseladb_sqlparse::dialect::Dialect;
use teseladb_sqlparse::parser::Parser;
use teseladb_sqlplan::common::config::{ConfigField, ConfigTimeZone};
use teseladb_sqlplan::common::pruning::{PrunableStatistics, PruningStatistics};
use teseladb_sqlplan::common::stats::Precision;
use teseladb_sqlplan::common::types::{LogicalField, NativeType, logical_binary};
use teseladb_sqlplan::common::utils::proxy::VecAllocExt;
use teseladb_sqlplan::common::{Column, HashSet, Statistics};
use teseladb_sqlplan::common::{
    ColumnStatistics, NullHandling, ParamValues, Result, ScalarValue, TableReference, UnnestOptions,
};
use teseladb_sqlplan::expr::arguments::{ArgumentName, resolve_function_arguments};
use teseladb_sqlplan::expr::lit;
use teseladb_sqlplan::expr::window_frame::{WindowFrame, WindowFrameBound, WindowFrameUnits};
use teseladb_sqlplan::expr_common::signature::{Coercion, TypeSignatureClass};
use teseladb_sqlplan::sql::resolve::resolve_table_references;

#[test]
fn a_list_of_parameters_of_another_length_is_refused() {
    let params = ParamValues::from(vec![ScalarValue::Int32(Some(1))]);
    let fields = [
        Rc::new(Field::new("a", DataType::Int32, true)),
        Rc::new(Field::new("b", DataType::Int32, true)),
    ];
    let refused = params.verify_fields(&fields).expect_err("two placeholders, one value");
    assert!(refused.to_string().contains("Expected 2 parameters, got 1"), "{refused}");
}

#[test]
fn named_arguments_that_do_not_fit_the_parameters_are_refused() {
    let names = ["a".to_string()];
    let unequal = resolve_function_arguments(&names, vec![lit(1)], vec![]).expect_err("lengths");
    assert!(unequal.to_string().contains("args length (1) != arg_names length (0)"), "{unequal}");
    let named = Some(ArgumentName { value: "a".to_string(), is_quoted: false });
    let too_many =
        resolve_function_arguments(&names, vec![lit(1), lit(2), lit(3)], vec![None, None, named])
            .expect_err("two positional arguments for one parameter");
    assert!(too_many.to_string().contains("Too many positional arguments"), "{too_many}");
}

#[test]
fn nullable_lists_and_maps_are_written_without_non_null() {
    let item = Rc::new(Field::new("item", DataType::Int32, true));
    assert_eq!(
        NativeType::from(DataType::FixedSizeList(Rc::clone(&item), 2)).to_string(),
        "FixedSizeList(2 x Int32)"
    );
    let entries = Fields::from(vec![
        Field::new("key", DataType::Utf8, false),
        Field::new("value", DataType::Int32, true),
    ]);
    let map = DataType::Map(Rc::new(Field::new("entries", DataType::Struct(entries), true)), false);
    assert_eq!(
        NativeType::from(map).to_string(),
        r#"Map(Struct("key": non-null String, "value": Int32))"#,
        "the entries may be null, their keys may not"
    );
}

#[test]
fn logical_fields_differ_by_name_and_by_type() {
    let a = LogicalField::from(&Field::new("a", DataType::Int32, true));
    assert_eq!(a, LogicalField::from(&Field::new("a", DataType::Int32, true)));
    assert_ne!(a, LogicalField::from(&Field::new("b", DataType::Int32, true)));
    assert_ne!(a, LogicalField::from(&Field::new("a", DataType::Utf8, true)));
}

#[test]
fn a_full_name_is_resolved_equal_only_to_its_table_and_schema() {
    let full = TableReference::full("c", "s", "t");
    assert!(full.resolved_eq(&TableReference::bare("t")));
    assert!(!full.resolved_eq(&TableReference::bare("u")));
    assert!(!full.resolved_eq(&TableReference::partial("x", "t")));
    assert!(!full.resolved_eq(&TableReference::full("d", "s", "t")));
}

#[test]
fn a_name_read_without_keeping_its_case_is_lower_case_unless_quoted() {
    assert_eq!(
        TableReference::parse_str_normalized("Shop.Orders", false),
        TableReference::partial("shop", "orders")
    );
    assert_eq!(
        TableReference::parse_str_normalized("\"Shop\".Orders", false),
        TableReference::partial("Shop", "orders")
    );
}

#[test]
fn the_time_zone_option_is_put_back_to_none() -> Result<()> {
    let mut zone: Option<ConfigTimeZone> = None;
    ConfigField::set(&mut zone, "", "+01:00")?;
    assert!(zone.is_some());
    assert!(ConfigField::reset(&mut zone, "nested").is_err());
    assert!(zone.is_some(), "a refused reset changes nothing");
    ConfigField::reset(&mut zone, "")?;
    assert!(zone.is_none());
    Ok(())
}

#[test]
fn a_column_whose_bounds_are_null_is_no_singleton() {
    let mut nulls = ColumnStatistics::new_unknown();
    nulls.min_value = Precision::Exact(ScalarValue::Int32(None));
    nulls.max_value = Precision::Exact(ScalarValue::Int32(None));
    assert!(!nulls.is_singleton());
    let mut one = ColumnStatistics::new_unknown();
    one.min_value = Precision::Exact(ScalarValue::Int32(Some(4)));
    one.max_value = Precision::Exact(ScalarValue::Int32(Some(4)));
    assert!(one.is_singleton());
}

#[test]
fn unnest_options_that_keep_nulls_preserve_them() {
    let options = UnnestOptions::new().with_preserve_nulls(true);
    assert!(matches!(options.null_handling, NullHandling::Preserve));
    let options = UnnestOptions::new().with_preserve_nulls(false);
    assert!(matches!(options.null_handling, NullHandling::Drop));
}

#[test]
fn coercions_are_equal_only_with_the_same_casts() {
    let exact = Coercion::new_exact(TypeSignatureClass::Timestamp);
    let implicit = Coercion::new_implicit(TypeSignatureClass::Timestamp, vec![], NativeType::Int64);
    assert_ne!(exact, implicit);
    let from_binary = Coercion::new_implicit(
        TypeSignatureClass::Timestamp,
        vec![TypeSignatureClass::Native(logical_binary())],
        NativeType::Int64,
    );
    assert_ne!(implicit, from_binary);
    assert_eq!(
        implicit,
        Coercion::new_implicit(TypeSignatureClass::Timestamp, vec![], NativeType::Int64)
    );
}

#[test]
fn a_null_argument_keeps_its_type_for_classes_without_a_default() -> Result<()> {
    for class in [TypeSignatureClass::Interval, TypeSignatureClass::Duration] {
        assert_eq!(class.default_casted_type(&NativeType::Null, &DataType::Null)?, DataType::Null);
    }
    assert_eq!(
        TypeSignatureClass::Binary.default_casted_type(&NativeType::Null, &DataType::Null)?,
        DataType::Binary
    );
    assert!(
        TypeSignatureClass::Binary
            .default_casted_type(&NativeType::Int64, &DataType::Int64)
            .is_err()
    );
    Ok(())
}

#[test]
fn arrays_past_the_bound_of_the_cache_are_built_each_time() -> Result<()> {
    let rows = 1024 * 1024 + 1;
    let nulls = ScalarValue::Null.to_array_of_size(rows)?;
    assert_eq!((nulls.len(), nulls.data_type()), (rows, &DataType::Null));
    let dictionary =
        ScalarValue::Dictionary(Box::new(DataType::Int8), Box::new(ScalarValue::Int32(Some(1))));
    let keys = dictionary.to_array_of_size(rows)?;
    assert_eq!((keys.len(), keys.null_count()), (rows, 0));
    Ok(())
}

#[test]
fn show_columns_names_the_table_it_shows_when_it_has_one() -> Result<()> {
    let tables = |sql: &str| -> Result<Vec<String>> {
        let statement = Parser::parse_sql(&Dialect, sql)?.remove(0);
        let (tables, _) = resolve_table_references(&statement, true)?;
        Ok(tables.iter().map(ToString::to_string).collect())
    };
    assert_eq!(tables("SHOW COLUMNS FROM orders")?, ["orders"]);
    assert!(tables("SHOW COLUMNS IN DATABASE LIMIT 1")?.is_empty());
    Ok(())
}

#[test]
fn a_frame_that_ends_unbounded_before_the_row_is_causal() {
    let unbounded = || WindowFrameBound::Preceding(ScalarValue::Int64(None));
    for units in [WindowFrameUnits::Range, WindowFrameUnits::Groups] {
        assert!(WindowFrame::new_bounds(units, unbounded(), unbounded()).is_causal(), "{units:?}");
    }
    let one_before = WindowFrameBound::Preceding(ScalarValue::UInt64(Some(1)));
    assert!(WindowFrame::new_bounds(WindowFrameUnits::Groups, unbounded(), one_before).is_causal());
}

#[test]
#[expect(deprecated, reason = "the statistics of partitions are still planned with")]
fn partitions_without_values_or_with_only_nulls_prune_nothing() -> Result<()> {
    use teseladb_sqlplan::common::pruning::PartitionPruningStatistics;
    let field = Rc::new(Field::new("a", DataType::Int32, true));
    let none = PartitionPruningStatistics::try_new(vec![], vec![Rc::clone(&field)])?;
    assert!(none.min_values(&Column::from_name("a")).is_none());
    let nulls = PartitionPruningStatistics::try_new(
        vec![vec![ScalarValue::Int32(None)], vec![ScalarValue::Int32(None)]],
        vec![field],
    )?;
    let values = HashSet::from_iter([ScalarValue::Int32(Some(1))]);
    assert!(nulls.contained(&Column::from_name("a"), &values).is_none());
    Ok(())
}

#[test]
fn only_exact_statistics_of_a_container_are_read() {
    let schema = Rc::new(Schema::new(vec![Field::new("a", DataType::Int32, true)]));
    let mut exact = Statistics::new_unknown(&schema);
    exact.num_rows = Precision::Exact(10);
    exact.column_statistics[0].min_value = Precision::Exact(ScalarValue::Int32(Some(1)));
    exact.column_statistics[0].null_count = Precision::Exact(2);
    let mut inexact = Statistics::new_unknown(&schema);
    inexact.num_rows = Precision::Inexact(10);
    inexact.column_statistics[0].min_value = Precision::Inexact(ScalarValue::Int32(Some(1)));
    inexact.column_statistics[0].null_count = Precision::Inexact(2);
    let stats = PrunableStatistics::new(vec![Rc::new(exact), Rc::new(inexact)], schema);
    let a = Column::from_name("a");
    // The container without an exact least value gives an untyped null, so the least values do not make one
    // array: the column has no statistic and prunes nothing.
    assert!(stats.min_values(&a).is_none());
    let nulls = stats.null_counts(&a).expect("one exact null count");
    assert_eq!((nulls.len(), nulls.null_count()), (2, 1));
    let rows = stats.row_counts().expect("one exact row count");
    assert_eq!((rows.len(), rows.null_count()), (2, 1));
}

#[test]
fn pushing_into_a_vector_counts_what_it_grows_by() {
    let mut accounted = 27;
    let mut values: Vec<u32> = Vec::new();
    values.push_accounted(1, &mut accounted);
    assert_eq!(accounted, 27 + values.allocated_size());
    let after_first = accounted;
    values.push_accounted(2, &mut accounted);
    assert_eq!(accounted, after_first, "the room was there");
}
