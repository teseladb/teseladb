//! The commands of the transaction in course, for `cmin` and `cmax` of the rows it wrote. The version of a row says the order
//! of its write in the transaction ([`RowId::VERSION`]); this says which command each order was of.

use crate::services::RowId;

/// Orders in a row, each of the command after that of the one before. One that writes twice ends its run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// The first order.
    pub order: u32,
    /// The command it was of.
    pub command: u32,
    /// The last command of the run, which has the orders that are left.
    pub last: u32,
}

/// The commands of a transaction, from 0. Only one that writes, or that could, takes a number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commands {
    /// The transaction, once it has a number.
    xid: u64,
    /// The command in course.
    current: u32,
    /// The first order that may be of the command in course.
    from: u32,
    /// Whether the command in course is one that writes, though it wrote nothing.
    used: bool,
    ended: Vec<Run>,
}

impl Default for Commands {
    fn default() -> Commands {
        // The orders of a transaction begin at 1.
        Commands { xid: 0, current: 0, from: 1, used: false, ended: Vec::new() }
    }
}

impl Commands {
    /// Those of another session that reads as the transaction does.
    #[must_use]
    pub fn of(xid: u64, current: u32, from: u32, ended: Vec<Run>) -> Commands {
        Commands { xid, current, from, used: false, ended }
    }

    /// The command in course, the first order that may be of it and the runs of those before.
    #[must_use]
    pub fn parts(&self) -> (u32, u32, &[Run]) {
        (self.current, self.from, &self.ended)
    }

    /// The command in course is one that writes.
    pub fn uses(&mut self) {
        self.used = true;
    }

    /// Whether the command in course is one that writes.
    #[must_use]
    pub fn is_used(&self) -> bool {
        self.used
    }

    /// The command in course ends and the next order is this one.
    pub fn advance(&mut self, xid: u64, next: u32) {
        self.xid = xid;
        let wrote = next > self.from;
        if !wrote && !self.used {
            return;
        }
        if wrote {
            let (order, command) = (self.from, self.current);
            match self.ended.last_mut() {
                // Orders and commands went on at the same pace, so the one before had only one order.
                Some(run)
                    if command == run.last + 1 && order - run.order == command - run.command =>
                {
                    run.last = command;
                }
                _ => self.ended.push(Run { order, command, last: command }),
            }
        }
        (self.current, self.from, self.used) = (self.current + 1, next, false);
    }

    /// The command of a transaction that wrote a row, by the version of the row; 0 when the transaction is another one, as
    /// what is committed does not keep it.
    #[must_use]
    pub fn command(&self, xid: u64, row: &RowId) -> u32 {
        let Some(order) = row.0.first_chunk::<{ RowId::VERSION }>().map(|v| {
            // The low half is the order.
            u128::from_be_bytes(*v) as u32
        }) else {
            return 0;
        };
        if xid == 0 || xid != self.xid {
            return 0;
        }
        if order >= self.from {
            return self.current;
        }
        let after = self.ended.partition_point(|run| run.order <= order);
        let Some(run) = after.checked_sub(1).map(|at| self.ended[at]) else { return 0 };
        run.last.min(run.command.saturating_add(order - run.order))
    }

    /// The transaction in course has this number.
    pub fn know(&mut self, xid: u64) {
        self.xid = xid;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XID: u64 = 7;

    fn row(order: u32) -> RowId {
        let version = u128::from(XID) << 64 | u128::from(order);
        RowId(version.to_be_bytes().iter().copied().chain([1, 2]).collect())
    }

    /// Each command writes some batches, `None` for one that only reads.
    fn after(commands: &[Option<u32>]) -> (Commands, Vec<u32>) {
        let (mut all, mut next, mut wants) = (Commands::default(), 1, Vec::new());
        let mut number = 0;
        for batches in commands {
            if let Some(batches) = batches {
                all.uses();
                (0..*batches).for_each(|_| wants.push(number));
                next += batches;
                number += 1;
            }
            all.advance(XID, next);
        }
        (all, wants)
    }

    #[test]
    fn each_order_is_of_its_command() {
        let cases: [&[Option<u32>]; 6] = [
            &[Some(1), Some(1), Some(1)],
            &[Some(0), Some(0), Some(1), None, Some(1), Some(0)],
            &[Some(1), Some(1), Some(3), Some(1), Some(1)],
            &[Some(1), Some(2), Some(0), Some(0), Some(1), None, Some(4)],
            &[Some(3), Some(0), Some(1)],
            &[None, Some(1), Some(0), Some(1), Some(1)],
        ];
        for case in cases {
            let (all, wants) = after(case);
            let has: Vec<u32> =
                (1..=wants.len() as u32).map(|o| all.command(XID, &row(o))).collect();
            assert_eq!(has, wants, "{case:?}");
            let (current, from, ended) = all.parts();
            let other = Commands::of(XID, current, from, ended.to_vec());
            assert_eq!(other.command(XID, &row(1)), wants[0]);
        }
    }

    #[test]
    fn the_command_in_course_has_what_it_wrote() {
        let (mut all, _) = after(&[Some(1), Some(1)]);
        assert!(!all.is_used());
        assert_eq!(all.command(XID, &row(3)), 2);
        // Of another transaction, of a store without versions, and before it has a number.
        assert_eq!(all.command(XID + 1, &row(2)), 0);
        assert_eq!(all.command(XID, &RowId(std::rc::Rc::from([]))), 0);
        assert_eq!(Commands::default().command(0, &row(2)), 0);
        all.know(XID + 1);
        assert_eq!(all.command(XID + 1, &row(2)), 1);
    }

    #[test]
    fn many_commands_of_one_write_are_one_run() {
        let (all, _) = after(&vec![Some(1); 100_000]);
        assert_eq!(
            all.parts(),
            (100_000, 100_001, &[Run { order: 1, command: 0, last: 99_999 }][..])
        );
    }
}
