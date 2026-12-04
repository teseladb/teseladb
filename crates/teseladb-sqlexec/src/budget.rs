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

/// The fewest units a step must have spent for its time to count: the time of a step that did next to nothing is
/// that of entering and leaving it.
const PACED_UNITS: u64 = 256;

/// The most a pace may grow over the one it started with.
const MOST_PACE: f64 = 64.0;

/// How many units of work each operator of a statement does in a microsecond, measured step by step.
///
/// A unit is a row or 64 bytes, whatever the operator does with them, and a step of 200 µs paid at one fixed rate
/// lasted 29 µs on average (025 campaign, pass `r1-report`): a projection goes through its units several times
/// faster than the rate assumed, so an operator given batches of 8,192 rows cut each one into three or four steps,
/// and steps ten times longer took 14 % off the 13 operator queries (series `b1-rows-*`). The pace of an operator
/// starts at the fixed rate and follows what its steps measure, so a step lasts about the microseconds of its
/// budget. It goes up a quarter of the way at a time and comes down at once, to the pace of the slowest step it
/// saw last, so that few steps last longer than their budget; and no operator gets fewer units than the fixed
/// rate gave it.
#[derive(Debug, Clone)]
pub struct Pace {
    /// The units a microsecond pays for before anything is measured.
    start: f64,
    /// Each operator's units a microsecond, by its name.
    operators: Vec<(&'static str, f64)>,
}

impl Pace {
    /// A pace that starts at `units_per_micro` for every operator.
    pub fn new(units_per_micro: u64) -> Self {
        Self { start: units_per_micro.max(1) as f64, operators: Vec::new() }
    }

    /// The units a microsecond pays for in a step of `operator`.
    pub fn rate(&self, operator: &'static str) -> f64 {
        self.operators
            .iter()
            .find(|(name, _)| *name == operator)
            .map_or(self.start, |(_, rate)| *rate)
    }

    /// The units of a step of `operator` with a budget of `micros` microseconds: at least one.
    pub fn units(&self, operator: &'static str, micros: u64) -> u64 {
        let units = micros as f64 * self.rate(operator);
        if units >= u64::MAX as f64 { u64::MAX } else { (units as u64).max(1) }
    }

    /// Takes in a step of `operator` that spent `units` in `micros` microseconds. A faster step moves its pace a
    /// quarter of the way to what it measured and a slower one all the way, never under the rate it started with
    /// nor over [`MOST_PACE`] times it. A step that spent few units says nothing.
    pub fn took(&mut self, operator: &'static str, units: u64, micros: u64) {
        if units < PACED_UNITS {
            return;
        }
        let measured = units as f64 / micros.max(1) as f64;
        let rate = self.rate(operator);
        let followed = if measured < rate { measured } else { rate + (measured - rate) / 4.0 };
        let next = followed.clamp(self.start, self.start * MOST_PACE);
        match self.operators.iter_mut().find(|(name, _)| *name == operator) {
            Some((_, kept)) => *kept = next,
            None => self.operators.push((operator, next)),
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// The reason of the pace: an operator that goes through its units faster than the fixed rate assumed gets
    /// steps of more units, until a step lasts about its budget.
    #[test]
    fn a_fast_operator_gets_the_units_its_budget_of_time_pays_for() {
        let mut pace = Pace::new(16);
        assert_eq!(pace.units("Project", 200), 3_200, "nothing measured yet");
        // Its steps do 160 units a microsecond: ten times the rate assumed.
        for _ in 0..40 {
            let units = pace.units("Project", 200);
            pace.took("Project", units, units / 160);
        }
        let units = pace.units("Project", 200);
        assert!((30_000..=33_000).contains(&units), "{units}");
        // Another operator of the statement keeps its own.
        assert_eq!(pace.units("HashJoin", 200), 3_200);
    }

    #[test]
    fn a_slow_operator_keeps_the_rate_it_started_with() {
        let mut pace = Pace::new(16);
        for _ in 0..40 {
            pace.took("HashJoin", 3_200, 1_600);
        }
        assert_eq!(
            pace.units("HashJoin", 200),
            3_200,
            "never fewer units than the fixed rate gave"
        );
    }

    #[test]
    fn a_pace_follows_an_operator_that_slows_down() {
        let mut pace = Pace::new(16);
        for _ in 0..40 {
            pace.took("Sort", 32_000, 200);
        }
        assert!(pace.units("Sort", 200) > 30_000);
        // Its rows now cost four times more: one step lasts four budgets, and the next is paid at the new pace.
        let units = pace.units("Sort", 200);
        pace.took("Sort", units, units / 40);
        let slowed = pace.units("Sort", 200);
        assert!((7_900..=8_100).contains(&slowed), "{slowed}");
        // And ten times more than at first: back at the rate it started with, never under it.
        pace.took("Sort", slowed, slowed / 8);
        assert_eq!(pace.units("Sort", 200), 3_200);
    }

    #[test]
    fn a_pace_has_a_ceiling_and_takes_no_step_of_few_units() {
        let mut pace = Pace::new(16);
        for _ in 0..200 {
            pace.took("Limit", 1_000_000, 1);
        }
        assert_eq!(
            pace.units("Limit", 200),
            200 * 16 * 64,
            "sixty-four times the rate it started with"
        );
        let mut pace = Pace::new(16);
        pace.took("Limit", 255, 1);
        assert_eq!(pace.units("Limit", 200), 3_200, "a step of few units says nothing");
        // A step timed at no microsecond counts as one.
        pace.took("Limit", 256, 0);
        assert_eq!(pace.rate("Limit"), 16.0 + (256.0 - 16.0) / 4.0);
        assert_eq!(Pace::new(0).units("Limit", 0), 1, "a step always makes progress");
        assert_eq!(Pace::new(u64::MAX).units("Limit", u64::MAX), u64::MAX);
    }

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
