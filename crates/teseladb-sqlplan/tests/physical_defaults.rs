//! What a physical expression does when it does not say otherwise (025 T043, T212), and the scatter of values back
//! to the rows a mask selects: evaluation over a selection of rows, bounds, constraints, statistics, properties and
//! children kept or replaced; and for every kind of column, scattered values land in the selected rows and nulls
//! in the others, as the original's defaults and scatter answer.

#![expect(
    deprecated,
    reason = "the statistics of the original's expressions are still defaults of the trait"
)]

use std::fmt::{self, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, Int32Array};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_columns::record_batch::RecordBatch;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::expr_common::interval_arithmetic::Interval;
use teseladb_sqlplan::expr_common::placement::ExpressionPlacement;
use teseladb_sqlplan::expr_common::sort_properties::SortProperties;
use teseladb_sqlplan::expr_common::statistics::Distribution;
use teseladb_sqlplan::physical_common::physical_expr::{
    PhysicalExpr, format_physical_expr_list, with_new_children_if_necessary,
};
use teseladb_sqlplan::physical_common::utils::{ExprPropertiesNode, scatter};

/// An expression that relies on the trait's defaults for all it can.
#[derive(Debug, PartialEq, Eq)]
enum Probe {
    /// The column at an index of the batch.
    Column(usize),
    /// One value for every row.
    Fixed(ScalarValue),
    /// Bounds given, and the constraints it would propagate to its children.
    Bounded { out: Interval, propagated: Option<Vec<Interval>> },
    /// A node over other expressions.
    Node(Vec<Rc<dyn PhysicalExpr>>),
}

impl Hash for Probe {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
    }
}

impl Display for Probe {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "probe")
    }
}

impl PhysicalExpr for Probe {
    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        Ok(match self {
            Probe::Column(i) => ColumnarValue::Array(Rc::clone(batch.column(*i))),
            Probe::Fixed(value) => ColumnarValue::Scalar(value.clone()),
            Probe::Bounded { .. } | Probe::Node(_) => ColumnarValue::Scalar(ScalarValue::Null),
        })
    }

    fn return_field(&self, input_schema: &Schema) -> Result<FieldRef> {
        let data_type = match self {
            Probe::Column(i) => input_schema.field(*i).data_type().clone(),
            Probe::Fixed(value) => value.data_type(),
            Probe::Bounded { out, .. } => out.data_type(),
            Probe::Node(_) => DataType::Null,
        };
        Ok(Rc::new(Field::new("probe", data_type, true)))
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        match self {
            Probe::Node(children) => children.iter().collect(),
            _ => vec![],
        }
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(match self.as_ref() {
            Probe::Node(_) => Rc::new(Probe::Node(children)),
            _ => self,
        })
    }

    fn evaluate_bounds(&self, children: &[&Interval]) -> Result<Interval> {
        match self {
            Probe::Bounded { out, .. } => Ok(out.clone()),
            _ => Ok(children[0].clone()),
        }
    }

    fn propagate_constraints(
        &self,
        _interval: &Interval,
        _children: &[&Interval],
    ) -> Result<Option<Vec<Interval>>> {
        match self {
            Probe::Bounded { propagated, .. } => Ok(propagated.clone()),
            _ => Ok(Some(vec![])),
        }
    }

    fn fmt_sql(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "probe")
    }
}

/// An expression with none of the trait's optional methods.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Bare;

impl Display for Bare {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "bare")
    }
}

impl PhysicalExpr for Bare {
    fn evaluate(&self, _: &RecordBatch) -> Result<ColumnarValue> {
        Ok(ColumnarValue::Scalar(ScalarValue::Null))
    }

    fn return_field(&self, _: &Schema) -> Result<FieldRef> {
        Ok(Rc::new(Field::new("bare", DataType::Null, true)))
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![]
    }

    fn with_new_children(
        self: Rc<Self>,
        _: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(self)
    }

    fn fmt_sql(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "bare")
    }
}

fn batch() -> RecordBatch {
    let schema = Schema::new(vec![Field::new("v", DataType::Int32, true)]);
    RecordBatch::try_new(Rc::new(schema), vec![Rc::new(Int32Array::from(vec![1, 2, 3, 4]))])
        .expect("a batch")
}

fn ints(value: ColumnarValue) -> Vec<Option<i32>> {
    let array = value.into_array(4).expect("an array");
    (0..array.len())
        .map(|i| match ScalarValue::try_from_array(&array, i).expect("a value") {
            ScalarValue::Int32(v) => v,
            other => panic!("{other:?}"),
        })
        .collect()
}

fn booleans(value: ColumnarValue) -> Vec<Option<bool>> {
    let array = value.into_array(4).expect("an array");
    (0..array.len())
        .map(|i| match ScalarValue::try_from_array(&array, i).expect("a value") {
            ScalarValue::Boolean(v) => v,
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn an_expression_is_evaluated_only_for_the_rows_selected() {
    let batch = batch();
    let column = Probe::Column(0);
    let select = |values: Vec<Option<bool>>| BooleanArray::from(values);

    let all = column.evaluate_selection(&batch, &select(vec![Some(true); 4])).expect("all");
    assert_eq!(ints(all), [Some(1), Some(2), Some(3), Some(4)]);
    let none = column.evaluate_selection(&batch, &select(vec![Some(false); 4])).expect("none");
    assert_eq!(ints(none), [None; 4]);
    let some = select(vec![Some(true), None, Some(true), Some(false)]);
    assert_eq!(
        ints(column.evaluate_selection(&batch, &some).expect("some")),
        [Some(1), None, Some(3), None]
    );
    let short = column.evaluate_selection(&batch, &select(vec![Some(true)])).expect_err("short");
    assert!(short.to_string().contains("does not match batch row count: 1 != 4"), "{short}");

    // A constant true is the selection itself, a false or another value stays as it is, and a null is null
    // everywhere.
    let half = select(vec![Some(true), Some(false), Some(true), Some(false)]);
    let yes = Probe::Fixed(ScalarValue::Boolean(Some(true)));
    assert_eq!(
        booleans(yes.evaluate_selection(&batch, &half).expect("true")),
        [Some(true), Some(false), Some(true), Some(false)]
    );
    let no = Probe::Fixed(ScalarValue::Boolean(Some(false)));
    assert!(matches!(
        no.evaluate_selection(&batch, &half).expect("false"),
        ColumnarValue::Scalar(ScalarValue::Boolean(Some(false)))
    ));
    let unknown = Probe::Fixed(ScalarValue::Boolean(None));
    assert_eq!(booleans(unknown.evaluate_selection(&batch, &half).expect("null")), [None; 4]);
    let five = Probe::Fixed(ScalarValue::Int32(Some(5)));
    assert!(matches!(
        five.evaluate_selection(&batch, &half).expect("five"),
        ColumnarValue::Scalar(ScalarValue::Int32(Some(5)))
    ));
}

#[test]
fn without_its_own_bounds_an_expression_has_none_and_constrains_nothing() {
    let error = Bare.evaluate_bounds(&[]).expect_err("no bounds");
    assert!(error.to_string().contains("Not implemented for bare"), "{error}");
    assert_eq!(Bare.propagate_constraints(&Interval::TRUE, &[]).expect("none"), Some(vec![]));
    assert_eq!(Bare.placement(), ExpressionPlacement::KeepInPlace);
    assert_eq!(Bare.expression_id(), None);
    assert!(!Bare.is_volatile_node());
    assert!(Bare.snapshot().expect("no snapshot").is_none());
    assert_eq!(Bare.snapshot_generation(), 0);
    let properties = Bare.get_properties(&[]).expect("unknown");
    assert_eq!(properties.sort_properties, SortProperties::Unordered);
    let schema = Schema::empty();
    assert_eq!(Bare.data_type(&schema).expect("a type"), DataType::Null);
    assert!(Bare.nullable(&schema).expect("nullable"));
}

#[test]
fn the_statistics_of_an_expression_come_from_its_bounds() {
    // A condition that is surely true has probability one, surely false zero, and otherwise an unknown one.
    let cases = [
        (Interval::TRUE, Distribution::new_bernoulli(ScalarValue::Float64(Some(1.0)))),
        (Interval::FALSE, Distribution::new_bernoulli(ScalarValue::Float64(Some(0.0)))),
        (Interval::UNCERTAIN, Distribution::new_bernoulli(ScalarValue::Float64(None))),
    ];
    let child = Distribution::new_from_interval(Interval::make(Some(1), Some(10)).expect("range"))
        .expect("a child");
    for (out, expected) in cases {
        let probe = Probe::Bounded { out, propagated: Some(vec![]) };
        assert_eq!(
            probe.evaluate_statistics(&[&child]).expect("statistics"),
            expected.expect("expected")
        );
    }
    let numeric = Interval::make(Some(2), Some(4)).expect("range");
    let probe = Probe::Bounded { out: numeric.clone(), propagated: Some(vec![]) };
    assert_eq!(
        probe.evaluate_statistics(&[&child]).expect("statistics"),
        Distribution::new_from_interval(numeric).expect("generic")
    );
}

#[test]
fn statistics_flow_down_to_the_children_where_the_bounds_narrow() {
    let parent = Distribution::new_from_interval(Interval::make(Some(0), Some(5)).expect("range"))
        .expect("a parent");
    let wide = Interval::make(Some(0), Some(100)).expect("range");
    let child = Distribution::new_from_interval(wide.clone()).expect("a child");
    let flag = Distribution::new_bernoulli(ScalarValue::Float64(Some(0.5))).expect("a flag");

    let infeasible = Probe::Bounded { out: Interval::TRUE, propagated: None };
    assert_eq!(infeasible.propagate_statistics(&parent, &[&child]).expect("none"), None);

    let unchanged = Probe::Bounded { out: Interval::TRUE, propagated: Some(vec![wide]) };
    assert_eq!(
        unchanged.propagate_statistics(&parent, &[&child]).expect("same"),
        Some(vec![child.clone()])
    );

    let narrow = Interval::make(Some(0), Some(5)).expect("range");
    let narrowed = Probe::Bounded {
        out: Interval::TRUE,
        propagated: Some(vec![narrow.clone(), Interval::TRUE, Interval::FALSE]),
    };
    let children = narrowed
        .propagate_statistics(&parent, &[&child, &flag, &flag])
        .expect("narrowed")
        .expect("feasible");
    assert_eq!(
        children,
        vec![
            Distribution::new_from_interval(narrow).expect("generic"),
            Distribution::new_bernoulli(ScalarValue::Float64(Some(1.0))).expect("true"),
            Distribution::new_bernoulli(ScalarValue::Float64(Some(0.0))).expect("false"),
        ]
    );
}

#[test]
fn children_are_replaced_only_when_one_changes_and_in_the_same_number() {
    let a: Rc<dyn PhysicalExpr> = Rc::new(Probe::Column(0));
    let b: Rc<dyn PhysicalExpr> = Rc::new(Probe::Column(1));
    let node: Rc<dyn PhysicalExpr> = Rc::new(Probe::Node(vec![Rc::clone(&a)]));

    let same = with_new_children_if_necessary(Rc::clone(&node), vec![Rc::clone(&a)]).expect("same");
    assert!(Rc::ptr_eq(&same, &node));
    let changed =
        with_new_children_if_necessary(Rc::clone(&node), vec![Rc::clone(&b)]).expect("new");
    assert!(!Rc::ptr_eq(&changed, &node));
    assert!(Rc::ptr_eq(changed.children()[0], &b));
    let wrong = with_new_children_if_necessary(Rc::clone(&node), vec![]).expect_err("wrong count");
    assert!(wrong.to_string().contains("Wrong number of children"), "{wrong}");
    let leaf = with_new_children_if_necessary(Rc::clone(&a), vec![]).expect("a leaf");
    assert!(Rc::ptr_eq(&leaf, &a));

    assert!(node.is::<Probe>() && !node.is::<Bare>());
    assert!(node.downcast_ref::<Probe>().is_some());
    assert_eq!(format_physical_expr_list([&a, &b]).to_string(), "[probe, probe]");
    assert_eq!(format_physical_expr_list(Vec::<&Rc<dyn PhysicalExpr>>::new()).to_string(), "[]");

    let tree = ExprPropertiesNode::new_unknown(Rc::clone(&node));
    assert_eq!(tree.children.len(), 1);
    assert!(tree.children[0].children.is_empty());
}

/// Ten values of a kind, the second one null.
fn kinds() -> Vec<ArrayRef> {
    let of = |make: &dyn Fn(usize) -> ScalarValue, null: ScalarValue| -> ArrayRef {
        ScalarValue::iter_to_array((0..10).map(|i| if i == 1 { null.clone() } else { make(i) }))
            .expect("an array")
    };
    let text = |i: usize| format!("value number {i}, longer than twelve bytes");
    vec![
        of(&|i| ScalarValue::Int32(Some(i as i32)), ScalarValue::Int32(None)),
        of(&|i| ScalarValue::Boolean(Some(i % 2 == 0)), ScalarValue::Boolean(None)),
        of(&|i| ScalarValue::Utf8(Some(text(i))), ScalarValue::Utf8(None)),
        of(&|i| ScalarValue::LargeUtf8(Some(text(i))), ScalarValue::LargeUtf8(None)),
        of(&|i| ScalarValue::Utf8View(Some(text(i))), ScalarValue::Utf8View(None)),
        of(&|i| ScalarValue::Binary(Some(vec![i as u8; 3])), ScalarValue::Binary(None)),
        of(&|i| ScalarValue::LargeBinary(Some(vec![i as u8; 3])), ScalarValue::LargeBinary(None)),
        of(&|i| ScalarValue::BinaryView(Some(vec![i as u8; 20])), ScalarValue::BinaryView(None)),
        of(
            &|i| ScalarValue::FixedSizeBinary(2, Some(vec![i as u8, 7])),
            ScalarValue::FixedSizeBinary(2, None),
        ),
        of(
            &|i| {
                ScalarValue::Dictionary(
                    Box::new(DataType::Int32),
                    Box::new(ScalarValue::Utf8(Some(text(i % 3)))),
                )
            },
            ScalarValue::Dictionary(Box::new(DataType::Int32), Box::new(ScalarValue::Utf8(None))),
        ),
        of(
            &|i| {
                ScalarValue::List(ScalarValue::new_list_nullable(
                    &[ScalarValue::Int32(Some(i as i32))],
                    &DataType::Int32,
                ))
            },
            ScalarValue::List(ScalarValue::new_list_nullable(&[], &DataType::Int32)),
        ),
    ]
}

/// What a scatter must give: for each place, the next value of `truthy` where the mask is true, a null elsewhere.
fn expected(mask: &[Option<bool>], truthy: &ArrayRef) -> Vec<ScalarValue> {
    let null = ScalarValue::try_from(truthy.data_type()).expect("a null");
    let mut next = 0;
    mask.iter()
        .map(|m| {
            if *m == Some(true) {
                next += 1;
                ScalarValue::try_from_array(truthy, next - 1).expect("a value")
            } else {
                null.clone()
            }
        })
        .collect()
}

fn scalars(array: &ArrayRef) -> Vec<ScalarValue> {
    (0..array.len()).map(|i| ScalarValue::try_from_array(array, i).expect("a value")).collect()
}

#[test]
fn scattered_values_land_in_the_selected_rows_and_nulls_in_the_others() {
    let masks: Vec<Vec<Option<bool>>> = vec![
        // Most rows selected: copied by runs.
        (0..10).map(|i| Some(i != 4)).collect(),
        // Few rows selected: copied one by one.
        (0..10).map(|i| Some(i % 4 == 0)).collect(),
        // A mask with nulls, which select nothing.
        (0..10).map(|i| if i % 3 == 0 { None } else { Some(true) }).collect(),
        // Every row, and no row.
        vec![Some(true); 10],
        vec![Some(false); 10],
        vec![None; 10],
    ];
    for kind in kinds() {
        for mask in &masks {
            let selected = mask.iter().filter(|m| **m == Some(true)).count();
            let truthy = kind.slice(0, selected);
            let scattered =
                scatter(&BooleanArray::from(mask.clone()), truthy.as_ref()).expect("scattered");
            assert_eq!(scattered.data_type(), kind.data_type());
            assert_eq!(
                scalars(&scattered),
                expected(mask, &truthy),
                "{} {mask:?}",
                kind.data_type()
            );
        }
    }
}
