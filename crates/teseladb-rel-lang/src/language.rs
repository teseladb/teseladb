//! What a language of functions does (037, contracts/language-handler.md).

use teseladb_rel_core::fmgr::FnCall;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::hooks::StatementContext;

/// Whether what `CALL` or `DO` runs can end the transaction: the statement says so, and it is not inside a transaction of
/// a block with handlers.
pub fn can_end_transaction(s: &mut Session) -> bool {
    s.slot::<StatementContext>().nonatomic && s.txn().depth(s) <= 1
}

/// A language whose functions the session can call.
pub trait Language {
    /// Checks a function that has just been defined.
    fn validate(&self, s: &mut Session, function: Oid) -> SqlResult<()>;
    /// Calls a function.
    fn call(&self, s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>>;
    /// Runs the text of a `DO`.
    fn inline(&self, s: &mut Session, text: &str) -> SqlResult<()>;
}

/// Runs what `CALL` or `DO` runs, which can end the transaction unless it is `atomic`.
pub fn at_level<T>(
    s: &mut Session,
    atomic: bool,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let before = std::mem::replace(&mut s.slot::<StatementContext>().nonatomic, !atomic);
    let result = run(s);
    s.slot::<StatementContext>().nonatomic = before;
    result
}
