//! The error of a request and its code, with the numbers and the names that the clients of the HTTP port know.

use teseladb_bson::Document;

/// A code of an error with its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Code {
    /// Number.
    pub code: i32,
    /// Name.
    pub name: &'static str,
}

macro_rules! codes {
    ($($(#[$doc:meta])* $id:ident = $n:literal, $name:literal;)*) => {
        $( $(#[$doc])* pub const $id: Code = Code { code: $n, name: $name }; )*
        /// Every code of this module.
        pub const ALL: &[Code] = &[$($id),*];
    };
}

codes! {
    /// The node failed.
    INTERNAL_ERROR = 1, "InternalError";
    /// A value that does not do.
    BAD_VALUE = 2, "BadValue";
    /// A statement that does not read, or none.
    FAILED_TO_PARSE = 9, "FailedToParse";
    /// The role may not do it.
    UNAUTHORIZED = 13, "Unauthorized";
    /// A value of another type.
    TYPE_MISMATCH = 14, "TypeMismatch";
    /// The credential is not good.
    AUTHENTICATION_FAILED = 18, "AuthenticationFailed";
    /// The table, the schema or the database is not there.
    NAMESPACE_NOT_FOUND = 26, "NamespaceNotFound";
    /// The cursor is not there, or is of another role.
    CURSOR_NOT_FOUND = 43, "CursorNotFound";
    /// The statement took longer than it could, or was cancelled.
    MAX_TIME_MS_EXPIRED = 50, "MaxTimeMSExpired";
    /// Another transaction was first.
    WRITE_CONFLICT = 112, "WriteConflict";
    /// The node does not do it.
    COMMAND_NOT_SUPPORTED = 115, "CommandNotSupported";
    /// A unique key that is there already.
    DUPLICATE_KEY = 11_000, "DuplicateKey";
    /// The node stopped what it did.
    INTERRUPTED = 11_601, "Interrupted";
}

/// The label of an error of something that did not run, which can be tried again.
pub const RETRYABLE_WRITE_ERROR: &str = "RetryableWriteError";

/// The error of a request.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandError {
    /// Code and name.
    pub code: Code,
    /// Message.
    pub errmsg: String,
    /// `errorLabels`.
    pub labels: Vec<&'static str>,
    /// The other fields, as `sqlState`.
    pub extra: Document,
}

impl CommandError {
    /// An error without labels nor other fields.
    pub fn new(code: Code, errmsg: impl Into<String>) -> CommandError {
        CommandError { code, errmsg: errmsg.into(), labels: Vec::new(), extra: Document::new() }
    }

    /// The error with a label more.
    #[must_use]
    pub fn with_label(mut self, label: &'static str) -> CommandError {
        if !self.labels.contains(&label) {
            self.labels.push(label);
        }
        self
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.name, self.errmsg)
    }
}

impl std::error::Error for CommandError {}
