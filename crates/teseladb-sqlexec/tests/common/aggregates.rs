//! Aggregates written for the tests of the operators: the accumulators of the node come with the functions
//! (`teseladb-sqlfn`, 025 FR-012), and the operators only need the trait they implement.

use std::rc::Rc;

use teseladb_columns::array::{Array, ArrayRef, BooleanArray, Int64Array};
use teseladb_columns::datatypes::{DataType, Field, FieldRef, Schema};
use teseladb_sqlexec::physical_expr::PhysicalExpr;
use teseladb_sqlexec::physical_expr::aggregate::{AggregateExprBuilder, AggregateFunctionExpr};
use teseladb_sqlplan::common::{Result, ScalarValue, SqlError};
use teseladb_sqlplan::expr::function::{AccumulatorArgs, StateFieldsArgs};
use teseladb_sqlplan::expr::{
    Accumulator, AggregateUDF, AggregateUDFImpl, EmitTo, GroupsAccumulator, Signature, Volatility,
};

thread_local! {
    static MOVED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The group states the test accumulators of this thread moved when giving groups, since the last call; what giving
/// the first groups of an accumulator costs is moving every group it still holds.
pub fn take_moved() -> u64 {
    MOVED.with(|moved| moved.replace(0))
}

/// Whether `test_sum` adds the values or `test_count` counts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The sum of the values that are not null, or null when there are none.
    Sum,
    /// The number of values that are not null.
    Count,
}

/// A test aggregate over one Int64 argument.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct TestAggregate {
    kind: Kind,
    signature: Signature,
}

impl AggregateUDFImpl for TestAggregate {
    fn name(&self) -> &str {
        match self.kind {
            Kind::Sum => "test_sum",
            Kind::Count => "test_count",
        }
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int64)
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(TestOne { groups: TestGroups { kind: self.kind, values: Vec::new() } }))
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        Ok(vec![Rc::new(Field::new(format!("{}[state]", args.name), DataType::Int64, true))])
    }

    fn groups_accumulator_supported(&self, _args: AccumulatorArgs) -> bool {
        true
    }

    fn create_groups_accumulator(
        &self,
        _args: AccumulatorArgs,
    ) -> Result<Box<dyn GroupsAccumulator>> {
        Ok(Box::new(TestGroups { kind: self.kind, values: Vec::new() }))
    }
}

/// The state of every group of a test aggregate.
#[derive(Debug)]
struct TestGroups {
    kind: Kind,
    values: Vec<Option<i64>>,
}

impl TestGroups {
    fn add(
        &mut self,
        values: &[ArrayRef],
        groups: &[usize],
        filter: Option<&BooleanArray>,
        total: usize,
        merge: bool,
    ) -> Result<()> {
        if self.values.len() < total {
            let empty = match self.kind {
                Kind::Sum => None,
                Kind::Count => Some(0),
            };
            self.values.resize(total, empty);
        }
        let column = values[0]
            .as_any()
            .downcast_ref::<Int64Array>()
            .ok_or_else(|| SqlError::Internal("the test aggregates take Int64".into()))?;
        for (row, &group) in groups.iter().enumerate() {
            if filter.is_some_and(|filter| !filter.value(row)) || column.is_null(row) {
                continue;
            }
            let value = column.value(row);
            let slot = &mut self.values[group];
            *slot = Some(match (self.kind, merge) {
                (Kind::Count, false) => slot.unwrap_or(0) + 1,
                _ => slot.unwrap_or(0) + value,
            });
        }
        Ok(())
    }

    fn emit(&mut self, emit_to: EmitTo) -> ArrayRef {
        // Giving the first groups moves the rest to the front; giving all of them moves each once.
        MOVED.with(|moved| moved.set(moved.get() + self.values.len() as u64));
        let taken = emit_to.take_needed(&mut self.values);
        Rc::new(Int64Array::from(taken))
    }
}

impl GroupsAccumulator for TestGroups {
    fn update_batch(
        &mut self,
        values: &[ArrayRef],
        groups: &[usize],
        filter: Option<&BooleanArray>,
        total: usize,
    ) -> Result<()> {
        self.add(values, groups, filter, total, false)
    }

    fn evaluate(&mut self, emit_to: EmitTo) -> Result<ArrayRef> {
        Ok(self.emit(emit_to))
    }

    fn state(&mut self, emit_to: EmitTo) -> Result<Vec<ArrayRef>> {
        Ok(vec![self.emit(emit_to)])
    }

    fn merge_batch(&mut self, values: &[ArrayRef], groups: &[usize], total: usize) -> Result<()> {
        self.add(values, groups, None, total, true)
    }

    fn convert_to_state(
        &self,
        values: &[ArrayRef],
        filter: Option<&BooleanArray>,
    ) -> Result<Vec<ArrayRef>> {
        let column = values[0]
            .as_any()
            .downcast_ref::<Int64Array>()
            .ok_or_else(|| SqlError::Internal("the test aggregates take Int64".into()))?;
        let state = (0..column.len()).map(|row| {
            let kept = filter.is_none_or(|filter| filter.value(row)) && column.is_valid(row);
            match (self.kind, kept) {
                (Kind::Sum, true) => Some(column.value(row)),
                (Kind::Sum, false) => None,
                (Kind::Count, kept) => Some(i64::from(kept)),
            }
        });
        Ok(vec![Rc::new(Int64Array::from_iter(state))])
    }

    fn size(&self) -> usize {
        self.values.capacity() * std::mem::size_of::<Option<i64>>()
    }
}

/// The accumulator of one group of a test aggregate (an aggregation without groups): the state of one group.
#[derive(Debug)]
struct TestOne {
    groups: TestGroups,
}

impl TestOne {
    fn value(&self) -> ScalarValue {
        ScalarValue::Int64(self.groups.values.first().copied().flatten().or(
            match self.groups.kind {
                Kind::Sum => None,
                Kind::Count => Some(0),
            },
        ))
    }
}

impl Accumulator for TestOne {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.groups.add(values, &vec![0; values[0].len()], None, 1, false)
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        Ok(self.value())
    }

    fn size(&self) -> usize {
        self.groups.size()
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        Ok(vec![self.value()])
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        self.groups.add(states, &vec![0; states[0].len()], None, 1, true)
    }
}

/// The aggregate `kind` of the column `column` of `schema`, named `alias`.
pub fn aggregate(
    kind: Kind,
    column: &str,
    schema: &Schema,
    alias: &str,
) -> Rc<AggregateFunctionExpr> {
    let fun = Rc::new(AggregateUDF::new_from_impl(TestAggregate {
        kind,
        signature: Signature::exact(vec![DataType::Int64], Volatility::Immutable),
    }));
    let arg: Rc<dyn PhysicalExpr> =
        teseladb_sqlexec::physical_expr::expressions::col(column, schema).expect("the column");
    Rc::new(
        AggregateExprBuilder::new(fun, vec![arg])
            .schema(Rc::new(schema.clone()))
            .alias(alias)
            .build()
            .expect("an aggregate"),
    )
}
