//! The accumulator of an aggregation without groups: the function's own accumulator of one group, as the original's
//! aggregation without groups runs it (its stream of accumulators), so a function whose accumulator of one group
//! checks its input batch by batch (a percentile constant across the aggregation) answers as the original does.
//! The one group takes every row, so no row is moved or indexed.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, BooleanArray, new_empty_array};
use teseladb_columns::compute::filter;
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::{Accumulator, EmitTo, GroupsAccumulator};

use crate::error;
use crate::physical_expr::aggregate::AggregateFunctionExpr;

/// The accumulator of the one group of an aggregation without groups.
pub(crate) struct SingleGroup {
    aggregate: Rc<AggregateFunctionExpr>,
    accumulator: Box<dyn Accumulator>,
    /// Whether the group exists: an update or a merge with one group made it, an emission took it.
    present: bool,
}

impl SingleGroup {
    pub(crate) fn try_new(aggregate: &Rc<AggregateFunctionExpr>) -> Result<Self> {
        Ok(Self {
            aggregate: Rc::clone(aggregate),
            accumulator: aggregate.create_accumulator()?,
            present: false,
        })
    }

    fn check(total_num_groups: usize) -> Result<()> {
        if total_num_groups > 1 {
            return Err(error::internal(format!(
                "an aggregation without groups has one group, not {total_num_groups}"
            )));
        }
        Ok(())
    }

    /// Takes the group, leaving a new accumulator: emitting a group removes it.
    fn take(&mut self) -> Result<(bool, Box<dyn Accumulator>)> {
        let fresh = self.aggregate.create_accumulator()?;
        let present = std::mem::replace(&mut self.present, false);
        Ok((present, std::mem::replace(&mut self.accumulator, fresh)))
    }
}

impl GroupsAccumulator for SingleGroup {
    fn update_batch(
        &mut self,
        values: &[ArrayRef],
        _group_indices: &[usize],
        opt_filter: Option<&BooleanArray>,
        total_num_groups: usize,
    ) -> Result<()> {
        Self::check(total_num_groups)?;
        self.present |= total_num_groups == 1;
        match opt_filter {
            Some(keep) => {
                let kept = values
                    .iter()
                    .map(|v| filter(v.as_ref(), keep))
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                self.accumulator.update_batch(&kept)
            }
            None => self.accumulator.update_batch(values),
        }
    }

    fn evaluate(&mut self, _emit_to: EmitTo) -> Result<ArrayRef> {
        let (present, mut accumulator) = self.take()?;
        let value = accumulator.evaluate()?;
        if present { value.to_array_of_size(1) } else { Ok(new_empty_array(&value.data_type())) }
    }

    fn state(&mut self, _emit_to: EmitTo) -> Result<Vec<ArrayRef>> {
        let (present, mut accumulator) = self.take()?;
        accumulator
            .state()?
            .into_iter()
            .map(|value: ScalarValue| {
                if present {
                    value.to_array_of_size(1)
                } else {
                    Ok(new_empty_array(&value.data_type()))
                }
            })
            .collect()
    }

    fn merge_batch(
        &mut self,
        values: &[ArrayRef],
        _group_indices: &[usize],
        total_num_groups: usize,
    ) -> Result<()> {
        Self::check(total_num_groups)?;
        self.present |= total_num_groups == 1;
        self.accumulator.merge_batch(values)
    }

    fn convert_to_state(
        &self,
        _values: &[ArrayRef],
        _opt_filter: Option<&BooleanArray>,
    ) -> Result<Vec<ArrayRef>> {
        Err(error::internal("an aggregation without groups does not skip its partial half"))
    }

    fn size(&self) -> usize {
        self.accumulator.size()
    }
}
