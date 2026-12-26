//! What a core knows of its leases of a database (contracts/schema-lease.md, 12). `spec/tla/LeaseRows.tla` is its model.

use super::{Notices, TTL};

/// A lease of the core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Own {
    /// The row it is written in, where no other lease ever is.
    pub row: u64,
    pub version: u64,
    pub expiry: i64,
    /// How many statements run at its version.
    pub users: u32,
    /// Whether its row is being written again.
    renewing: bool,
}

/// The leases of a database.
#[derive(Default)]
pub(super) struct Held {
    /// The newest version there was a lease of.
    pub newest: u64,
    /// The newest version that the core knows was the committed one.
    committed: u64,
    /// The leases, the newest one at the end.
    leases: Vec<Own>,
    /// The rows that can be there and that nobody uses. Each one stays here until its range says that it is not there: a
    /// change waits for it, and nobody else knows of it.
    owed: Vec<u64>,
    /// How many notices there were when the change of the last one was given up: it did not commit in all its time.
    given_up: u64,
    /// The notices there were of a change that was still to commit, and until when it is waited for.
    doubt: Option<(u64, i64)>,
    /// Since when the node heard of every change as the committed version was read. One that was read before can be older
    /// than a change that is over, of which nobody tells any more.
    since: Option<i64>,
}

impl Held {
    /// The lease of the newest version there is one of.
    pub fn last(&self) -> Option<Own> {
        self.leases.last().copied()
    }

    /// That of a version.
    pub fn of(&self, version: u64) -> Option<Own> {
        self.leases.iter().find(|own| own.version == version).copied()
    }

    /// Those that a statement uses and end before a moment.
    pub fn due(&self, limit: i64) -> impl Iterator<Item = Own> {
        self.leases.iter().filter(move |own| own.users > 0 && own.expiry < limit).copied()
    }

    /// There is a lease of a version in a new row. If there was one, only that which ends later stays, and who works at the
    /// version has it.
    pub fn take(&mut self, row: u64, version: u64, expiry: i64) {
        self.newest = self.newest.max(version);
        let new = Own { row, version, expiry, users: 0, renewing: false };
        match self.leases.iter_mut().find(|own| own.version == version) {
            Some(own) if own.expiry > expiry => self.owe(new),
            Some(own) => {
                let before = std::mem::replace(own, Own { users: own.users, ..new });
                self.owe(before);
            }
            None => {
                self.leases.push(new);
                self.leases.sort_unstable_by_key(|own| own.version);
            }
        }
    }

    /// One more statement works at a version. `false` if there is no lease of it.
    pub fn enter(&mut self, version: u64) -> bool {
        let own = self.leases.iter_mut().find(|own| own.version == version);
        own.map(|own| own.users += 1).is_some()
    }

    /// One less does.
    pub fn exit(&mut self, version: u64) {
        if let Some(own) = self.leases.iter_mut().find(|own| own.version == version) {
            own.users = own.users.saturating_sub(1);
        }
    }

    /// A version is the committed one.
    pub fn passed(&mut self, version: u64) {
        self.committed = self.committed.max(version);
    }

    /// Lets go of the leases that no statement uses. That of the newest version stays for the next one, unless it goes too
    /// or the core knows that there is a later version: nothing would begin at it, and a change can wait for it.
    pub fn let_go(&mut self, newest_too: bool) {
        let newest = self.leases.last().map(|own| own.version);
        let stays = newest.filter(|version| !newest_too && *version >= self.committed);
        let goes = |own: &mut Own| own.users == 0 && Some(own.version) != stays;
        let gone: Vec<Own> = self.leases.extract_if(.., goes).collect();
        gone.into_iter().for_each(|own| self.owe(own));
    }

    /// The row of a lease is to be taken out. One that is being written again waits until that ends: taken out before, it
    /// would be there once more after its range said that it is not.
    fn owe(&mut self, own: Own) {
        if !own.renewing {
            self.owed.push(own.row);
        }
    }

    /// A row that can be there is of nobody.
    pub fn lost(&mut self, row: u64) {
        self.owed.push(row);
    }

    /// The rows to take out.
    pub fn owed(&self) -> Vec<u64> {
        self.owed.clone()
    }

    /// Its range said that a row is not there.
    pub fn paid(&mut self, row: u64) {
        self.owed.retain(|owed| *owed != row);
    }

    /// The row of a lease is about to be written again. `false` if it already is, or if the lease went.
    pub fn renews(&mut self, row: u64) -> bool {
        let own = self.leases.iter_mut().find(|own| own.row == row && !own.renewing);
        own.map(|own| own.renewing = true).is_some()
    }

    /// It was, with another end if it did in time. The lease can have gone meanwhile, and then its row is there again.
    pub fn renewed(&mut self, row: u64, expiry: Option<i64>) {
        match self.leases.iter_mut().find(|own| own.row == row) {
            Some(own) => {
                own.renewing = false;
                own.expiry = expiry.unwrap_or(own.expiry);
            }
            None => self.owed.push(row),
        }
    }

    /// Whether no change that the core was told of can replace a version. The notice of a change comes before it commits:
    /// until the version it makes is the committed one, that of before is about to be replaced.
    pub fn is_last(&self, version: u64, told: Notices) -> bool {
        let hears = told.since.is_some() && self.since == told.since;
        let is_over = version >= told.version || self.given_up == told.count;
        hears && is_over && version >= told.committed
    }

    /// Takes note of the committed version, read after there were those notices. The change of one that was undone is
    /// waited for some time and then given up.
    pub fn settle(&mut self, version: u64, told: Notices, now: i64) {
        self.passed(version);
        self.since = told.since;
        if told.since.is_none() {
            return;
        }
        if self.is_last(version, told) {
            self.doubt = None;
            return;
        }
        let until = match self.doubt {
            Some((seen, until)) if seen == told.count => until,
            _ => now + TTL,
        };
        self.doubt = (now < until).then_some((told.count, until));
        if self.doubt.is_none() {
            self.given_up = told.count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPIRY: i64 = 100;

    fn with(leases: &[(u64, u64)]) -> Held {
        let mut held = Held::default();
        leases.iter().for_each(|(row, version)| held.take(*row, *version, EXPIRY));
        held
    }

    #[test]
    fn a_lease_of_the_same_version_takes_the_users_of_the_one_there_was_and_not_its_row() {
        let mut held = with(&[(1, 4)]);
        assert!(held.enter(4));
        held.take(2, 4, EXPIRY + 1);
        let own = held.last().unwrap();
        assert_eq!((own.row, own.expiry, own.users), (2, EXPIRY + 1, 1));
        assert_eq!(held.owed(), [1]);
        held.paid(1);
        assert!(held.owed().is_empty());
    }

    /// The answer of its range came late.
    #[test]
    fn a_lease_that_ends_before_the_one_there_is_does_not_take_its_place() {
        let mut held = with(&[(2, 4)]);
        assert!(held.enter(4));
        held.take(1, 4, EXPIRY - 1);
        let own = held.last().unwrap();
        assert_eq!((own.row, own.expiry, own.users), (2, EXPIRY, 1));
        assert_eq!(held.owed(), [1]);
    }

    #[test]
    fn what_a_statement_uses_stays_and_so_does_the_newest_one_unless_it_goes_too() {
        let mut held = with(&[(1, 4), (2, 5), (3, 6)]);
        assert!(held.enter(4) && !held.enter(9));
        held.let_go(false);
        assert_eq!((held.owed(), held.of(5)), (vec![2], None));
        held.let_go(true);
        assert_eq!((held.owed(), held.last().unwrap().version), (vec![2, 3], 4));
        held.exit(4);
        held.let_go(true);
        assert_eq!((held.owed(), held.last(), held.newest), (vec![2, 3, 1], None, 6));
    }

    /// Nothing newer came to the core while a statement worked at it.
    #[test]
    fn the_newest_one_does_not_stay_once_there_is_a_later_version() {
        let mut held = with(&[(1, 4)]);
        assert!(held.enter(4));
        held.passed(5);
        held.let_go(false);
        assert_eq!((held.owed(), held.last().unwrap().version), (vec![], 4));
        held.exit(4);
        held.let_go(false);
        assert_eq!((held.owed(), held.last()), (vec![1], None));
        held.take(2, 5, EXPIRY);
        held.let_go(false);
        assert_eq!(held.last().unwrap().version, 5);
    }

    /// It committed after all, when the core no longer waited for it.
    #[test]
    fn a_version_is_not_the_last_one_after_a_change_that_was_given_up_commits() {
        let mut held = with(&[(1, 4)]);
        let mut told = Notices::default();
        told.add(5);
        held.settle(4, told, 0);
        assert!(!held.is_last(4, told));
        held.settle(4, told, TTL);
        assert!(held.is_last(4, told));
        told.passed(5);
        assert!(!held.is_last(4, told) && held.is_last(5, told));
    }

    #[test]
    fn a_row_that_is_written_again_is_not_taken_out_until_that_ends() {
        let mut held = with(&[(1, 4)]);
        assert!(held.renews(1));
        // Somebody else is at it.
        assert!(!held.renews(1));
        held.let_go(true);
        assert!(held.owed().is_empty() && !held.renews(1));
        held.renewed(1, Some(EXPIRY + 9));
        assert_eq!(held.owed(), [1]);
        // The same when another lease takes its place.
        let mut held = with(&[(1, 4)]);
        assert!(held.renews(1));
        held.take(2, 4, EXPIRY + 1);
        assert!(held.owed().is_empty());
        held.renewed(1, Some(EXPIRY + 9));
        assert_eq!((held.owed(), held.last().unwrap().expiry), (vec![1], EXPIRY + 1));
    }

    #[test]
    fn a_lease_that_is_renewed_late_keeps_its_end() {
        let mut held = with(&[(1, 4)]);
        assert!(held.renews(1));
        held.renewed(1, None);
        assert_eq!(held.last().unwrap().expiry, EXPIRY);
        assert!(held.renews(1));
        held.renewed(1, Some(EXPIRY + 9));
        assert_eq!(held.last().unwrap().expiry, EXPIRY + 9);
    }
}
