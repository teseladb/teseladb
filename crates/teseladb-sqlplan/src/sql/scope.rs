//! The statements in scope and their kinds (025 FR-022, D-194).
//!
//! The SQL of the node only reads: a query, its `EXPLAIN`, `SHOW` and `SET`. The analyser refuses any other
//! statement by its first words, so every statement it gives is one of these kinds. The statements a BI tool
//! sends by its protocol without expecting an effect, those of a transaction and those that clean a session, are
//! answered by the connection and have no plan (contracts/bi-wire.md).

use teseladb_sqlparse::ast::Statement;

/// What a statement is, for who runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatementKind {
    /// A query: `SELECT`, `VALUES`, a `WITH` and the set operations between them.
    Query,
    /// `EXPLAIN`, `EXPLAIN ANALYZE` or `DESCRIBE` of a query.
    Explain,
    /// `SHOW` of a variable, of the tables, of the columns of a table or of the functions.
    Show,
    /// `SET` of a variable of the session.
    Set,
    /// `BEGIN`, `START TRANSACTION`, `COMMIT` or `ROLLBACK`: accepted without an effect.
    Transaction,
    /// `DISCARD`, `DEALLOCATE` or `RESET`: what cleans the state of a session.
    Cleanup,
}

/// The kind of a statement the analyser gave.
pub fn kind_of(statement: &Statement) -> StatementKind {
    match statement {
        Statement::Query(_) => StatementKind::Query,
        Statement::Explain { .. } => StatementKind::Explain,
        Statement::ShowFunctions { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowTables { .. } => StatementKind::Show,
        Statement::Set(_) => StatementKind::Set,
        Statement::StartTransaction { .. }
        | Statement::Commit { .. }
        | Statement::Rollback { .. } => StatementKind::Transaction,
        Statement::Discard { .. } | Statement::Deallocate { .. } | Statement::Reset(_) => {
            StatementKind::Cleanup
        }
    }
}
