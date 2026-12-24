//! The options of `EXPLAIN`. Translated from commands/explain_state.c of the reference (see NOTICE).

use teseladb_rel_core::{Session, SqlError, SqlResult, SqlState, states};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{DefElem, ExplainStmt, Node};

use super::format::Format;

/// What `SERIALIZE` turns the rows into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Serialize {
    /// Nothing: they are only counted.
    #[default]
    None,
    /// Texts, as the client would read them.
    Text,
    /// The binary format of their types.
    Binary,
}

/// The options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub analyze: bool,
    pub verbose: bool,
    pub costs: bool,
    pub buffers: bool,
    pub wal: bool,
    pub io: bool,
    pub timing: bool,
    pub summary: bool,
    pub memory: bool,
    pub settings: bool,
    pub generic: bool,
    pub serialize: Serialize,
    pub format: Format,
}

impl Default for Options {
    /// Those of `NewExplainState`: only the costs.
    fn default() -> Options {
        Options {
            costs: true,
            analyze: false,
            verbose: false,
            buffers: false,
            wal: false,
            io: false,
            timing: false,
            summary: false,
            memory: false,
            settings: false,
            generic: false,
            serialize: Serialize::None,
            format: Format::Text,
        }
    }
}

fn error<T>(code: SqlState, message: String) -> SqlResult<T> {
    Err(SqlError::new(code, message))
}

/// The value of an option as a text: `defGetString`.
fn string(s: &mut Session, name: &str, option: &DefElem) -> SqlResult<String> {
    Ok(match &option.arg {
        None => return error(states::SYNTAX_ERROR, format!("{name} requires a parameter")),
        Some(Node::Integer(n)) => n.to_string(),
        Some(Node::Float(text) | Node::String(text)) => text.clone(),
        Some(Node::Boolean(value)) => value.to_string(),
        Some(Node::TypeName(name)) => (s.slot::<Pipeline>().type_text)(name),
        Some(Node::List(names)) => {
            names.iter().filter_map(Node::as_string).collect::<Vec<_>>().join(".")
        }
        Some(Node::A_Star(_)) => "*".to_owned(),
        Some(other) => {
            return Err(SqlError::internal(format!("unrecognized node type: {}", other.tag())));
        }
    })
}

/// Whether an option is on: `defGetBoolean`.
fn boolean(s: &mut Session, name: &str, option: &DefElem) -> SqlResult<bool> {
    match &option.arg {
        None => return Ok(true),
        Some(Node::Integer(n @ (0 | 1))) => return Ok(*n == 1),
        Some(Node::Integer(_)) => {}
        Some(_) => match string(s, name, option)?.to_ascii_lowercase().as_str() {
            "true" | "on" => return Ok(true),
            "false" | "off" => return Ok(false),
            _ => {}
        },
    }
    error(states::SYNTAX_ERROR, format!("{name} requires a Boolean value"))
}

fn unknown_value<T>(name: &str, value: &str, text: &str, location: i32) -> SqlResult<T> {
    let message = format!("unrecognized value for EXPLAIN option \"{name}\": \"{value}\"");
    Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message).at(text, location))
}

fn serialize(s: &mut Session, option: &DefElem, text: &str) -> SqlResult<Serialize> {
    if option.arg.is_none() {
        return Ok(Serialize::Text);
    }
    match string(s, "serialize", option)?.as_str() {
        "off" | "none" => Ok(Serialize::None),
        "text" => Ok(Serialize::Text),
        "binary" => Ok(Serialize::Binary),
        other => unknown_value("serialize", other, text, option.location),
    }
}

fn format(s: &mut Session, option: &DefElem, text: &str) -> SqlResult<Format> {
    match string(s, "format", option)?.as_str() {
        "text" => Ok(Format::Text),
        "xml" => Ok(Format::Xml),
        "json" => Ok(Format::Json),
        "yaml" => Ok(Format::Yaml),
        other => unknown_value("format", other, text, option.location),
    }
}

/// Reads the options and checks that they go together: `ParseExplainOptionList`. The text gives the errors their position.
pub fn options(s: &mut Session, stmt: &ExplainStmt, text: &str) -> SqlResult<Options> {
    let mut o = Options::default();
    let (mut timing, mut buffers, mut summary) = (None, None, None);
    for option in &stmt.options {
        let Node::DefElem(option) = option else {
            return Err(SqlError::internal(format!("an option is a {}", option.tag())));
        };
        let name = option.defname.as_deref().unwrap_or_default();
        match name {
            "analyze" => o.analyze = boolean(s, name, option)?,
            "verbose" => o.verbose = boolean(s, name, option)?,
            "costs" => o.costs = boolean(s, name, option)?,
            "buffers" => buffers = Some(boolean(s, name, option)?),
            "wal" => o.wal = boolean(s, name, option)?,
            "settings" => o.settings = boolean(s, name, option)?,
            "generic_plan" => o.generic = boolean(s, name, option)?,
            "timing" => timing = Some(boolean(s, name, option)?),
            "summary" => summary = Some(boolean(s, name, option)?),
            "memory" => o.memory = boolean(s, name, option)?,
            "serialize" => o.serialize = serialize(s, option, text)?,
            "format" => o.format = format(s, option, text)?,
            "io" => o.io = boolean(s, name, option)?,
            _ => {
                let message = format!("unrecognized EXPLAIN option \"{name}\"");
                let error = SqlError::new(states::SYNTAX_ERROR, message);
                return Err(error.at(text, option.location));
            }
        }
    }
    o.timing = timing.unwrap_or(o.analyze);
    o.buffers = buffers.unwrap_or(o.analyze);
    o.summary = summary.unwrap_or(o.analyze);
    let measured = [
        (o.wal, "WAL"),
        (o.timing, "TIMING"),
        (o.io, "IO"),
        (o.serialize != Serialize::None, "SERIALIZE"),
    ];
    if let Some((_, name)) = measured.iter().find(|(on, _)| *on && !o.analyze) {
        let message = format!("EXPLAIN option {name} requires ANALYZE");
        return error(states::INVALID_PARAMETER_VALUE, message);
    }
    if o.generic && o.analyze {
        let message = "EXPLAIN options ANALYZE and GENERIC_PLAN cannot be used together";
        return error(states::INVALID_PARAMETER_VALUE, message.to_owned());
    }
    Ok(o)
}
