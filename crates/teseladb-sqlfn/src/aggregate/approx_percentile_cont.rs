// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

use std::fmt::Debug;
use std::mem::size_of_val;
use std::rc::Rc;

use crate::aggregate::common::tdigest::{DEFAULT_MAX_SIZE, TDigest};
use teseladb_columns::array::Array;
use teseladb_columns::datatypes::FieldRef;
use teseladb_columns::{
    array::{ArrayRef, Float32Array, Float64Array},
    datatypes::{DataType, Field},
};
use teseladb_sqlplan::common::types::{NativeType, logical_float64};
use teseladb_sqlplan::common::{Result, ScalarValue};
use teseladb_sqlplan::expr::DistinctHandling;
use teseladb_sqlplan::expr::expr::{AggregateFunction, Sort};
use teseladb_sqlplan::expr::function::{AccumulatorArgs, StateFieldsArgs};
use teseladb_sqlplan::expr::utils::format_state_name;
use teseladb_sqlplan::expr::{
    Accumulator, AggregateUDFImpl, Coercion, Documentation, Expr, Signature, TypeSignature,
    TypeSignatureClass, Volatility,
};
use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
use teseladb_sqlplan::{downcast_value, internal_err, not_impl_err, plan_err, plan_error};

use crate::aggregate::utils::{PercentileParam, get_scalar_value};

create_func!(ApproxPercentileCont, approx_percentile_cont_udaf);

// state field index for the percentile argument
/// State percentile idx.
pub const STATE_PERCENTILE_IDX: usize = 6;

/// Computes the approximate percentile continuous of a set of numbers
pub fn approx_percentile_cont(order_by: Sort, percentile: Expr, centroids: Option<Expr>) -> Expr {
    let expr = order_by.expr.clone();

    let args = if let Some(centroids) = centroids {
        vec![expr, percentile, centroids]
    } else {
        vec![expr, percentile]
    };

    Expr::AggregateFunction(AggregateFunction::new_udf(
        approx_percentile_cont_udaf(),
        args,
        false,
        None,
        vec![order_by],
        None,
    ))
}

/// The SQL function `approx_percentile_cont`.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct ApproxPercentileCont {
    signature: Signature,
}

impl ApproxPercentileCont {
    fn doc(&self) -> Option<&teseladb_sqlplan::doc::Documentation> {
        crate::doc::documentation!(|| {
            teseladb_sqlplan::doc::Documentation::builder(crate::doc::section("Approximate Functions"), "Returns the approximate percentile of input values using the t-digest algorithm.".to_string(), "approx_percentile_cont(percentile [, centroids]) WITHIN GROUP (ORDER BY expression)".to_string())
                .with_sql_example(r#"```sql
> SELECT approx_percentile_cont(0.75) WITHIN GROUP (ORDER BY column_name) FROM table_name;
+------------------------------------------------------------------+
| approx_percentile_cont(0.75) WITHIN GROUP (ORDER BY column_name) |
+------------------------------------------------------------------+
| 65.0                                                             |
+------------------------------------------------------------------+
> SELECT approx_percentile_cont(0.75, 100) WITHIN GROUP (ORDER BY column_name) FROM table_name;
+-----------------------------------------------------------------------+
| approx_percentile_cont(0.75, 100) WITHIN GROUP (ORDER BY column_name) |
+-----------------------------------------------------------------------+
| 65.0                                                                  |
+-----------------------------------------------------------------------+
```
An alternate syntax is also supported:
```sql
> SELECT approx_percentile_cont(column_name, 0.75) FROM table_name;
+-----------------------------------------------+
| approx_percentile_cont(column_name, 0.75)     |
+-----------------------------------------------+
| 65.0                                          |
+-----------------------------------------------+

> SELECT approx_percentile_cont(column_name, 0.75, 100) FROM table_name;
+----------------------------------------------------------+
| approx_percentile_cont(column_name, 0.75, 100)           |
+----------------------------------------------------------+
| 65.0                                                     |
+----------------------------------------------------------+
```
"#)
                .with_standard_argument("expression", None)
                .with_argument("percentile", "Percentile to compute. Must be a float value between 0 and 1 (inclusive).")
                .with_argument("centroids", "Number of centroids to use in the t-digest algorithm. _Default is 100_. A higher number results in more accurate approximation but requires more memory.")
                .build()
        })
    }
}

impl Default for ApproxPercentileCont {
    fn default() -> Self {
        Self::new()
    }
}

impl ApproxPercentileCont {
    /// Create a new [`ApproxPercentileCont`] aggregate function.
    pub fn new() -> Self {
        // Accept any numeric value paired with a float64 percentile
        let signature = Signature::one_of(
            vec![
                // 2 args - numeric, percentile (float)
                TypeSignature::Coercible(vec![
                    Coercion::new_implicit(
                        TypeSignatureClass::Float,
                        vec![TypeSignatureClass::Numeric],
                        NativeType::Float64,
                    ),
                    Coercion::new_implicit_native(
                        logical_float64(),
                        vec![TypeSignatureClass::Numeric],
                    ),
                ]),
                // 3 args - numeric, percentile (float), number of centroid for T-Digest (integer)
                TypeSignature::Coercible(vec![
                    Coercion::new_implicit(
                        TypeSignatureClass::Float,
                        vec![TypeSignatureClass::Numeric],
                        NativeType::Float64,
                    ),
                    Coercion::new_implicit_native(
                        logical_float64(),
                        vec![TypeSignatureClass::Numeric],
                    ),
                    Coercion::new_implicit(
                        TypeSignatureClass::Integer,
                        vec![TypeSignatureClass::Numeric],
                        NativeType::Int64,
                    ),
                ]),
            ],
            Volatility::Immutable,
        );
        Self { signature }
    }

    pub(crate) fn create_accumulator(
        &self,
        args: &AccumulatorArgs,
    ) -> Result<ApproxPercentileAccumulator> {
        let is_descending =
            args.order_bys.first().map(|sort_expr| sort_expr.options.descending).unwrap_or(false);

        let percentile =
            PercentileParam::try_new(&args.exprs[1], "APPROX_PERCENTILE_CONT", is_descending)?;

        let tdigest_max_size = if args.exprs.len() == 3 {
            Some(validate_input_max_size_expr(&args.exprs[2])?)
        } else {
            None
        };

        let data_type = args.expr_fields[0].data_type();
        let accumulator: ApproxPercentileAccumulator = match data_type {
            DataType::Float32 | DataType::Float64 => {
                if let Some(max_size) = tdigest_max_size {
                    ApproxPercentileAccumulator::new_with_max_size(
                        percentile,
                        data_type.clone(),
                        max_size,
                    )
                } else {
                    ApproxPercentileAccumulator::new(percentile, data_type.clone())
                }
            }
            other => {
                return not_impl_err!(
                    "Support for 'APPROX_PERCENTILE_CONT' for data type {other} is not implemented"
                );
            }
        };

        Ok(accumulator)
    }
}

fn validate_input_max_size_expr(expr: &Rc<dyn PhysicalExpr>) -> Result<usize> {
    let scalar_value = get_scalar_value(expr).map_err(|_e| {
        plan_error!("Tdigest max_size value for 'APPROX_PERCENTILE_CONT' must be a literal")
    })?;

    let max_size = match scalar_value {
        ScalarValue::UInt8(Some(q)) => q as usize,
        ScalarValue::UInt16(Some(q)) => q as usize,
        ScalarValue::UInt32(Some(q)) => q as usize,
        ScalarValue::UInt64(Some(q)) => q as usize,
        ScalarValue::Int32(Some(q)) if q > 0 => q as usize,
        ScalarValue::Int64(Some(q)) if q > 0 => q as usize,
        ScalarValue::Int16(Some(q)) if q > 0 => q as usize,
        ScalarValue::Int8(Some(q)) if q > 0 => q as usize,
        sv => {
            return plan_err!(
                "Tdigest max_size value for 'APPROX_PERCENTILE_CONT' must be UInt > 0 literal (got data type {}).",
                sv.data_type()
            );
        }
    };

    Ok(max_size)
}

impl AggregateUDFImpl for ApproxPercentileCont {
    /// See [`TDigest::to_scalar_state()`] for a description of the serialized
    /// state.
    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        Ok(vec![
            Field::new(format_state_name(args.name, "max_size"), DataType::UInt64, false),
            Field::new(format_state_name(args.name, "sum"), DataType::Float64, false),
            Field::new(format_state_name(args.name, "count"), DataType::Float64, false),
            Field::new(format_state_name(args.name, "max"), DataType::Float64, false),
            Field::new(format_state_name(args.name, "min"), DataType::Float64, false),
            Field::new_list(
                format_state_name(args.name, "centroids"),
                Field::new_list_field(DataType::Float64, true),
                false,
            ),
            Field::new(format_state_name(args.name, "percentile"), DataType::Float64, true),
        ]
        .into_iter()
        .map(Rc::new)
        .collect())
    }

    fn name(&self) -> &str {
        "approx_percentile_cont"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    #[inline]
    fn accumulator(&self, acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(Box::new(self.create_accumulator(&acc_args)?))
    }

    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        // Defensive: the public signature already restricts callers to 2 or 3
        // arguments. This guards against aggregate planning accidentally
        // feeding state-field types (e.g. from `PartialReduce`) back into
        // `return_type`, which would otherwise silently choose the wrong type.
        if arg_types.len() > 3 {
            return plan_err!("approx_percentile_cont requires at most 3 arguments");
        }
        if !arg_types[0].is_numeric() {
            return plan_err!("approx_percentile_cont requires numeric input types");
        }
        if arg_types.len() == 3 && !arg_types[2].is_integer() {
            return plan_err!("approx_percentile_cont requires integer centroids input types");
        }
        Ok(arg_types[0].clone())
    }

    fn supports_within_group_clause(&self) -> bool {
        true
    }

    fn documentation(&self) -> Option<&Documentation> {
        self.doc()
    }

    fn distinct_handling(&self) -> DistinctHandling {
        // Duplicate-sensitive, but the accumulator does not read
        // `is_distinct` and today silently returns the non-distinct answer.
        // The tag records the intent; enforcement is a follow-up change.
        DistinctHandling::Unsupported
    }
}

/// How many values go into the digest at once: the rows of one batch of the original (its default batch size). The
/// original merges each batch it reads into the digest, so its estimate depends on where its batches end; the
/// accumulator keeps the values it receives and merges them by whole runs of this many, whatever batches, fragments
/// and partial states carried them, so that a group of up to this many values gets the estimate the original gives
/// when it reads them in one batch (025 FR-007, FR-012).
pub(crate) const VALUES_PER_MERGE: usize = 8_192;

/// The sign bit of a double and of its order key.
const SIGN: u64 = 1 << 63;

/// The key of `value` whose order as an integer is the order of `f64::total_cmp`: the sign bit set for a positive
/// value, every bit flipped for a negative one.
fn order_key(value: f64) -> u64 {
    let bits = value.to_bits();
    if bits & SIGN == 0 { bits | SIGN } else { !bits }
}

/// The value whose key is `key` ([`order_key`]).
fn value_of_key(key: u64) -> f64 {
    f64::from_bits(if key & SIGN == 0 { !key } else { key & !SIGN })
}

/// Below this many keys a comparison sort is quicker than the radix sort's eight counts per key.
const RADIX_SORT_FROM: usize = 512;

/// Sorts `keys` ascending: a least-significant-digit radix sort by bytes, which skips a byte every key shares (the
/// high bytes of values of one magnitude), so that a run costs a few linear passes where a comparison sort of 8,192
/// values takes about 13 comparisons each.
fn sort_keys(keys: &mut [u64]) {
    if keys.len() < RADIX_SORT_FROM {
        keys.sort_unstable();
        return;
    }
    let mut counts = [[0_usize; 256]; 8];
    for &key in keys.iter() {
        for (byte, count) in counts.iter_mut().enumerate() {
            count[(key >> (8 * byte)) as usize & 0xFF] += 1;
        }
    }
    let mut other = vec![0_u64; keys.len()];
    let mut sorted_in_keys = true;
    for (byte, count) in counts.iter().enumerate() {
        if count.contains(&keys.len()) {
            continue;
        }
        let mut next = [0_usize; 256];
        let mut start = 0;
        for (slot, &many) in next.iter_mut().zip(count) {
            *slot = start;
            start += many;
        }
        let (from, to): (&[u64], &mut [u64]) =
            if sorted_in_keys { (&*keys, &mut other[..]) } else { (&other[..], &mut *keys) };
        for &key in from {
            let digit = (key >> (8 * byte)) as usize & 0xFF;
            to[next[digit]] = key;
            next[digit] += 1;
        }
        sorted_in_keys = !sorted_in_keys;
    }
    if !sorted_in_keys {
        keys.copy_from_slice(&other);
    }
}

/// The values of `keys` in ascending order (`f64::total_cmp`), sorting `keys`.
fn sorted_values(keys: &mut [u64]) -> Vec<f64> {
    sort_keys(keys);
    keys.iter().map(|&key| value_of_key(key)).collect()
}

/// Approx percentile accumulator.
#[derive(Debug)]
pub struct ApproxPercentileAccumulator {
    digest: TDigest,
    /// The values received and not merged into `digest` yet, fewer than [`VALUES_PER_MERGE`], as their order keys
    /// ([`order_key`]), which sort quicker than the doubles.
    pending: Vec<u64>,
    percentile: PercentileParam,
    return_type: DataType,
}

impl ApproxPercentileAccumulator {
    /// Makes it with its signature.
    pub fn new(percentile: PercentileParam, return_type: DataType) -> Self {
        Self::new_with_max_size(percentile, return_type, DEFAULT_MAX_SIZE)
    }

    pub(crate) fn new_with_max_size(
        percentile: PercentileParam,
        return_type: DataType,
        max_size: usize,
    ) -> Self {
        Self { digest: TDigest::new(max_size), pending: Vec::new(), percentile, return_type }
    }

    /// Callers must only invoke this when a percentile argument actually
    /// exists in the current batch.
    pub(crate) fn resolve_percentile(&mut self, percentile_array: &ArrayRef) -> Result<()> {
        self.percentile.resolve(percentile_array)
    }

    // pub(crate) for approx_percentile_cont_with_weight
    pub(crate) fn max_size(&self) -> usize {
        self.digest.max_size()
    }

    // pub(crate) for approx_percentile_cont_with_weight
    pub(crate) fn merge_digests(&mut self, digests: &[TDigest]) {
        let digests = digests.iter().chain(std::iter::once(&self.digest));
        self.digest = TDigest::merge_digests(digests)
    }

    /// Merges the pending values into the digest, sorted, as the original merges the values of one batch.
    fn merge_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        self.digest = self.digest.merge_sorted_f64(&sorted_values(&mut self.pending));
        self.pending.clear();
    }

    /// Merges each whole run of pending values, in the order they came, and keeps the rest pending.
    fn merge_full_run(&mut self) {
        while self.pending.len() >= VALUES_PER_MERGE {
            let run = sorted_values(&mut self.pending[..VALUES_PER_MERGE]);
            self.digest = self.digest.merge_sorted_f64(&run);
            self.pending.drain(..VALUES_PER_MERGE);
        }
    }

    /// Adds the values of `values`, without its nulls, to the pending ones.
    fn keep_values(&mut self, values: &ArrayRef) -> Result<()> {
        let valid = |row: &usize| values.is_valid(*row);
        match values.data_type() {
            DataType::Float64 => {
                let array = downcast_value!(values, Float64Array);
                if values.null_count() == 0 {
                    self.pending.extend(array.values().iter().map(|&value| order_key(value)));
                } else {
                    let key = |row: usize| order_key(array.value(row));
                    self.pending.extend((0..array.len()).filter(valid).map(key));
                }
            }
            DataType::Float32 => {
                let array = downcast_value!(values, Float32Array);
                let key = |row: usize| order_key(f64::from(array.value(row)));
                self.pending.extend((0..array.len()).filter(valid).map(key));
            }
            e => {
                return internal_err!(
                    "APPROX_PERCENTILE_CONT is not expected to receive the type {e:?}"
                );
            }
        }
        Ok(())
    }

    // pub(crate) for approx_percentile_cont_with_weight
    pub(crate) fn convert_to_float(values: &ArrayRef) -> Result<Vec<f64>> {
        debug_assert!(
            values.null_count() == 0,
            "convert_to_float assumes nulls have already been filtered out"
        );
        match values.data_type() {
            DataType::Float64 => {
                let array = downcast_value!(values, Float64Array);
                Ok(array.values().iter().copied().collect::<Vec<_>>())
            }
            DataType::Float32 => {
                let array = downcast_value!(values, Float32Array);
                Ok(array.values().iter().map(|v| *v as f64).collect::<Vec<_>>())
            }
            e => internal_err!("APPROX_PERCENTILE_CONT is not expected to receive the type {e:?}"),
        }
    }
}

impl Accumulator for ApproxPercentileAccumulator {
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        // Values not merged into anything go as the values themselves (centroids of weight one), so that the final
        // stage merges them with the other states' values as if they had come in one batch.
        let mut state: Vec<ScalarValue> = if self.digest.count() == 0.0 && !self.pending.is_empty()
        {
            let values = sorted_values(&mut self.pending);
            TDigest::of_values(self.digest.max_size(), &values).to_scalar_state()
        } else {
            self.merge_pending();
            self.digest.to_scalar_state()
        };
        state.push(ScalarValue::Float64(self.percentile.get().ok()));
        Ok(state)
    }

    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        if values.len() > 1 {
            self.resolve_percentile(&values[1])?;
        }
        self.keep_values(&values[0])?;
        self.merge_full_run();
        Ok(())
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        self.merge_pending();
        if self.digest.count() == 0.0 {
            return ScalarValue::try_from(self.return_type.clone());
        }
        let q = self.digest.estimate_quantile(self.percentile.effective_percentile()?);

        // These acceptable return types MUST match the validation in
        // ApproxPercentile::create_accumulator.
        Ok(match &self.return_type {
            DataType::Float32 => ScalarValue::Float32(Some(q as f32)),
            DataType::Float64 => ScalarValue::Float64(Some(q)),
            v => unreachable!("unexpected return type {}", v),
        })
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        if states.is_empty() {
            return Ok(());
        }

        if let Some(percentile_array) = states.get(STATE_PERCENTILE_IDX) {
            self.percentile.resolve(percentile_array)?;
        }

        let tdigest_states = &states[..STATE_PERCENTILE_IDX];
        let states = (0..tdigest_states[0].len())
            .map(|index| {
                tdigest_states
                    .iter()
                    .map(|array| ScalarValue::try_from_array(array, index))
                    .collect::<Result<Vec<_>>>()
                    .map(|state| TDigest::from_scalar_state(&state))
            })
            .collect::<Result<Vec<_>>>()?;

        // A state of values (centroids of weight one) adds its values to the pending ones; the others are digests.
        let (values, digests): (Vec<TDigest>, Vec<TDigest>) =
            states.into_iter().partition(TDigest::holds_values);
        for state in &values {
            self.pending
                .extend(state.centroids().iter().map(|centroid| order_key(centroid.mean())));
        }
        if !digests.is_empty() {
            self.merge_digests(&digests);
        }
        self.merge_full_run();
        Ok(())
    }

    fn size(&self) -> usize {
        size_of_val(self) + self.digest.size() - size_of_val(&self.digest) + self.return_type.size()
            - size_of_val(&self.return_type)
            + self.pending.capacity() * size_of::<u64>()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_columns::array::{ArrayRef, Float64Array};
    use teseladb_columns::datatypes::DataType;
    use teseladb_sqlplan::common::ScalarValue;
    use teseladb_sqlplan::expr::Accumulator;

    use crate::aggregate::common::tdigest::TDigest;

    use crate::aggregate::approx_percentile_cont::ApproxPercentileAccumulator;
    use crate::aggregate::utils::{PercentileParam, PercentileParamState};

    fn make_accumulator() -> ApproxPercentileAccumulator {
        ApproxPercentileAccumulator::new_with_max_size(
            PercentileParam {
                aggregate_fn_name: "APPROX_PERCENTILE_CONT".to_string(),
                state: PercentileParamState::Resolved(0.5),
                is_desc: false,
            },
            DataType::Float64,
            100,
        )
    }

    fn floats(values: impl IntoIterator<Item = f64>) -> ArrayRef {
        Rc::new(Float64Array::from_iter_values(values))
    }

    fn evaluated(accumulator: &mut ApproxPercentileAccumulator) -> f64 {
        match accumulator.evaluate().expect("evaluate") {
            ScalarValue::Float64(Some(value)) => value,
            other => panic!("not a double: {other:?}"),
        }
    }

    /// The states of `partials` as the final stage receives them: one row per partial state.
    fn states_of(partials: &mut [ApproxPercentileAccumulator]) -> Vec<ArrayRef> {
        let states: Vec<Vec<ScalarValue>> =
            partials.iter_mut().map(|p| p.state().expect("state")).collect();
        (0..states[0].len())
            .map(|field| {
                ScalarValue::iter_to_array(states.iter().map(|state| state[field].clone()))
                    .expect("state column")
            })
            .collect()
    }

    #[test]
    fn values_sorted_by_their_keys_come_in_the_order_of_total_cmp_with_their_bits() {
        let specials = [
            f64::NAN,
            -f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -0.0,
            f64::MIN_POSITIVE,
            -f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::from_bits(1 | (1 << 63)),
            f64::MAX,
            f64::MIN,
            1.5,
            -1.5,
        ];
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        // Below and above the size where the radix sort starts; one magnitude (shared high bytes) and any bits.
        for len in [3, super::RADIX_SORT_FROM - 1, super::RADIX_SORT_FROM, 9_000] {
            for narrow in [false, true] {
                let values: Vec<f64> = (0..len)
                    .map(|i| match i % 7 {
                        0 => specials[(next() % specials.len() as u64) as usize],
                        _ if narrow => 1_000.0 + (next() % 1_000) as f64 / 7.0,
                        _ => f64::from_bits(next()),
                    })
                    .collect();
                let mut expected = values.clone();
                expected.sort_by(f64::total_cmp);
                let mut keys: Vec<u64> = values.iter().map(|&v| super::order_key(v)).collect();
                let sorted = super::sorted_values(&mut keys);
                let bits = |all: &[f64]| all.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
                assert_eq!(bits(&sorted), bits(&expected), "{len} values, narrow {narrow}");
            }
        }
    }

    #[test]
    fn a_percentile_of_few_values_does_not_depend_on_how_batches_and_partial_states_split_them() {
        // One batch of the hundred values, as the original reads a collection of a hundred rows.
        let mut whole = make_accumulator();
        whole.update_batch(&[floats((1..=100).rev().map(f64::from))]).expect("update");
        let alone = TDigest::new(100).merge_unsorted_f64((1..=100).map(f64::from).collect());
        assert_eq!(evaluated(&mut whole), alone.estimate_quantile(0.5));

        // Batches of ten spread over four partial states, as a read over several fragments gives them.
        let mut partials: Vec<_> = (0..4).map(|_| make_accumulator()).collect();
        for (index, start) in (1..=100).step_by(10).enumerate() {
            let batch = floats((start..start + 10).map(f64::from));
            partials[index % 4].update_batch(&[batch]).expect("update");
        }
        let mut last = make_accumulator();
        last.merge_batch(&states_of(&mut partials)).expect("merge");
        assert_eq!(evaluated(&mut last), evaluated(&mut whole));
    }

    #[test]
    fn values_past_one_merge_are_merged_by_whole_runs_as_the_original_merges_its_batches() {
        let run = super::VALUES_PER_MERGE;
        let values: Vec<f64> = (0..3 * run).map(|v| ((v * 7919) % (3 * run)) as f64).collect();
        let mut accumulator = make_accumulator();
        for chunk in values.chunks(1_000) {
            accumulator.update_batch(&[floats(chunk.iter().copied())]).expect("update");
        }
        let expected = values
            .chunks(run)
            .fold(TDigest::new(100), |digest, chunk| digest.merge_unsorted_f64(chunk.to_vec()));
        assert_eq!(evaluated(&mut accumulator), expected.estimate_quantile(0.5));
        assert_eq!(accumulator.digest.count(), values.len() as f64);
    }

    #[test]
    fn a_state_that_carries_merged_centroids_is_merged_as_a_digest() {
        let run = super::VALUES_PER_MERGE;
        let mut big = make_accumulator();
        big.update_batch(&[floats((0..run).map(|v| v as f64))]).expect("update");
        let mut small = make_accumulator();
        small.update_batch(&[floats([0.5, 1.5])]).expect("update");
        let mut last = make_accumulator();
        last.merge_batch(&states_of(&mut [big, small, make_accumulator()])).expect("merge");
        assert_eq!(last.digest.count() + last.pending.len() as f64, run as f64 + 2.0);
        let median = evaluated(&mut last);
        assert!((median - run as f64 / 2.0).abs() < run as f64 * 0.01, "{median}");
    }

    #[test]
    fn nulls_are_left_out_and_the_size_counts_the_values_kept() {
        let mut accumulator = make_accumulator();
        let before = accumulator.size();
        let with_nulls: ArrayRef = Rc::new(Float64Array::from(vec![Some(3.0), None, Some(1.0)]));
        accumulator.update_batch(&[with_nulls]).expect("update");
        assert!(accumulator.size() >= before + 2 * size_of::<f64>());
        assert_eq!(evaluated(&mut accumulator), 2.0);
    }

    #[test]
    fn test_combine_approx_percentile_accumulator() {
        let mut digests: Vec<TDigest> = Vec::new();

        // one TDigest with 50_000 values from 1 to 1_000
        for _ in 1..=50 {
            let t = TDigest::new(100);
            let values: Vec<_> = (1..=1_000).map(f64::from).collect();
            let t = t.merge_unsorted_f64(values);
            digests.push(t)
        }

        let t1 = TDigest::merge_digests(&digests);
        let t2 = TDigest::merge_digests(&digests);

        let mut accumulator = make_accumulator();

        accumulator.merge_digests(&[t1]);
        assert_eq!(accumulator.digest.count(), 50_000.0);
        accumulator.merge_digests(&[t2]);
        assert_eq!(accumulator.digest.count(), 100_000.0);
    }
}
