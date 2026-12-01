//! The budget of one step of an operator (025 FR-027, `contracts/operator-api.md`).
//!
//! An operator charges the budget for each row and for the bytes it processes, so that a long string or an
//! expensive expression does not lengthen a step: when the budget reaches zero the operator returns `Yield` at its
//! next cut point. A cut point always lets one row through, so an operator with a budget of one unit still advances.

/// The bytes that cost one unit of work, on top of the unit of each row.
pub const BYTES_PER_UNIT: usize = 64;

/// The units of work one step may spend.
#[derive(Debug, Clone)]
pub struct Budget {
    limit: u64,
    spent: u64,
    rows: u64,
    bytes: u64,
}

impl Budget {
    /// A budget of `units` units of work.
    pub fn new(units: u64) -> Self {
        Self { limit: units, spent: 0, rows: 0, bytes: 0 }
    }

    /// A budget that never runs out: what a test compares the bounded steps against.
    pub fn unlimited() -> Self {
        Self::new(u64::MAX)
    }

    /// The units that processing `rows` rows of `bytes` bytes costs.
    pub fn cost(rows: usize, bytes: usize) -> u64 {
        rows as u64 + (bytes / BYTES_PER_UNIT) as u64
    }

    /// Spends what processing `rows` rows of `bytes` bytes costs.
    pub fn charge(&mut self, rows: usize, bytes: usize) {
        self.spent = self.spent.saturating_add(Self::cost(rows, bytes));
        self.rows += rows as u64;
        self.bytes += bytes as u64;
    }

    /// Spends `units` units of work that are not rows nor bytes, as the slots a hash table moves when it grows.
    pub fn charge_units(&mut self, units: u64) {
        self.spent = self.spent.saturating_add(units);
    }

    /// The units still to spend in this step.
    pub fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.spent)
    }

    /// Whether the step spent its budget: the operator yields at its next cut point.
    pub fn is_exhausted(&self) -> bool {
        self.spent >= self.limit
    }

    /// The units the step was given.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// The units spent in this step.
    pub fn spent(&self) -> u64 {
        self.spent
    }

    /// The rows charged in this step.
    pub fn rows(&self) -> u64 {
        self.rows
    }

    /// The bytes charged in this step.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn a_row_costs_one_unit_and_each_block_of_bytes_one_more() {
        assert_eq!(Budget::cost(1, 0), 1);
        assert_eq!(Budget::cost(10, BYTES_PER_UNIT * 3), 13);
    }

    #[test]
    fn a_budget_is_exhausted_when_its_units_are_spent() {
        let mut budget = Budget::new(5);
        budget.charge(4, 0);
        assert!(!budget.is_exhausted());
        assert_eq!(budget.remaining(), 1);
        budget.charge_units(1);
        assert!(budget.is_exhausted());
        assert_eq!((budget.rows(), budget.bytes(), budget.spent(), budget.limit()), (4, 0, 5, 5));
    }

    #[test]
    fn an_unlimited_budget_never_runs_out() {
        let mut budget = Budget::unlimited();
        budget.charge(usize::MAX / 2, usize::MAX / 2);
        assert!(!budget.is_exhausted());
    }

    #[test]
    fn fewer_bytes_than_a_block_cost_nothing_beyond_their_row() {
        assert_eq!(Budget::cost(0, BYTES_PER_UNIT - 1), 0);
        assert_eq!(Budget::cost(2, BYTES_PER_UNIT * 2 - 1), 3);
    }

    #[test]
    fn a_step_past_its_budget_has_nothing_left_and_stays_exhausted() {
        let mut budget = Budget::new(3);
        budget.charge(10, BYTES_PER_UNIT);
        assert_eq!(budget.spent(), 11);
        assert_eq!(budget.remaining(), 0, "never below zero");
        assert!(budget.is_exhausted());
        assert_eq!((budget.rows(), budget.bytes()), (10, BYTES_PER_UNIT as u64));
    }

    #[test]
    fn a_budget_of_no_units_is_exhausted_before_its_first_row() {
        let budget = Budget::new(0);
        assert!(budget.is_exhausted());
        assert_eq!(budget.remaining(), 0);
    }

    #[test]
    fn the_spent_units_saturate_instead_of_wrapping() {
        let mut budget = Budget::new(5);
        budget.charge_units(u64::MAX);
        budget.charge_units(1);
        assert_eq!(budget.spent(), u64::MAX);
        assert!(budget.is_exhausted());
        let mut unlimited = Budget::unlimited();
        unlimited.charge_units(u64::MAX);
        assert!(unlimited.is_exhausted(), "an unlimited budget is spent by its whole range");
    }
}
