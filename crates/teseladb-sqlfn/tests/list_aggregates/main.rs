//! ARRAY_AGG in each of its forms (025 FR-012, T043, T212): plain, DISTINCT, ordered and DISTINCT ordered by its
//! argument, as one accumulator and as the accumulator of groups. Batches and states with no columns change
//! nothing, partial states merge into the list of all the rows, an ordered list follows its ordering or its
//! reverse, and a list of no rows is null — as the original gathers them.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int64Array, ListArray};
use teseladb_columns::compute::SortOptions;
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_sqlfn::aggregate::array_agg::array_agg_udaf;
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::Column;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{Accumulator, AggregateUDF, EmitTo, GroupsAccumulator};
use teseladb_sqlplan::function_args::aggregate::accumulator::AccumulatorArgs;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

/// How ARRAY_AGG is called over the column `c0` of integers.
#[derive(Clone, Copy, Debug)]
struct Form {
    distinct: bool,
    ordered: bool,
    descending: bool,
    reversed: bool,
}

const FORMS: [Form; 6] = [
    Form { distinct: false, ordered: false, descending: false, reversed: false },
    Form { distinct: true, ordered: false, descending: false, reversed: false },
    Form { distinct: false, ordered: true, descending: false, reversed: false },
    Form { distinct: false, ordered: true, descending: true, reversed: false },
    Form { distinct: false, ordered: true, descending: false, reversed: true },
    Form { distinct: true, ordered: true, descending: true, reversed: false },
];

struct Call {
    function: Rc<AggregateUDF>,
    schema: Schema,
    fields: Vec<FieldRef>,
    exprs: Vec<Rc<dyn PhysicalExpr>>,
    order: Vec<PhysicalSortExpr>,
    form: Form,
}

impl Call {
    fn new(form: Form) -> Self {
        let field = Rc::new(Field::new("c0", DataType::Int64, true));
        let column: Rc<dyn PhysicalExpr> = Rc::new(Column::new("c0", 0));
        let order = if form.ordered {
            let options = SortOptions { descending: form.descending, nulls_first: false };
            vec![PhysicalSortExpr { expr: Rc::clone(&column), options }]
        } else {
            vec![]
        };
        Self {
            function: array_agg_udaf(),
            schema: Schema::new(vec![field.as_ref().clone()]),
            fields: vec![field],
            exprs: vec![column],
            order,
            form,
        }
    }

    fn args(&self) -> Result<AccumulatorArgs<'_>> {
        Ok(AccumulatorArgs {
            return_field: self.function.return_field(&self.fields)?,
            schema: &self.schema,
            ignore_nulls: false,
            order_bys: &self.order,
            is_reversed: self.form.reversed,
            name: self.function.name(),
            is_distinct: self.form.distinct,
            exprs: &self.exprs,
            expr_fields: &self.fields,
        })
    }

    fn accumulator(&self) -> Result<Box<dyn Accumulator>> {
        self.function.accumulator(self.args()?)
    }

    fn groups(&self) -> Result<Option<Box<dyn GroupsAccumulator>>> {
        if !self.function.groups_accumulator_supported(self.args()?) {
            return Ok(None);
        }
        self.function.create_groups_accumulator(self.args()?).map(Some)
    }

    /// The arguments the executor gives for `values`: the value, then the ordering column when ordered without
    /// DISTINCT.
    fn input(&self, values: &[i64]) -> Vec<ArrayRef> {
        let column: ArrayRef = Rc::new(Int64Array::from(values.to_vec()));
        if self.form.ordered && !self.form.distinct {
            vec![Rc::clone(&column), column]
        } else {
            vec![column]
        }
    }

    /// The values the form gives for `rows`, in its order.
    fn expected(&self, rows: &[i64]) -> Vec<i64> {
        let mut values = rows.to_vec();
        if self.form.distinct {
            values.sort_unstable();
            values.dedup();
        }
        if self.form.ordered {
            values.sort_unstable();
            if self.form.descending != self.form.reversed {
                values.reverse();
            }
        }
        values
    }
}

fn arrays(state: &[ScalarValue]) -> Result<Vec<ArrayRef>> {
    state.iter().map(ScalarValue::to_array).collect()
}

/// The integers of a list scalar, sorted when the form gives no order.
fn ints(value: &ScalarValue, ordered: bool) -> Vec<i64> {
    let ScalarValue::List(list) = value else { panic!("a list: {value:?}") };
    let values = list.value(0);
    let ints = values.as_any().downcast_ref::<Int64Array>().expect("integers");
    let mut out: Vec<i64> = ints.iter().map(|v| v.expect("no nulls")).collect();
    if !ordered {
        out.sort_unstable();
    }
    out
}

const PARTS: [&[i64]; 3] = [&[5, 3, 5], &[1, 9], &[3, 7]];

#[test]
fn every_form_merges_its_parts_into_the_list_of_all_the_rows() -> Result<()> {
    for form in FORMS {
        let call = Call::new(form);
        let all: Vec<i64> = PARTS.concat();
        let sorted_by_form = form.ordered;

        let mut whole = call.accumulator()?;
        let mut merged = call.accumulator()?;
        for part in PARTS {
            whole.update_batch(&call.input(part))?;
            let mut partial = call.accumulator()?;
            partial.update_batch(&call.input(part))?;
            merged.merge_batch(&arrays(&partial.state()?)?)?;
        }
        let mut expected = call.expected(&all);
        if !sorted_by_form {
            expected.sort_unstable();
        }
        assert_eq!(ints(&whole.evaluate()?, sorted_by_form), expected, "{form:?}");
        assert_eq!(ints(&merged.evaluate()?, sorted_by_form), expected, "{form:?}");
        assert!(whole.size() > 0);
    }
    Ok(())
}

#[test]
fn batches_and_states_without_columns_change_nothing() -> Result<()> {
    for form in FORMS {
        let call = Call::new(form);
        let mut accumulator = call.accumulator()?;
        accumulator.update_batch(&[])?;
        accumulator.merge_batch(&[])?;
        assert!(accumulator.evaluate()?.is_null(), "{form:?}: no rows give a null list");
        accumulator.update_batch(&call.input(&[]))?;
        let empty_state = arrays(&call.accumulator()?.state()?)?;
        let no_rows: Vec<ArrayRef> = empty_state.iter().map(|a| a.slice(0, 0)).collect();
        accumulator.merge_batch(&no_rows)?;
        assert!(accumulator.evaluate()?.is_null(), "{form:?}");

        if let Some(mut groups) = call.groups()? {
            groups.update_batch(&call.input(&[]), &[], None, 0)?;
            let states = groups.state(EmitTo::All)?;
            groups.merge_batch(&states, &[], 0)?;
            assert_eq!(groups.evaluate(EmitTo::All)?.len(), 0, "{form:?}");
        }
    }
    Ok(())
}

#[test]
fn the_groups_of_every_form_keep_their_lists_when_emitted_in_parts() -> Result<()> {
    for form in FORMS {
        let call = Call::new(form);
        let Some(mut groups) = call.groups()? else { continue };
        let rows = [4_i64, 2, 4, 8, 6, 2];
        let group_of = [0_usize, 1, 0, 2, 1, 2];
        groups.update_batch(&call.input(&rows), &group_of, None, 3)?;
        let first = groups.state(EmitTo::First(1))?;
        let rest = groups.state(EmitTo::All)?;
        let mut merged = call.groups()?.expect("the same form");
        merged.merge_batch(&first, &[0], 3)?;
        merged.merge_batch(&rest, &[1, 2], 3)?;
        let lists = merged.evaluate(EmitTo::All)?;
        let lists = lists.as_any().downcast_ref::<ListArray>().expect("lists");
        let expected = [vec![4_i64, 4], vec![2, 6], vec![2, 8]];
        for (group, want) in expected.iter().enumerate() {
            let value = ScalarValue::List(Rc::new(lists.slice(group, 1)));
            let mut want = call.expected(want);
            want.sort_unstable();
            assert_eq!(ints(&value, false), want, "{form:?} group {group}");
        }
    }
    Ok(())
}
