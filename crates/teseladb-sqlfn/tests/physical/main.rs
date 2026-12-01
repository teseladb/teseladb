//! The physical expressions the functions are built over (025 FR-012): casts, columns and literals, as the
//! planner compares, hashes, rebuilds and bounds them.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use teseladb_columns::compute::{CastOptions, SortOptions};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_columns::schema::extension::EXTENSION_TYPE_NAME_KEY;
use teseladb_columns::util::display::FormatOptions;
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{
    CastExpr, Column, Literal, cast, cast_with_target_field, col, with_new_schema,
};
use teseladb_sqlplan::common::{HashMap, Result, ScalarValue};
use teseladb_sqlplan::expr_common::interval_arithmetic::Interval;
use teseladb_sqlplan::expr_common::placement::ExpressionPlacement;
use teseladb_sqlplan::expr_common::sort_properties::{ExprProperties, SortProperties};

fn hash_of(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn two_columns() -> Schema {
    Schema::new(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Int32, true),
    ])
}

fn metadata(value: &str) -> HashMap<String, String> {
    <HashMap<_, _>>::from_iter([("k".to_string(), value.to_string())])
}

fn target(kind: DataType, nullable: bool, value: &str) -> Rc<Field> {
    Rc::new(Field::new("target", kind, nullable).with_metadata(metadata(value)))
}

#[test]
fn casts_are_equal_and_hash_alike_only_when_every_part_agrees() -> Result<()> {
    let schema = two_columns();
    let a = col("a", &schema)?;
    let b = col("b", &schema)?;
    let explicit =
        CastExpr::new_with_target_field(Rc::clone(&a), target(DataType::Int64, true, "1"), None);
    // The name of the target field does not matter.
    let renamed = CastExpr::new_with_target_field(
        Rc::clone(&a),
        Rc::new(Field::new("other", DataType::Int64, true).with_metadata(metadata("1"))),
        None,
    );
    assert_eq!(explicit, renamed);
    assert_eq!(hash_of(&explicit), hash_of(&renamed));

    let other_child = CastExpr::new_with_target_field(b, target(DataType::Int64, true, "1"), None);
    let other_type =
        CastExpr::new_with_target_field(Rc::clone(&a), target(DataType::Utf8, true, "1"), None);
    let other_metadata =
        CastExpr::new_with_target_field(Rc::clone(&a), target(DataType::Int64, true, "2"), None);
    let other_nullability =
        CastExpr::new_with_target_field(Rc::clone(&a), target(DataType::Int64, false, "1"), None);
    for other in [&other_child, &other_type, &other_metadata, &other_nullability] {
        assert_ne!(&explicit, other);
    }

    let type_only = CastExpr::new(Rc::clone(&a), DataType::Int64, None);
    let same = CastExpr::new(a, DataType::Int64, None);
    assert_eq!(type_only, same);
    assert_eq!(hash_of(&type_only), hash_of(&same));
    assert_ne!(type_only, explicit);
    Ok(())
}

#[test]
fn a_cast_rebuilt_with_a_new_child_keeps_its_options() -> Result<()> {
    let schema = two_columns();
    let safe = CastOptions { safe: true, format_options: FormatOptions::new() };
    let cast = CastExpr::new(col("a", &schema)?, DataType::Int64, Some(safe));
    let rebuilt = cast.with_new_expr_and_target_field(
        col("b", &schema)?,
        Rc::new(Field::new("x", DataType::Utf8, false)),
    );
    assert_eq!(rebuilt.expr().to_string(), "b@1");
    assert_eq!(rebuilt.cast_type(), &DataType::Utf8);
    assert_eq!(rebuilt.target_nullable(), Some(false));
    assert!(rebuilt.cast_options().safe);
    Ok(())
}

#[test]
fn the_bounds_of_a_cast_are_its_child_bounds_in_the_new_type() -> Result<()> {
    let schema = two_columns();
    let cast = CastExpr::new(col("a", &schema)?, DataType::Int64, None);
    let input = Interval::make(Some(1_i32), Some(5_i32))?;
    assert_eq!(cast.evaluate_bounds(&[&input])?, Interval::make(Some(1_i64), Some(5_i64))?);
    Ok(())
}

fn ordered(kind: &DataType) -> Result<ExprProperties> {
    Ok(ExprProperties::new_unknown()
        .with_order(SortProperties::Ordering(SortOptions::default()))
        .with_range(Interval::make_unbounded(kind)?)
        .with_strictly_order_preserving(true))
}

fn cast_properties(source: &DataType, to: DataType, safe: bool) -> Result<ExprProperties> {
    let schema = Schema::new(vec![Field::new("a", source.clone(), true)]);
    let options = CastOptions { safe, format_options: FormatOptions::new() };
    CastExpr::new(col("a", &schema)?, to, Some(options)).get_properties(&[ordered(source)?])
}

#[test]
fn a_cast_keeps_the_order_of_its_child_only_where_the_conversion_keeps_it() -> Result<()> {
    // Narrowing numbers keeps the order but not its strictness.
    let narrow = cast_properties(&DataType::Int64, DataType::Int8, false)?;
    assert!(matches!(narrow.sort_properties, SortProperties::Ordering(_)));
    assert!(!narrow.strictly_order_preserving);
    // Booleans as numbers keep their order.
    let boolean = cast_properties(&DataType::Boolean, DataType::Int32, false)?;
    assert!(matches!(boolean.sort_properties, SortProperties::Ordering(_)));
    // Numbers as texts do not.
    let text = cast_properties(&DataType::Int64, DataType::Utf8, false)?;
    assert!(matches!(text.sort_properties, SortProperties::Unordered));
    // A cast that gives null where it fails may break the place of the nulls.
    let safe = cast_properties(&DataType::Int64, DataType::Int8, true)?;
    assert!(matches!(safe.sort_properties, SortProperties::Unordered));
    Ok(())
}

#[test]
fn a_cast_to_the_same_type_is_the_expression_itself_unless_it_drops_an_extension() -> Result<()> {
    let schema = two_columns();
    let same = cast(col("a", &schema)?, &schema, DataType::Int32)?;
    assert_eq!(same.to_string(), "a@0");

    let extension = <HashMap<_, _>>::from_iter([(
        EXTENSION_TYPE_NAME_KEY.to_string(),
        "an.extension".to_string(),
    )]);
    let schema = Schema::new(vec![Field::new("a", DataType::Int32, true).with_metadata(extension)]);
    let type_only = Rc::new(Field::new("", DataType::Int32, true));
    let stripped = cast_with_target_field(col("a", &schema)?, &schema, &type_only, None)?;
    assert_eq!(stripped.to_string(), "CAST(a@0 AS Int32)");
    let field = stripped.return_field(&schema)?;
    assert!(!field.metadata().contains_key(EXTENSION_TYPE_NAME_KEY));
    Ok(())
}

#[test]
fn columns_and_literals_say_where_they_are_placed_and_keep_themselves_as_their_children()
-> Result<()> {
    assert!(matches!(Column::new("a", 0).placement(), ExpressionPlacement::Column));
    let literal = Literal::new(ScalarValue::Int64(Some(5)));
    assert!(matches!(literal.placement(), ExpressionPlacement::Literal));
    let rebuilt = Rc::new(literal).with_new_children(vec![])?;
    assert_eq!(rebuilt.to_string(), "5");
    Ok(())
}

#[test]
fn a_column_past_the_end_of_a_new_schema_is_refused() -> Result<()> {
    let schema = two_columns();
    let narrow = Rc::new(Schema::new(vec![Field::new("a", DataType::Int32, true)]));
    let found = with_new_schema(col("b", &schema)?, &narrow);
    let error = found.expect_err("a schema without the column");
    assert!(
        error.to_string().contains("New schema has fewer columns than original schema"),
        "{error}"
    );
    Ok(())
}
