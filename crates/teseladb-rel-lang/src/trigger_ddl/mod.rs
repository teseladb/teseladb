//! Translated from the commands of commands/trigger.c of the reference (see NOTICE) and from what commands/tablecmds.c does
//! with the triggers of the partitions: `CREATE TRIGGER`, its names, and whether they fire (037 FR-004). Who fires them is
//! the executor.

mod change;
mod checks;
mod clones;
mod create;
mod when;

pub use change::{Which, enable_disable, remove, rename, set_parent, trigger_oid};
pub use clones::{clone_row_triggers, drop_cloned_triggers};
pub use create::{Firing, create};

use teseladb_rel_catalog::forms::{Form, PgTrigger};
use teseladb_rel_core::ids::pg_trigger;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};

/// `TRIGGER_FIRES_ON_ORIGIN`.
pub const FIRES_ON_ORIGIN: u8 = b'O';
/// `TRIGGER_FIRES_ALWAYS`.
pub const FIRES_ALWAYS: u8 = b'A';
/// `TRIGGER_FIRES_ON_REPLICA`.
pub const FIRES_ON_REPLICA: u8 = b'R';
/// `TRIGGER_DISABLED`.
pub const DISABLED: u8 = b'D';

/// The number the old row has in the condition of a trigger.
const OLD: i32 = 1;
/// The number the new row has.
const NEW: i32 = 2;

/// What a trigger is, from `tgtype`.
#[derive(Clone, Copy)]
struct Kind(i32);

impl Kind {
    fn has(self, bit: i32) -> bool {
        self.0 & bit != 0
    }

    fn row(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_ROW)
    }

    fn before(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_BEFORE)
    }

    fn instead(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_INSTEAD)
    }

    fn insert(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_INSERT)
    }

    fn update(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_UPDATE)
    }

    fn delete(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_DELETE)
    }

    fn truncate(self) -> bool {
        self.has(pg_trigger::TRIGGER_TYPE_TRUNCATE)
    }
}

/// The triggers of a relation, in the order of their names, which is the one they fire in.
pub fn triggers(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgTrigger>> {
    let filter = [(pg_trigger::TGRELID, relation.into())];
    let rows = s.catalog().scan(s, PgTrigger::CATALOG, &filter)?;
    let mut found = rows.iter().map(|r| PgTrigger::of(r)).collect::<SqlResult<Vec<_>>>()?;
    found.sort_by(|a, b| a.tgname.cmp(&b.tgname));
    Ok(found)
}

fn named(s: &mut Session, relation: Oid, name: &str) -> SqlResult<Option<PgTrigger>> {
    Ok(triggers(s, relation)?.into_iter().find(|t| t.tgname == name))
}

fn no_such(name: &str, table: &str) -> SqlError {
    let message = format!("trigger \"{name}\" for table \"{table}\" does not exist");
    SqlError::new(states::UNDEFINED_OBJECT, message)
}

fn already(name: &str, relation: &str, what: &str) -> SqlError {
    let message = format!("trigger \"{name}\" for relation \"{relation}\" {what}");
    SqlError::new(states::DUPLICATE_OBJECT, message)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_commands_of_triggers_answer_as_the_reference() {
        crate::double::shell::compare(include_str!("trigger.txt"));
    }
}
