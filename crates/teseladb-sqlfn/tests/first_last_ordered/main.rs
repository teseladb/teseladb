//! FIRST_VALUE and LAST_VALUE with an ORDER BY (025 FR-012, T043, T212): the value of the row with the least or the
//! greatest ordering key, for every kind of value, as one accumulator over batches and partial states, as the
//! accumulator of groups, skipping nulls when asked, and taking the first or last row when the input already comes
//! in order — as the original picks them.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, Int64Array, StructArray};
use teseladb_columns::compute::{SortOptions, cast};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, TimeUnit};
use teseladb_sqlfn::aggregate::first_last::{first_value_udaf, last_value_udaf};
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::Column;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{Accumulator, AggregateUDF, EmitTo, GroupsAccumulator};
use teseladb_sqlplan::function_args::aggregate::accumulator::AccumulatorArgs;
use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

const VALUES: [Option<i64>; 6] = [Some(10), Some(20), Some(30), Some(40), Some(50), Some(60)];
const ORDER: [i64; 6] = [3, 1, 2, 6, 5, 4];
const GROUPS: [usize; 6] = [0, 1, 0, 1, 0, 1];

struct Call {
    function: Rc<AggregateUDF>,
    schema: Schema,
    fields: Vec<FieldRef>,
    exprs: Vec<Rc<dyn PhysicalExpr>>,
    order: Vec<PhysicalSortExpr>,
    ignore_nulls: bool,
}

impl Call {
    fn new(function: Rc<AggregateUDF>, kind: &DataType) -> Self {
        let value = Field::new("c0", kind.clone(), true);
        let order = Field::new("o", DataType::Int64, false);
        Self {
            function,
            schema: Schema::new(vec![value.clone(), order]),
            fields: vec![Rc::new(value)],
            exprs: vec![Rc::new(Column::new("c0", 0))],
            order: vec![PhysicalSortExpr {
                expr: Rc::new(Column::new("o", 1)),
                options: SortOptions::default(),
            }],
            ignore_nulls: false,
        }
    }

    fn args(&self) -> Result<AccumulatorArgs<'_>> {
        Ok(AccumulatorArgs {
            return_field: self.function.return_field(&self.fields)?,
            schema: &self.schema,
            ignore_nulls: self.ignore_nulls,
            order_bys: &self.order,
            is_reversed: false,
            name: self.function.name(),
            is_distinct: false,
            exprs: &self.exprs,
            expr_fields: &self.fields,
        })
    }

    fn accumulator(&self) -> Result<Box<dyn Accumulator>> {
        self.function.accumulator(self.args()?)
    }

    fn groups(&self) -> Result<Box<dyn GroupsAccumulator>> {
        assert!(self.function.groups_accumulator_supported(self.args()?));
        self.function.create_groups_accumulator(self.args()?)
    }
}

/// `values` as a column of `kind`.
fn column(kind: &DataType, values: &[Option<i64>]) -> ArrayRef {
    let ints: ArrayRef = Rc::new(Int64Array::from(values.to_vec()));
    if let DataType::Struct(fields) = kind {
        let nulls = ints.nulls().cloned();
        return Rc::new(StructArray::try_new(fields.clone(), vec![ints], nulls).expect("a struct"));
    }
    let step = match kind {
        DataType::Date64 | DataType::Time32(_) => {
            cast(ints.as_ref(), &DataType::Int32).expect("ints")
        }
        _ => ints,
    };
    cast(step.as_ref(), kind).expect("a cast of integers")
}

fn input(kind: &DataType, values: &[Option<i64>], order: &[i64]) -> Vec<ArrayRef> {
    vec![column(kind, values), Rc::new(Int64Array::from(order.to_vec()))]
}

fn kinds() -> Vec<DataType> {
    vec![
        DataType::Int8,
        DataType::Int16,
        DataType::Int64,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::Float32,
        DataType::Decimal32(5, 1),
        DataType::Decimal64(10, 1),
        DataType::Decimal256(40, 1),
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Timestamp(TimeUnit::Millisecond, None),
        DataType::Timestamp(TimeUnit::Microsecond, None),
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Struct(vec![Field::new("v", DataType::Int64, true)].into()),
    ]
}

/// The row of `rows` with the least (`first`) or greatest ordering key.
fn chosen(rows: &[usize], first: bool) -> usize {
    let by_key = |&&r: &&usize| ORDER[r];
    *if first { rows.iter().min_by_key(by_key) } else { rows.iter().max_by_key(by_key) }
        .expect("rows")
}

#[test]
fn the_groups_of_every_kind_take_the_value_of_their_least_or_greatest_key() -> Result<()> {
    for kind in kinds() {
        for (function, first) in [(first_value_udaf(), true), (last_value_udaf(), false)] {
            let call = Call::new(function, &kind);
            let values = column(&kind, &VALUES);
            let mut groups = call.groups()?;
            groups.update_batch(&input(&kind, &VALUES, &ORDER), &GROUPS, None, 2)?;
            assert!(groups.size() > 0);
            groups.shrink_to_fit();
            // Emitting the first group apart and merging both states again gives the same values.
            let head = groups.state(EmitTo::First(1))?;
            let tail = groups.state(EmitTo::All)?;
            let mut merged = call.groups()?;
            merged.merge_batch(&head, &[0], 2)?;
            merged.merge_batch(&tail, &[1], 2)?;
            let result = merged.evaluate(EmitTo::All)?;
            for group in 0..2 {
                let rows: Vec<usize> = (0..6).filter(|&r| GROUPS[r] == group).collect();
                let want = ScalarValue::try_from_array(values.as_ref(), chosen(&rows, first))?;
                let got = ScalarValue::try_from_array(result.as_ref(), group)?;
                assert_eq!(got, want, "{kind} first={first} group {group}");
            }
        }
    }
    Ok(())
}

#[test]
fn one_accumulator_over_batches_and_states_takes_the_value_of_the_extreme_key() -> Result<()> {
    for kind in [DataType::Int64, DataType::Utf8] {
        for (function, first) in [(first_value_udaf(), true), (last_value_udaf(), false)] {
            let call = Call::new(function, &kind);
            let values = column(&kind, &VALUES);
            let mut whole = call.accumulator()?;
            let mut merged = call.accumulator()?;
            for (start, end) in [(0, 3), (3, 6)] {
                let part = input(&kind, &VALUES[start..end], &ORDER[start..end]);
                whole.update_batch(&part)?;
                let mut partial = call.accumulator()?;
                partial.update_batch(&part)?;
                let state: Vec<ArrayRef> =
                    partial.state()?.iter().map(ScalarValue::to_array).collect::<Result<_>>()?;
                merged.merge_batch(&state)?;
            }
            let want =
                ScalarValue::try_from_array(values.as_ref(), chosen(&[0, 1, 2, 3, 4, 5], first))?;
            assert_eq!(whole.evaluate()?, want, "{kind} first={first}");
            assert_eq!(merged.evaluate()?, want, "{kind} first={first}");
            assert!(whole.size() > 0);
        }
    }
    Ok(())
}

#[test]
fn nulls_are_skipped_when_asked_and_ordered_input_gives_its_ends() -> Result<()> {
    let with_null = [Some(10), None, Some(30), None, Some(50), Some(60)];
    let kind = DataType::Int64;
    for (function, first) in [(first_value_udaf(), true), (last_value_udaf(), false)] {
        let call = Call { ignore_nulls: true, ..Call::new(Rc::clone(&function), &kind) };
        let mut accumulator = call.accumulator()?;
        accumulator.update_batch(&input(&kind, &with_null, &ORDER))?;
        // The least key with a value is row 2 (key 2); the greatest is row 4 (key 5).
        let want = if first { 30 } else { 50 };
        assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(Some(want)), "first={first}");

        // An input already in order gives its first or last row, nulls skipped when asked.
        let ordered =
            Rc::unwrap_or_clone(function).with_beneficial_ordering(true)?.expect("ordered");
        for ignore_nulls in [false, true] {
            let call = Call { ignore_nulls, ..Call::new(Rc::new(ordered.clone()), &kind) };
            let mut accumulator = call.accumulator()?;
            accumulator.update_batch(&input(&kind, &[None, Some(1), Some(2)], &[1, 2, 3]))?;
            accumulator.update_batch(&input(&kind, &[Some(3), Some(4), None], &[4, 5, 6]))?;
            accumulator.update_batch(&input(&kind, &[], &[]))?;
            let want = match (first, ignore_nulls) {
                (true, false) => None,
                (true, true) => Some(1),
                (false, false) => None,
                (false, true) => Some(4),
            };
            assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(want), "{first} {ignore_nulls}");
            let mut groups = call.groups()?;
            groups.update_batch(&input(&kind, &[Some(5), Some(6)], &[1, 2]), &[0, 0], None, 1)?;
            let got = ScalarValue::try_from_array(groups.evaluate(EmitTo::All)?.as_ref(), 0)?;
            assert_eq!(got, ScalarValue::Int64(Some(if first { 5 } else { 6 })));
        }
    }
    Ok(())
}
