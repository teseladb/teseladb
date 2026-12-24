//! What this crate asks of the others whose crates it does not need for anything else. In a slot of the session.

use std::rc::Rc;

use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};

/// What empties the tables, between their triggers.
pub type Work<'a> = &'a mut dyn FnMut(&mut Session) -> SqlResult<()>;

/// Who uses a database, besides the session that asks.
#[derive(Clone, Debug, Default)]
pub struct DatabaseUse {
    /// The other sessions, with their roles.
    pub sessions: Vec<(i32, Oid)>,
    /// How many transactions are prepared in it.
    pub prepared: usize,
    /// How many of its replication slots a session has.
    pub slots: usize,
}

/// The pieces of the others.
#[derive(Clone, Copy)]
pub struct Links {
    /// 035: runs some work that empties tables, with the triggers of these for it before and after: `truncating`.
    pub truncate_triggers: fn(&mut Session, &[Rc<Relation>], Work<'_>) -> SqlResult<()>,
    /// 032: makes ready an index whose rows of the catalogs were just written, in the same transaction, to be filled while
    /// others change its table: `online::prepare`.
    pub prepare_index: fn(&mut Session, Oid) -> SqlResult<()>,
    /// 032: fills it, outside any transaction: `online::build`.
    pub fill_index: fn(&mut Session, Oid) -> SqlResult<()>,
    /// 032: takes an index out of use, outside any transaction: `online::leave`.
    pub leave_index: fn(&mut Session, Oid) -> SqlResult<()>,
    /// 032: gives an index that is about to be filled again a new storage: `build::renew_index`. A store whose indexes have
    /// none has nothing to do.
    pub renew_index: fn(&mut Session, Oid) -> SqlResult<()>,
    /// 032: whether the rows of a table are the entries of its primary key: `size::orders_table`.
    pub orders_table: fn(&mut Session, Oid) -> SqlResult<bool>,
    /// 036: who uses a database: `databases::users`.
    pub database_use: fn(&mut Session, Oid) -> SqlResult<DatabaseUse>,
    /// 036: ends a session.
    pub stop_session: fn(&mut Session, i32) -> SqlResult<()>,
    /// 036: copies what is in a database to another one, which is there once the transaction commits.
    pub copy_database: fn(&mut Session, Oid, Oid) -> SqlResult<()>,
    /// 036: what is in a database goes once the transaction commits.
    pub forget_database: fn(&mut Session, Oid) -> SqlResult<()>,
}

fn absent<T>(what: &str) -> SqlResult<T> {
    Err(SqlError::internal(format!("the session has no {what}")))
}

impl Default for Links {
    fn default() -> Links {
        Links {
            truncate_triggers: |_, _, _| absent("triggers for the truncation"),
            prepare_index: |_, _| absent("indexes made by states"),
            fill_index: |_, _| absent("indexes made by states"),
            leave_index: |_, _| absent("indexes made by states"),
            renew_index: |_, _| Ok(()),
            orders_table: |_, _| Ok(true),
            database_use: |_, _| absent("other sessions"),
            stop_session: |_, _| absent("other sessions"),
            copy_database: |_, _, _| absent("databases"),
            forget_database: |_, _| absent("databases"),
        }
    }
}
