use teseladb_columns::account::MemoryAccount;
use teseladb_columns::array::{ArrayRef, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_columns::record_batch::RecordBatch;

use super::*;

fn schema() -> SchemaRef {
    Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]))
}

fn batch(from: i64, to: i64) -> RecordBatch {
    let values: ArrayRef = Rc::new(Int64Array::from_iter_values(from..to));
    RecordBatch::try_new(schema(), vec![values]).expect("a batch")
}

fn env() -> StatementEnv {
    StatementEnv::new(0, 0, MemoryAccount::new(usize::MAX))
}

fn limit(rows: u64) -> RowsPerStatement {
    RowsPerStatement { rows, refusal: format!("at most {rows} rows") }
}

#[test]
fn it_gives_nothing_until_its_input_is_finished_then_every_batch_in_order() {
    let mut hold = HoldRows::new(schema(), limit(10));
    let mut input = Inputs::new(1);
    input.push(INPUT, batch(0, 4));
    let step = hold.step(&mut Budget::unlimited(), &mut input, &env());
    assert!(matches!(step, Step::NeedInput(InputId(0))), "{step:?}");
    input.push(INPUT, batch(4, 10));
    input.finish(INPUT);
    let mut rows = Vec::new();
    loop {
        match hold.step(&mut Budget::unlimited(), &mut input, &env()) {
            Step::Output(b) => rows.push(b.num_rows()),
            Step::Done => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(rows, [4, 6], "exactly the limit passes");
}

#[test]
fn the_row_past_the_limit_fails_before_anything_is_given() {
    let mut hold = HoldRows::new(schema(), limit(10));
    let mut input = Inputs::new(1);
    input.push(INPUT, batch(0, 6));
    input.push(INPUT, batch(6, 11));
    match hold.step(&mut Budget::unlimited(), &mut input, &env()) {
        Step::Failed(SqlError::Plan(said)) => assert_eq!(said, "at most 10 rows"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_spent_budget_yields_and_keeps_the_batch() {
    let mut hold = HoldRows::new(schema(), limit(10));
    let mut input = Inputs::new(1);
    input.push(INPUT, batch(0, 3));
    input.finish(INPUT);
    assert!(matches!(hold.step(&mut Budget::new(0), &mut input, &env()), Step::Yield));
    assert!(input.has(INPUT));
    assert!(matches!(hold.step(&mut Budget::unlimited(), &mut input, &env()), Step::Output(_)));
    assert_eq!((hold.inputs(), hold.name(), hold.schema()), (1, "HoldRows", schema()));
}

#[test]
fn expressions_without_a_limited_function_have_no_limit() {
    let column: Rc<dyn PhysicalExpr> =
        Rc::new(crate::physical_expr::expressions::Column::new("n", 0));
    assert_eq!(rows_per_statement([&column]).expect("no error"), None);
}
