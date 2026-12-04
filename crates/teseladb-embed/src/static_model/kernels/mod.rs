//! SIMD kernels of the static model (D-151), each with its scalar version, under Miri in the gates
//! (`scripts/miri-embed.sh`).
//!
//! A kernel adds a batch of weighted int8 rows to the i32 accumulators. The node chooses one when it starts
//! ([`RowSums::detect`]) and keeps it with the model; the tests and the gates can force each one the CPU has
//! ([`RowSums::available`]). Integer addition is exact and associative, so every kernel gives the same accumulators as
//! the scalar one ([`super::pool::add_row`]), and wraps the same way on inputs past [`super::MAX_TOKENS`].

/// Rows a kernel takes in one call.
pub const BATCH: usize = 32;

/// One row of a batch: its int8 values and the weight of its token.
pub type WeightedRow<'a> = (&'a [i8], u8);

/// The batched row sum the node runs, among those the CPU has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowSums(Choice);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Scalar,
}

impl RowSums {
    /// The scalar kernel, which every CPU has.
    #[must_use]
    pub fn scalar() -> RowSums {
        RowSums(Choice::Scalar)
    }

    /// The fastest kernel the CPU has, chosen once when the node starts.
    #[must_use]
    pub fn detect() -> RowSums {
        RowSums::scalar()
    }

    /// Every kernel the CPU has, the scalar one first.
    #[must_use]
    pub fn available() -> Vec<RowSums> {
        vec![RowSums::scalar()]
    }

    /// Its name in the logs and the gates.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self.0 {
            Choice::Scalar => "scalar",
        }
    }

    /// Adds `weight × row` of each row of the batch to `acc`, with wrapping i32 arithmetic.
    ///
    /// # Panics
    ///
    /// If a row is not as long as `acc`.
    pub fn add_rows(self, acc: &mut [i32], rows: &[WeightedRow<'_>]) {
        for (row, _) in rows {
            assert_eq!(row.len(), acc.len(), "a row of another length than the accumulators");
        }
        match self.0 {
            Choice::Scalar => {
                for &(row, weight) in rows {
                    super::pool::add_row(acc, row, weight);
                }
            }
        }
    }
}
