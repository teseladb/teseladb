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
        let Some(nulls) = array.nulls().filter(|nulls| nulls.null_count() > 0) else {
            self.add_values(array.values());
            return;
        };
        // The values that are not null, 64 at a time by their validity word, packed in order and added as a dense
        // run: the same lanes as one by one, without a lane index per value.
        let mut packed = [N::ZERO; 64];
        let words = nulls.inner().bit_chunks();
        let (chunks, rest) = array.values().as_chunks::<64>();
        for (chunk, valid) in chunks.iter().zip(words.iter()) {
            let kept = pack(chunk, valid, &mut packed);
            self.add_values(&packed[..kept]);
        }
        let kept = pack(rest, words.remainder_bits(), &mut packed);
        self.add_values(&packed[..kept]);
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

/// Copies into `packed`, in order, the values of `values` (at most 64) whose bit is set in `valid`, and gives how
/// many: each value is written, and the next place moves only past a valid one.
fn pack<N: Copy>(values: &[N], valid: u64, packed: &mut [N; 64]) -> usize {
    let mut kept = 0;
    for (at, &value) in values.iter().enumerate() {
        packed[kept] = value;
        kept += ((valid >> at) & 1) as usize;
    }
    kept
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
    fn values_with_nulls_go_to_the_lanes_one_by_one_would_give_them_also_in_a_slice() {
        // Lengths around the 64 values of a validity word, and slices that start inside a word.
        let values: Vec<Option<f64>> = values().into_iter().cycle().take(1_300).collect();
        for (from, len) in
            [(0, 1_300), (0, 64), (0, 63), (0, 130), (3, 64), (17, 1_000), (63, 2), (65, 129)]
        {
            let array = Float64Array::from(values.clone()).slice(from, len);
            let mut packed = LaneSum::<f64>::default();
            packed.add(1.5); // a lane already started
            packed.add_array::<Float64Type>(&array);
            let mut one_by_one = LaneSum::<f64>::default();
            one_by_one.add(1.5);
            values[from..from + len].iter().flatten().for_each(|&value| one_by_one.add(value));
            assert_eq!(
                packed.total().map(f64::to_bits),
                one_by_one.total().map(f64::to_bits),
                "from {from}, {len} values"
            );
            assert_eq!(packed.next, one_by_one.next);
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
