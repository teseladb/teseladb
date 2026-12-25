//! The errors of the node's own work: what Group 0, a range, a model or a provider refused, with a number and a name that
//! the administration port and the log show.

use std::fmt;

use teseladb_bson::Document;
use teseladb_range::host::RangeError;

/// The number of an error and its name.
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
        /// Every code, to find one by its number.
        pub const ALL: &[Code] = &[$($id),*];
    };
}

codes! {
    /// A failure of the node itself.
    INTERNAL_ERROR = 1, "InternalError";
    /// An invalid option or value.
    BAD_VALUE = 2, "BadValue";
    /// A parameter that does not exist.
    NO_SUCH_KEY = 4, "NoSuchKey";
    /// The credentials are not those of a role.
    AUTHENTICATION_FAILED = 18, "AuthenticationFailed";
    /// An operation that its target does not allow.
    ILLEGAL_OPERATION = 20, "IllegalOperation";
    /// The time of the operation ended.
    MAX_TIME_MS_EXPIRED = 50, "MaxTimeMSExpired";
    /// Options that do not go together.
    INVALID_OPTIONS = 72, "InvalidOptions";
    /// A range did not answer in time.
    NETWORK_TIMEOUT = 89, "NetworkTimeout";
    /// A write that met another one.
    WRITE_CONFLICT = 112, "WriteConflict";
    /// A write that needs more memory than its core has.
    EXCEEDED_MEMORY_LIMIT = 146, "ExceededMemoryLimit";
    /// The node had no answer within its limit.
    NETWORK_INTERFACE_EXCEEDED_TIME_LIMIT = 202, "NetworkInterfaceExceededTimeLimit";
    /// A read older than the history that is kept.
    SNAPSHOT_TOO_OLD = 239, "SnapshotTooOld";
    /// The transaction was undone.
    NO_SUCH_TRANSACTION = 251, "NoSuchTransaction";
    /// A range with too much to do.
    EXCEEDED_TIME_LIMIT = 262, "ExceededTimeLimit";
    /// A change of the audit on a node without one.
    AUDITING_NOT_ENABLED = 344, "AuditingNotEnabled";
    /// A change of the audit on a node started without `--auditRuntimeConfiguration`.
    RUNTIME_AUDIT_CONFIGURATION_NOT_ENABLED = 345, "RuntimeAuditConfigurationNotEnabled";
    /// A write larger than an entry of the log.
    OBJECT_TOO_LARGE = 10_334, "ObjectTooLarge";
    /// The leader is not reachable.
    NOT_WRITABLE_PRIMARY = 10_107, "NotWritablePrimary";
    /// The node is stopping.
    INTERRUPTED_AT_SHUTDOWN = 11_600, "InterruptedAtShutdown";
    /// Who asked called it off.
    INTERRUPTED = 11_601, "Interrupted";
    /// The leader changed with the write in doubt.
    LEADER_CHANGED = 11_602, "LeaderChanged";
    /// The model is not in the catalog.
    EMBEDDING_MODEL_NOT_FOUND = 1_000_000_001, "EmbeddingModelNotFound";
    /// The model has not reached every node.
    EMBEDDING_MODEL_NOT_READY = 1_000_000_002, "EmbeddingModelNotReady";
    /// The model or the provider is used by an index.
    EMBEDDING_MODEL_IN_USE = 1_000_000_003, "EmbeddingModelInUse";
    /// The file of a model does not pass its checks.
    EMBEDDING_MODEL_REJECTED = 1_000_000_004, "EmbeddingModelRejected";
    /// The model does not give what is asked of it.
    EMBEDDING_MODEL_KIND_MISMATCH = 1_000_000_005, "EmbeddingModelKindMismatch";
    /// No node can run the model in time.
    EMBEDDING_INFERENCE_UNAVAILABLE = 1_000_000_006, "EmbeddingInferenceUnavailable";
    /// The provider does not answer in time, or the node does not take its address.
    EMBEDDING_PROVIDER_UNAVAILABLE = 1_000_000_007, "EmbeddingProviderUnavailable";
    /// Vectors of other dimensions than those of the model.
    EMBEDDING_DIMENSION_MISMATCH = 1_000_000_009, "EmbeddingDimensionMismatch";
}

/// An error of the node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandError {
    /// Its number and its name.
    pub code: Code,
    /// What went wrong.
    pub errmsg: String,
}

impl CommandError {
    /// An error with `code` and `errmsg`.
    pub fn new(code: Code, errmsg: impl Into<String>) -> CommandError {
        CommandError { code, errmsg: errmsg.into() }
    }

    /// The error as the answer of one node to another.
    #[must_use]
    pub fn to_document(&self) -> Document {
        Document::new()
            .with("ok", 0.0)
            .with("errmsg", self.errmsg.as_str())
            .with("code", self.code.code)
            .with("codeName", self.code.name)
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.name, self.errmsg)
    }
}

impl std::error::Error for CommandError {}

impl From<teseladb_bson::BsonError> for CommandError {
    fn from(e: teseladb_bson::BsonError) -> CommandError {
        CommandError::new(BAD_VALUE, e.to_string())
    }
}

/// The code numbered `n`, if it is one of the node's.
#[must_use]
pub fn code(n: i32) -> Option<Code> {
    ALL.iter().copied().find(|c| c.code == n)
}

/// What a range refused, as an error of the node.
#[must_use]
pub fn from_range(e: &RangeError) -> CommandError {
    let (code, text) = match e {
        RangeError::NotLeader { .. } => {
            (NOT_WRITABLE_PRIMARY, "the range's leader is not reachable")
        }
        RangeError::Timeout | RangeError::ReadIntent { .. } => {
            (NETWORK_TIMEOUT, "the range did not answer in time")
        }
        RangeError::Overloaded => (EXCEEDED_TIME_LIMIT, "the range is overloaded"),
        RangeError::OutOfRange => (INTERNAL_ERROR, "the key is outside the range"),
        RangeError::Unsatisfiable => {
            (NOT_WRITABLE_PRIMARY, "not enough nodes with data to confirm the write")
        }
        RangeError::TooLarge => (OBJECT_TOO_LARGE, "the write is too large"),
        RangeError::ExceededMemory { needed, free } => {
            let text = format!(
                "the write needs about {} MiB of its range's core, which has room for {} MiB",
                needed >> 20,
                free >> 20
            );
            return CommandError::new(EXCEEDED_MEMORY_LIMIT, text);
        }
        RangeError::Unavailable => (INTERRUPTED_AT_SHUTDOWN, "the node is stopping"),
        RangeError::EntryLost => {
            (LEADER_CHANGED, "the operation was interrupted because the range's leader changed")
        }
        RangeError::ReadUncertain { .. } => {
            (WRITE_CONFLICT, "the read met a version written in its uncertainty window")
        }
        RangeError::SnapshotTooOld => {
            (SNAPSHOT_TOO_OLD, "the read timestamp is older than the history")
        }
        RangeError::Mutation(m) => return CommandError::new(INTERNAL_ERROR, m.0.as_str()),
        RangeError::WriteConflict | RangeError::IntentConflict(_) | RangeError::KeyLocked => {
            (WRITE_CONFLICT, "the write conflicted with another one")
        }
        RangeError::NoSuchTransaction => (NO_SUCH_TRANSACTION, "the transaction has been aborted"),
        RangeError::Fenced => (WRITE_CONFLICT, "the range takes no writes for now"),
    };
    CommandError::new(code, text)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_types::NodeId;

    use super::*;

    #[test]
    fn each_code_has_a_number_and_a_name_of_its_own() {
        for (i, a) in ALL.iter().enumerate() {
            let rest = &ALL[i + 1..];
            assert!(rest.iter().all(|b| b.code != a.code && b.name != a.name), "{a:?}");
        }
        assert_eq!(code(BAD_VALUE.code), Some(BAD_VALUE));
        assert_eq!(code(424_242), None);
    }

    #[test]
    fn an_error_says_its_code_to_a_node_and_to_a_person() {
        let e = CommandError::new(BAD_VALUE, "no such model");
        let d = e.to_document();
        assert_eq!(d.get("code"), Some(&BAD_VALUE.code.into()));
        assert_eq!(d.get("codeName"), Some(&BAD_VALUE.name.into()));
        assert_eq!(e.to_string(), "BadValue: no such model");
    }

    #[test]
    fn a_range_s_error_keeps_what_it_says() {
        let of = |e: RangeError| from_range(&e);
        assert_eq!(of(RangeError::NotLeader { hint: NodeId(2) }).code, NOT_WRITABLE_PRIMARY);
        assert_eq!(of(RangeError::Timeout).code, NETWORK_TIMEOUT);
        assert_eq!(of(RangeError::Overloaded).code, EXCEEDED_TIME_LIMIT);
        assert_eq!(of(RangeError::Unavailable).code, INTERRUPTED_AT_SHUTDOWN);
        assert_eq!(of(RangeError::NoSuchTransaction).code, NO_SUCH_TRANSACTION);
        let full = of(RangeError::ExceededMemory { needed: 3 << 20, free: 1 << 20 });
        assert!(full.errmsg.contains("3 MiB") && full.errmsg.contains("1 MiB"), "{full}");
    }
}
