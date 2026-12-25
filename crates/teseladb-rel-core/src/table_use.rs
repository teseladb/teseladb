//! The tables the statements in course of a session have open, which no command can change below them:
//! `CheckTableNotInUse` of the reference.

use crate::HashMap;
use crate::datum::Oid;
use crate::error::{SqlError, SqlResult};
use crate::session::Session;
use crate::states;

/// Whether a table has triggers that wait for the end of the statement or of the transaction.
pub type HasPending = fn(&mut Session, Oid) -> SqlResult<bool>;

/// The tables open. In a slot of the session: who runs a plan (035) opens its tables and closes them when it ends, also when
/// it fails.
#[derive(Default)]
pub struct TablesInUse {
    open: HashMap<Oid, usize>,
    /// Those of a command that goes through several transactions, whose ends do not close them.
    held: Vec<Oid>,
    /// The triggers that wait (035).
    pub pending: Option<HasPending>,
}

impl TablesInUse {
    /// A statement starts to use a table.
    pub fn open(&mut self, table: Oid) {
        *self.open.entry(table).or_default() += 1;
    }

    /// It stops using it.
    pub fn close(&mut self, table: Oid) {
        if let Some(count) = self.open.get_mut(&table) {
            *count -= 1;
            if *count == 0 {
                self.open.remove(&table);
            }
        }
    }

    /// A command keeps some tables open until it releases them, also from one transaction to the next.
    pub fn hold(&mut self, tables: &[Oid]) {
        self.held.extend_from_slice(tables);
    }

    /// It releases them.
    pub fn release(&mut self, tables: &[Oid]) {
        for table in tables {
            if let Some(at) = self.held.iter().rposition(|held| held == table) {
                self.held.remove(at);
            }
        }
    }

    fn has(&self, table: Oid) -> bool {
        self.open.contains_key(&table) || self.held.contains(&table)
    }

    /// Forgets those of the statements, when the transaction ends.
    pub fn clear(&mut self) {
        self.open.clear();
    }
}

/// Fails when a statement in course uses a table, or when triggers wait for it, for a command that is about to change it.
pub fn check_not_in_use(s: &mut Session, table: Oid, name: &str, command: &str) -> SqlResult<()> {
    let refused = |why: &str| {
        let text = format!("cannot {command} \"{name}\" because {why}");
        Err(SqlError::new(states::OBJECT_IN_USE, text))
    };
    if s.slot::<TablesInUse>().has(table) {
        return refused("it is being used by active queries in this session");
    }
    let pending = s.slot::<TablesInUse>().pending;
    if let Some(pending) = pending
        && pending(s, table)?
    {
        return refused("it has pending trigger events");
    }
    Ok(())
}

/// How many commands in course are putting changes into a materialized view, which nobody else can write to:
/// `MatViewIncrementalMaintenanceIsEnabled` of the reference is whether there is any. In a slot of the session: the refresh
/// (037) counts, and who checks the table a statement writes to (035) reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewMaintenance(pub usize);

impl ViewMaintenance {
    /// Whether the rows of a materialized view can be written now.
    pub fn is_open(self) -> bool {
        self.0 > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_is_in_use_until_every_statement_closes_it() {
        let mut all = TablesInUse::default();
        all.open(Oid(7));
        all.open(Oid(7));
        all.close(Oid(7));
        assert!(all.open.contains_key(&Oid(7)));
        all.close(Oid(7));
        all.close(Oid(7));
        assert!(all.open.is_empty());
    }

    #[test]
    fn a_table_that_is_held_is_in_use_also_after_the_transaction() {
        let mut all = TablesInUse::default();
        all.hold(&[Oid(7), Oid(8), Oid(7)]);
        all.clear();
        all.release(&[Oid(7), Oid(8)]);
        assert!(all.has(Oid(7)) && !all.has(Oid(8)));
        all.release(&[Oid(7), Oid(7)]);
        assert!(!all.has(Oid(7)));
    }

    #[test]
    fn the_materialized_views_are_closed_until_someone_opens_them() {
        assert!(!ViewMaintenance::default().is_open());
        assert!(ViewMaintenance(1).is_open());
    }
}
