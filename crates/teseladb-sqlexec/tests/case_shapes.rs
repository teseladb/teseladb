//! CASE in each of its shapes (025 T043, T212): a CASE needs a WHEN; a base that is null for every row gives the
//! ELSE, or null without one; a CASE rebuilt from children of its own count keeps its shape and refuses another
//! count; and it is written as SQL with or without its base and ELSE — as the original's CASE answers.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int32Array, RecordBatch, StringArray};
use teseladb_columns::datatypes::{DataType, Field, Schema};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::expressions::{case, col, lit};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::physical_common::physical_expr::fmt_sql;

fn batch(values: Vec<Option<i32>>) -> RecordBatch {
    let schema = Rc::new(Schema::new(vec![Field::new("a", DataType::Int32, true)]));
    RecordBatch::try_new(schema, vec![Rc::new(Int32Array::from(values)) as ArrayRef])
        .expect("a batch")
}

fn texts(expr: &Rc<dyn PhysicalExpr>, batch: &RecordBatch) -> Result<Vec<Option<String>>> {
    let array = expr.evaluate(batch)?.into_array(batch.num_rows())?;
    let array = array.as_any().downcast_ref::<StringArray>().expect("texts");
    Ok(array.iter().map(|v| v.map(str::to_string)).collect())
}

fn text(s: &str) -> Rc<dyn PhysicalExpr> {
    lit(ScalarValue::Utf8(Some(s.into())))
}

#[test]
fn a_case_without_a_when_is_refused() {
    assert!(case(None, vec![], Some(text("x"))).is_err());
}

#[test]
fn a_base_null_on_every_row_gives_the_else_or_null() -> Result<()> {
    let rows = batch(vec![None, None, None]);
    let schema = rows.schema();
    let column = col("a", &schema)?;
    let when = vec![(lit(ScalarValue::Int32(Some(1))), text("one"))];
    let with_else = case(Some(Rc::clone(&column)), when.clone(), Some(text("other")))?;
    assert_eq!(texts(&with_else, &rows)?, vec![Some("other".to_string()); 3]);
    let without_else = case(Some(Rc::clone(&column)), when.clone(), None)?;
    assert_eq!(texts(&without_else, &rows)?, vec![None; 3]);
    // Some rows null, some matching: the null rows take the ELSE.
    let mixed = batch(vec![Some(1), None, Some(2)]);
    assert_eq!(
        texts(&with_else, &mixed)?,
        vec![Some("one".into()), Some("other".into()), Some("other".into())]
    );
    Ok(())
}

#[test]
fn a_case_on_a_value_compared_with_a_column_that_holds_nulls_takes_the_next_branch_there()
-> Result<()> {
    let schema = Rc::new(Schema::new(vec![
        Field::new("a", DataType::Int32, true),
        Field::new("b", DataType::Int32, true),
    ]));
    let rows = RecordBatch::try_new(
        Rc::clone(&schema),
        vec![
            Rc::new(Int32Array::from(vec![Some(1), Some(2), Some(3), None])) as ArrayRef,
            Rc::new(Int32Array::from(vec![Some(1), None, Some(4), Some(1)])) as ArrayRef,
        ],
    )?;
    let (a, b) = (col("a", &schema)?, col("b", &schema)?);
    let with_else = case(Some(Rc::clone(&a)), vec![(Rc::clone(&b), text("eq"))], Some(text("ne")))?;
    assert_eq!(
        texts(&with_else, &rows)?,
        vec![Some("eq".into()), Some("ne".into()), Some("ne".into()), Some("ne".into())]
    );
    let two_whens = case(
        Some(a),
        vec![(b, text("x")), (lit(ScalarValue::Int32(Some(3))), text("three"))],
        None,
    )?;
    assert_eq!(texts(&two_whens, &rows)?, vec![Some("x".into()), None, Some("three".into()), None]);
    Ok(())
}

#[test]
fn a_case_rebuilt_keeps_its_shape_and_is_written_as_sql() -> Result<()> {
    let rows = batch(vec![Some(1), Some(2), None]);
    let schema = rows.schema();
    let column = col("a", &schema)?;
    let one = lit(ScalarValue::Int32(Some(1)));
    let shapes = [
        case(Some(Rc::clone(&column)), vec![(Rc::clone(&one), text("one"))], None)?,
        case(
            None,
            vec![(
                Rc::new(teseladb_sqlexec::physical_expr::expressions::IsNullExpr::new(Rc::clone(
                    &column,
                ))) as Rc<dyn PhysicalExpr>,
                text("null"),
            )],
            None,
        )?,
        case(Some(Rc::clone(&column)), vec![(Rc::clone(&one), text("one"))], Some(text("x")))?,
    ];
    for shape in shapes {
        let children: Vec<Rc<dyn PhysicalExpr>> = shape.children().into_iter().cloned().collect();
        let rebuilt = Rc::clone(&shape).with_new_children(children.clone())?;
        assert_eq!(texts(&rebuilt, &rows)?, texts(&shape, &rows)?);
        assert!(Rc::clone(&shape).with_new_children(children[1..].to_vec()).is_err());
        let sql = fmt_sql(shape.as_ref()).to_string();
        assert!(sql.starts_with("CASE "), "{sql}");
        assert!(sql.ends_with("END"), "{sql}");
    }
    Ok(())
}

#[test]
fn a_case_of_one_when_and_an_else_expression_over_one_column_takes_each_row_from_its_branch()
-> Result<()> {
    // One plain column: the rows of each branch are filtered without the optimized filter of several columns.
    use teseladb_sqlexec::physical_expr::expressions::{cast, is_null};
    let rows = batch(vec![Some(1), None, Some(3), None]);
    let schema = rows.schema();
    let column = col("a", &schema)?;
    let else_text = cast(Rc::clone(&column), &schema, DataType::Utf8)?;
    let expr = case(None, vec![(is_null(column)?, text("none"))], Some(else_text))?;
    assert_eq!(
        texts(&expr, &rows)?,
        vec![Some("1".to_string()), Some("none".into()), Some("3".into()), Some("none".into())]
    );
    Ok(())
}
