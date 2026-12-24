//! What a trigger gives to the function it runs, in `FnState::context`. The one that fires it (035) makes it; the
//! languages (037) and the functions of the constraints read it.

use std::cell::RefCell;
use std::rc::Rc;

use crate::catalog_data::functions as f;
use crate::datum::Oid;
use crate::error::{SqlError, SqlResult};
use crate::relation::Relation;
use crate::row::Row;
use crate::services::RowId;
use crate::session::Session;

/// The statement that fires a trigger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum TriggerOp {
    Insert,
    Delete,
    Update,
    Truncate,
}

/// When it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum TriggerWhen {
    Before,
    After,
    InsteadOf,
}

/// A trigger, from `pg_trigger`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trigger {
    /// Its identifier.
    pub oid: Oid,
    /// `tgname`.
    pub name: String,
    /// `tgfoid`.
    pub function: Oid,
    /// `tgtype`.
    pub kind: i16,
    /// `tgenabled`.
    pub enabled: u8,
    /// `tgisinternal`.
    pub internal: bool,
    /// Whether it came from the table this one is a partition of.
    pub is_clone: bool,
    /// `tgconstrrelid`.
    pub constraint_relation: Oid,
    /// `tgconstrindid`.
    pub constraint_index: Oid,
    /// `tgconstraint`.
    pub constraint: Oid,
    /// `tgdeferrable`.
    pub deferrable: bool,
    /// `tginitdeferred`.
    pub initially_deferred: bool,
    /// `tgattr`: the columns of `UPDATE OF`.
    pub columns: Vec<i16>,
    /// `tgargs`.
    pub arguments: Vec<String>,
    /// `tgqual`, as the text of its tree.
    pub condition: Option<String>,
    /// `tgoldtable`.
    pub old_table: Option<String>,
    /// `tgnewtable`.
    pub new_table: Option<String>,
}

/// The call of a trigger's function. Its result is in `result`, because it is a row and not a value.
#[derive(Debug)]
pub struct TriggerData {
    /// The statement.
    pub op: TriggerOp,
    /// When it runs.
    pub when: TriggerWhen,
    /// Whether it runs once for each row.
    pub for_each_row: bool,
    /// The table.
    pub relation: Rc<Relation>,
    /// The row inserted, deleted or as it was before the update.
    pub row: Option<Row>,
    /// The row an update leaves.
    pub new_row: Option<Row>,
    /// The trigger.
    pub trigger: Rc<Trigger>,
    /// The rows a statement took away, when the trigger names them.
    pub old_rows: Option<Rc<Vec<Row>>>,
    /// The rows a statement left, when the trigger names them.
    pub new_rows: Option<Rc<Vec<Row>>>,
    /// The row the function gives back, with every column of the table; `None` when it gives none.
    pub result: RefCell<Option<Row>>,
}

/// The call of an event trigger's function.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventTriggerData {
    /// The event, such as `ddl_command_end`.
    pub event: String,
    /// The tag of the command.
    pub tag: String,
}

/// The rows a statement changed, which the queries of a trigger's function read by the names the trigger gives them.
#[derive(Clone, Debug, PartialEq)]
pub struct TransitionTable {
    /// The name.
    pub name: String,
    /// The table whose columns they have.
    pub relation: Oid,
    /// The rows.
    pub rows: Rc<Vec<Row>>,
}

/// The transition tables the statements of a function see, in a slot of the session. The language sets them while the
/// function runs, and the analysis and the executor look the names up here before the catalogs.
#[derive(Clone, Debug, Default)]
pub struct TransitionTables(pub Vec<TransitionTable>);

/// Where the rows of a [`TriggerData`] are, in a slot of the session while the function runs: the function of a trigger that
/// waited looks whether they have changed since. The one that fires the trigger (035) sets it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TriggerPlaces {
    /// That of the row as it was.
    pub old: Option<RowId>,
    /// That of the row as it is.
    pub new: Option<RowId>,
}

/// Which table of a foreign key a trigger is of (`RI_FKey_trigger_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySide {
    /// The one with the primary key: its triggers do what `ON DELETE` and `ON UPDATE` say.
    Referenced,
    /// The one with the foreign key: its triggers look for the key.
    Referencing,
}

impl KeySide {
    /// That of a trigger with this function, if it is one of a foreign key.
    pub fn of(function: Oid) -> Option<KeySide> {
        match function {
            f::F_RI_FKEY_CASCADE_DEL
            | f::F_RI_FKEY_CASCADE_UPD
            | f::F_RI_FKEY_RESTRICT_DEL
            | f::F_RI_FKEY_RESTRICT_UPD
            | f::F_RI_FKEY_SETNULL_DEL
            | f::F_RI_FKEY_SETNULL_UPD
            | f::F_RI_FKEY_SETDEFAULT_DEL
            | f::F_RI_FKEY_SETDEFAULT_UPD
            | f::F_RI_FKEY_NOACTION_DEL
            | f::F_RI_FKEY_NOACTION_UPD => Some(KeySide::Referenced),
            f::F_RI_FKEY_CHECK_INS | f::F_RI_FKEY_CHECK_UPD => Some(KeySide::Referencing),
            _ => None,
        }
    }
}

/// Whether the change of a row matters to a foreign key, so that its trigger is only queued when it does. 037 fills it, in a
/// slot of the session; the one that queues the triggers (035) asks.
#[derive(Clone, Copy)]
pub struct KeyChanges {
    /// For a trigger of the referenced table: the row as it was, and as it is unless it is gone
    /// (`RI_FKey_pk_upd_check_required`).
    pub referenced:
        fn(&mut Session, &Trigger, &Rc<Relation>, &Row, Option<&Row>) -> SqlResult<bool>,
    /// For a trigger of the referencing table: the row as it was, as it is, and whether this transaction wrote the one it was
    /// (`RI_FKey_fk_upd_check_required`).
    pub referencing: fn(&mut Session, &Trigger, &Rc<Relation>, &Row, &Row, bool) -> SqlResult<bool>,
}

impl Default for KeyChanges {
    fn default() -> KeyChanges {
        const NONE: &str = "the session has no foreign keys";
        KeyChanges {
            referenced: |_, _, _, _, _| Err(SqlError::internal(NONE)),
            referencing: |_, _, _, _, _, _| Err(SqlError::internal(NONE)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_functions_of_the_foreign_keys_say_their_table() {
        assert_eq!(KeySide::of(f::F_RI_FKEY_CASCADE_DEL), Some(KeySide::Referenced));
        assert_eq!(KeySide::of(f::F_RI_FKEY_CHECK_UPD), Some(KeySide::Referencing));
        assert_eq!(KeySide::of(f::F_UNIQUE_KEY_RECHECK), None);
    }
}
