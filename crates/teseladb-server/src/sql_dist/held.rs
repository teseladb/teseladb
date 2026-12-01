//! The credit a coordinator holds back from the fragments of a join's probe side until the join's build side is whole
//! and its bounds went to them (025 FR-052).
//!
//! A receiver gives a sender its bytes back as soon as it holds them, and a join reads its probe side only once its
//! build side is whole: without holding, the probe side's fragments read on and could read everything before the
//! bounds came, and no block of theirs would be ruled out. Held, they read their first credit and wait; the bounds go
//! first and the credit after them, so every piece they still read is planned with the filters.

use std::collections::BTreeSet;
use std::ops::Range;

/// The fragments whose credit waits for their join's bounds, and the grants owed to them meanwhile.
#[derive(Debug)]
pub(super) struct HeldCredits<T> {
    held: BTreeSet<u32>,
    owed: Vec<(u32, T)>,
}

impl<T> Default for HeldCredits<T> {
    fn default() -> Self {
        Self { held: BTreeSet::new(), owed: Vec::new() }
    }
}

impl<T> HeldCredits<T> {
    /// The credit of the fragments `fragments` waits from now on.
    pub(super) fn hold(&mut self, fragments: Range<u32>) {
        self.held.extend(fragments);
    }

    /// The grant `grant` to `sender`: back to be sent now, or `None` when it waits for the sender's bounds.
    pub(super) fn grant(&mut self, sender: u32, grant: T) -> Option<T> {
        if self.held.contains(&sender) {
            self.owed.push((sender, grant));
            return None;
        }
        Some(grant)
    }

    /// The bounds went to `fragments`: their credit waits no more, and what was owed to them goes now, in the order it
    /// was granted.
    pub(super) fn release(&mut self, fragments: Range<u32>) -> Vec<T> {
        for fragment in fragments.clone() {
            self.held.remove(&fragment);
        }
        let (now, still): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.owed).into_iter().partition(|(s, _)| fragments.contains(s));
        self.owed = still;
        now.into_iter().map(|(_, grant)| grant).collect()
    }

    /// Whether the credit of `sender` waits.
    #[cfg(test)]
    pub(super) fn holds(&self, sender: u32) -> bool {
        self.held.contains(&sender)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::HeldCredits;

    #[test]
    fn a_probe_fragment_gets_no_credit_until_its_bounds_went() {
        let mut held = HeldCredits::default();
        held.hold(3..5);
        // The build side's fragments and those of other leaves are not held.
        assert_eq!(held.grant(1, "build"), Some("build"));
        assert_eq!(held.grant(5, "other"), Some("other"));
        // The probe side's grants wait, whatever their number.
        assert_eq!(held.grant(3, "probe 3, first"), None);
        assert_eq!(held.grant(4, "probe 4"), None);
        assert_eq!(held.grant(3, "probe 3, second"), None);
        assert!(held.holds(3) && held.holds(4));
        // The bounds went: what was owed goes, in order, and later grants go at once.
        assert_eq!(held.release(3..5), vec!["probe 3, first", "probe 4", "probe 3, second"]);
        assert!(!held.holds(3) && !held.holds(4));
        assert_eq!(held.grant(3, "later"), Some("later"));
        assert!(held.release(3..5).is_empty(), "nothing owed twice");
    }

    #[test]
    fn releasing_one_join_s_fragments_leaves_another_join_s_held() {
        let mut held = HeldCredits::default();
        held.hold(0..2);
        held.hold(6..8);
        assert_eq!(held.grant(1, 1), None);
        assert_eq!(held.grant(7, 7), None);
        assert_eq!(held.release(0..2), vec![1]);
        assert!(held.holds(6) && held.holds(7));
        assert_eq!(held.grant(6, 6), None);
        assert_eq!(held.release(6..8), vec![7, 6]);
    }
}
