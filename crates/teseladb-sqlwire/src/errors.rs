//! The errors of the BI protocol (025 FR-022, FR-069): a SQLSTATE, a message and, for an error of syntax, where in
//! the statement it is, sent as the fields of an `ErrorResponse`.

use crate::messages::Backend;

/// The five characters of a SQLSTATE (`contracts/sql-command.md`, `contracts/bi-wire.md`).
pub mod sqlstate {
    /// A password or a user that does not authenticate.
    pub const INVALID_PASSWORD: &str = "28P01";
    /// An authorization that is not valid: no user, or a start the node refuses.
    pub const INVALID_AUTHORIZATION: &str = "28000";
    /// What the node does not do: copies, writes, functions by identifier.
    pub const FEATURE_NOT_SUPPORTED: &str = "0A000";
    /// An error of syntax, with its position.
    pub const SYNTAX_ERROR: &str = "42601";
    /// A statement nested deeper than the node reads.
    pub const STATEMENT_TOO_COMPLEX: &str = "54001";
    /// A message that breaks the protocol.
    pub const PROTOCOL_VIOLATION: &str = "08P01";
    /// A prepared statement that does not exist.
    pub const INVALID_STATEMENT_NAME: &str = "26000";
    /// A portal that does not exist.
    pub const INVALID_CURSOR_NAME: &str = "34000";
    /// A statement cancelled by the client or by its time.
    pub const QUERY_CANCELED: &str = "57014";
    /// A parameter whose value does not read as its type.
    pub const INVALID_PARAMETER_VALUE: &str = "22023";
    /// A text that is not valid in its encoding.
    pub const CHARACTER_NOT_IN_REPERTOIRE: &str = "22021";
    /// The node or the tenant has no room for another connection.
    pub const TOO_MANY_CONNECTIONS: &str = "53300";
    /// The start or the authentication took longer than they may.
    pub const CONNECTION_TIMEOUT: &str = "08006";
    /// Past a limit of the protocol or of the connection: parameters, a row's bytes, prepared statements.
    pub const PROGRAM_LIMIT_EXCEEDED: &str = "54000";
    /// More columns than a message of the protocol can count.
    pub const TOO_MANY_COLUMNS: &str = "54011";
    /// `BEGIN` inside a transaction block (a warning).
    pub const ACTIVE_TRANSACTION: &str = "25001";
    /// The end of a block, or a savepoint, outside one.
    pub const NO_ACTIVE_TRANSACTION: &str = "25P01";
}

/// How bad an error is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// The statement failed; the connection goes on.
    Error,
    /// The connection ends.
    Fatal,
}

impl Severity {
    fn text(self) -> &'static str {
        match self {
            Severity::Error => "ERROR",
            Severity::Fatal => "FATAL",
        }
    }
}

/// An error to send to the client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlError {
    /// How bad.
    pub severity: Severity,
    /// Its SQLSTATE.
    pub code: &'static str,
    /// What happened, for a person.
    pub message: String,
    /// Where in the statement, counted in characters from 1, when it has a place.
    pub position: Option<u32>,
}

impl SqlError {
    /// An error of a statement.
    pub fn error(code: &'static str, message: impl Into<String>) -> SqlError {
        SqlError { severity: Severity::Error, code, message: message.into(), position: None }
    }

    /// An error that ends the connection.
    pub fn fatal(code: &'static str, message: impl Into<String>) -> SqlError {
        SqlError { severity: Severity::Fatal, code, message: message.into(), position: None }
    }

    /// The same error at a place of the statement.
    pub fn at(self, position: u32) -> SqlError {
        SqlError { position: Some(position), ..self }
    }

    /// The `ErrorResponse` that carries it.
    pub fn response(&self) -> Backend {
        let mut fields = vec![
            (b'S', self.severity.text().to_owned()),
            (b'V', self.severity.text().to_owned()),
            (b'C', self.code.to_owned()),
            (b'M', self.message.clone()),
        ];
        if let Some(position) = self.position {
            fields.push((b'P', position.to_string()));
        }
        Backend::ErrorResponse(fields)
    }
}

impl std::fmt::Display for SqlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}: {}", self.severity.text(), self.code, self.message)
    }
}

impl std::error::Error for SqlError {}
