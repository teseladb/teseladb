// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: See the NOTICE file distributed with this work for additional information regarding copyright ownership
// SPDX-FileContributor: Licensed to the Apache Software Foundation (ASF) under one or more contributor license agreements

//! There are two types of errors that can be raised:
//!
//! 1. Expected errors – These indicate invalid operations performed by the caller,
//!    such as attempting to open a non-existent file. Different categories exist to
//!    distinguish their sources (e.g., [`SqlError::ArrowError`],
//!    [`SqlError::IoError`], etc.).
//!
//! 2. Unexpected errors – Represented by [`SqlError::Internal`], these
//!    indicate that an internal invariant has been broken, suggesting a potential
//!    bug in the system.
//!
//! There are several convenient macros for throwing errors. For example, use
//! `exec_err!` for expected errors.
//! For invariant checks, you can use `assert_or_internal_err!`,
//! `assert_eq_or_internal_err!`, `assert_ne_or_internal_err!` for easier assertions.
//! On the performance-critical path, use `debug_assert!` instead to reduce overhead.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::error::Error;
use std::fmt::{Display, Formatter};
use std::io;
use std::rc::Rc;
use std::result;

use crate::common::utils::quote_identifier;
use crate::common::utils::strsim::{levenshtein_with_buffer, normalized_levenshtein};
use crate::common::{Column, DFSchema, Diagnostic, TableReference};
use teseladb_columns::error::ArrowError;
use teseladb_sqlparse::parser::ParserError;

/// Result type for operations that could result in an [SqlError]
pub type Result<T, E = SqlError> = result::Result<T, E>;

/// Result type for operations that could result in an [SqlError] and needs to be shared (wrapped into `Rc`).
pub type SharedResult<T> = result::Result<T, Rc<SqlError>>;

/// Error type for generic operations that could result in SqlError::External
pub type GenericError = Box<dyn Error>;

/// The error of a statement, by the step that failed.
#[derive(Debug)]
pub enum SqlError {
    /// Error returned by arrow.
    ///
    /// 2nd argument is for optional backtrace
    ArrowError(Box<ArrowError>, Option<String>),
    /// Error when an I/O operation fails
    IoError(io::Error),
    /// Error when SQL is syntactically incorrect.
    ///
    /// 2nd argument is for optional backtrace
    SQL(Box<ParserError>, Option<String>),
    /// Error when a feature is not yet implemented.
    ///
    /// These errors are sometimes returned for features that are still in
    /// development and are not entirely complete. Often, these errors are
    /// tracked in our issue tracker.
    NotImplemented(String),
    /// Error due to bugs
    ///
    /// This error should not happen in normal usage. It results from something that wasn't
    /// expected/anticipated by the implementation and that is most likely a bug (the error message
    /// even encourages users to open a bug report). A user should not be able to trigger internal
    /// errors under normal circumstances by feeding in malformed queries, bad data, etc.
    ///
    /// Note that I/O errors (or any error that happens due to external systems)
    /// do NOT fall under this category. See other variants such as
    /// [`Self::IoError`] and [`Self::External`].
    ///
    /// Has internal invariants that the compiler is not always able to check. This error is raised
    /// when one of those invariants does not hold for some reason.
    Internal(String),
    /// Error during planning of the query.
    ///
    /// This error happens when the user provides a bad query or plan, for
    /// example the user attempts to call a function that doesn't exist, or if
    /// the types of a function call are not supported.
    Plan(String),
    /// Error for invalid or unsupported configuration options.
    Configuration(String),
    /// Error when there is a problem with the query related to schema.
    ///
    /// This error can be returned in cases such as when schema inference is not
    /// possible and when column names are not unique.
    ///
    /// 2nd argument is for optional backtrace
    /// Boxing the optional backtrace to prevent <https://rust-lang.github.io/rust-clippy/master/index.html#/result_large_err>
    SchemaError(Box<SchemaError>, Box<Option<String>>),
    /// Error during execution of the query.
    ///
    /// This error is returned when an error happens during execution due to a
    /// malformed input. For example, the user passed malformed arguments to a
    /// SQL method, opened a CSV file that is broken, or tried to divide an
    /// integer by zero.
    Execution(String),
    /// Error when resources (such as memory of scratch disk space) are exhausted.
    ///
    /// This error is thrown when a consumer cannot acquire additional memory
    /// or other resources needed to execute the query from the Memory Manager.
    ResourcesExhausted(String),
    /// An error of another library, kept whole.
    External(GenericError),
    /// Error with additional context
    Context(String, Box<SqlError>),
    /// Errors from either mapping LogicalPlans to/from Substrait plans
    /// or serializing/deserializing protobytes to Substrait plans
    Substrait(String),
    /// Error wrapped together with additional contextual information intended
    /// for end users, to help them understand what went wrong by providing
    /// human-readable messages, and locations in the source query that relate
    /// to the error in some way.
    Diagnostic(Box<Diagnostic>, Box<SqlError>),
    /// A collection of one or more [`SqlError`]. The end result is that the user can see errors
    /// about all `SelectItem`, instead of just the first one.
    Collection(Vec<SqlError>),
    /// A [`SqlError`] which shares an underlying [`SqlError`].
    ///
    /// This is useful when the same underlying [`SqlError`] is passed
    /// to multiple receivers. For example, when the source of a repartition
    /// errors and the error is propagated to multiple consumers.
    Shared(Rc<SqlError>),
    /// An error that originated during a foreign function interface call.
    /// Transferring errors across the FFI boundary is difficult, so the original
    /// error will be converted to a string.
    Ffi(String),
}

/// Adds a text of context to the error of a result.
#[macro_export]
macro_rules! context {
    ($desc:expr, $err:expr) => {
        $err.context(format!("{} at {}:{}", $desc, file!(), line!()))
    };
}

/// Schema-related errors
#[derive(Debug)]
pub enum SchemaError {
    /// Schema contains a (possibly) qualified and unqualified field with same unqualified name
    AmbiguousReference {
        /// The column whose name is in more than one place.
        field: Box<Column>,
    },
    /// Schema contains duplicate qualified field name
    DuplicateQualifiedField {
        /// The table the field is in.
        qualifier: Box<TableReference>,
        /// The name that is there twice.
        name: String,
    },
    /// Schema contains duplicate unqualified field name
    DuplicateUnqualifiedField {
        /// The name that is there twice.
        name: String,
    },
    /// No field with this name
    FieldNotFound {
        /// The column that was asked for.
        field: Box<Column>,
        /// The columns there are.
        valid_fields: Vec<Column>,
    },
}

fn case_insensitive_field_match<'a>(
    field: &Column,
    valid_fields: &'a [Column],
) -> Option<&'a Column> {
    let field_name = field.name();
    let field_flat_name = field.flat_name();
    let field_name_lower = field_name.to_lowercase();
    let field_flat_name_lower = field_flat_name.to_lowercase();

    valid_fields.iter().find(|valid_field| {
        let valid_field_name = valid_field.name();
        let valid_field_flat_name = valid_field.flat_name();
        let valid_field_name_lower = valid_field_name.to_lowercase();
        let valid_field_flat_name_lower = valid_field_flat_name.to_lowercase();

        let name_differs_only_by_case =
            field_name_lower == valid_field_name_lower && field_name != valid_field_name;
        let flat_name_differs_only_by_case = field_flat_name_lower == valid_field_flat_name_lower
            && field_flat_name != valid_field_flat_name;

        name_differs_only_by_case || flat_name_differs_only_by_case
    })
}

/// Find the most similar field name based on edit distance.
/// Returns `None` if all candidate edit distances are too far away.
fn closest_valid_field<'a>(field: &Column, valid_fields: &'a [Column]) -> Option<&'a Column> {
    // Find the most similar valid field name.
    let target_names = [field.name().to_lowercase(), field.flat_name().to_lowercase()];

    let mut best_match: Option<(usize, usize, usize, &Column)> = None;
    let mut cache = Vec::new();
    for (index, valid_field) in valid_fields.iter().enumerate() {
        let valid_names =
            [valid_field.name().to_lowercase(), valid_field.flat_name().to_lowercase()];
        for target in &target_names {
            for valid_name in &valid_names {
                let distance = levenshtein_with_buffer(target, valid_name, &mut cache);
                let max_len = target.chars().count().max(valid_name.chars().count());
                // If there are no shared characters, or we would have to edit
                // more than half of the longer name, don't suggest a potential match.
                if max_len == 0 || distance * 2 > max_len {
                    continue;
                }

                let should_replace =
                    best_match.is_none_or(|(best_distance, best_max_len, best_index, _)| {
                        distance < best_distance
                            || distance == best_distance
                                && (max_len > best_max_len
                                    || max_len == best_max_len && index < best_index)
                    });
                if should_replace {
                    best_match = Some((distance, max_len, index, valid_field));
                }
            }
        }
    }

    best_match.map(|(_, _, _, valid_field)| valid_field)
}

/// Maximum number of field names listed in a [`SchemaError::FieldNotFound`]
/// message. Schemas with hundreds or thousands of columns are ordinary in
/// analytics workloads, and listing all of them produced error messages
/// thousands of characters long that pushed the actual error off screen.
const MAX_LISTED_VALID_FIELDS: usize = 20;

impl Display for SchemaError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FieldNotFound { field, valid_fields } => {
                let closest_field = closest_valid_field(field, valid_fields);
                let case_sensitive_match = case_insensitive_field_match(field, valid_fields);

                write!(f, "No field named {}", field.quoted_flat_name())?;
                if let Some(matched) = closest_field {
                    write!(f, ". Did you mean '{}'?", matched.quoted_flat_name())?;
                } else {
                    write!(f, ".")?;
                }

                if let Some(case_sensitive_match) = case_sensitive_match {
                    write!(
                        f,
                        "\nColumn names are case sensitive: the {} column is written with another case.",
                        case_sensitive_match.quoted_flat_name()
                    )?;
                }

                if !valid_fields.is_empty() {
                    // Wide schemas are common, and listing every field turns a
                    // one-line mistake into a screenful of output. The "Did you
                    // mean" hint above is the actionable part; the list is just
                    // context, so cap it.
                    let listed = valid_fields
                        .iter()
                        .take(MAX_LISTED_VALID_FIELDS)
                        .map(|field| field.quoted_flat_name())
                        .collect::<Vec<String>>()
                        .join(", ");
                    match valid_fields.len().saturating_sub(MAX_LISTED_VALID_FIELDS) {
                        0 => write!(f, "\nValid fields are {listed}."),
                        remaining => write!(
                            f,
                            "\nValid fields are {listed} and {remaining} other{}.",
                            if remaining == 1 { "" } else { "s" }
                        ),
                    }
                } else {
                    Ok(())
                }
            }
            Self::DuplicateQualifiedField { qualifier, name } => {
                write!(
                    f,
                    "Schema contains duplicate qualified field name {}.{}",
                    qualifier.to_quoted_string(),
                    quote_identifier(name)
                )
            }
            Self::DuplicateUnqualifiedField { name } => {
                write!(
                    f,
                    "Schema contains duplicate unqualified field name {}",
                    quote_identifier(name)
                )
            }
            Self::AmbiguousReference { field } => {
                if field.relation.is_some() {
                    write!(
                        f,
                        "Schema contains qualified field name {} and unqualified field name {} which would be ambiguous",
                        field.quoted_flat_name(),
                        quote_identifier(&field.name)
                    )
                } else {
                    write!(
                        f,
                        "Ambiguous reference to unqualified field {}",
                        field.quoted_flat_name()
                    )
                }
            }
        }
    }
}

impl Error for SchemaError {}

impl From<std::fmt::Error> for SqlError {
    fn from(_e: std::fmt::Error) -> Self {
        SqlError::Execution("Fail to format".to_string())
    }
}

impl From<io::Error> for SqlError {
    fn from(e: io::Error) -> Self {
        SqlError::IoError(e)
    }
}

impl From<ArrowError> for SqlError {
    fn from(e: ArrowError) -> Self {
        SqlError::ArrowError(Box::new(e), Some(SqlError::get_back_trace()))
    }
}

impl From<SqlError> for ArrowError {
    fn from(e: SqlError) -> Self {
        match e {
            SqlError::ArrowError(e, _) => *e,
            SqlError::External(e) => ArrowError::ExternalError(e),
            other => ArrowError::ExternalError(Box::new(other)),
        }
    }
}

impl From<&Rc<SqlError>> for SqlError {
    fn from(e: &Rc<SqlError>) -> Self {
        if let SqlError::Shared(e_inner) = e.as_ref() {
            // don't re-wrap
            SqlError::Shared(Rc::clone(e_inner))
        } else {
            SqlError::Shared(Rc::clone(e))
        }
    }
}

impl From<ParserError> for SqlError {
    fn from(e: ParserError) -> Self {
        SqlError::SQL(Box::new(e), None)
    }
}

impl From<GenericError> for SqlError {
    fn from(err: GenericError) -> Self {
        // If the error is already a SqlError, not wrapping it.
        match err.downcast::<SqlError>() {
            Ok(e) => *e,
            Err(err) => SqlError::External(err),
        }
    }
}

impl Display for SqlError {
    fn fmt(&self, f: &mut Formatter) -> std::fmt::Result {
        let error_prefix = self.error_prefix();
        let message = self.message();
        write!(f, "{error_prefix}{message}")
    }
}

impl Error for SqlError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            SqlError::ArrowError(e, _) => Some(e.as_ref()),
            SqlError::IoError(e) => Some(e),
            SqlError::SQL(e, _) => Some(e.as_ref()),
            SqlError::NotImplemented(_) => None,
            SqlError::Internal(_) => None,
            SqlError::Configuration(_) => None,
            SqlError::Plan(_) => None,
            SqlError::SchemaError(e, _) => Some(e.as_ref()),
            SqlError::Execution(_) => None,
            SqlError::ResourcesExhausted(_) => None,
            SqlError::External(e) => Some(e.as_ref()),
            SqlError::Context(_, e) => Some(e.as_ref()),
            SqlError::Substrait(_) => None,
            SqlError::Diagnostic(_, e) => Some(e.as_ref()),
            // Can't really make a Collection fit into the mold of "an error has
            // at most one source", but returning the first one is probably good
            // idea. Especially since `SqlError::Collection` is mostly
            // meant for consumption by the end user, so shouldn't interfere
            // with programmatic usage too much. Plus, having 1 or 5 errors
            // doesn't really change the fact that the query is invalid and
            // can't be executed.
            SqlError::Collection(errs) => errs.first().map(|e| e as &dyn Error),
            SqlError::Shared(e) => Some(e.as_ref()),
            SqlError::Ffi(_) => None,
        }
    }
}

impl SqlError {
    /// The separator between the error message and the backtrace
    pub const BACK_TRACE_SEP: &'static str = "\n\nbacktrace: ";

    /// Get deepest underlying [`SqlError`]
    ///
    /// [`SqlError`]s sometimes form a chain, such as `SqlError::ArrowError()` in order to conform
    /// to the correct error signature. Thus sometimes there is a chain several layers deep that can obscure the
    /// original error. This function finds the lowest level SqlError possible.
    ///
    /// For example,  `find_root` will return`SqlError::ResourceExhausted` given the input
    /// ```text
    /// SqlError::ArrowError
    ///   ArrowError::External
    ///    Box(SqlError::Context)
    ///      SqlError::ResourceExhausted
    /// ```
    ///
    /// This may be the same as `self`.
    pub fn find_root(&self) -> &Self {
        // Note: This is a non-recursive algorithm so we do not run
        // out of stack space, even for long error chains.

        let mut last_sql_error = self;
        let mut root_error: &dyn Error = self;
        while let Some(source) = root_error.source() {
            // walk the next level
            root_error = source;
            if let Some(e) = root_error.downcast_ref::<SqlError>() {
                last_sql_error = e;
            }
        }
        // return last checkpoint (which may be the original error)
        last_sql_error
    }

    /// wraps self in Self::Context with a description
    pub fn context(self, description: impl Into<String>) -> Self {
        Self::Context(description.into(), Box::new(self))
    }

    /// Strips backtrace out of the error message
    /// If backtrace enabled then error has a format "message" [`Self::BACK_TRACE_SEP`] "backtrace"
    /// The method strips the backtrace and outputs "message"
    pub fn strip_backtrace(&self) -> String {
        (*self
            .to_string()
            .split(Self::BACK_TRACE_SEP)
            .collect::<Vec<&str>>()
            .first()
            .unwrap_or(&""))
        .to_string()
    }

    /// Example:
    /// cargo build --features 'backtrace'
    /// RUST_BACKTRACE=1 ./app
    #[inline(always)]
    pub fn get_back_trace() -> String {
        "".to_owned()
    }

    /// Return a [`SqlErrorBuilder`] to build a [`SqlError`]
    pub fn builder() -> SqlErrorBuilder {
        SqlErrorBuilder::default()
    }

    fn error_prefix(&self) -> &'static str {
        match self {
            SqlError::ArrowError(_, _) => "Arrow error: ",
            SqlError::IoError(_) => "IO error: ",
            SqlError::SQL(_, _) => "SQL error: ",
            SqlError::NotImplemented(_) => "This feature is not implemented: ",
            SqlError::Internal(_) => "Internal error: ",
            SqlError::Plan(_) => "Error during planning: ",
            SqlError::Configuration(_) => "Invalid or Unsupported Configuration: ",
            SqlError::SchemaError(_, _) => "Schema error: ",
            SqlError::Execution(_) => "Execution error: ",
            SqlError::ResourcesExhausted(_) => "Resources exhausted: ",
            SqlError::External(_) => "External error: ",
            SqlError::Context(_, _) => "",
            SqlError::Substrait(_) => "Substrait error: ",
            SqlError::Diagnostic(_, _) => "",
            SqlError::Collection(errs) => errs
                .first()
                .expect(
                    "cannot construct SqlError::Collection with 0 errors, but got one such case",
                )
                .error_prefix(),
            SqlError::Shared(_) => "",
            SqlError::Ffi(_) => "FFI error: ",
        }
    }

    /// The text of the error, without the name of its kind.
    pub fn message(&self) -> Cow<'_, str> {
        match *self {
            SqlError::ArrowError(ref desc, ref backtrace) => {
                let backtrace = backtrace.clone().unwrap_or_else(|| "".to_owned());
                Cow::Owned(format!("{desc}{backtrace}"))
            }
            SqlError::IoError(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::SQL(ref desc, ref backtrace) => {
                let backtrace: String = backtrace.clone().unwrap_or_else(|| "".to_owned());
                Cow::Owned(format!("{desc:?}{backtrace}"))
            }
            SqlError::Configuration(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::NotImplemented(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::Internal(ref desc) => Cow::Owned(format!(
                "{desc}.\nThis is a defect of the server, not of the statement."
            )),
            SqlError::Plan(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::SchemaError(ref desc, ref backtrace) => {
                let backtrace: &str = &backtrace.as_ref().clone().unwrap_or_else(|| "".to_owned());
                Cow::Owned(format!("{desc}{backtrace}"))
            }
            SqlError::Execution(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::ResourcesExhausted(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::External(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::Context(ref desc, ref err) => {
                Cow::Owned(format!("{desc}\ncaused by\n{}", *err))
            }
            SqlError::Substrait(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::Diagnostic(_, ref err) => Cow::Owned(err.to_string()),
            // Returning the message of the first error is probably fine enough,
            // and makes `SqlError::Collection` a transparent wrapped,
            // unless the end user explicitly calls `SqlError::iter`.
            SqlError::Collection(ref errs) => {
                errs.first().expect("cannot construct SqlError::Collection with 0 errors").message()
            }
            SqlError::Shared(ref desc) => Cow::Owned(desc.to_string()),
            SqlError::Ffi(ref desc) => Cow::Owned(desc.to_string()),
        }
    }

    /// Wraps the error with contextual information intended for end users
    pub fn with_diagnostic(self, diagnostic: Diagnostic) -> Self {
        Self::Diagnostic(Box::new(diagnostic), Box::new(self))
    }

    /// Gets the [`Diagnostic`] associated with the error, if any. If there is
    /// more than one, only the outermost [`Diagnostic`] is returned.
    pub fn diagnostic(&self) -> Option<&Diagnostic> {
        struct DiagnosticsIterator<'a> {
            head: &'a SqlError,
        }

        impl<'a> Iterator for DiagnosticsIterator<'a> {
            type Item = &'a Diagnostic;

            fn next(&mut self) -> Option<Self::Item> {
                loop {
                    if let SqlError::Diagnostic(diagnostics, source) = self.head {
                        self.head = source.as_ref();
                        return Some(diagnostics);
                    }

                    {
                        let source = self
                            .head
                            .source()
                            .and_then(|source| source.downcast_ref::<SqlError>())?;
                        self.head = source;
                    }
                }
            }
        }

        DiagnosticsIterator { head: self }.next()
    }

    /// Return an iterator over this [`SqlError`] and any other
    /// [`SqlError`]s in a [`SqlError::Collection`].
    ///
    /// This method returns an iterator over all the errors in the collection.
    ///
    /// For this to work, the top-level error must be a
    /// `SqlError::Collection`, not something that contains it.
    pub fn iter(&self) -> impl Iterator<Item = &SqlError> {
        struct ErrorIterator<'a> {
            queue: VecDeque<&'a SqlError>,
        }

        impl<'a> Iterator for ErrorIterator<'a> {
            type Item = &'a SqlError;

            fn next(&mut self) -> Option<Self::Item> {
                loop {
                    let popped = self.queue.pop_front()?;
                    match popped {
                        SqlError::Collection(errs) => self.queue.extend(errs),
                        _ => return Some(popped),
                    }
                }
            }
        }

        let mut queue = VecDeque::new();
        queue.push_back(self);
        ErrorIterator { queue }
    }
}

/// A builder for [`SqlError`]
///
/// This builder can be used to collect multiple errors and return them as a
/// [`SqlError::Collection`].
///
/// # Example: no errors
/// ```
/// # use teseladb_sqlplan::common::SqlError;
/// let mut builder = SqlError::builder();
/// // ok_or returns the value if no errors have been added
/// assert_eq!(builder.error_or(42).unwrap(), 42);
/// ```
///
/// # Example: with errors
/// ```
/// # use teseladb_sqltest::assert_contains;
/// # use teseladb_sqlplan::common::SqlError;
/// let mut builder = SqlError::builder();
/// builder.add_error(SqlError::Internal("foo".to_owned()));
/// // ok_or returns the value if no errors have been added
/// assert_contains!(
///     builder.error_or(42).unwrap_err().to_string(),
///     "Internal error: foo"
/// );
/// ```
#[derive(Debug, Default)]
pub struct SqlErrorBuilder(Vec<SqlError>);

impl SqlErrorBuilder {
    /// Create a new [`SqlErrorBuilder`]
    pub fn new() -> Self {
        Default::default()
    }

    /// Add an error to the in progress list
    ///
    /// # Example
    /// ```
    /// # use teseladb_sqltest::assert_contains;
    /// # use teseladb_sqlplan::common::SqlError;
    /// let mut builder = SqlError::builder();
    /// builder.add_error(SqlError::Internal("foo".to_owned()));
    /// assert_contains!(
    ///     builder.error_or(42).unwrap_err().to_string(),
    ///     "Internal error: foo"
    /// );
    /// ```
    pub fn add_error(&mut self, error: SqlError) {
        self.0.push(error);
    }

    /// Add an error to the in progress list, returning the builder
    ///
    /// # Example
    /// ```
    /// # use teseladb_sqltest::assert_contains;
    /// # use teseladb_sqlplan::common::SqlError;
    /// let builder = SqlError::builder()
    ///     .with_error(SqlError::Internal("foo".to_owned()));
    /// assert_contains!(
    ///     builder.error_or(42).unwrap_err().to_string(),
    ///     "Internal error: foo"
    /// );
    /// ```
    pub fn with_error(mut self, error: SqlError) -> Self {
        self.0.push(error);
        self
    }

    /// Returns `Ok(ok)` if no errors were added to the builder,
    /// otherwise returns a `Result::Err`
    pub fn error_or<T>(self, ok: T) -> Result<T, SqlError> {
        match self.0.len() {
            0 => Ok(ok),
            1 => Err(self.0.into_iter().next().expect("length matched 1")),
            _ => Err(SqlError::Collection(self.0)),
        }
    }
}

/// Unwrap an `Option` if possible. Otherwise return an `SqlError::Internal`. In normal usage the
/// unwrap should always succeed.
///
/// Example: `let values = unwrap_or_internal_err!(values)`
#[macro_export]
macro_rules! unwrap_or_internal_err {
    ($Value: ident) => {
        $Value.ok_or_else(|| {
            $crate::common::error::_internal_error!("{} should not be None", stringify!($Value))
        })?
    };
}

/// Assert a condition, returning `SqlError::Internal` on failure.
///
/// # Examples
///
/// ```text
/// assert_or_internal_err!(predicate);
/// assert_or_internal_err!(predicate, "human readable message");
/// assert_or_internal_err!(predicate, format!("details: {}", value));
/// ```
#[macro_export]
macro_rules! assert_or_internal_err {
    ($cond:expr) => {
        if !$cond {
            return Err($crate::common::error::_internal_error!(
                "Assertion failed: {}",
                stringify!($cond)
            ));
        }
    };
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            return Err($crate::common::error::_internal_error!(
                "Assertion failed: {}: {}",
                stringify!($cond),
                format!($($arg)+)
            ));
        }
    };
}

/// Assert equality, returning `SqlError::Internal` on failure.
///
/// # Examples
///
/// ```text
/// assert_eq_or_internal_err!(actual, expected);
/// assert_eq_or_internal_err!(left_expr, right_expr, "values must match");
/// assert_eq_or_internal_err!(lhs, rhs, "metadata: {}", extra);
/// ```
#[macro_export]
macro_rules! assert_eq_or_internal_err {
    ($left:expr, $right:expr $(,)?) => {{
        let left_val = &$left;
        let right_val = &$right;
        if left_val != right_val {
            return Err($crate::common::error::_internal_error!(
                "Assertion failed: {} == {} (left: {:?}, right: {:?})",
                stringify!($left),
                stringify!($right),
                left_val,
                right_val
            ));
        }
    }};
    ($left:expr, $right:expr, $($arg:tt)+) => {{
        let left_val = &$left;
        let right_val = &$right;
        if left_val != right_val {
            return Err($crate::common::error::_internal_error!(
                "Assertion failed: {} == {} (left: {:?}, right: {:?}): {}",
                stringify!($left),
                stringify!($right),
                left_val,
                right_val,
                format!($($arg)+)
            ));
        }
    }};
}

/// Assert inequality, returning `SqlError::Internal` on failure.
///
/// # Examples
///
/// ```text
/// assert_ne_or_internal_err!(left, right);
/// assert_ne_or_internal_err!(lhs_expr, rhs_expr, "values must differ");
/// assert_ne_or_internal_err!(a, b, "context {}", info);
/// ```
#[macro_export]
macro_rules! assert_ne_or_internal_err {
    ($left:expr, $right:expr $(,)?) => {{
        let left_val = &$left;
        let right_val = &$right;
        if left_val == right_val {
            return Err($crate::common::error::_internal_error!(
                "Assertion failed: {} != {} (left: {:?}, right: {:?})",
                stringify!($left),
                stringify!($right),
                left_val,
                right_val
            ));
        }
    }};
    ($left:expr, $right:expr, $($arg:tt)+) => {{
        let left_val = &$left;
        let right_val = &$right;
        if left_val == right_val {
            return Err($crate::common::error::_internal_error!(
                "Assertion failed: {} != {} (left: {:?}, right: {:?}): {}",
                stringify!($left),
                stringify!($right),
                left_val,
                right_val,
                format!($($arg)+)
            ));
        }
    }};
}

/// Add a macros for concise  SqlError::* errors declaration
/// supports placeholders the same way as `format!`
/// Examples:
///     plan_err!("Error")
///     plan_err!("Error {}", val)
///     plan_err!("Error {:?}", val)
///     plan_err!("Error {val}")
///     plan_err!("Error {val:?}")
///
/// `NAME_ERR` -  macro name for wrapping Err(SqlError::*)
/// `PREFIXED_NAME_ERR` - underscore-prefixed alias for NAME_ERR (e.g., _plan_err)
/// (Needed to avoid compiler error when using macro in the same crate: `macros from the current crate cannot be referred to by absolute paths`)
/// `NAME_DF_ERR` -  macro name for wrapping SqlError::*. Needed to keep backtrace opportunity
/// in construction where SqlError::* used directly, like `map_err`, `ok_or_else`, etc
/// `PREFIXED_NAME_DF_ERR` - underscore-prefixed alias for NAME_DF_ERR (e.g., _plan_error).
/// (Needed to avoid compiler error when using macro in the same crate: `macros from the current crate cannot be referred to by absolute paths`)
macro_rules! make_error {
    ($NAME_ERR:ident, $PREFIXED_NAME_ERR:ident, $NAME_DF_ERR:ident, $PREFIXED_NAME_DF_ERR:ident, $ERR:ident) => {
        make_error!(@inner ($), $NAME_ERR, $PREFIXED_NAME_ERR, $NAME_DF_ERR, $PREFIXED_NAME_DF_ERR, $ERR);
    };
    (@inner ($d:tt), $NAME_ERR:ident, $PREFIXED_NAME_ERR:ident, $NAME_DF_ERR:ident, $PREFIXED_NAME_DF_ERR:ident, $ERR:ident) => {
        /// Macro wraps `$ERR` to add backtrace feature
        #[macro_export]
        macro_rules! $NAME_DF_ERR {
            ($d($d args:expr),* $d(; diagnostic = $d DIAG:expr)?) => {{
                let err = $crate::common::SqlError::$ERR(
                    ::std::format!(
                        "{}{}",
                        ::std::format!($d($d args),*),
                        $crate::common::SqlError::get_back_trace(),
                    ).into()
                );
                $d (
                    let err = err.with_diagnostic($d DIAG);
                )?
                err
            }}
        }

        /// Macro wraps Err(`$ERR`) to add backtrace feature
        #[macro_export]
        macro_rules! $NAME_ERR {
            ($d($d args:expr),* $d(; diagnostic = $d DIAG:expr)?) => {{
                let err = $crate::common::$PREFIXED_NAME_DF_ERR!($d($d args),*);
                $d (
                    let err = err.with_diagnostic($d DIAG);
                )?
                Err(err)
            }}
        }

        #[doc(hidden)]
        pub use $NAME_ERR as $PREFIXED_NAME_ERR;
        #[doc(hidden)]
        pub use $NAME_DF_ERR as $PREFIXED_NAME_DF_ERR;
    };
}

// Exposes a macro to create `SqlError::Plan` with optional backtrace
make_error!(plan_err, _plan_err, plan_error, _plan_error, Plan);

// Exposes a macro to create `SqlError::Internal` with optional backtrace
make_error!(internal_err, _internal_err, internal_error, _internal_error, Internal);

// Exposes a macro to create `SqlError::NotImplemented` with optional backtrace
make_error!(not_impl_err, _not_impl_err, not_impl_error, _not_impl_error, NotImplemented);

// Exposes a macro to create `SqlError::Execution` with optional backtrace
make_error!(exec_err, _exec_err, exec_error, _exec_error, Execution);

// Exposes a macro to create `SqlError::Configuration` with optional backtrace
make_error!(config_err, _config_err, config_error, _config_error, Configuration);

// Exposes a macro to create `SqlError::Substrait` with optional backtrace
make_error!(substrait_err, _substrait_err, substrait_error, _substrait_error, Substrait);

// Exposes a macro to create `SqlError::ResourcesExhausted` with optional backtrace
make_error!(resources_err, _resources_err, resources_error, _resources_error, ResourcesExhausted);

// Exposes a macro to create `SqlError::Ffi` with optional backtrace
make_error!(ffi_err, _ffi_err, ffi_error, _ffi_error, Ffi);

// Exposes a macro to create `SqlError::SQL` with optional backtrace
/// An error of the syntax of a statement.
#[macro_export]
macro_rules! sql_error {
    ($ERR:expr $(; diagnostic = $DIAG:expr)?) => {{
        let err = $crate::common::SqlError::SQL(Box::new($ERR), Some($crate::common::SqlError::get_back_trace()));
        $(
            let err = err.with_diagnostic($DIAG);
        )?
        err
    }};
}

// Exposes a macro to create `Err(SqlError::SQL)` with optional backtrace
/// A result that is an error of the syntax of a statement.
#[macro_export]
macro_rules! sql_err {
    ($ERR:expr $(; diagnostic = $DIAG:expr)?) => {{
        let err = $crate::sql_error!($ERR);
        $(
            let err = err.with_diagnostic($DIAG);
        )?
        Err(err)
    }};
}

// Exposes a macro to create `SqlError::ArrowError` with optional backtrace
/// An error of the columns.
#[macro_export]
macro_rules! arrow_error {
    ($ERR:expr $(; diagnostic = $DIAG:expr)?) => {{
        let err = $crate::common::SqlError::ArrowError(Box::new($ERR), Some($crate::common::SqlError::get_back_trace()));
        $(
            let err = err.with_diagnostic($DIAG);
        )?
        err
    }};
}

// Exposes a macro to create `Err(SqlError::ArrowError)` with optional backtrace
/// A result that is an error of the columns.
#[macro_export]
macro_rules! arrow_err {
    ($ERR:expr $(; diagnostic = $DIAG:expr)?) => {
    {
        let err = $crate::arrow_error!($ERR);
        $(
            let err = err.with_diagnostic($DIAG);
        )?
        Err(err)
    }};
}

// Exposes a macro to create `SqlError::SchemaError` with optional backtrace
/// An error of a schema.
#[macro_export]
macro_rules! schema_error {
    ($ERR:expr $(; diagnostic = $DIAG:expr)?) => {{
        let err = $crate::common::SqlError::SchemaError(
            Box::new($ERR),
            Box::new(Some($crate::common::SqlError::get_back_trace())),
        );
        $(
            let err = err.with_diagnostic($DIAG);
        )?
        err
    }};
}

// Exposes a macro to create `Err(SqlError::SchemaError)` with optional backtrace
/// A result that is an error of a schema.
#[macro_export]
macro_rules! schema_err {
    ($ERR:expr $(; diagnostic = $DIAG:expr)?) => {{
        let err = $crate::common::SqlError::SchemaError(
            Box::new($ERR),
            Box::new(Some($crate::common::SqlError::get_back_trace())),
        );
        $(
            let err = err.with_diagnostic($DIAG);
        )?
        Err(err)
    }
    };
}

// To avoid compiler error when using macro in the same crate:
// macros from the current crate cannot be referred to by absolute paths
pub use schema_err as _schema_err;

/// The error of a field that no schema has, with the fields there are.
pub fn field_not_found<R: Into<TableReference>>(
    qualifier: Option<R>,
    name: &str,
    schema: &DFSchema,
) -> SqlError {
    schema_error!(SchemaError::FieldNotFound {
        field: Box::new(Column::new(qualifier, name)),
        valid_fields: schema.columns().to_vec(),
    })
}

/// Convenience wrapper over [`field_not_found`] for when there is no qualifier
pub fn unqualified_field_not_found(name: &str, schema: &DFSchema) -> SqlError {
    schema_error!(SchemaError::FieldNotFound {
        field: Box::new(Column::new_unqualified(name)),
        valid_fields: schema.columns().to_vec(),
    })
}

/// Adds to a diagnostic the columns the name may have meant.
pub fn add_possible_columns_to_diag(
    diagnostic: &mut Diagnostic,
    field: &Column,
    valid_fields: &[Column],
) {
    let field_names: Vec<String> = valid_fields
        .iter()
        .filter_map(|f| {
            if normalized_levenshtein(f.name(), field.name()) >= 0.5 {
                Some(f.flat_name())
            } else {
                None
            }
        })
        .collect();

    for name in field_names {
        diagnostic.add_note(format!("possible column {name}"), None);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod test {
    use super::*;

    use std::mem::size_of;
    use std::rc::Rc;

    use teseladb_columns::error::ArrowError;
    use teseladb_sqltest::assert_snapshot;

    fn field_not_found_message(num_fields: usize) -> String {
        let valid_fields = (0..num_fields)
            .map(|i| Column::new_unqualified(format!("col_{i}")))
            .collect::<Vec<_>>();
        SchemaError::FieldNotFound {
            field: Box::new(Column::new_unqualified("nope")),
            valid_fields,
        }
        .to_string()
    }

    #[test]
    fn field_not_found_lists_every_field_for_a_narrow_schema() {
        assert_snapshot!(field_not_found_message(3), @r"
        No field named nope.
        Valid fields are col_0, col_1, col_2.
        ");
    }

    #[test]
    fn field_not_found_lists_every_field_at_the_cap() {
        assert_snapshot!(field_not_found_message(MAX_LISTED_VALID_FIELDS), @r"
        No field named nope.
        Valid fields are col_0, col_1, col_2, col_3, col_4, col_5, col_6, col_7, col_8, col_9, col_10, col_11, col_12, col_13, col_14, col_15, col_16, col_17, col_18, col_19.
        ");
    }

    #[test]
    fn field_not_found_uses_singular_for_one_extra_field() {
        assert_snapshot!(field_not_found_message(MAX_LISTED_VALID_FIELDS + 1), @r"
        No field named nope.
        Valid fields are col_0, col_1, col_2, col_3, col_4, col_5, col_6, col_7, col_8, col_9, col_10, col_11, col_12, col_13, col_14, col_15, col_16, col_17, col_18, col_19 and 1 other.
        ");
    }

    /// A 200 column schema used to produce roughly 2.8k characters.
    #[test]
    fn field_not_found_truncates_a_wide_schema() {
        assert_snapshot!(field_not_found_message(200), @r"
        No field named nope.
        Valid fields are col_0, col_1, col_2, col_3, col_4, col_5, col_6, col_7, col_8, col_9, col_10, col_11, col_12, col_13, col_14, col_15, col_16, col_17, col_18, col_19 and 180 others.
        ");
    }

    fn ok_result() -> Result<()> {
        Ok(())
    }

    #[test]
    fn test_assert_eq_or_internal_err_passes() -> Result<()> {
        assert_eq_or_internal_err!(1, 1);
        ok_result()
    }

    #[test]
    fn test_assert_eq_or_internal_err_fails() {
        fn check() -> Result<()> {
            assert_eq_or_internal_err!(1, 2, "expected equality");
            ok_result()
        }

        let err = check().unwrap_err().strip_backtrace();
        assert!(err.starts_with(
            "Internal error: Assertion failed: 1 == 2 (left: 1, right: 2): expected equality"
        ));
    }

    #[test]
    fn test_assert_ne_or_internal_err_passes() -> Result<()> {
        assert_ne_or_internal_err!(1, 2);
        ok_result()
    }

    #[test]
    fn test_assert_ne_or_internal_err_fails() {
        fn check() -> Result<()> {
            assert_ne_or_internal_err!(3, 3, "values must differ");
            ok_result()
        }

        let err = check().unwrap_err().strip_backtrace();
        assert!(err.starts_with(
            "Internal error: Assertion failed: 3 != 3 (left: 3, right: 3): values must differ"
        ));
    }

    #[test]
    fn test_assert_or_internal_err_passes() -> Result<()> {
        assert_or_internal_err!(true);
        assert_or_internal_err!(true, "message");
        ok_result()
    }

    #[test]
    fn test_assert_or_internal_err_fails_default() {
        fn check() -> Result<()> {
            assert_or_internal_err!(false);
            ok_result()
        }

        let err = check().unwrap_err().strip_backtrace();
        assert!(err.starts_with("Internal error: Assertion failed: false"));
    }

    #[test]
    fn test_assert_or_internal_err_fails_with_message() {
        fn check() -> Result<()> {
            assert_or_internal_err!(false, "custom message");
            ok_result()
        }

        let err = check().unwrap_err().strip_backtrace();
        assert!(err.starts_with("Internal error: Assertion failed: false: custom message"));
    }

    #[test]
    fn test_assert_or_internal_err_with_format_arguments() {
        fn check() -> Result<()> {
            assert_or_internal_err!(false, "custom {}", 42);
            ok_result()
        }

        let err = check().unwrap_err().strip_backtrace();
        assert!(err.starts_with("Internal error: Assertion failed: false: custom 42"));
    }

    #[test]
    fn test_error_size() {
        // Since Errors influence the size of Result which influence the size of the stack
        // please don't allow this to grow larger
        assert_eq!(size_of::<SchemaError>(), 40);
        assert_eq!(size_of::<SqlError>(), 40);
    }

    #[test]
    fn sql_error_to_arrow() {
        let res = return_arrow_error().unwrap_err();
        assert!(res.to_string().starts_with("External error: Error during planning: foo"));
    }

    #[test]
    fn arrow_error_to_sql() {
        let res = return_sql_error().unwrap_err();
        assert_eq!(res.strip_backtrace(), "Arrow error: Schema error: bar");
    }

    // To pass the test the environment variable RUST_BACKTRACE should be set to 1 to enforce backtrace

    // To pass the test the environment variable RUST_BACKTRACE should be set to 1 to enforce backtrace

    #[test]
    fn test_disabled_backtrace() {
        let res: Result<(), SqlError> = plan_err!("Err");
        assert_err_without_backtrace_and_equal(&res.unwrap_err(), "Error during planning: Err");
    }

    fn assert_err_without_backtrace_and_equal(err: &SqlError, expected_message: &str) {
        let err = err.to_string();
        assert!(!err.contains(SqlError::BACK_TRACE_SEP));
        assert_eq!(err, expected_message);
    }

    fn assert_internal_err_without_backtrace_and_equal(err: &SqlError, expected_message: &str) {
        let expected_message_before_backtrace =
            format!("{expected_message}.\nThis is a defect of the server, not of the statement.");
        assert_err_without_backtrace_and_equal(err, expected_message_before_backtrace.as_str());
    }

    // To pass the test the environment variable RUST_BACKTRACE should be set to 1 to enforce backtrace
    #[test]
    fn test_disabled_backtrace_for_unwrap_or_internal_err() {
        fn get_error() -> Result<(), SqlError> {
            let item = None::<()>;
            unwrap_or_internal_err!(item);

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: item should not be None",
        );
    }

    #[test]
    fn test_disabled_backtrace_for_assert_or_internal_err_without_args() {
        fn get_error() -> Result<(), SqlError> {
            assert_or_internal_err!(false);

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: Assertion failed: false",
        );
    }

    #[test]
    fn test_disabled_backtrace_for_assert_or_internal_err_with_args() {
        fn get_error() -> Result<(), SqlError> {
            assert_or_internal_err!(false, "my cool context");

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: Assertion failed: false: my cool context",
        );
    }

    #[test]
    fn test_disabled_backtrace_for_assert_eq_or_internal_err_without_args() {
        fn get_error() -> Result<(), SqlError> {
            let arg1 = 1;
            let arg2 = 2;
            assert_eq_or_internal_err!(arg1, arg2);

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: Assertion failed: arg1 == arg2 (left: 1, right: 2)",
        );
    }

    #[test]
    fn test_disabled_backtrace_for_assert_eq_or_internal_err_with_args() {
        fn get_error() -> Result<(), SqlError> {
            let arg1 = 1;
            let arg2 = 2;
            assert_eq_or_internal_err!(arg1, arg2, "my cool context");

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: Assertion failed: arg1 == arg2 (left: 1, right: 2): my cool context",
        );
    }

    #[test]
    fn test_disabled_backtrace_for_assert_ne_or_internal_err_without_args() {
        fn get_error() -> Result<(), SqlError> {
            let arg1 = 1;
            let arg2 = 1;
            assert_ne_or_internal_err!(arg1, arg2);

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: Assertion failed: arg1 != arg2 (left: 1, right: 1)",
        );
    }

    #[test]
    fn test_disabled_backtrace_for_assert_ne_or_internal_err_with_args() {
        fn get_error() -> Result<(), SqlError> {
            let arg1 = 1;
            let arg2 = 1;
            assert_ne_or_internal_err!(arg1, arg2, "my cool context");

            unreachable!("should return error");
        }

        let res: Result<(), SqlError> = get_error();
        assert_internal_err_without_backtrace_and_equal(
            &res.unwrap_err(),
            "Internal error: Assertion failed: arg1 != arg2 (left: 1, right: 1): my cool context",
        );
    }

    #[test]
    fn test_find_root_error() {
        do_root_test(
            SqlError::Context(
                "it happened!".to_string(),
                Box::new(SqlError::ResourcesExhausted("foo".to_string())),
            ),
            SqlError::ResourcesExhausted("foo".to_string()),
        );

        do_root_test(
            SqlError::ArrowError(
                Box::new(ArrowError::ExternalError(Box::new(SqlError::ResourcesExhausted(
                    "foo".to_string(),
                )))),
                None,
            ),
            SqlError::ResourcesExhausted("foo".to_string()),
        );

        do_root_test(
            SqlError::External(Box::new(SqlError::ResourcesExhausted("foo".to_string()))),
            SqlError::ResourcesExhausted("foo".to_string()),
        );

        do_root_test(
            SqlError::External(Box::new(ArrowError::ExternalError(Box::new(
                SqlError::ResourcesExhausted("foo".to_string()),
            )))),
            SqlError::ResourcesExhausted("foo".to_string()),
        );

        do_root_test(
            SqlError::ArrowError(
                Box::new(ArrowError::ExternalError(Box::new(ArrowError::ExternalError(Box::new(
                    SqlError::ResourcesExhausted("foo".to_string()),
                ))))),
                None,
            ),
            SqlError::ResourcesExhausted("foo".to_string()),
        );

        do_root_test(
            SqlError::External(Box::new(SqlError::Shared(Rc::new(SqlError::ResourcesExhausted(
                "foo".to_string(),
            ))))),
            SqlError::ResourcesExhausted("foo".to_string()),
        );
    }

    #[test]
    fn test_make_error_parse_input() {
        let res: Result<(), SqlError> = plan_err!("Err");
        let res = res.unwrap_err();
        assert_eq!(res.strip_backtrace(), "Error during planning: Err");

        let extra1 = "extra1";
        let extra2 = "extra2";

        let res: Result<(), SqlError> = plan_err!("Err {} {}", extra1, extra2);
        let res = res.unwrap_err();
        assert_eq!(res.strip_backtrace(), "Error during planning: Err extra1 extra2");

        let res: Result<(), SqlError> = plan_err!("Err {:?} {:#?}", extra1, extra2);
        let res = res.unwrap_err();
        assert_eq!(res.strip_backtrace(), "Error during planning: Err \"extra1\" \"extra2\"");

        let res: Result<(), SqlError> = plan_err!("Err {extra1} {extra2}");
        let res = res.unwrap_err();
        assert_eq!(res.strip_backtrace(), "Error during planning: Err extra1 extra2");

        let res: Result<(), SqlError> = plan_err!("Err {extra1:?} {extra2:#?}");
        let res = res.unwrap_err();
        assert_eq!(res.strip_backtrace(), "Error during planning: Err \"extra1\" \"extra2\"");
    }

    #[test]
    fn external_error() {
        // assert not wrapping SqlError
        let generic_error: GenericError = Box::new(SqlError::Plan("test".to_string()));
        let sql_error: SqlError = generic_error.into();
        println!("{}", sql_error.strip_backtrace());
        assert_eq!(sql_error.strip_backtrace(), "Error during planning: test");

        // assert wrapping other Error
        let generic_error: GenericError = Box::new(io::Error::other("io error"));
        let sql_error: SqlError = generic_error.into();
        println!("{}", sql_error.strip_backtrace());
        assert_eq!(sql_error.strip_backtrace(), "External error: io error");
    }

    #[test]
    fn external_error_no_recursive() {
        let generic_error_1: GenericError = Box::new(io::Error::other("io error"));
        let external_error_1: SqlError = generic_error_1.into();
        let generic_error_2: GenericError = Box::new(external_error_1);
        let external_error_2: SqlError = generic_error_2.into();

        println!("{external_error_2}");
        assert!(external_error_2.to_string().starts_with("External error: io error"));
    }

    fn return_arrow_error() -> teseladb_columns::error::Result<()> {
        // Expect the '?' to work
        Err(SqlError::Plan("foo".to_string()).into())
    }

    /// Model what happens when using arrow kernels code: need to turn an ArrowError into a SqlError
    fn return_sql_error() -> Result<()> {
        // Expect the '?' to work
        Err(ArrowError::SchemaError("bar".to_string()).into())
    }

    fn do_root_test(e: SqlError, exp: SqlError) {
        let e = e.find_root();

        // SqlError does not implement Eq, so we use a string comparison + some cheap "same variant" test instead
        assert_eq!(e.strip_backtrace(), exp.strip_backtrace());
        assert_eq!(std::mem::discriminant(e), std::mem::discriminant(&exp),)
    }

    #[test]
    fn test_iter() {
        let err = SqlError::Collection(vec![
            SqlError::Plan("a".to_string()),
            SqlError::Collection(vec![
                SqlError::Plan("b".to_string()),
                SqlError::Plan("c".to_string()),
            ]),
        ]);
        let errs = err.iter().collect::<Vec<_>>();
        assert_eq!(errs.len(), 3);
        assert_eq!(errs[0].strip_backtrace(), "Error during planning: a");
        assert_eq!(errs[1].strip_backtrace(), "Error during planning: b");
        assert_eq!(errs[2].strip_backtrace(), "Error during planning: c");
    }

    #[test]
    fn a_shared_error_is_shared_once_however_often_it_is_shared() {
        let inner = Rc::new(SqlError::Plan("p".to_string()));
        let once = SqlError::from(&inner);
        let SqlError::Shared(ref first) = once else { panic!("shared: {once:?}") };
        assert!(Rc::ptr_eq(first, &inner));
        let twice = SqlError::from(&Rc::new(once));
        let SqlError::Shared(ref second) = twice else { panic!("shared: {twice:?}") };
        assert!(Rc::ptr_eq(second, &inner), "the shared error is not wrapped again");
    }

    #[test]
    fn an_empty_name_suggests_no_field() {
        let message = SchemaError::FieldNotFound {
            field: Box::new(Column::new_unqualified("")),
            valid_fields: vec![Column::new_unqualified("")],
        }
        .to_string();
        assert!(!message.contains("Did you mean"), "{message}");
    }

    #[test]
    fn the_diagnostic_of_an_error_is_found_under_its_context() {
        let plain = SqlError::Plan("p".to_string());
        assert!(plain.diagnostic().is_none());
        let diagnosed = SqlError::Plan("p".to_string())
            .with_diagnostic(Diagnostic::new_error("look here", None))
            .context("while planning");
        assert_eq!(diagnosed.diagnostic().map(|d| d.message.as_str()), Some("look here"));
    }
}
