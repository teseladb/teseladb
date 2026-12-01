//! A sum of floating-point values that is the same however its values were cut into batches (025 FR-007, FR-034).
//!
//! The kernel of the columns adds a batch in lanes and the lanes in a tree, and the sum of each batch is then added
//! to the running one, so the result of a sum of doubles changed with where its input was cut: the rows a step's
//! budget pays for, the rows of a batch (`sqlBatchRows`, or the 8,192 of a fold thread that reads a piece away) and
//! the vector width of the machine. Here the k-th value that is not null of the whole input always goes to lane
//! k mod [`LANES`], each lane adds its values in their order, and the lanes meet in a fixed order at the end: the same
//! input gives the same bits whatever its batches, and the lanes still let the compiler add eight values at once.

use teseladb_columns::array::{Array, ArrowNativeTypeOp, ArrowPrimitiveType, PrimitiveArray};

/// The lanes of a sum, the same on every machine.
pub(crate) const LANES: usize = 8;

/// The running sum of a stream of values, in lanes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaneSum<N> {
    lanes: [N; LANES],
    /// The lane of the next value: the values added so far, modulo the lanes.
    next: usize,
    /// Whether a value was added.
    any: bool,
}

impl<N: ArrowNativeTypeOp> Default for LaneSum<N> {
    fn default() -> Self {
        Self { lanes: [N::ZERO; LANES], next: 0, any: false }
    }
}

impl<N: ArrowNativeTypeOp> LaneSum<N> {
    /// Adds the values of `array` that are not null, in their order.
    pub(crate) fn add_array<T: ArrowPrimitiveType<Native = N>>(
        &mut self,
        array: &PrimitiveArray<T>,
    ) {
        if array.null_count() == 0 {
            self.add_values(array.values());
        } else {
            array.iter().flatten().for_each(|value| self.add(value));
        }
    }

    /// Adds one value.
    pub(crate) fn add(&mut self, value: N) {
        self.lanes[self.next] = self.lanes[self.next].add_wrapping(value);
        self.next = (self.next + 1) % LANES;
        self.any = true;
    }

    /// Adds `values`, in their order: one by one up to the first lane, then eight at a time.
    fn add_values(&mut self, values: &[N]) {
        let lead = ((LANES - self.next) % LANES).min(values.len());
        let (head, rest) = values.split_at(lead);
        head.iter().for_each(|&value| self.add(value));
        let (chunks, tail) = rest.as_chunks::<LANES>();
        let mut lanes = self.lanes;
        for chunk in chunks {
            for (lane, &value) in lanes.iter_mut().zip(chunk) {
                *lane = lane.add_wrapping(value);
            }
        }
        self.lanes = lanes;
        self.any |= !chunks.is_empty();
        tail.iter().for_each(|&value| self.add(value));
    }

    /// The sum, `None` when no value was added: the lanes added in pairs, always the same pairs.
    pub(crate) fn total(&self) -> Option<N> {
        self.any.then(|| {
            let mut lanes = self.lanes;
            let mut width = LANES;
            while width > 1 {
                width /= 2;
                let (low, high) = lanes.split_at_mut(width);
                for (lane, &other) in low.iter_mut().zip(&high[..width]) {
                    *lane = lane.add_wrapping(other);
                }
            }
            lanes[0]
        })
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::array::Float64Array;
    use teseladb_columns::datatypes::Float64Type;

    use super::LaneSum;

    /// Values of many magnitudes, whose sum changes with the order of its terms, with some nulls.
    fn values() -> Vec<Option<f64>> {
        (0..1_000_i32)
            .map(|i| {
                (i % 13 != 5).then(|| (f64::from((i * 37) % 101) - 50.5) * 10_f64.powi((i % 9) * 2))
            })
            .collect()
    }

    fn sum_in_batches(values: &[Option<f64>], cuts: &[usize]) -> Option<f64> {
        let mut sum = LaneSum::<f64>::default();
        let mut from = 0;
        for &to in cuts.iter().chain(std::iter::once(&values.len())) {
            sum.add_array::<Float64Type>(&Float64Array::from(values[from..to].to_vec()));
            from = to;
        }
        sum.total()
    }

    #[test]
    fn a_sum_of_doubles_gives_the_same_bits_however_its_values_are_cut_into_batches() {
        let values = values();
        let whole = sum_in_batches(&values, &[]).expect("a sum");
        for cuts in
            [vec![1], vec![3, 4, 5, 13], vec![500], (7..1_000).step_by(7).collect::<Vec<_>>()]
        {
            let cut = sum_in_batches(&values, &cuts).expect("a sum");
            assert_eq!(cut.to_bits(), whole.to_bits(), "cut at {cuts:?}");
        }
        // Without nulls, where the batches are added eight at a time.
        let dense: Vec<Option<f64>> = values.iter().copied().flatten().map(Some).collect();
        let whole = sum_in_batches(&dense, &[]).expect("a sum");
        for cuts in [vec![1], vec![3, 4, 5, 13], (11..900).step_by(11).collect::<Vec<_>>()] {
            let cut = sum_in_batches(&dense, &cuts).expect("a sum");
            assert_eq!(cut.to_bits(), whole.to_bits(), "cut at {cuts:?}");
        }
    }

    #[test]
    fn a_sum_with_no_value_is_none_and_one_of_a_value_is_that_value() {
        let mut sum = LaneSum::<f64>::default();
        sum.add_array::<Float64Type>(&Float64Array::from(vec![None, None]));
        assert_eq!(sum.total(), None);
        sum.add(-0.0);
        assert_eq!(sum.total().map(f64::to_bits), Some(0.0_f64.to_bits()));
        let mut one = LaneSum::<f64>::default();
        one.add_array::<Float64Type>(&Float64Array::from(vec![2.5]));
        assert_eq!(one.total(), Some(2.5));
    }
}
