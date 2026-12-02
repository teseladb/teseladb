//! Every aggregate function over every kind of value it takes (025 FR-012, FR-032): one accumulator over all the
//! rows, the merge of the partial states of one accumulator per part, a sliding accumulator that retracts the first
//! part, and the accumulator of groups (in one batch, emitting the first group apart, merging partial states, with a
//! filter and from the state of each row) all give the same values.

use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, BooleanArray, Int64Array, StructArray, UInt32Array,
};
use teseladb_columns::compute::{cast, concat, take};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema, TimeUnit};
use teseladb_sqlfn::aggregate;
use teseladb_sqlfn::aggregate::common::aggregate::groups_accumulator::GroupsAccumulatorAdapter;
use teseladb_sqlfn::physical::PhysicalExpr;
use teseladb_sqlfn::physical::expressions::{Column, Literal};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{
    Accumulator, AggregateUDF, EmitTo, GroupSelection, GroupsAccumulator,
};
use teseladb_sqlplan::function_args::aggregate::accumulator::{AccumulatorArgs, StateFieldsArgs};

/// The groups of the rows: row `r` is in group `r % GROUPS`.
const GROUPS: usize = 3;

/// The values of the first argument, in three parts, with nulls and repeated values.
const PARTS: [&[Option<i64>]; 3] = [
    &[Some(3), Some(1), None, Some(4), Some(1)],
    &[Some(5), Some(9), Some(2), None],
    &[Some(6), Some(5), Some(3), Some(5), Some(0)],
];

/// A call of an aggregate function: its arguments are columns, then literals.
struct Call {
    function: Rc<AggregateUDF>,
    types: Vec<DataType>,
    schema: Schema,
    fields: Vec<FieldRef>,
    exprs: Vec<Rc<dyn PhysicalExpr>>,
    distinct: bool,
    ignore_nulls: bool,
}

impl Call {
    fn new(function: Rc<AggregateUDF>, types: &[DataType], literals: &[ScalarValue]) -> Self {
        let mut fields: Vec<FieldRef> = types
            .iter()
            .enumerate()
            .map(|(index, kind)| Rc::new(Field::new(format!("c{index}"), kind.clone(), true)))
            .collect();
        let mut exprs: Vec<Rc<dyn PhysicalExpr>> = fields
            .iter()
            .enumerate()
            .map(|(index, field)| Rc::new(Column::new(field.name(), index)) as Rc<dyn PhysicalExpr>)
            .collect();
        for (index, literal) in literals.iter().enumerate() {
            fields.push(Rc::new(Field::new(format!("l{index}"), literal.data_type(), true)));
            exprs.push(Rc::new(Literal::new(literal.clone())));
        }
        let schema = Schema::new(
            fields.iter().take(types.len()).map(|f| f.as_ref().clone()).collect::<Vec<_>>(),
        );
        Self {
            function,
            types: types.to_vec(),
            schema,
            fields,
            exprs,
            distinct: false,
            ignore_nulls: false,
        }
    }

    fn distinct(self) -> Self {
        Self { distinct: true, ..self }
    }

    fn ignoring_nulls(self) -> Self {
        Self { ignore_nulls: true, ..self }
    }

    fn what(&self) -> String {
        format!(
            "{}{}{}({:?})",
            self.function.name(),
            if self.distinct { " distinct" } else { "" },
            if self.ignore_nulls { " ignoring nulls" } else { "" },
            self.types
        )
    }

    fn args(&self) -> Result<AccumulatorArgs<'_>> {
        Ok(AccumulatorArgs {
            return_field: self.function.return_field(&self.fields)?,
            schema: &self.schema,
            ignore_nulls: self.ignore_nulls,
            order_bys: &[],
            is_reversed: false,
            name: self.function.name(),
            is_distinct: self.distinct,
            exprs: &self.exprs,
            expr_fields: &self.fields,
        })
    }

    fn state_fields(&self) -> Result<Vec<FieldRef>> {
        self.function.state_fields(StateFieldsArgs {
            name: self.function.name(),
            input_fields: &self.fields,
            return_field: self.function.return_field(&self.fields)?,
            ordering_fields: &[],
            is_distinct: self.distinct,
        })
    }

    fn accumulator(&self) -> Result<Box<dyn Accumulator>> {
        self.function.accumulator(self.args()?)
    }

    /// The value of one accumulator over `columns`.
    fn value_of(&self, columns: &[ArrayRef]) -> Result<ScalarValue> {
        let mut accumulator = self.accumulator()?;
        accumulator.update_batch(columns)?;
        accumulator.evaluate()
    }
}

/// `values` as a column of `kind`.
fn column(kind: &DataType, values: &[Option<i64>]) -> ArrayRef {
    let ints: ArrayRef = Rc::new(Int64Array::from(values.to_vec()));
    if let DataType::Struct(fields) = kind {
        // A struct of one integer field, null where the integer is.
        let nulls = ints.nulls().cloned();
        return Rc::new(
            StructArray::try_new(fields.clone(), vec![ints], nulls).expect("a struct of one field"),
        );
    }
    let through = match kind {
        DataType::Binary | DataType::LargeBinary | DataType::BinaryView => Some(DataType::Utf8),
        DataType::Date32 | DataType::Time32(_) => Some(DataType::Int32),
        _ => None,
    };
    let ints = match through {
        Some(step) => cast(ints.as_ref(), &step).expect("a cast of integers"),
        None => ints,
    };
    cast(ints.as_ref(), kind).expect("a cast of integers")
}

/// The values of the second argument: other values, nulls where the first one has them.
fn second(values: &[Option<i64>]) -> Vec<Option<i64>> {
    values
        .iter()
        .enumerate()
        .map(|(index, value)| value.map(|v| v * 2 + index as i64 % 3))
        .collect()
}

/// The arguments of `call` for each of the three parts.
fn parts(call: &Call) -> Vec<Vec<ArrayRef>> {
    PARTS
        .iter()
        .map(|part| {
            call.types
                .iter()
                .enumerate()
                .map(
                    |(index, kind)| {
                        if index == 0 { column(kind, part) } else { column(kind, &second(part)) }
                    },
                )
                .collect()
        })
        .collect()
}

fn arrays(state: &[ScalarValue]) -> Result<Vec<ArrayRef>> {
    state.iter().map(ScalarValue::to_array).collect()
}

fn assert_same(left: &ScalarValue, right: &ScalarValue, what: &str) {
    match (left, right) {
        (ScalarValue::Float64(Some(a)), ScalarValue::Float64(Some(b))) => {
            assert!((a - b).abs() <= 1e-9 * a.abs().max(1.0), "{what}: {a} and {b}");
        }
        _ => assert_eq!(left, right, "{what}"),
    }
}

fn assert_groups(values: &ArrayRef, expected: &[ScalarValue], what: &str) -> Result<()> {
    assert_eq!(values.len(), expected.len(), "{what}: the number of groups");
    for (index, expected) in expected.iter().enumerate() {
        assert_same(&ScalarValue::try_from_array(values.as_ref(), index)?, expected, what);
    }
    Ok(())
}

/// Checks one call: whole against merged, sliding, and the accumulator of groups.
fn check(call: &Call) -> Result<()> {
    let what = call.what();
    let parts = parts(call);
    check_no_rows(call, &parts[0], &what)?;
    let mut whole = call.accumulator()?;
    let mut merged = call.accumulator()?;
    for part in &parts {
        whole.update_batch(part)?;
        let mut partial = call.accumulator()?;
        partial.update_batch(part)?;
        let state = partial.state()?;
        assert_eq!(call.state_fields()?.len(), state.len(), "{what}: the fields of its state");
        merged.merge_batch(&arrays(&state)?)?;
    }
    assert!(whole.size() > 0 && merged.size() > 0, "{what}: its size");
    let expected = whole.evaluate()?;
    assert_same(&merged.evaluate()?, &expected, &what);

    // Some functions have no sliding form for some kinds (a distinct sum of anything but integers).
    let sliding = call.function.create_sliding_accumulator(call.args()?);
    if let Ok(mut sliding) = sliding
        && sliding.supports_retract_batch()
    {
        for part in &parts {
            sliding.update_batch(part)?;
        }
        sliding.retract_batch(&parts[0])?;
        let mut rest = call.accumulator()?;
        for part in &parts[1..] {
            rest.update_batch(part)?;
        }
        assert_same(&sliding.evaluate()?, &rest.evaluate()?, &format!("{what} sliding"));
        // The state of a sliding accumulator merged into a fresh one gives its value.
        assert!(sliding.size() > 0, "{what}: the size of the sliding one");
        let state = arrays(&sliding.state()?)?;
        let mut from_state = call.function.create_sliding_accumulator(call.args()?)?;
        from_state.merge_batch(&state)?;
        assert_same(&from_state.evaluate()?, &rest.evaluate()?, &format!("{what} sliding state"));
    }

    if call.function.groups_accumulator_supported(call.args()?) {
        let native = || call.function.create_groups_accumulator(call.args()?);
        check_groups(call, &parts, &what, &native)?;
    }
    // The adapter keeps one accumulator per group for the functions without groups of their own.
    let factory = factory(call);
    let adapter = || -> Result<Box<dyn GroupsAccumulator>> {
        Ok(Box::new(GroupsAccumulatorAdapter::new(factory.clone())))
    };
    check_groups(call, &parts, &format!("{what} adapted"), &adapter)
}

/// Batches of no rows and states of no rows change nothing: an accumulator fed only those gives the value of no
/// rows, and one fed the rows of `part` around them gives the value of `part`.
fn check_no_rows(call: &Call, part: &[ArrayRef], what: &str) -> Result<()> {
    let no_rows: Vec<ArrayRef> = part.iter().map(|column| column.slice(0, 0)).collect();
    let mut fresh = call.accumulator()?;
    let empty_value = fresh.evaluate()?;
    let mut fed = call.accumulator()?;
    fed.update_batch(&no_rows)?;
    let state = arrays(&call.accumulator()?.state()?)?;
    let no_states: Vec<ArrayRef> = state.iter().map(|column| column.slice(0, 0)).collect();
    fed.merge_batch(&no_states)?;
    assert_same(&fed.evaluate()?, &empty_value, &format!("{what} of no rows"));

    let mut around = call.accumulator()?;
    around.update_batch(&no_rows)?;
    around.update_batch(part)?;
    around.update_batch(&no_rows)?;
    around.merge_batch(&no_states)?;
    if around.supports_retract_batch() {
        around.retract_batch(&no_rows)?;
    }
    assert_same(&around.evaluate()?, &call.value_of(part)?, &format!("{what} around no rows"));

    if call.function.groups_accumulator_supported(call.args()?) {
        let mut groups = call.function.create_groups_accumulator(call.args()?)?;
        groups.update_batch(&no_rows, &[], None, GROUPS)?;
        let groups_state = groups.state(EmitTo::All)?;
        let mut merged = call.function.create_groups_accumulator(call.args()?)?;
        let no_group_states: Vec<ArrayRef> =
            groups_state.iter().map(|column| column.slice(0, 0)).collect();
        merged.merge_batch(&no_group_states, &[], GROUPS)?;
        let values = merged.evaluate(EmitTo::All)?;
        assert_groups(&values, &vec![empty_value; GROUPS], &format!("{what} groups of no rows"))?;
    }
    Ok(())
}

/// A maker of accumulators of `call` that owns what it needs, as the adapter keeps it.
fn factory(call: &Call) -> impl Fn() -> Result<Box<dyn Accumulator>> + Clone + 'static {
    let function = Rc::clone(&call.function);
    let (schema, fields, exprs) = (call.schema.clone(), call.fields.clone(), call.exprs.clone());
    let (distinct, ignore_nulls) = (call.distinct, call.ignore_nulls);
    move || {
        function.accumulator(AccumulatorArgs {
            return_field: function.return_field(&fields)?,
            schema: &schema,
            ignore_nulls,
            order_bys: &[],
            is_reversed: false,
            name: function.name(),
            is_distinct: distinct,
            exprs: &exprs,
            expr_fields: &fields,
        })
    }
}

/// The value of each group over the rows that `keep` keeps.
fn per_group(
    call: &Call,
    columns: &[ArrayRef],
    keep: impl Fn(usize) -> bool,
) -> Result<Vec<ScalarValue>> {
    let rows = columns[0].len();
    (0..GROUPS)
        .map(|group| {
            let indices: Vec<u32> = (0..rows)
                .filter(|&row| row % GROUPS == group && keep(row))
                .map(|row| u32::try_from(row).expect("few rows"))
                .collect();
            let indices = UInt32Array::from(indices);
            let taken: Vec<ArrayRef> = columns
                .iter()
                .map(|column| take(column.as_ref(), &indices, None).expect("rows of the group"))
                .collect();
            call.value_of(&taken)
        })
        .collect()
}

fn check_groups(
    call: &Call,
    parts: &[Vec<ArrayRef>],
    what: &str,
    made: &dyn Fn() -> Result<Box<dyn GroupsAccumulator>>,
) -> Result<()> {
    let columns: Vec<ArrayRef> = (0..parts[0].len())
        .map(|index| {
            let pieces: Vec<&dyn Array> = parts.iter().map(|part| part[index].as_ref()).collect();
            concat(&pieces).expect("parts of one type")
        })
        .collect();
    let rows = columns[0].len();
    let groups: Vec<usize> = (0..rows).map(|row| row % GROUPS).collect();
    let expected = per_group(call, &columns, |_| true)?;

    let mut one = made()?;
    one.update_batch(&columns, &groups, None, GROUPS)?;
    assert!(one.size() > 0, "{what}: the size of its groups");
    // Releasing spare capacity keeps the groups.
    one.shrink_to_fit();
    if one.supports_evaluate_preserving() {
        assert_groups(&one.evaluate_preserving(GroupSelection::all(GROUPS))?, &expected, what)?;
    }
    if one.supports_state_preserving() {
        let kept = one.state_preserving(GroupSelection::all(GROUPS))?;
        let mut from_kept = made()?;
        from_kept.merge_batch(&kept, &[0, 1, 2], GROUPS)?;
        assert_groups(&from_kept.evaluate(EmitTo::All)?, &expected, what)?;
    }
    assert_groups(&one.evaluate(EmitTo::All)?, &expected, what)?;

    let mut first = made()?;
    first.update_batch(&columns, &groups, None, GROUPS)?;
    assert_groups(&first.evaluate(EmitTo::First(1))?, &expected[..1], what)?;
    assert_groups(&first.evaluate(EmitTo::All)?, &expected[1..], what)?;

    let mut first_state = made()?;
    first_state.update_batch(&columns, &groups, None, GROUPS)?;
    let head = first_state.state(EmitTo::First(1))?;
    let tail = first_state.state(EmitTo::All)?;
    let mut from_parts = made()?;
    from_parts.merge_batch(&head, &[0], GROUPS)?;
    from_parts.merge_batch(&tail, &[1, 2], GROUPS)?;
    assert_groups(&from_parts.evaluate(EmitTo::All)?, &expected, what)?;

    let mut merged = made()?;
    let mut offset = 0;
    for part in parts {
        let len = part[0].len();
        let mut partial = made()?;
        partial.update_batch(part, &groups[offset..offset + len], None, GROUPS)?;
        merged.merge_batch(&partial.state(EmitTo::All)?, &[0, 1, 2], GROUPS)?;
        offset += len;
    }
    assert_groups(&merged.evaluate(EmitTo::All)?, &expected, what)?;

    // A filter leaves out the odd rows.
    let filter = BooleanArray::from((0..rows).map(|row| row % 2 == 0).collect::<Vec<_>>());
    let filtered = per_group(call, &columns, |row| row % 2 == 0)?;
    let mut with_filter = made()?;
    with_filter.update_batch(&columns, &groups, Some(&filter), GROUPS)?;
    assert_groups(&with_filter.evaluate(EmitTo::All)?, &filtered, &format!("{what} filtered"))?;

    // The state of each row on its own, merged under its group.
    let converter = made()?;
    let no_rows: Vec<ArrayRef> = columns.iter().map(|column| column.slice(0, 0)).collect();
    if let Ok(states) = converter.convert_to_state(&no_rows, None) {
        assert!(states.iter().all(|state| state.is_empty()), "{what}: no rows, no states");
    }
    if let Ok(states) = converter.convert_to_state(&columns, None) {
        let mut from_rows = made()?;
        from_rows.merge_batch(&states, &groups, GROUPS)?;
        assert_groups(&from_rows.evaluate(EmitTo::All)?, &expected, &format!("{what} by row"))?;
        let states = converter.convert_to_state(&columns, Some(&filter))?;
        let mut from_rows = made()?;
        from_rows.merge_batch(&states, &groups, GROUPS)?;
        assert_groups(
            &from_rows.evaluate(EmitTo::All)?,
            &filtered,
            &format!("{what} by row filtered"),
        )?;
    }
    Ok(())
}

fn calls_of(function: &Rc<AggregateUDF>, kinds: &[DataType]) -> Vec<Call> {
    kinds
        .iter()
        .map(|kind| Call::new(Rc::clone(function), std::slice::from_ref(kind), &[]))
        .collect()
}

fn decimal() -> DataType {
    DataType::Decimal128(10, 2)
}

#[test]
fn sums_and_averages_agree_however_their_rows_are_gathered() -> Result<()> {
    let sum = aggregate::sum::sum_udaf();
    let avg = aggregate::average::avg_udaf();
    let mut calls =
        calls_of(&sum, &[DataType::Int64, DataType::UInt64, DataType::Float64, decimal()]);
    calls.extend(calls_of(&avg, &[DataType::Float64, decimal()]));
    for kind in [DataType::Int64, DataType::Float64, decimal()] {
        calls.push(Call::new(Rc::clone(&sum), &[kind], &[]).distinct());
    }
    for kind in [DataType::Float64, decimal()] {
        calls.push(Call::new(Rc::clone(&avg), &[kind], &[]).distinct());
    }
    for call in &calls {
        check(call)?;
    }
    Ok(())
}

#[test]
fn averages_of_every_decimal_width_and_of_durations_agree() -> Result<()> {
    let avg = aggregate::average::avg_udaf();
    let sum = aggregate::sum::sum_udaf();
    // Each width, and precisions whose average needs the next width up.
    let decimals = [
        DataType::Decimal32(7, 2),
        DataType::Decimal32(9, 2),
        DataType::Decimal64(12, 2),
        DataType::Decimal64(17, 3),
        DataType::Decimal128(36, 2),
        DataType::Decimal256(40, 2),
    ];
    let durations = [
        DataType::Duration(TimeUnit::Second),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Duration(TimeUnit::Nanosecond),
    ];
    let mut calls = calls_of(&avg, &decimals);
    calls.extend(calls_of(&avg, &durations));
    calls.extend(calls_of(&sum, &decimals));
    calls.extend(calls_of(&sum, &durations));
    for kind in &decimals {
        calls.push(Call::new(Rc::clone(&avg), std::slice::from_ref(kind), &[]).distinct());
        calls.push(Call::new(Rc::clone(&sum), std::slice::from_ref(kind), &[]).distinct());
    }
    for call in &calls {
        check(call)?;
    }
    Ok(())
}

#[test]
fn extremes_agree_for_every_numeric_and_temporal_kind() -> Result<()> {
    let kinds = [
        DataType::Int16,
        DataType::Int32,
        DataType::UInt16,
        DataType::UInt32,
        DataType::UInt64,
        DataType::Float32,
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Timestamp(TimeUnit::Millisecond, Some("+01:00".into())),
        DataType::Timestamp(TimeUnit::Microsecond, None),
        DataType::Timestamp(TimeUnit::Nanosecond, None),
        DataType::Duration(TimeUnit::Second),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Duration(TimeUnit::Nanosecond),
        DataType::Decimal32(7, 2),
        DataType::Decimal64(12, 2),
        DataType::Decimal256(40, 2),
    ];
    for function in [aggregate::min_max::min_udaf(), aggregate::min_max::max_udaf()] {
        for call in calls_of(&function, &kinds) {
            check(&call)?;
        }
    }
    Ok(())
}

#[test]
fn extremes_agree_for_every_kind_of_value() -> Result<()> {
    let kinds = [
        DataType::Int64,
        DataType::Int8,
        DataType::UInt8,
        DataType::Float64,
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::Boolean,
        DataType::Date32,
        decimal(),
        DataType::Struct(vec![Field::new("v", DataType::Int64, true)].into()),
    ];
    for function in [aggregate::min_max::min_udaf(), aggregate::min_max::max_udaf()] {
        for call in calls_of(&function, &kinds) {
            check(&call)?;
        }
    }
    Ok(())
}

#[test]
fn counts_agree_with_and_without_distinct_for_every_kind_of_value() -> Result<()> {
    let count = aggregate::count::count_udaf();
    check(&Call::new(Rc::clone(&count), &[DataType::Int64], &[]))?;
    let kinds = [
        DataType::Int8,
        DataType::Int16,
        DataType::Int32,
        DataType::Int64,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::UInt64,
        DataType::Float32,
        DataType::Float64,
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::Boolean,
        DataType::Date32,
        decimal(),
    ];
    for kind in kinds {
        check(&Call::new(Rc::clone(&count), &[kind], &[]).distinct())?;
    }
    Ok(())
}

#[test]
fn counts_of_two_columns_skip_the_rows_where_either_is_null() -> Result<()> {
    let count = aggregate::count::count_udaf();
    let pair = Call::new(Rc::clone(&count), &[DataType::Int64, DataType::Int64], &[]);
    check(&pair)?;
    let full: ArrayRef = Rc::new(Int64Array::from(vec![1, 2, 3]));
    let holes: ArrayRef = Rc::new(Int64Array::from(vec![Some(1), None, Some(3)]));
    for (columns, expected) in [
        (vec![Rc::clone(&full), Rc::clone(&full)], 3),
        (vec![Rc::clone(&holes), Rc::clone(&full)], 2),
        (vec![Rc::clone(&full), Rc::clone(&holes)], 2),
    ] {
        assert_eq!(pair.value_of(&columns)?, ScalarValue::Int64(Some(expected)));
    }
    Ok(())
}

#[test]
fn the_state_of_each_row_of_a_count_follows_the_filter_and_its_nulls() -> Result<()> {
    let count = aggregate::count::count_udaf();
    let call = Call::new(Rc::clone(&count), &[DataType::Int64], &[]);
    let groups = count.create_groups_accumulator(call.args()?)?;
    let filter = BooleanArray::from(vec![Some(true), None, Some(false), Some(true)]);
    let full: ArrayRef = Rc::new(Int64Array::from(vec![1, 2, 3, 4]));
    let holes: ArrayRef = Rc::new(Int64Array::from(vec![Some(1), Some(2), Some(3), None]));
    for (values, expected) in [(full, vec![1, 0, 0, 1]), (holes, vec![1, 0, 0, 0])] {
        let state = groups.convert_to_state(&[values], Some(&filter))?;
        let expected: ArrayRef = Rc::new(Int64Array::from(expected));
        assert_eq!(&state[0], &expected);
    }
    Ok(())
}

#[test]
fn a_distinct_count_of_nulls_is_zero_and_a_null_state_is_refused() -> Result<()> {
    let count = aggregate::count::count_udaf();
    let call = Call::new(Rc::clone(&count), &[DataType::Null], &[]).distinct();
    let mut accumulator = call.accumulator()?;
    accumulator.update_batch(&[])?;
    accumulator.update_batch(&[Rc::new(teseladb_columns::array::NullArray::new(3))])?;
    accumulator.merge_batch(&[])?;
    assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(Some(0)));
    let null_state: ArrayRef = Rc::new(teseladb_columns::array::ListArray::new_null(
        Rc::new(Field::new_list_field(DataType::Null, true)),
        1,
    ));
    let error = accumulator.merge_batch(&[null_state]).unwrap_err();
    assert!(error.to_string().contains("should always be non null"), "{error}");
    Ok(())
}

#[test]
fn a_correlation_of_nans_is_nan_and_of_one_nan_column_or_a_constant_is_null() -> Result<()> {
    let corr = aggregate::correlation::corr_udaf();
    let call = Call::new(Rc::clone(&corr), &[DataType::Float64, DataType::Float64], &[]);
    let floats = |values: Vec<Option<f64>>| -> ArrayRef {
        Rc::new(teseladb_columns::array::Float64Array::from(values))
    };
    let nan = floats(vec![Some(f64::NAN), Some(f64::NAN)]);
    let rising = floats(vec![Some(1.0), Some(2.0)]);
    let flat = floats(vec![Some(3.0), Some(3.0)]);
    let is_nan = |value: ScalarValue| matches!(value, ScalarValue::Float64(Some(v)) if v.is_nan());
    assert!(is_nan(call.value_of(&[Rc::clone(&nan), Rc::clone(&nan)])?));
    assert_eq!(call.value_of(&[Rc::clone(&nan), Rc::clone(&rising)])?, ScalarValue::Float64(None));
    assert_eq!(call.value_of(&[Rc::clone(&flat), Rc::clone(&rising)])?, ScalarValue::Float64(None));
    // A row with a null on either side is left out.
    let holes = floats(vec![Some(1.0), None, Some(3.0)]);
    let other = floats(vec![Some(2.0), Some(5.0), Some(6.0)]);
    assert_eq!(call.value_of(&[holes, other])?, ScalarValue::Float64(Some(1.0)));

    // The accumulator of groups answers the same.
    let mut groups = corr.create_groups_accumulator(call.args()?)?;
    groups.update_batch(&[Rc::clone(&nan), Rc::clone(&nan)], &[0, 0], None, 1)?;
    assert!(is_nan(ScalarValue::try_from_array(groups.evaluate(EmitTo::All)?.as_ref(), 0)?));
    let mut groups = corr.create_groups_accumulator(call.args()?)?;
    groups.update_batch(&[flat, rising], &[0, 0], None, 1)?;
    let value = ScalarValue::try_from_array(groups.evaluate(EmitTo::All)?.as_ref(), 0)?;
    assert_eq!(value, ScalarValue::Float64(None));
    Ok(())
}

#[test]
fn a_correlation_with_nans_or_nulls_on_its_second_side_answers_as_on_its_first() -> Result<()> {
    let corr = aggregate::correlation::corr_udaf();
    let call = Call::new(Rc::clone(&corr), &[DataType::Float64, DataType::Float64], &[]);
    let floats = |values: Vec<Option<f64>>| -> ArrayRef {
        Rc::new(teseladb_columns::array::Float64Array::from(values))
    };
    let nan = floats(vec![Some(f64::NAN), Some(f64::NAN)]);
    let rising = floats(vec![Some(1.0), Some(2.0)]);
    assert_eq!(call.value_of(&[Rc::clone(&rising), Rc::clone(&nan)])?, ScalarValue::Float64(None));
    let first = floats(vec![Some(2.0), Some(5.0), Some(6.0)]);
    let holes = floats(vec![Some(1.0), None, Some(3.0)]);
    assert_eq!(
        call.value_of(&[Rc::clone(&first), Rc::clone(&holes)])?,
        ScalarValue::Float64(Some(1.0))
    );
    // A window takes rows back out: with a null on the second side, that row was never in.
    let mut accumulator = corr.accumulator(call.args()?)?;
    accumulator.update_batch(&[Rc::clone(&first), Rc::clone(&holes)])?;
    accumulator.retract_batch(&[floats(vec![Some(5.0)]), floats(vec![None])])?;
    assert_eq!(accumulator.evaluate()?, ScalarValue::Float64(Some(1.0)));
    // The accumulator of groups gives a null where one side alone is NaN.
    for pair in [[Rc::clone(&nan), Rc::clone(&rising)], [rising, nan]] {
        let mut groups = corr.create_groups_accumulator(call.args()?)?;
        groups.update_batch(&pair, &[0, 0], None, 1)?;
        let value = ScalarValue::try_from_array(groups.evaluate(EmitTo::All)?.as_ref(), 0)?;
        assert_eq!(value, ScalarValue::Float64(None));
    }
    Ok(())
}

#[test]
fn array_agg_takes_empty_states_and_retractions_of_nothing() -> Result<()> {
    use teseladb_columns::array::ListArray;
    use teseladb_columns::datatypes::Int64Type;
    let array_agg = aggregate::array_agg::array_agg_udaf();
    // An ordering that helps it gives the same function, taking its input in order.
    let ordered = Rc::clone(array_agg.inner()).with_beneficial_ordering(true)?;
    assert_eq!(ordered.expect("the function takes an ordering").name(), "array_agg");

    let call = Call::new(Rc::clone(&array_agg), &[DataType::Int64], &[]);
    let mut plain = call.accumulator()?;
    plain.retract_batch(&[])?;
    let empty_lists: ArrayRef =
        Rc::new(ListArray::from_iter_primitive::<Int64Type, _, _>(vec![Some(
            Vec::<Option<i64>>::new(),
        )]));
    plain.merge_batch(&[empty_lists])?;
    assert!(plain.evaluate()?.is_null());

    let distinct = Call::new(array_agg, &[DataType::Int64], &[]).distinct();
    let mut accumulator = distinct.accumulator()?;
    accumulator.retract_batch(&[])?;
    let nothing: ArrayRef = Rc::new(Int64Array::from(Vec::<i64>::new()));
    accumulator.retract_batch(&[nothing])?;
    assert!(accumulator.evaluate()?.is_null());
    Ok(())
}

#[test]
fn percentiles_take_digest_sizes_of_any_integer_and_decimals_of_every_width() -> Result<()> {
    use teseladb_sqlplan::expr::{Expr, col, lit};
    let approx = aggregate::approx_percentile_cont::approx_percentile_cont_udaf();
    for size in [
        ScalarValue::UInt8(Some(100)),
        ScalarValue::UInt16(Some(100)),
        ScalarValue::UInt64(Some(100)),
        ScalarValue::Int32(Some(100)),
        ScalarValue::Int16(Some(100)),
    ] {
        check(&Call::new(
            Rc::clone(&approx),
            &[DataType::Float64],
            &[ScalarValue::Float64(Some(0.5)), size],
        ))?;
    }
    for size in
        [ScalarValue::Int32(Some(-1)), ScalarValue::Int16(Some(0)), ScalarValue::Int8(Some(-3))]
    {
        let call = Call::new(
            Rc::clone(&approx),
            &[DataType::Float64],
            &[ScalarValue::Float64(Some(0.5)), size],
        );
        assert!(call.accumulator().is_err());
    }
    let inner = approx.inner();
    let four = [DataType::Float64, DataType::Float64, DataType::Int64, DataType::Int64];
    assert!(inner.return_type(&four).is_err());
    assert!(inner.return_type(&[DataType::Utf8, DataType::Float64]).is_err());
    let mut accumulator =
        Call::new(Rc::clone(&approx), &[DataType::Float64], &[ScalarValue::Float64(Some(0.5))])
            .accumulator()?;
    accumulator.merge_batch(&[])?;
    let expr = aggregate::approx_percentile_cont::approx_percentile_cont(
        col("a").sort(true, false),
        lit(0.5),
        Some(lit(100)),
    );
    assert!(matches!(expr, Expr::AggregateFunction(_)));
    let expr = aggregate::approx_percentile_cont::approx_percentile_cont(
        col("a").sort(true, false),
        lit(0.5),
        None,
    );
    assert!(matches!(expr, Expr::AggregateFunction(_)));

    let exact = aggregate::percentile_cont::percentile_cont_udaf();
    for kind in [DataType::Decimal32(7, 2), DataType::Decimal256(40, 2)] {
        check(&Call::new(Rc::clone(&exact), &[kind], &[ScalarValue::Float64(Some(0.25))]))?;
    }
    let expr = aggregate::percentile_cont::percentile_cont(col("a").sort(true, false), lit(0.5));
    assert!(matches!(expr, Expr::AggregateFunction(_)));
    Ok(())
}

#[test]
fn a_weighted_percentile_checks_its_types_and_leaves_out_rows_with_a_null_on_either_side()
-> Result<()> {
    use teseladb_sqlplan::expr::{Expr, col, lit};
    let weighted =
        aggregate::approx_percentile_cont_with_weight::approx_percentile_cont_with_weight_udaf();
    let inner = weighted.inner();
    let f64s = DataType::Float64;
    for (types, ok) in [
        (vec![DataType::Utf8, f64s.clone(), f64s.clone()], false),
        (vec![f64s.clone(), DataType::Utf8, f64s.clone()], false),
        (vec![f64s.clone(), f64s.clone(), DataType::Float32], false),
        (vec![f64s.clone(), f64s.clone(), f64s.clone(), DataType::Utf8], false),
        (vec![f64s.clone(), f64s.clone(), f64s.clone(), DataType::Int64], true),
    ] {
        assert_eq!(inner.return_type(&types).is_ok(), ok, "{types:?}");
    }
    let with_size = Call::new(
        Rc::clone(&weighted),
        &[DataType::Float64, DataType::Float64],
        &[ScalarValue::Float64(Some(0.5)), ScalarValue::Int64(Some(100))],
    );
    assert!(with_size.accumulator().is_ok());
    assert_eq!(with_size.state_fields()?.len(), 7);

    let call = Call::new(
        Rc::clone(&weighted),
        &[DataType::Float64, DataType::Float64],
        &[ScalarValue::Float64(Some(0.5))],
    );
    let floats = |values: Vec<Option<f64>>| -> ArrayRef {
        Rc::new(teseladb_columns::array::Float64Array::from(values))
    };
    let half = floats(vec![Some(0.5); 3]);
    for (values, weights) in [
        (floats(vec![Some(1.0), Some(2.0), Some(9.0)]), floats(vec![Some(1.0), None, Some(1.0)])),
        (floats(vec![Some(1.0), None, Some(9.0)]), floats(vec![Some(1.0), Some(1.0), Some(1.0)])),
    ] {
        let mut accumulator = call.accumulator()?;
        accumulator.update_batch(&[values, weights, Rc::clone(&half)])?;
        let ScalarValue::Float64(Some(median)) = accumulator.evaluate()? else { panic!("a float") };
        assert!((1.0..=9.0).contains(&median), "{median}");
    }
    let sort = || col("a").sort(true, false);
    use aggregate::approx_percentile_cont_with_weight::approx_percentile_cont_with_weight as build;
    assert!(matches!(
        build(sort(), col("w"), lit(0.5), Some(lit(100))),
        Expr::AggregateFunction(_)
    ));
    assert!(matches!(build(sort(), col("w"), lit(0.5), None), Expr::AggregateFunction(_)));
    Ok(())
}

#[test]
fn sum_rewrites_only_a_plus_of_a_typed_literal() -> Result<()> {
    use teseladb_sqlplan::expr::{Expr, Operator, col, lit};
    let sum = aggregate::sum::sum_udaf();
    let Expr::AggregateFunction(function) = aggregate::sum::sum_distinct(col("a")) else {
        panic!("an aggregate function")
    };
    assert!(function.params.distinct);
    let a = col("a");
    assert_eq!(sum.simplify_expr_op_literal(&function, &a, Operator::Minus, &lit(1), true)?, None);
    let null = lit(ScalarValue::Null);
    assert_eq!(sum.simplify_expr_op_literal(&function, &a, Operator::Plus, &null, true)?, None);
    let error =
        sum.simplify_expr_op_literal(&function, &a, Operator::Plus, &col("b"), true).unwrap_err();
    assert!(error.to_string().contains("got a non literal argument"), "{error}");
    Ok(())
}

#[test]
fn sum_accumulators_say_their_type() -> Result<()> {
    let sum = aggregate::sum::sum_udaf();
    let call = Call::new(Rc::clone(&sum), &[DataType::Int64], &[]);
    assert_eq!(format!("{:?}", call.accumulator()?), "SumAccumulator(Int64)");
    let sliding = sum.create_sliding_accumulator(call.args()?)?;
    assert_eq!(format!("{sliding:?}"), "SlidingSumAccumulator(Int64)");
    Ok(())
}

#[test]
fn count_expressions_name_what_they_count() {
    use teseladb_sqlplan::expr::{Expr, col};
    let distinct = aggregate::count::count_distinct(col("a"));
    assert_eq!(distinct.schema_name().to_string(), "count(DISTINCT a)");
    assert_eq!(aggregate::count::count_all().schema_name().to_string(), "count(*)");
    assert!(matches!(aggregate::count::count_all_window(), Expr::WindowFunction(_)));
}

#[test]
fn bitwise_and_logical_aggregates_agree() -> Result<()> {
    let integers = [DataType::Int64, DataType::Int32, DataType::UInt8, DataType::UInt64];
    for function in [
        aggregate::bit_and_or_xor::bit_and_udaf(),
        aggregate::bit_and_or_xor::bit_or_udaf(),
        aggregate::bit_and_or_xor::bit_xor_udaf(),
    ] {
        for call in calls_of(&function, &integers) {
            check(&call)?;
        }
        check(&Call::new(Rc::clone(&function), &[DataType::Int64], &[]).distinct())?;
    }
    for function in
        [aggregate::bool_and_or::bool_and_udaf(), aggregate::bool_and_or::bool_or_udaf()]
    {
        check(&Call::new(function, &[DataType::Boolean], &[]))?;
    }
    Ok(())
}

#[test]
fn moments_of_one_and_two_columns_agree() -> Result<()> {
    for function in [aggregate::variance::var_samp_udaf(), aggregate::variance::var_pop_udaf()] {
        check(&Call::new(Rc::clone(&function), &[DataType::Float64], &[]))?;
        check(&Call::new(function, &[DataType::Float64], &[]).distinct())?;
    }
    // The planner removes the duplicates before a distinct deviation: its accumulator takes no distinct.
    for function in [aggregate::stddev::stddev_udaf(), aggregate::stddev::stddev_pop_udaf()] {
        check(&Call::new(Rc::clone(&function), &[DataType::Float64], &[]))?;
        let distinct = Call::new(function, &[DataType::Float64], &[]).distinct();
        let error = distinct.accumulator().expect_err("no distinct deviation");
        assert!(error.to_string().contains("(DISTINCT) aggregations are not available"), "{error}");
    }
    let pair = [DataType::Float64, DataType::Float64];
    for function in [
        aggregate::covariance::covar_samp_udaf(),
        aggregate::covariance::covar_pop_udaf(),
        aggregate::correlation::corr_udaf(),
        aggregate::regr::regr_slope_udaf(),
        aggregate::regr::regr_intercept_udaf(),
        aggregate::regr::regr_count_udaf(),
        aggregate::regr::regr_r2_udaf(),
        aggregate::regr::regr_avgx_udaf(),
        aggregate::regr::regr_avgy_udaf(),
        aggregate::regr::regr_sxx_udaf(),
        aggregate::regr::regr_syy_udaf(),
        aggregate::regr::regr_sxy_udaf(),
    ] {
        check(&Call::new(function, &pair, &[]))?;
    }
    Ok(())
}

#[test]
fn medians_and_percentiles_agree() -> Result<()> {
    let median = aggregate::median::median_udaf();
    for call in calls_of(&median, &[DataType::Float64, decimal()]) {
        check(&call)?;
    }

    check(&Call::new(Rc::clone(&median), &[DataType::Float64], &[]).distinct())?;
    let percentile = aggregate::percentile_cont::percentile_cont_udaf();
    for fraction in [0.0, 0.25, 1.0] {
        check(&Call::new(
            Rc::clone(&percentile),
            &[DataType::Float64],
            &[ScalarValue::Float64(Some(fraction))],
        ))?;
    }
    check(
        &Call::new(percentile, &[DataType::Float64], &[ScalarValue::Float64(Some(0.5))]).distinct(),
    )
}

#[test]
fn values_kept_in_the_order_of_the_rows_agree() -> Result<()> {
    for function in [
        aggregate::first_last::first_value_udaf(),
        aggregate::first_last::last_value_udaf(),
        aggregate::any_value::any_value_udaf(),
        aggregate::array_agg::array_agg_udaf(),
    ] {
        for kind in [DataType::Int64, DataType::Utf8] {
            check(&Call::new(Rc::clone(&function), std::slice::from_ref(&kind), &[]))?;
            check(&Call::new(Rc::clone(&function), &[kind], &[]).ignoring_nulls())?;
        }
    }
    // The first and last values keep a column of each primitive kind.
    let kinds = [
        DataType::Int8,
        DataType::Int16,
        DataType::UInt8,
        DataType::UInt16,
        DataType::UInt32,
        DataType::Float32,
        DataType::Decimal32(5, 1),
        DataType::Decimal64(12, 2),
        DataType::Decimal256(40, 3),
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Timestamp(TimeUnit::Millisecond, None),
        DataType::Timestamp(TimeUnit::Microsecond, None),
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
    ];
    for function in
        [aggregate::first_last::first_value_udaf(), aggregate::first_last::last_value_udaf()]
    {
        for call in calls_of(&function, &kinds) {
            check(&call)?;
        }
    }
    let nth = aggregate::nth_value::nth_value_udaf();
    for n in [1_i64, 2, -1] {
        check(&Call::new(Rc::clone(&nth), &[DataType::Int64], &[ScalarValue::Int64(Some(n))]))?;
    }
    let string_agg = aggregate::string_agg::string_agg_udaf();
    for kind in [DataType::Utf8, DataType::LargeUtf8, DataType::Utf8View] {
        check(&Call::new(
            Rc::clone(&string_agg),
            &[kind],
            &[ScalarValue::Utf8(Some(", ".to_string()))],
        ))?;
    }
    Ok(())
}

#[test]
fn first_and_last_values_and_lists_agree_for_more_kinds() -> Result<()> {
    let kinds = [
        DataType::Int32,
        DataType::UInt64,
        DataType::Float64,
        DataType::Decimal128(20, 2),
        DataType::Date32,
        DataType::Timestamp(TimeUnit::Nanosecond, Some("UTC".into())),
        DataType::Duration(TimeUnit::Second),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Duration(TimeUnit::Nanosecond),
        DataType::Boolean,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
    ];
    for function in [
        aggregate::first_last::first_value_udaf(),
        aggregate::first_last::last_value_udaf(),
        aggregate::array_agg::array_agg_udaf(),
    ] {
        for call in calls_of(&function, &kinds) {
            check(&call)?;
        }
        for kind in [DataType::Int32, DataType::Utf8View, DataType::Boolean] {
            check(&Call::new(Rc::clone(&function), &[kind], &[]).ignoring_nulls())?;
        }
    }
    Ok(())
}

#[test]
fn approximate_percentiles_and_medians_agree() -> Result<()> {
    let percentile = aggregate::approx_percentile_cont::approx_percentile_cont_udaf();
    // The signature casts integers to floats: the accumulator takes floats.
    let kinds = [DataType::Float64, DataType::Float32];
    for kind in &kinds {
        for fraction in [0.0, 0.5, 1.0] {
            check(&Call::new(
                Rc::clone(&percentile),
                std::slice::from_ref(kind),
                &[ScalarValue::Float64(Some(fraction))],
            ))?;
        }
        // A size of the digest given as an unsigned or a positive integer, larger than the rows: a smaller
        // digest compresses, and a merged one is then only near the whole one.
        for size in [
            ScalarValue::UInt32(Some(50)),
            ScalarValue::Int64(Some(80)),
            ScalarValue::Int8(Some(100)),
        ] {
            check(&Call::new(
                Rc::clone(&percentile),
                std::slice::from_ref(kind),
                &[ScalarValue::Float64(Some(0.5)), size],
            ))?;
        }
    }
    let ints =
        Call::new(Rc::clone(&percentile), &[DataType::Int64], &[ScalarValue::Float64(Some(0.5))]);
    let error = ints.accumulator().expect_err("integers are cast before");
    assert!(error.to_string().contains("for data type Int64 is not implemented"), "{error}");
    for (size, reason) in [
        (ScalarValue::Int64(Some(0)), "must be UInt > 0 literal"),
        (ScalarValue::Float64(Some(5.0)), "requires integer centroids input types"),
    ] {
        let call = Call::new(
            Rc::clone(&percentile),
            &[DataType::Float64],
            &[ScalarValue::Float64(Some(0.5)), size],
        );
        let error = call.accumulator().expect_err("not a size");
        assert!(error.to_string().contains(reason), "{error}");
    }
    // The weighted percentile reads its fraction from the batch: its batches carry the literal column too.
    let weighted =
        aggregate::approx_percentile_cont_with_weight::approx_percentile_cont_with_weight_udaf();
    let call = Call::new(
        Rc::clone(&weighted),
        &[DataType::Float64, DataType::Float64],
        &[ScalarValue::Float64(Some(0.5))],
    );
    let with_fraction = |part: Vec<ArrayRef>| -> Vec<ArrayRef> {
        let rows = part[0].len();
        let fraction: ArrayRef =
            Rc::new(teseladb_columns::array::Float64Array::from(vec![0.5; rows]));
        part.into_iter().chain([fraction]).collect()
    };
    let mut whole = call.accumulator()?;
    let mut merged = call.accumulator()?;
    for part in parts(&call) {
        let part = with_fraction(part);
        whole.update_batch(&part)?;
        let mut partial = call.accumulator()?;
        partial.update_batch(&part)?;
        merged.merge_batch(&arrays(&partial.state()?)?)?;
    }
    assert!(whole.size() > 0);
    assert_same(&merged.evaluate()?, &whole.evaluate()?, "weighted percentile");
    // Weights pull the percentile: one heavy value is the median.
    let mut heavy = call.accumulator()?;
    let values: ArrayRef = Rc::new(teseladb_columns::array::Float64Array::from(vec![
        Some(1.0),
        Some(2.0),
        Some(50.0),
        None,
    ]));
    let weights: ArrayRef = Rc::new(teseladb_columns::array::Float64Array::from(vec![
        Some(1.0),
        None,
        Some(100.0),
        Some(3.0),
    ]));
    heavy.update_batch(&with_fraction(vec![values, weights]))?;
    // The digest interpolates inside the heavy centroid: the median is just under its value.
    let ScalarValue::Float64(Some(median)) = heavy.evaluate()? else { panic!("a float") };
    assert!(median > 45.0 && median <= 50.0, "{median}");
    let distinct = Call::new(
        weighted,
        &[DataType::Float64, DataType::Float64],
        &[ScalarValue::Float64(Some(0.5))],
    )
    .distinct();
    assert!(distinct.accumulator().is_err(), "no distinct weighted percentile");
    let median = aggregate::approx_median::approx_median_udaf();
    for call in calls_of(&median, &kinds) {
        check(&call)?;
    }
    let exact = aggregate::percentile_cont::percentile_cont_udaf();
    for kind in [DataType::Float32, DataType::Decimal64(12, 2), decimal()] {
        check(&Call::new(Rc::clone(&exact), &[kind], &[ScalarValue::Float64(Some(0.75))]))?;
    }
    Ok(())
}

#[test]
fn distinct_counts_agree_for_temporal_decimal_and_dictionary_kinds() -> Result<()> {
    let count = aggregate::count::count_udaf();
    let approx = aggregate::approx_distinct::approx_distinct_udaf();
    let kinds = [
        DataType::Date64,
        DataType::Time32(TimeUnit::Second),
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Time64(TimeUnit::Nanosecond),
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Timestamp(TimeUnit::Millisecond, None),
        DataType::Timestamp(TimeUnit::Microsecond, None),
        DataType::Timestamp(TimeUnit::Nanosecond, None),
        DataType::Duration(TimeUnit::Second),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Duration(TimeUnit::Nanosecond),
        DataType::Decimal32(7, 2),
        DataType::Decimal64(12, 2),
        DataType::Decimal256(40, 2),
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
        DataType::Dictionary(Box::new(DataType::Int8), Box::new(DataType::Int64)),
    ];
    for kind in kinds {
        check(&Call::new(Rc::clone(&count), std::slice::from_ref(&kind), &[]).distinct())?;
        check(&Call::new(Rc::clone(&count), &[kind], &[]))?;
    }
    for call in calls_of(
        &approx,
        &[
            DataType::Int8,
            DataType::Int32,
            DataType::UInt16,
            DataType::UInt64,
            DataType::Date32,
            DataType::Date64,
            DataType::Time32(TimeUnit::Second),
            DataType::Time64(TimeUnit::Nanosecond),
            DataType::Timestamp(TimeUnit::Millisecond, None),
            DataType::Timestamp(TimeUnit::Nanosecond, None),
            DataType::Duration(TimeUnit::Second),
        ],
    ) {
        check(&call)?;
    }
    Ok(())
}

#[test]
fn approximate_distinct_counts_agree_for_every_kind_of_value() -> Result<()> {
    let approx = aggregate::approx_distinct::approx_distinct_udaf();
    let kinds = [
        DataType::Int64,
        DataType::UInt8,
        DataType::Int16,
        DataType::UInt32,
        DataType::Utf8,
        DataType::LargeUtf8,
        DataType::Utf8View,
        DataType::Binary,
        DataType::LargeBinary,
        DataType::BinaryView,
        DataType::Boolean,
    ];
    for call in calls_of(&approx, &kinds) {
        check(&call)?;
    }
    Ok(())
}

#[test]
fn approximate_distinct_counts_agree_for_temporal_decimal_and_dictionary_kinds() -> Result<()> {
    let approx = aggregate::approx_distinct::approx_distinct_udaf();
    let kinds = [
        DataType::Time32(TimeUnit::Millisecond),
        DataType::Time64(TimeUnit::Microsecond),
        DataType::Timestamp(TimeUnit::Second, None),
        DataType::Timestamp(TimeUnit::Microsecond, None),
        DataType::Duration(TimeUnit::Millisecond),
        DataType::Duration(TimeUnit::Microsecond),
        DataType::Duration(TimeUnit::Nanosecond),
        DataType::Decimal32(7, 2),
        DataType::Decimal64(12, 2),
        decimal(),
        DataType::Decimal256(40, 2),
        DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
        DataType::Dictionary(Box::new(DataType::Int8), Box::new(DataType::Int64)),
    ];
    for call in calls_of(&approx, &kinds) {
        check(&call)?;
    }
    Ok(())
}

#[test]
fn string_agg_joins_distinct_values_and_takes_a_null_delimiter_as_empty() -> Result<()> {
    let string_agg = aggregate::string_agg::string_agg_udaf();
    let texts: ArrayRef = Rc::new(teseladb_columns::array::StringArray::from(vec![
        Some("a"),
        Some("b"),
        Some("a"),
        None,
    ]));
    let dash = ScalarValue::Utf8(Some("-".to_string()));
    let distinct = Call::new(Rc::clone(&string_agg), &[DataType::Utf8], &[dash]).distinct();
    assert!(!distinct.state_fields()?.is_empty());
    assert_eq!(distinct.accumulator()?.evaluate()?, ScalarValue::LargeUtf8(None));
    let mut accumulator = distinct.accumulator()?;
    accumulator.update_batch(&[Rc::clone(&texts)])?;
    assert!(accumulator.size() > 0);
    let ScalarValue::LargeUtf8(Some(joined)) = accumulator.evaluate()? else {
        panic!("a text from texts")
    };
    // The distinct values come in no promised order.
    let mut parts: Vec<&str> = joined.split('-').collect();
    parts.sort_unstable();
    assert_eq!(parts, ["a", "b"]);

    let no_delimiter = Call::new(string_agg, &[DataType::Utf8], &[ScalarValue::Utf8(None)]);
    let mut accumulator = no_delimiter.accumulator()?;
    accumulator.update_batch(&[texts])?;
    assert_eq!(accumulator.evaluate()?, ScalarValue::LargeUtf8(Some("aba".to_string())));
    Ok(())
}

#[test]
fn a_sample_covariance_of_no_pairs_is_null_also_after_retracting_the_last_one() -> Result<()> {
    let pair = [DataType::Float64, DataType::Float64];
    let call = Call::new(aggregate::covariance::covar_samp_udaf(), &pair, &[]);
    assert_eq!(call.accumulator()?.evaluate()?, ScalarValue::Float64(None));
    let mut sliding = call.function.create_sliding_accumulator(call.args()?)?;
    let one: ArrayRef = Rc::new(teseladb_columns::array::Float64Array::from(vec![1.0]));
    sliding.update_batch(&[Rc::clone(&one), Rc::clone(&one)])?;
    sliding.retract_batch(&[Rc::clone(&one), one])?;
    assert_eq!(sliding.evaluate()?, ScalarValue::Float64(None));
    Ok(())
}

#[test]
fn medians_and_bitwise_aggregates_of_a_null_typed_column_are_null() -> Result<()> {
    let nulls: ArrayRef = Rc::new(teseladb_columns::array::NullArray::new(2));
    for function in [
        aggregate::approx_median::approx_median_udaf(),
        aggregate::bit_and_or_xor::bit_and_udaf(),
        aggregate::bit_and_or_xor::bit_xor_udaf(),
    ] {
        let call = Call::new(function, &[DataType::Null], &[]);
        let what = call.what();
        assert_eq!(call.state_fields()?.len(), 1, "{what}");
        assert!(!call.function.groups_accumulator_supported(call.args()?), "{what}");
        assert!(call.value_of(&[Rc::clone(&nulls)])?.is_null(), "{what}");
    }
    Ok(())
}

#[test]
fn a_distinct_bitwise_xor_takes_no_columns_and_no_states_as_nothing() -> Result<()> {
    let call =
        Call::new(aggregate::bit_and_or_xor::bit_xor_udaf(), &[DataType::Int64], &[]).distinct();
    let mut accumulator = call.accumulator()?;
    accumulator.update_batch(&[])?;
    accumulator.merge_batch(&[])?;
    assert_eq!(accumulator.evaluate()?, ScalarValue::Int64(None));
    Ok(())
}
