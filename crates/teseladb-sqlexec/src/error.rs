//! The errors with a code of their own that an operator fails with (025 FR-034, FR-035, FR-044, FR-055).

use std::fmt;

use teseladb_columns::account::MemoryError;
use teseladb_columns::error::ArrowError;
use teseladb_sqlplan::common::SqlError;

/// `ExceededMemoryLimit`: an operator over its limit that cannot spill, or a statement over the node's limit.
pub const EXCEEDED_MEMORY_LIMIT: i32 = 146;
/// `BSONObjectTooLarge`: a value of an expression over 16 MiB.
pub const BSON_OBJECT_TOO_LARGE: i32 = 10334;
/// `OutOfDiskSpace`: the spill stopped to leave room to the log and the LSM.
pub const OUT_OF_DISK_SPACE: i32 = 14031;
/// `CommandNotSupported`: a fragment names a function the node does not know.
pub const COMMAND_NOT_SUPPORTED: i32 = 115;
/// `InternalError`: a broken invariant of the exchange, as bytes over the credit or a gap in a sequence.
pub const INTERNAL_ERROR: i32 = 1;
/// `MaxTimeMSExpired`: the statement's `maxTimeMS` passed, in its queue or between two steps.
pub const MAX_TIME_MS_EXPIRED: i32 = 50;
/// `Interrupted`: the statement was killed (`killOp`, a closed cursor or connection) between two steps.
pub const INTERRUPTED: i32 = 11601;
/// `DataCorruptionDetected`: a file of the archive whose page does not match its CRC, or that declares more than
/// the reader admits (contracts/archive.md).
pub const DATA_CORRUPTION_DETECTED: i32 = 347;
/// The largest value an expression may give, as the largest document.
pub const MAX_VALUE_BYTES: usize = 16 * 1024 * 1024;

/// An error with the code and the name the client sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodedError {
    /// The numeric code.
    pub code: i32,
    /// The name of the code.
    pub name: &'static str,
    /// What happened.
    pub message: String,
    /// Whether the client may run the statement again (`RetryableError`).
    pub retryable: bool,
}

impl fmt::Display for CodedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.name, self.code, self.message)
    }
}

impl std::error::Error for CodedError {}

fn coded(code: i32, name: &'static str, message: String, retryable: bool) -> SqlError {
    SqlError::External(Box::new(CodedError { code, name, message, retryable }))
}

/// `ExceededMemoryLimit` with what was over its limit.
pub fn exceeded_memory_limit(message: impl fmt::Display) -> SqlError {
    coded(EXCEEDED_MEMORY_LIMIT, "ExceededMemoryLimit", message.to_string(), false)
}

/// The error a memory refusal ends the statement with.
pub fn from_memory(error: &MemoryError) -> SqlError {
    exceeded_memory_limit(error)
}

/// `BSONObjectTooLarge` for a value of `bytes` bytes.
pub fn value_too_large(bytes: usize) -> SqlError {
    coded(
        BSON_OBJECT_TOO_LARGE,
        "BSONObjectTooLarge",
        format!("a value of {bytes} bytes is over the limit of {MAX_VALUE_BYTES} bytes"),
        false,
    )
}

/// `OutOfDiskSpace` from the spill.
pub fn out_of_disk_space(message: impl fmt::Display) -> SqlError {
    coded(OUT_OF_DISK_SPACE, "OutOfDiskSpace", message.to_string(), false)
}

/// `CommandNotSupported`, as for a function a fragment names and the node does not know.
pub fn not_supported(message: impl fmt::Display) -> SqlError {
    coded(COMMAND_NOT_SUPPORTED, "CommandNotSupported", message.to_string(), false)
}

/// `MaxTimeMSExpired`: the statement ran out of its time.
pub fn max_time_expired(message: impl fmt::Display) -> SqlError {
    coded(MAX_TIME_MS_EXPIRED, "MaxTimeMSExpired", message.to_string(), false)
}

/// `Interrupted`: the statement was killed.
pub fn interrupted(message: impl fmt::Display) -> SqlError {
    coded(INTERRUPTED, "Interrupted", message.to_string(), false)
}

/// `DataCorruptionDetected`, as for a file of the archive that does not read.
pub fn data_corruption(message: impl fmt::Display) -> SqlError {
    coded(DATA_CORRUPTION_DETECTED, "DataCorruptionDetected", message.to_string(), false)
}

/// A broken invariant of the exchange, which ends the statement.
pub fn internal(message: impl fmt::Display) -> SqlError {
    coded(INTERNAL_ERROR, "InternalError", message.to_string(), false)
}

/// A value the order of an operator's steps guarantees, as its coalescer once it started or the state of a
/// partition it just inserted: missing, it is a broken invariant that ends the statement with [`internal`].
pub trait Invariant<T> {
    /// The value, or [`internal`] naming what is missing.
    ///
    /// # Errors
    ///
    /// `InternalError` with `what` when the value is missing.
    fn invariant(self, what: &str) -> Result<T, SqlError>;
}

impl<T> Invariant<T> for Option<T> {
    fn invariant(self, what: &str) -> Result<T, SqlError> {
        match self {
            Some(value) => Ok(value),
            None => Err(internal(what)),
        }
    }
}

/// The error a statement ends with after its retries, which the client may run again.
pub fn retryable(message: impl fmt::Display) -> SqlError {
    coded(INTERNAL_ERROR, "RetryableError", message.to_string(), true)
}

/// The coded error inside `error`, if it has one.
pub fn coded_of(error: &SqlError) -> Option<&CodedError> {
    match error {
        SqlError::External(inner) => coded_in(inner.as_ref()),
        // An operator that passes an error through the columns' errors wraps it as their external error, and it comes
        // back as one: the code and the text are still the coded error's.
        SqlError::ArrowError(inner, _) => match inner.as_ref() {
            ArrowError::ExternalError(source) => coded_in(source.as_ref()),
            _ => None,
        },
        SqlError::Context(_, inner) => coded_of(inner),
        SqlError::Diagnostic(_, inner) => coded_of(inner),
        SqlError::Shared(inner) => coded_of(inner),
        _ => None,
    }
}

/// The coded error an error carries as its source: itself, or one inside an SQL error it carries.
fn coded_in<'a>(source: &'a (dyn std::error::Error + 'static)) -> Option<&'a CodedError> {
    if let Some(coded) = source.downcast_ref::<CodedError>() {
        return Some(coded);
    }
    source.downcast_ref::<SqlError>().and_then(coded_of)
}

/// The code of `error`, if it has one.
pub fn code_of(error: &SqlError) -> Option<i32> {
    coded_of(error).map(|coded| coded.code)
}

/// The text `error` travels with to another node or to the client: the message of its coded error when it has one,
/// so that an error handed on from fragment to stage to coordinator keeps the text it was raised with, and else its
/// own text.
pub fn message_of(error: &SqlError) -> String {
    coded_of(error).map_or_else(|| error.to_string(), |coded| coded.message.clone())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn each_error_carries_its_code_through_a_context() {
        let error = exceeded_memory_limit("over").context("in the aggregation");
        assert_eq!(code_of(&error), Some(EXCEEDED_MEMORY_LIMIT));
        assert_eq!(code_of(&value_too_large(MAX_VALUE_BYTES + 1)), Some(BSON_OBJECT_TOO_LARGE));
        assert_eq!(code_of(&out_of_disk_space("full")), Some(OUT_OF_DISK_SPACE));
        assert_eq!(code_of(&not_supported("f")), Some(COMMAND_NOT_SUPPORTED));
        assert_eq!(code_of(&internal("gap")), Some(INTERNAL_ERROR));
        assert!(coded_of(&retryable("three attempts")).is_some_and(|coded| coded.retryable));
        assert_eq!(code_of(&SqlError::Plan("p".into())), None);
    }

    #[test]
    fn a_memory_refusal_ends_with_exceeded_memory_limit() {
        let error = from_memory(&MemoryError::StatementLimit { used: 2, limit: 1 });
        assert_eq!(code_of(&error), Some(EXCEEDED_MEMORY_LIMIT));
        assert!(error.to_string().contains("ExceededMemoryLimit (146)"), "{error}");
    }

    #[test]
    fn the_ends_of_a_statement_by_its_time_its_kill_and_a_corrupt_archive_carry_their_codes() {
        assert_eq!(code_of(&max_time_expired("late")), Some(MAX_TIME_MS_EXPIRED));
        assert_eq!(code_of(&interrupted("killed")), Some(INTERRUPTED));
        assert_eq!(code_of(&data_corruption("crc")), Some(DATA_CORRUPTION_DETECTED));
        let retry = retryable("again");
        let coded = coded_of(&retry).expect("coded");
        assert_eq!((coded.code, coded.name), (INTERNAL_ERROR, "RetryableError"));
        assert!(!coded_of(&internal("gap")).expect("coded").retryable);
    }

    #[test]
    fn a_coded_error_reads_as_its_name_its_code_and_its_message() {
        let coded = CodedError {
            code: OUT_OF_DISK_SPACE,
            name: "OutOfDiskSpace",
            message: "full".into(),
            retryable: false,
        };
        assert_eq!(coded.to_string(), "OutOfDiskSpace (14031): full");
    }

    #[test]
    fn an_error_of_another_crate_has_no_code() {
        let other = SqlError::External(Box::new(std::io::Error::other("disk")));
        assert_eq!(code_of(&other), None);
        assert_eq!(code_of(&SqlError::Internal("x".into())), None);
    }

    #[test]
    fn a_coded_error_passed_through_the_columns_errors_keeps_its_code_and_text() {
        let coded = internal("Arrow error: Parser error: bad digit");
        // An operator hands it to the columns' errors, which give it back as an SQL error.
        let through: SqlError = ArrowError::from(coded).into();
        let found = coded_of(&through).expect("still coded");
        assert_eq!(found.code, INTERNAL_ERROR);
        assert_eq!(found.message, "Arrow error: Parser error: bad digit");
        // Wrapped once more as an external SQL error, it is found too.
        let twice = SqlError::External(Box::new(through));
        assert_eq!(code_of(&twice), Some(INTERNAL_ERROR));
        // An Arrow error with no coded error inside has no code.
        let plain: SqlError = ArrowError::ComputeError("overflow".into()).into();
        assert_eq!(code_of(&plain), None);
    }

    #[test]
    fn the_message_an_error_travels_with_is_its_coded_message_without_the_wrappers_text() {
        let planning = SqlError::Plan("Tdigest max_size value must be a literal".into());
        assert_eq!(message_of(&planning), planning.to_string());
        // A fragment's failure that comes back coded and is handed on once more keeps the first text, not
        // "External error: InternalError (1): …" around it.
        let forwarded = SqlError::External(Box::new(CodedError {
            code: INTERNAL_ERROR,
            name: "InternalError",
            message: planning.to_string(),
            retryable: false,
        }));
        assert_eq!(message_of(&forwarded), planning.to_string());
        let through: SqlError = ArrowError::from(internal("bad digit")).into();
        assert_eq!(message_of(&through), "bad digit");
    }

    #[test]
    fn a_missing_invariant_is_an_internal_error_naming_what_is_missing() {
        assert_eq!(Some(3).invariant("a value").ok(), Some(3));
        let error = None::<u8>.invariant("no coalescer").expect_err("missing");
        let coded = coded_of(&error).expect("coded");
        assert_eq!((coded.code, coded.message.as_str()), (INTERNAL_ERROR, "no coalescer"));
    }

    #[test]
    fn a_value_too_large_names_its_bytes_and_the_limit() {
        let error = value_too_large(MAX_VALUE_BYTES + 7);
        let text = error.to_string();
        assert!(text.contains(&(MAX_VALUE_BYTES + 7).to_string()), "{text}");
        assert!(text.contains(&MAX_VALUE_BYTES.to_string()), "{text}");
    }
}
