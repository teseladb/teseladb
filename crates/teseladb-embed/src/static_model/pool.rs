//! The sum of the int8 rows of a text's tokens in i32 accumulators, each row times the whole weight of its token
//! (026 FR-025, step 2 of `contracts/static-model.md`).
//!
//! The pool keeps the accumulators, the tokens and the sum of their weights between calls, so the tokenizer can feed it
//! as it cuts the text. Under [`MAX_TOKENS`] tokens the sums are exact; the arithmetic wraps past them, the same in the
//! scalar sum and in every kernel, and the pool refuses the token that would pass the limit.

use super::kernels::{BATCH, RowSums, WeightedRow};
use super::{MAX_TOKENS, StaticModelError, StaticTableView};

/// The scalar sum, the reference of every kernel: `acc[d] += weight × row[d]` for each dimension in order.
///
/// # Panics
///
/// If `row` is not as long as `acc`.
pub fn add_row(acc: &mut [i32], row: &[i8], weight: u8) {
    assert_eq!(row.len(), acc.len(), "a row of another length than the accumulators");
    let weight = i32::from(weight);
    for (a, &v) in acc.iter_mut().zip(row) {
        *a = a.wrapping_add(i32::from(v).wrapping_mul(weight));
    }
}

/// The accumulators of one text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pool {
    acc: Vec<i32>,
    tokens: usize,
    weight_sum: u32,
}

impl Pool {
    /// An empty pool of `dimensions` accumulators.
    #[must_use]
    pub fn new(dimensions: usize) -> Pool {
        Pool { acc: vec![0; dimensions], tokens: 0, weight_sum: 0 }
    }

    /// Empties the pool for a new text, keeping its memory.
    pub fn reset(&mut self) {
        self.acc.fill(0);
        self.tokens = 0;
        self.weight_sum = 0;
    }

    /// The accumulators, one per dimension.
    #[must_use]
    pub fn accumulators(&self) -> &[i32] {
        &self.acc
    }

    /// Tokens added.
    #[must_use]
    pub fn tokens(&self) -> usize {
        self.tokens
    }

    /// Sum of the weights of the tokens added. At most 255 × [`MAX_TOKENS`], so it fits.
    #[must_use]
    pub fn weight_sum(&self) -> u32 {
        self.weight_sum
    }

    /// Adds one token with the scalar sum.
    ///
    /// # Errors
    ///
    /// [`StaticModelError::TokenOutOfRange`] and [`StaticModelError::TooManyTokens`]; the pool is left as it was.
    pub fn add(&mut self, table: &StaticTableView<'_>, token: u32) -> Result<(), StaticModelError> {
        self.check_room(1)?;
        let (row, weight) = table.row(token)?;
        add_row(&mut self.acc, row, weight);
        self.count(weight);
        Ok(())
    }

    /// Adds the tokens in batches of [`BATCH`] with the kernel given.
    ///
    /// # Errors
    ///
    /// [`StaticModelError::TooManyTokens`] before adding any, and [`StaticModelError::TokenOutOfRange`], after which
    /// the pool holds the tokens before the batch of the one refused.
    pub fn add_tokens(
        &mut self,
        table: &StaticTableView<'_>,
        tokens: &[u32],
        kernel: RowSums,
    ) -> Result<(), StaticModelError> {
        self.check_room(tokens.len())?;
        let empty: WeightedRow<'_> = (&[], 0);
        let mut batch = [empty; BATCH];
        for chunk in tokens.chunks(BATCH) {
            for (slot, &token) in batch.iter_mut().zip(chunk) {
                *slot = table.row(token)?;
            }
            let rows = &batch[..chunk.len()];
            kernel.add_rows(&mut self.acc, rows);
            for &(_, weight) in rows {
                self.count(weight);
            }
        }
        Ok(())
    }

    fn check_room(&self, more: usize) -> Result<(), StaticModelError> {
        if self.tokens.saturating_add(more) > MAX_TOKENS {
            return Err(StaticModelError::TooManyTokens { limit: MAX_TOKENS });
        }
        Ok(())
    }

    fn count(&mut self, weight: u8) {
        self.tokens += 1;
        self.weight_sum += u32::from(weight);
    }
}
