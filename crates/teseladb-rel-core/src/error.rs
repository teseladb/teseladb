//! The errors and the notices of SQL (027 FR-012).

use std::cmp::Ordering;
use std::fmt;
use std::panic::Location;

use crate::states;

/// The result of anything that can fail with an error of SQL.
pub type SqlResult<T> = Result<T, SqlError>;

/// A code of five characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SqlState(pub [u8; 5]);

impl SqlState {
    /// The five characters.
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("XX000")
    }

    /// Whether `self` is `other` or `other` is the class of `self`, as an exception handler matches.
    pub fn matches(self, other: SqlState) -> bool {
        self == other || (other.0[2..] == *b"000" && self.0[..2] == other.0[..2])
    }
}

impl fmt::Debug for SqlState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How serious a message is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Detail for whoever writes the server, from 5 to 1.
    Debug(u8),
    /// For the server's log.
    Log,
    /// Asked for by the client, whatever its level.
    Info,
    /// Something the client may want to know.
    Notice,
    /// Something that is probably wrong.
    Warning,
    /// The statement fails.
    Error,
    /// The connection ends.
    Fatal,
}

impl Severity {
    /// Its place among them: first which one it is, and then the level of those of debug, where 5 is the least.
    fn rank(self) -> (u8, u8) {
        match self {
            Severity::Debug(level) => (0, u8::MAX - level),
            Severity::Log => (1, 0),
            Severity::Info => (2, 0),
            Severity::Notice => (3, 0),
            Severity::Warning => (4, 0),
            Severity::Error => (5, 0),
            Severity::Fatal => (6, 0),
        }
    }
}

impl Ord for Severity {
    fn cmp(&self, other: &Severity) -> Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl PartialOrd for Severity {
    fn partial_cmp(&self, other: &Severity) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Where in the code of the server a message was made, which says nothing of what it is: any two places are equal, and so
/// are two messages that only differ in it.
#[derive(Clone, Default)]
pub enum Place {
    /// Nobody knows.
    #[default]
    Unknown,
    /// In this node.
    Here(&'static Location<'static>),
    /// In the node that sent it, with the name of the file and the line.
    There(String, u32),
}

impl Place {
    /// The name of the file, without its directories, and the line.
    pub fn file_and_line(&self) -> Option<(&str, u32)> {
        match self {
            Place::Unknown => None,
            Place::Here(at) => {
                let path = at.file();
                Some((path.rsplit(['/', '\\']).next().unwrap_or(path), at.line()))
            }
            Place::There(file, line) => Some((file, *line)),
        }
    }
}

impl PartialEq for Place {
    fn eq(&self, _: &Place) -> bool {
        true
    }
}

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("..")
    }
}

/// The fields a message seldom has, and where it was made.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ErrorFields {
    /// More about the error.
    pub detail: Option<String>,
    /// What to do about it.
    pub hint: Option<String>,
    /// Where it happened, the innermost call first.
    pub context: Vec<String>,
    /// The character of the statement, from 1.
    pub position: Option<u32>,
    /// The character of `internal_query`, from 1.
    pub internal_position: Option<u32>,
    /// The statement of a function that failed.
    pub internal_query: Option<String>,
    /// The schema of the object.
    pub schema: Option<String>,
    /// The table.
    pub table: Option<String>,
    /// The column.
    pub column: Option<String>,
    /// The type.
    pub data_type: Option<String>,
    /// The constraint.
    pub constraint: Option<String>,
    /// Where in the code it was made.
    pub place: Place,
    /// What each session of a deadlock was running, by its number. It goes to the log and never to the client.
    pub running: Vec<(i32, String)>,
}

/// An error or a notice.
#[derive(Clone, PartialEq)]
pub struct SqlError {
    /// How serious it is.
    pub severity: Severity,
    /// Its code.
    pub code: SqlState,
    /// Its text.
    pub message: String,
    /// The other fields.
    pub fields: Box<ErrorFields>,
}

macro_rules! field {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[must_use]
        pub fn $name(mut self, text: impl Into<String>) -> Self {
            self.fields.$name = Some(text.into());
            self
        }
    };
}

impl SqlError {
    /// An error.
    #[cold]
    #[track_caller]
    pub fn new(code: SqlState, message: impl Into<String>) -> SqlError {
        SqlError {
            severity: Severity::Error,
            code,
            message: message.into(),
            fields: Box::new(ErrorFields {
                place: Place::Here(Location::caller()),
                ..ErrorFields::default()
            }),
        }
    }

    /// A message of another severity.
    #[track_caller]
    pub fn message(severity: Severity, code: SqlState, message: impl Into<String>) -> SqlError {
        SqlError { severity, ..SqlError::new(code, message) }
    }

    /// A notice with the code of success.
    #[track_caller]
    pub fn notice(message: impl Into<String>) -> SqlError {
        SqlError::message(Severity::Notice, states::SUCCESSFUL_COMPLETION, message)
    }

    /// An error no statement should be able to cause.
    #[cold]
    #[track_caller]
    pub fn internal(message: impl Into<String>) -> SqlError {
        SqlError::new(states::INTERNAL_ERROR, message)
    }

    /// Something the server does not do.
    #[cold]
    #[track_caller]
    pub fn unsupported(message: impl Into<String>) -> SqlError {
        SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
    }

    field!(/// Sets the detail.
        detail);
    field!(/// Sets the hint.
        hint);
    field!(/// Sets the schema.
        schema);
    field!(/// Sets the table.
        table);
    field!(/// Sets the column.
        column);
    field!(/// Sets the type.
        data_type);
    field!(/// Sets the constraint.
        constraint);

    /// Sets the character of the statement from the byte offset of a node (-1: unknown), if it has none yet.
    #[must_use]
    pub fn at(mut self, text: &str, location: i32) -> Self {
        if self.fields.position.is_none()
            && let Ok(offset) = usize::try_from(location)
        {
            let chars = text.char_indices().take_while(|(i, _)| *i < offset).count();
            self.fields.position = u32::try_from(chars + 1).ok();
        }
        self
    }

    /// The detail that goes to the log, with what the client is not told: `errdetail_log`.
    pub fn log_detail(&self) -> Option<String> {
        let running = self.fields.running.iter().map(|(n, text)| format!("Process {n}: {text}"));
        let lines: Vec<String> = self.fields.detail.iter().cloned().chain(running).collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Adds a line to the context.
    #[must_use]
    pub fn within(mut self, line: impl Into<String>) -> Self {
        self.fields.context.push(line.into());
        self
    }
}

impl fmt::Debug for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} {:?}: {}", self.severity, self.code, self.message)?;
        if *self.fields != ErrorFields::default() {
            write!(f, " {:?}", self.fields)?;
        }
        Ok(())
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SqlError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_severities_go_from_debug5_to_fatal() {
        let debug = (1..=5).rev().map(Severity::Debug);
        let rest = [Severity::Log, Severity::Info, Severity::Notice, Severity::Warning];
        let all: Vec<_> = debug.chain(rest).chain([Severity::Error, Severity::Fatal]).collect();
        assert!(all.is_sorted_by(|a, b| a < b));
    }

    #[test]
    fn a_message_knows_where_it_was_made_and_keeps_it() {
        let line = line!() + 1;
        let all = [SqlError::internal("x"), SqlError::unsupported("x"), SqlError::notice("x")];
        for made in all {
            let again = SqlError { severity: Severity::Fatal, ..made }.hint("h").within("f");
            assert_eq!(again.fields.place.file_and_line(), Some(("error.rs", line)));
        }
        let there = Place::There("a.rs".to_owned(), 7);
        assert_eq!(there.file_and_line(), Some(("a.rs", 7)));
        assert_eq!(Place::default().file_and_line(), None);
    }

    #[test]
    fn where_it_was_made_does_not_tell_two_messages_apart_nor_makes_them_bigger() {
        let (one, other) = (SqlError::internal("x"), SqlError::internal("x"));
        assert_eq!(one, other);
        assert_eq!(format!("{one:?}"), "Error XX000: x");
        assert_eq!(size_of::<SqlError>(), size_of::<(String, Box<ErrorFields>, u64)>());
        assert_eq!(size_of::<SqlResult<()>>(), size_of::<SqlError>());
    }

    #[test]
    fn the_log_has_what_each_session_was_running_after_the_detail() {
        let mut e = SqlError::internal("x");
        assert_eq!(e.log_detail(), None);
        e = e.detail("why");
        assert_eq!(e.log_detail().as_deref(), Some("why"));
        e.fields.running = vec![(7, "select 1".into()), (9, "commit".into())];
        assert_eq!(e.log_detail().as_deref(), Some("why\nProcess 7: select 1\nProcess 9: commit"));
    }

    #[test]
    fn a_class_matches_its_codes() {
        assert!(states::DIVISION_BY_ZERO.matches(states::DATA_EXCEPTION));
        assert!(!states::DIVISION_BY_ZERO.matches(states::SYNTAX_ERROR));
    }

    #[test]
    fn the_position_counts_characters_and_is_set_once() {
        let e = SqlError::new(states::SYNTAX_ERROR, "x").at("año b", 5);
        assert_eq!(e.fields.position, Some(5));
        assert_eq!(e.at("año b", 0).fields.position, Some(5));
        assert_eq!(SqlError::internal("x").at("a", -1).fields.position, None);
    }
}
