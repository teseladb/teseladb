//! Translated from the options of commands/copy.c of the reference (see NOTICE): what goes in the parentheses of `COPY`,
//! and how the options go together.

use teseladb_rel_core::{Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{DefElem, Node};

use crate::encoding::Encoding;

/// How the rows are written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Text,
    Csv,
    Binary,
    Json,
}

/// What the lines before the rows are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Header {
    #[default]
    None,
    /// So many lines, which are left out.
    Lines(i32),
    /// The names of the columns, which have to be those of the table.
    Match,
}

/// What to do with a value that its type does not take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnError {
    #[default]
    Stop,
    Ignore,
    SetNull,
}

/// How much is told of the errors that are let go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verbosity {
    Silent,
    #[default]
    Default,
    Verbose,
}

/// Some columns of the command, or all of them.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Columns {
    #[default]
    None,
    All,
    Named(Vec<Node>),
}

impl Columns {
    fn is_given(&self) -> bool {
        *self != Columns::None
    }
}

/// The options.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    pub encoding: Option<Encoding>,
    pub format: Format,
    pub freeze: bool,
    pub header: Header,
    pub null: String,
    pub default: Option<String>,
    pub delimiter: u8,
    pub quote: u8,
    pub escape: u8,
    pub force_quote: Columns,
    pub force_not_null: Columns,
    pub force_null: Columns,
    pub force_array: bool,
    pub convert_selectively: Option<Vec<Node>>,
    pub on_error: OnError,
    pub verbosity: Verbosity,
    pub reject_limit: Option<i64>,
}

const FROM: &str = "COPY FROM";
const TO: &str = "COPY TO";
/// What a delimiter cannot be in text, as it would not be told from an escape or from the mark of a null.
const NOT_DELIMITERS: &[u8] = b"\\.abcdefghijklmnopqrstuvwxyz0123456789";

fn error<T>(code: SqlState, message: impl Into<String>) -> SqlResult<T> {
    Err(SqlError::new(code, message))
}

fn unsupported<T>(message: impl Into<String>) -> SqlResult<T> {
    error(states::FEATURE_NOT_SUPPORTED, message)
}

fn invalid<T>(message: impl Into<String>) -> SqlResult<T> {
    error(states::INVALID_PARAMETER_VALUE, message)
}

fn name(option: &DefElem) -> &str {
    option.defname.as_deref().unwrap_or_default()
}

/// The value of an option as a text.
fn string(s: &mut Session, option: &DefElem) -> SqlResult<String> {
    Ok(match &option.arg {
        None => {
            return error(states::SYNTAX_ERROR, format!("{} requires a parameter", name(option)));
        }
        Some(Node::Integer(n)) => n.to_string(),
        Some(Node::Float(text) | Node::String(text)) => text.clone(),
        Some(Node::Boolean(true)) => "true".to_owned(),
        Some(Node::Boolean(false)) => "false".to_owned(),
        Some(Node::TypeName(n)) => (s.slot::<Pipeline>().type_text)(n),
        Some(Node::List(names)) => {
            names.iter().filter_map(Node::as_string).collect::<Vec<_>>().join(".")
        }
        Some(Node::A_Star(_)) => "*".to_owned(),
        Some(_) => return Err(SqlError::internal("unrecognized node type")),
    })
}

fn boolean(s: &mut Session, option: &DefElem) -> SqlResult<bool> {
    match &option.arg {
        None => return Ok(true),
        Some(Node::Integer(n @ (0 | 1))) => return Ok(*n == 1),
        Some(Node::Integer(_)) => {}
        Some(_) => match string(s, option)?.to_ascii_lowercase().as_str() {
            "true" | "on" => return Ok(true),
            "false" | "off" => return Ok(false),
            _ => {}
        },
    }
    error(states::SYNTAX_ERROR, format!("{} requires a Boolean value", name(option)))
}

fn header(s: &mut Session, option: &DefElem, is_from: bool) -> SqlResult<Header> {
    let lines = match &option.arg {
        None => return Ok(Header::Lines(1)),
        Some(Node::Integer(n)) => *n,
        Some(_) => {
            let text = string(s, option)?;
            match text.to_ascii_lowercase().as_str() {
                "true" | "on" => 1,
                "false" | "off" => 0,
                "match" if is_from => return Ok(Header::Match),
                "match" => {
                    let message = format!("cannot use \"{text}\" with HEADER in COPY TO");
                    return unsupported(message);
                }
                _ => teseladb_rel_types::numutils::parse_i32(&text).or_else(|_| {
                    let message = format!(
                        "{} requires a Boolean value, an integer value greater than or equal to zero, or the \
                         string \"match\"",
                        name(option)
                    );
                    error(states::SYNTAX_ERROR, message)
                })?,
            }
        }
    };
    match lines {
        ..0 => {
            invalid(format!("a negative integer value cannot be specified for {}", name(option)))
        }
        0 => Ok(Header::None),
        2.. if !is_from => unsupported("cannot use multi-line header in COPY TO"),
        lines => Ok(Header::Lines(lines)),
    }
}

fn reject_limit(option: &DefElem) -> SqlResult<i64> {
    let limit = match &option.arg {
        Some(Node::Integer(n)) => i64::from(*n),
        Some(Node::Float(text) | Node::String(text)) => {
            teseladb_rel_types::numutils::parse_i64(text)?
        }
        _ => {
            return error(
                states::SYNTAX_ERROR,
                format!("{} requires a numeric value", name(option)),
            );
        }
    };
    if limit <= 0 {
        return invalid(format!("REJECT_LIMIT ({limit}) must be greater than zero"));
    }
    Ok(limit)
}

/// The columns of an option, `None` when the value is no list.
fn columns(option: &DefElem) -> Option<Columns> {
    match &option.arg {
        Some(Node::A_Star(_)) => Some(Columns::All),
        Some(Node::List(names)) => Some(Columns::Named(names.clone())),
        _ => None,
    }
}

/// The options as they are written.
#[derive(Default)]
struct Given {
    options: Options,
    delimiter: Option<String>,
    null: Option<String>,
    quote: Option<String>,
    escape: Option<String>,
    seen: Vec<String>,
}

impl Given {
    fn take(
        &mut self,
        s: &mut Session,
        option: &DefElem,
        is_from: bool,
        text: &str,
    ) -> SqlResult<()> {
        let at = |e: SqlError| e.at(text, option.location);
        let lists = || {
            let message =
                format!("argument to option \"{}\" must be a list of column names", name(option));
            at(SqlError::new(states::INVALID_PARAMETER_VALUE, message))
        };
        let unknown = |what: &str, value: &str| {
            let message = format!("COPY {what} \"{value}\" not recognized");
            at(SqlError::new(states::INVALID_PARAMETER_VALUE, message))
        };
        let o = &mut self.options;
        match name(option) {
            "format" => {
                let format = string(s, option)?;
                o.format = match format.as_str() {
                    "text" => Format::Text,
                    "csv" => Format::Csv,
                    "binary" => Format::Binary,
                    "json" => Format::Json,
                    _ => return Err(unknown("format", &format)),
                };
            }
            "freeze" => o.freeze = boolean(s, option)?,
            "delimiter" => self.delimiter = Some(string(s, option)?),
            "null" => self.null = Some(string(s, option)?),
            "default" => o.default = Some(string(s, option)?),
            "header" => o.header = header(s, option, is_from)?,
            "quote" => self.quote = Some(string(s, option)?),
            "escape" => self.escape = Some(string(s, option)?),
            "force_quote" => o.force_quote = columns(option).ok_or_else(lists)?,
            "force_not_null" => o.force_not_null = columns(option).ok_or_else(lists)?,
            "force_null" => o.force_null = columns(option).ok_or_else(lists)?,
            "convert_selectively" => {
                o.convert_selectively = Some(match &option.arg {
                    None => Vec::new(),
                    Some(Node::List(names)) => names.clone(),
                    Some(_) => return Err(lists()),
                });
            }
            "encoding" => {
                o.encoding = Encoding::named(&string(s, option)?);
                if o.encoding.is_none() {
                    let message = format!(
                        "argument to option \"{}\" must be a valid encoding name",
                        name(option)
                    );
                    return Err(at(SqlError::new(states::INVALID_PARAMETER_VALUE, message)));
                }
            }
            "force_array" => o.force_array = boolean(s, option)?,
            "on_error" => {
                let given = string(s, option)?;
                if !is_from {
                    let message = "COPY ON_ERROR cannot be used with COPY TO";
                    return Err(at(SqlError::new(states::INVALID_PARAMETER_VALUE, message)));
                }
                o.on_error = match given.to_ascii_lowercase().as_str() {
                    "stop" => OnError::Stop,
                    "ignore" => OnError::Ignore,
                    "set_null" => OnError::SetNull,
                    _ => return Err(unknown("ON_ERROR", &given)),
                };
            }
            "log_verbosity" => {
                let given = string(s, option)?;
                o.verbosity = match given.to_ascii_lowercase().as_str() {
                    "silent" => Verbosity::Silent,
                    "default" => Verbosity::Default,
                    "verbose" => Verbosity::Verbose,
                    _ => return Err(unknown("LOG_VERBOSITY", &given)),
                };
            }
            "reject_limit" => o.reject_limit = Some(reject_limit(option)?),
            other => {
                let message = format!("option \"{other}\" not recognized");
                return Err(at(SqlError::new(states::SYNTAX_ERROR, message)));
            }
        }
        Ok(())
    }

    /// Checks how the options go together, and fills those that were not given.
    fn finish(self, is_from: bool) -> SqlResult<Options> {
        let Given { mut options, delimiter, null, quote, escape, .. } = self;
        let format = options.format;
        let is_csv = format == Format::Csv;
        let mode = match format {
            Format::Binary => Some("BINARY"),
            Format::Json => Some("JSON"),
            _ => None,
        };
        if let Some(mode) = mode {
            let texts = [
                (delimiter.is_some(), "DELIMITER"),
                (null.is_some(), "NULL"),
                (options.default.is_some(), "DEFAULT"),
            ];
            if let Some((_, name)) = texts.iter().find(|(given, _)| *given) {
                return error(
                    states::SYNTAX_ERROR,
                    format!("cannot specify {name} in {mode} mode"),
                );
            }
        }
        let delimiter = delimiter.unwrap_or_else(|| if is_csv { "," } else { "\t" }.to_owned());
        options.null = null.unwrap_or_else(|| if is_csv { "" } else { "\\N" }.to_owned());
        let [byte] = delimiter.as_bytes() else {
            return unsupported("COPY delimiter must be a single one-byte character");
        };
        options.delimiter = *byte;
        let breaks = |text: &str| text.contains(['\r', '\n']);
        if breaks(&delimiter) {
            return invalid("COPY delimiter cannot be newline or carriage return");
        }
        if breaks(&options.null) {
            return invalid("COPY null representation cannot use newline or carriage return");
        }
        if options.default.as_deref().is_some_and(breaks) {
            return invalid("COPY default representation cannot use newline or carriage return");
        }
        if !is_csv && NOT_DELIMITERS.contains(byte) {
            return invalid(format!("COPY delimiter cannot be \"{delimiter}\""));
        }
        if let (Some(mode), true) = (mode, options.header != Header::None) {
            return unsupported(format!("cannot specify HEADER in {mode} mode"));
        }
        options.quotes(quote, escape)?;
        options.check_lists(is_from)?;
        options.check_marks(is_from)?;
        Ok(options)
    }
}

fn requires_csv(option: &str) -> String {
    format!("COPY {option} requires CSV mode")
}

fn cannot_go(option: &str, with: &str) -> String {
    format!("COPY {option} cannot be used with {with}")
}

impl Options {
    fn quotes(&mut self, quote: Option<String>, escape: Option<String>) -> SqlResult<()> {
        let is_csv = self.format == Format::Csv;
        let one = |text: &str, what: &str| match text.as_bytes() {
            [byte] => Ok(*byte),
            _ => unsupported(format!("COPY {what} must be a single one-byte character")),
        };
        if !is_csv {
            if quote.is_some() {
                return unsupported(requires_csv("QUOTE"));
            }
            return if escape.is_some() { unsupported(requires_csv("ESCAPE")) } else { Ok(()) };
        }
        let quote = quote.unwrap_or_else(|| "\"".to_owned());
        self.quote = one(&quote, "quote")?;
        if self.quote == self.delimiter {
            return invalid("COPY delimiter and quote must be different");
        }
        self.escape = one(&escape.unwrap_or(quote), "escape")?;
        Ok(())
    }

    fn check_lists(&self, is_from: bool) -> SqlResult<()> {
        let is_csv = self.format == Format::Csv;
        if self.force_quote.is_given() {
            if !is_csv {
                return unsupported(requires_csv("FORCE_QUOTE"));
            }
            if is_from {
                return unsupported(cannot_go("FORCE_QUOTE", FROM));
            }
        }
        for (columns, name) in
            [(&self.force_not_null, "FORCE_NOT_NULL"), (&self.force_null, "FORCE_NULL")]
        {
            if columns.is_given() {
                if !is_csv {
                    return unsupported(requires_csv(name));
                }
                if !is_from {
                    return invalid(cannot_go(name, TO));
                }
            }
        }
        Ok(())
    }

    fn check_marks(&self, is_from: bool) -> SqlResult<()> {
        let is_csv = self.format == Format::Csv;
        let has = |text: &str, byte: u8| text.as_bytes().contains(&byte);
        let delimiter =
            |name| format!("COPY delimiter character must not appear in the {name} specification");
        let quote =
            |name| format!("CSV quote character must not appear in the {name} specification");
        if has(&self.null, self.delimiter) {
            return invalid(delimiter("NULL"));
        }
        if is_csv && has(&self.null, self.quote) {
            return invalid(quote("NULL"));
        }
        if self.freeze && !is_from {
            return invalid(cannot_go("FREEZE", TO));
        }
        if self.format == Format::Json && is_from {
            return invalid("COPY FORMAT JSON is not supported for COPY FROM");
        }
        if self.format != Format::Json && self.force_array {
            return invalid("COPY FORCE_ARRAY can only be used with JSON mode");
        }
        if let Some(default) = &self.default {
            if !is_from {
                return unsupported(cannot_go("DEFAULT", TO));
            }
            if has(default, self.delimiter) {
                return unsupported(delimiter("DEFAULT"));
            }
            if is_csv && has(default, self.quote) {
                return unsupported(quote("DEFAULT"));
            }
            if *default == self.null {
                return unsupported(
                    "NULL specification and DEFAULT specification cannot be the same",
                );
            }
        }
        if self.format == Format::Binary && self.on_error != OnError::Stop {
            return error(states::SYNTAX_ERROR, "only ON_ERROR STOP is allowed in BINARY mode");
        }
        if self.reject_limit.is_some() && self.on_error != OnError::Ignore {
            return invalid("COPY REJECT_LIMIT requires ON_ERROR to be set to IGNORE");
        }
        Ok(())
    }
}

/// Reads the options of a command.
pub fn read(s: &mut Session, given: &[Node], is_from: bool, text: &str) -> SqlResult<Options> {
    let mut read = Given::default();
    for option in given {
        let Node::DefElem(option) = option else {
            return Err(SqlError::internal("an option of COPY is not a DefElem"));
        };
        let known = name(option).to_owned();
        if read.seen.contains(&known) {
            let e = SqlError::new(states::SYNTAX_ERROR, "conflicting or redundant options");
            return Err(e.at(text, option.location));
        }
        read.take(s, option, is_from, text)?;
        read.seen.push(known);
    }
    read.finish(is_from)
}
