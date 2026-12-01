//! What the expressions name of the execution (025 research R23): the physical expression and its order, the
//! arguments of an aggregate and of a window function, and the documentation of a function.

use std::fmt;
use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, AsArray, BooleanArray, Int32Array, RecordBatch};
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Int32Type, Schema};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use teseladb_sqlplan::doc::{DocSection, Documentation};
use teseladb_sqlplan::expr_common::columnar_value::ColumnarValue;
use teseladb_sqlplan::function_args::aggregate::order::AggregateOrderSensitivity;
use teseladb_sqlplan::function_args::window::field::WindowUDFFieldArgs;
use teseladb_sqlplan::physical_common::physical_expr::{PhysicalExpr, fmt_sql};
use teseladb_sqlplan::physical_common::sort_expr::{LexOrdering, PhysicalSortExpr};
use teseladb_sqlplan::physical_common::tree_node::ExprContext;
use teseladb_sqlplan::physical_common::utils::scatter;

/// A column by its place: the least a physical expression can be.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Place(usize);

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

impl PhysicalExpr for Place {
    fn data_type(&self, schema: &Schema) -> Result<DataType> {
        Ok(schema.field(self.0).data_type().clone())
    }

    fn nullable(&self, schema: &Schema) -> Result<bool> {
        Ok(schema.field(self.0).is_nullable())
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        Ok(ColumnarValue::Array(Rc::clone(batch.column(self.0))))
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
        write!(f, "c{}", self.0)
    }
}

/// One child passed through: the least an expression with something under it can be.
#[derive(Debug, Eq)]
struct Wrap(Rc<dyn PhysicalExpr>);

// By hand, as the expressions of the crate do: a derive over `Rc<dyn PhysicalExpr>` moves out of the reference.
impl PartialEq for Wrap {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq(&other.0)
    }
}

impl std::hash::Hash for Wrap {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl fmt::Display for Wrap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wrap({})", self.0)
    }
}

impl PhysicalExpr for Wrap {
    fn data_type(&self, schema: &Schema) -> Result<DataType> {
        self.0.data_type(schema)
    }

    fn nullable(&self, schema: &Schema) -> Result<bool> {
        self.0.nullable(schema)
    }

    fn evaluate(&self, batch: &RecordBatch) -> Result<ColumnarValue> {
        self.0.evaluate(batch)
    }

    fn children(&self) -> Vec<&Rc<dyn PhysicalExpr>> {
        vec![&self.0]
    }

    fn with_new_children(
        self: Rc<Self>,
        children: Vec<Rc<dyn PhysicalExpr>>,
    ) -> Result<Rc<dyn PhysicalExpr>> {
        Ok(Rc::new(Wrap(Rc::clone(&children[0]))))
    }

    fn fmt_sql(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "wrap")
    }
}

#[test]
fn a_context_of_expressions_carries_data_and_rebuilds_its_expression_from_its_children()
-> Result<()> {
    let expr: Rc<dyn PhysicalExpr> = Rc::new(Wrap(Rc::new(Place(0))));
    let context = ExprContext::<u8>::new_default(Rc::clone(&expr));
    assert_eq!((context.children.len(), context.data), (1, 0));
    assert!(context.to_string().starts_with("expr: "), "{context}");
    // The leaf becomes the second column, and the parent is rebuilt over it.
    let rewritten = context
        .transform_up(|node| {
            if node.children.is_empty() {
                Ok(Transformed::yes(ExprContext::new(Rc::new(Place(1)), node.data + 1, vec![])))
            } else {
                Ok(Transformed::no(node))
            }
        })?
        .data;
    assert_eq!(rewritten.expr.to_string(), "wrap(#1)");
    assert_eq!(rewritten.children[0].data, 1);
    let mut nodes = 0;
    rewritten.apply(|_| {
        nodes += 1;
        Ok(TreeNodeRecursion::Continue)
    })?;
    assert_eq!(nodes, 2);
    Ok(())
}

fn batch() -> RecordBatch {
    let schema = Schema::new(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Int32, false),
    ]);
    let a: ArrayRef = Rc::new(Int32Array::from(vec![Some(3), None, Some(1)]));
    let b: ArrayRef = Rc::new(Int32Array::from(vec![7, 8, 9]));
    RecordBatch::try_new(Rc::new(schema), vec![a, b]).expect("two columns of the schema")
}

#[test]
fn a_physical_expression_gives_its_value_for_a_batch_its_type_and_its_text() {
    let (batch, second) = (batch(), Place(1));
    let value = second.evaluate(&batch).expect("a column of the batch");
    assert_eq!(
        value.to_array(3).expect("a column").as_primitive::<Int32Type>().values(),
        &[7, 8, 9]
    );
    assert_eq!(second.data_type(&batch.schema()).expect("a field"), DataType::Int32);
    assert_eq!(
        (Place(0).nullable(&batch.schema()).ok(), second.nullable(&batch.schema()).ok()),
        (Some(true), Some(false))
    );
    assert_eq!(
        second.return_field(&batch.schema()).expect("a field").data_type(),
        &DataType::Int32
    );
    assert_eq!(
        (second.to_string(), fmt_sql(&second).to_string()),
        ("#1".to_string(), "c1".to_string())
    );
    let (first, same, other): (Rc<dyn PhysicalExpr>, Rc<dyn PhysicalExpr>, Rc<dyn PhysicalExpr>) =
        (Rc::new(Place(0)), Rc::new(Place(0)), Rc::new(Place(1)));
    assert!(first.eq(&same) && !first.eq(&other), "two expressions are equal by what they are");
}

#[test]
fn the_values_of_the_selected_rows_go_back_to_their_places() {
    let mask = BooleanArray::from(vec![true, false, true]);
    let spread =
        scatter(&mask, &Int32Array::from(vec![10, 20])).expect("as many values as rows selected");
    assert_eq!(
        spread.as_primitive::<Int32Type>().iter().collect::<Vec<_>>(),
        [Some(10), None, Some(20)]
    );
}

#[test]
fn an_order_is_an_expression_with_its_direction_and_several_make_an_order_of_rows() {
    let (first, second): (Rc<dyn PhysicalExpr>, Rc<dyn PhysicalExpr>) =
        (Rc::new(Place(0)), Rc::new(Place(1)));
    let down = PhysicalSortExpr::new(
        Rc::clone(&first),
        SortOptions { descending: true, nulls_first: false },
    );
    assert_eq!(down.to_string(), "#0 DESC NULLS LAST");
    assert_eq!(PhysicalSortExpr::new_default(Rc::clone(&second)).to_string(), "#1 ASC");
    let column = down.evaluate_to_sort_column(&batch()).expect("a column of the batch");
    assert_eq!(column.values.len(), 3);
    assert_eq!(column.options, Some(SortOptions { descending: true, nulls_first: false }));
    let order =
        LexOrdering::new([down, PhysicalSortExpr::new_default(second)]).expect("two expressions");
    assert_eq!((order.len(), order.to_string()), (2, "#0 DESC NULLS LAST, #1 ASC".to_string()));
    assert!(
        LexOrdering::new(Vec::<PhysicalSortExpr>::new()).is_none(),
        "no expression is no order"
    );
}

#[test]
fn an_aggregate_says_how_much_the_order_of_its_input_matters() {
    assert!(AggregateOrderSensitivity::Insensitive.is_insensitive());
    assert!(AggregateOrderSensitivity::Beneficial.is_beneficial());
    assert!(AggregateOrderSensitivity::HardRequirement.hard_requires());
    assert!(!AggregateOrderSensitivity::SoftRequirement.hard_requires());
}

#[test]
fn a_window_function_is_told_the_fields_of_its_arguments_and_its_name() {
    let fields: Vec<FieldRef> = vec![Rc::new(Field::new("a", DataType::Int32, true))];
    let args = WindowUDFFieldArgs::new(&fields, "rank() over w");
    assert_eq!((args.name(), args.input_fields().len()), ("rank() over w", 1));
    assert_eq!(args.get_input_field(0).map(|field| field.name().clone()), Some("a".to_string()));
    assert!(args.get_input_field(1).is_none());
}

#[test]
fn the_documentation_of_a_function_is_built_piece_by_piece() {
    let section = DocSection { include: true, label: "Math Functions", description: None };
    let doc = Documentation::builder(section, "The absolute value of a number.", "abs(number)")
        .with_argument("number", "A number.")
        .with_sql_example("select abs(-1);")
        .build();
    assert_eq!(
        (doc.description.as_str(), doc.syntax_example.as_str()),
        ("The absolute value of a number.", "abs(number)")
    );
    assert_eq!(doc.arguments, Some(vec![("number".to_string(), "A number.".to_string())]));
    assert_eq!(doc.sql_example.as_deref(), Some("select abs(-1);"));
    assert_eq!(doc.doc_section.label, "Math Functions");
}
