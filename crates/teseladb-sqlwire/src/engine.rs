//! What the protocol asks of the node: credentials, the description of a statement and its execution. The node's
//! server implements it over the sessions of the native SQL; the tests implement it over fixed answers.

use teseladb_auth::scram::Credentials;

use crate::errors::SqlError;
use crate::types::{ColumnType, Context, Value};

/// A column of a result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    /// Its name.
    pub name: String,
    /// Its type.
    pub ty: ColumnType,
}

/// The rows of a result, taken one at a time so that a portal stops where its client asks.
pub trait Rows {
    /// The next row, an error, or `None` at the end.
    fn next_row(&mut self) -> Option<Result<Vec<Value>, SqlError>>;
}

/// What a statement is before it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    /// The type of each parameter (`$1`, `$2`...), as the identifiers of [`crate::types::oid`].
    pub param_types: Vec<u32>,
    /// Its columns, or `None` for a statement that gives no rows.
    pub columns: Option<Vec<Column>>,
}

/// What a statement gave.
pub enum Outcome {
    /// Rows, with their columns.
    Rows {
        /// The columns.
        columns: Vec<Column>,
        /// The rows.
        rows: Box<dyn Rows>,
    },
    /// A statement without rows, with the tag its completion carries (`SET`).
    Command(String),
}

/// Who the session is and what it started with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    /// The authenticated user.
    pub user: String,
    /// The database it authenticated against.
    pub auth_source: String,
    /// The default database of the names without one.
    pub database: Option<String>,
    /// The settings of the start, which the session keeps.
    pub settings: Vec<(String, String)>,
}

/// The node, as the protocol sees it.
pub trait Engine {
    /// The SCRAM-SHA-256 credentials of a user of a database, or `None` when the user does not exist or has none.
    fn credentials(&mut self, user: &str, auth_source: &str) -> Option<Credentials>;

    /// The parameters and the columns of a statement; `param_types` are those the client fixed, 0 where it did not.
    fn describe(
        &mut self,
        session: &SessionInfo,
        sql: &str,
        param_types: &[u32],
    ) -> Result<Description, SqlError>;

    /// Runs a statement with its parameters.
    fn execute(
        &mut self,
        session: &SessionInfo,
        sql: &str,
        params: &[Value],
    ) -> Result<Outcome, SqlError>;

    /// The form of the session's values: its time zone.
    fn context(&self, session: &SessionInfo) -> Context;

    /// The parameters the protocol reports (`application_name`, `TimeZone`, `DateStyle`...) whose value changed since
    /// they were last announced, by their protocol names, taken: the connection sends a `ParameterStatus` for each, as
    /// the protocol does after a `SET`. None by default.
    fn reported_changes(&mut self) -> Vec<(String, String)> {
        Vec::new()
    }
}
