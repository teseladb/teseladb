//! What the plans kept by the crates have in common.

/// How many times the session was asked to make its plans again, as `DISCARD PLANS` does (`ResetPlanCache` of the
/// reference). In a slot of the session: the plans kept (036) add one, and whoever keeps others looks at it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlanResets(pub u64);
