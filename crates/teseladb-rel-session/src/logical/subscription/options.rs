//! The options of `CREATE SUBSCRIPTION` and of `ALTER SUBSCRIPTION`: `parse_subscription_options`.

use teseladb_rel_core::ids::pg_subscription::{
    LOGICALREP_STREAM_OFF, LOGICALREP_STREAM_ON, LOGICALREP_STREAM_PARALLEL,
};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_ddl::define;
use teseladb_rel_nodes::{DefElem, Node};
use teseladb_rel_types::ids::parse_lsn;

use crate::guc::units::parse_int;
use crate::guc::{self, Action, Change, Context, Source};
use crate::logical::{Lsn, slots};

/// The value of `origin` for the changes that were made there.
pub(super) const ORIGIN_NONE: &str = "none";
/// The value of `origin` for all the changes.
pub(super) const ORIGIN_ANY: &str = "any";

const CONNECT: &str = "connect";
const ENABLED: &str = "enabled";
const CREATE_SLOT: &str = "create_slot";
pub(super) const SLOT_NAME: &str = "slot_name";
const COPY_DATA: &str = "copy_data";
const SYNCHRONOUS_COMMIT: &str = "synchronous_commit";
const REFRESH: &str = "refresh";
const BINARY: &str = "binary";
const STREAMING: &str = "streaming";
pub(super) const TWO_PHASE: &str = "two_phase";
const DISABLE_ON_ERROR: &str = "disable_on_error";
const PASSWORD_REQUIRED: &str = "password_required";
const RUN_AS_OWNER: &str = "run_as_owner";
pub(super) const FAILOVER: &str = "failover";
pub(super) const RETAIN_DEAD_TUPLES: &str = "retain_dead_tuples";
const MAX_RETENTION_DURATION: &str = "max_retention_duration";
const ORIGIN: &str = "origin";
const LSN: &str = "lsn";
const WAL_RECEIVER_TIMEOUT: &str = "wal_receiver_timeout";

/// Those of `CREATE SUBSCRIPTION`.
pub(super) const OF_CREATE: &[&str] = &[
    CONNECT,
    ENABLED,
    CREATE_SLOT,
    SLOT_NAME,
    COPY_DATA,
    SYNCHRONOUS_COMMIT,
    BINARY,
    STREAMING,
    TWO_PHASE,
    DISABLE_ON_ERROR,
    PASSWORD_REQUIRED,
    RUN_AS_OWNER,
    FAILOVER,
    RETAIN_DEAD_TUPLES,
    MAX_RETENTION_DURATION,
    WAL_RECEIVER_TIMEOUT,
    ORIGIN,
];
/// Those of `ALTER SUBSCRIPTION … SET`.
pub(super) const OF_SET: &[&str] = &[
    SLOT_NAME,
    SYNCHRONOUS_COMMIT,
    BINARY,
    STREAMING,
    TWO_PHASE,
    DISABLE_ON_ERROR,
    PASSWORD_REQUIRED,
    RUN_AS_OWNER,
    FAILOVER,
    RETAIN_DEAD_TUPLES,
    MAX_RETENTION_DURATION,
    WAL_RECEIVER_TIMEOUT,
    ORIGIN,
];
pub(super) const OF_ENABLE: &[&str] = &[ENABLED];
pub(super) const OF_PUBLICATION: &[&str] = &[COPY_DATA, REFRESH];
pub(super) const OF_REFRESH: &[&str] = &[COPY_DATA];
pub(super) const OF_SKIP: &[&str] = &[LSN];

/// The values given, `None` where nothing was.
#[derive(Debug, Default)]
pub(super) struct Given {
    pub connect: Option<bool>,
    pub enabled: Option<bool>,
    pub create_slot: Option<bool>,
    /// The inner `None` is `NONE`.
    pub slot_name: Option<Option<String>>,
    pub copy_data: Option<bool>,
    pub synchronous_commit: Option<String>,
    pub refresh: Option<bool>,
    pub binary: Option<bool>,
    pub streaming: Option<u8>,
    pub two_phase: Option<bool>,
    pub disable_on_error: Option<bool>,
    pub password_required: Option<bool>,
    pub run_as_owner: Option<bool>,
    pub failover: Option<bool>,
    pub retain_dead_tuples: Option<bool>,
    pub max_retention: Option<i32>,
    pub origin: Option<String>,
    pub lsn: Option<Lsn>,
    pub wal_receiver_timeout: Option<String>,
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

/// Fails if a value is not one of a variable.
fn try_setting(s: &mut Session, name: &str, value: &str) -> SqlResult<()> {
    let change = Change {
        name,
        value: Some(value),
        context: Context::Backend,
        source: Source::Test,
        action: Action::Set,
    };
    guc::set(s, change, false).map(|_| ())
}

/// `defGetStreamingMode`: a condition, or `parallel`.
fn streaming(s: &mut Session, option: &DefElem) -> SqlResult<u8> {
    match &option.arg {
        None | Some(Node::Integer(1)) => return Ok(LOGICALREP_STREAM_ON),
        Some(Node::Integer(0)) => return Ok(LOGICALREP_STREAM_OFF),
        Some(Node::Integer(_)) => {}
        Some(_) => match define::string(s, option)?.to_ascii_lowercase().as_str() {
            "false" | "off" => return Ok(LOGICALREP_STREAM_OFF),
            "true" | "on" => return Ok(LOGICALREP_STREAM_ON),
            "parallel" => return Ok(LOGICALREP_STREAM_PARALLEL),
            _ => {}
        },
    }
    let text = format!("{} requires a Boolean value or \"parallel\"", define::name(option));
    Err(SqlError::new(states::SYNTAX_ERROR, text))
}

/// Keeps a value, where there can be only one.
fn put<T>(
    place: &mut Option<T>,
    option: &DefElem,
    text: &str,
    value: impl FnOnce() -> SqlResult<T>,
) -> SqlResult<()> {
    if place.is_some() {
        return Err(define::conflicting(option, text));
    }
    *place = Some(value()?);
    Ok(())
}

/// Reads the options of a command that knows some of them.
pub(super) fn parse(
    s: &mut Session,
    list: &[Node],
    known: &[&str],
    text: &str,
) -> SqlResult<Given> {
    let mut to = Given::default();
    for o in define::options(list)? {
        let name = define::name(o);
        match known.iter().copied().find(|k| *k == name) {
            Some(CONNECT) => put(&mut to.connect, o, text, || define::boolean(s, o))?,
            Some(ENABLED) => put(&mut to.enabled, o, text, || define::boolean(s, o))?,
            Some(CREATE_SLOT) => put(&mut to.create_slot, o, text, || define::boolean(s, o))?,
            Some(SLOT_NAME) => put(&mut to.slot_name, o, text, || slot(s, o))?,
            Some(COPY_DATA) => put(&mut to.copy_data, o, text, || define::boolean(s, o))?,
            Some(SYNCHRONOUS_COMMIT) => put(&mut to.synchronous_commit, o, text, || {
                let value = define::string(s, o)?;
                try_setting(s, SYNCHRONOUS_COMMIT, &value)?;
                Ok(value)
            })?,
            Some(REFRESH) => put(&mut to.refresh, o, text, || define::boolean(s, o))?,
            Some(BINARY) => put(&mut to.binary, o, text, || define::boolean(s, o))?,
            Some(STREAMING) => put(&mut to.streaming, o, text, || streaming(s, o))?,
            Some(TWO_PHASE) => put(&mut to.two_phase, o, text, || define::boolean(s, o))?,
            Some(DISABLE_ON_ERROR) => {
                put(&mut to.disable_on_error, o, text, || define::boolean(s, o))?;
            }
            Some(PASSWORD_REQUIRED) => {
                put(&mut to.password_required, o, text, || define::boolean(s, o))?;
            }
            Some(RUN_AS_OWNER) => put(&mut to.run_as_owner, o, text, || define::boolean(s, o))?,
            Some(FAILOVER) => put(&mut to.failover, o, text, || define::boolean(s, o))?,
            Some(RETAIN_DEAD_TUPLES) => {
                put(&mut to.retain_dead_tuples, o, text, || retention(s, o))?;
            }
            Some(MAX_RETENTION_DURATION) => put(&mut to.max_retention, o, text, || {
                let value = define::int32(o)?;
                let negative =
                    || invalid(format!("option \"{MAX_RETENTION_DURATION}\" cannot be negative"));
                if value < 0 { Err(negative()) } else { Ok(value) }
            })?,
            Some(ORIGIN) => put(&mut to.origin, o, text, || origin(s, o))?,
            Some(LSN) => put(&mut to.lsn, o, text, || place(s, o))?,
            Some(WAL_RECEIVER_TIMEOUT) => {
                put(&mut to.wal_receiver_timeout, o, text, || timeout(s, o))?;
            }
            _ => {
                let text = format!("unrecognized subscription parameter: \"{name}\"");
                return Err(SqlError::new(states::SYNTAX_ERROR, text));
            }
        }
    }
    Ok(to)
}

fn slot(s: &mut Session, option: &DefElem) -> SqlResult<Option<String>> {
    let name = define::string(s, option)?;
    if name == "none" {
        return Ok(None);
    }
    slots::check_name(&name)?;
    Ok(Some(name))
}

/// The rows that were deleted are not there for who applies the changes of others.
fn retention(s: &mut Session, option: &DefElem) -> SqlResult<bool> {
    if define::boolean(s, option)? {
        return Err(SqlError::unsupported(format!("{RETAIN_DEAD_TUPLES} is not supported")));
    }
    Ok(false)
}

fn origin(s: &mut Session, option: &DefElem) -> SqlResult<String> {
    let value = define::string(s, option)?;
    if [ORIGIN_NONE, ORIGIN_ANY].iter().any(|known| value.eq_ignore_ascii_case(known)) {
        return Ok(value);
    }
    Err(invalid(format!("unrecognized origin value: \"{value}\"")))
}

fn place(s: &mut Session, option: &DefElem) -> SqlResult<Lsn> {
    let value = define::string(s, option)?;
    if value == "none" {
        return Ok(0);
    }
    match parse_lsn(&value)? {
        0 => Err(invalid(format!("invalid WAL location (LSN): {value}"))),
        at => Ok(at),
    }
}

fn timeout(s: &mut Session, option: &DefElem) -> SqlResult<String> {
    let value = define::string(s, option)?;
    // That is for the value of the server, which the variable does not take.
    if !matches!(parse_int(&value, None), Ok(-1)) {
        try_setting(s, WAL_RECEIVER_TIMEOUT, &value)?;
    }
    Ok(value)
}

fn exclusive(one: &str, other: &str) -> SqlError {
    let text = format!("{one} and {other} are mutually exclusive options");
    SqlError::new(states::SYNTAX_ERROR, text)
}

/// Fails when the options of `CREATE SUBSCRIPTION` cannot go together, and gives those that others decide.
pub(super) fn combine(given: &mut Given) -> SqlResult<()> {
    if given.connect == Some(false) {
        let not_with = [
            (&mut given.enabled, "enabled = true"),
            (&mut given.create_slot, "create_slot = true"),
            (&mut given.copy_data, "copy_data = true"),
        ];
        for (option, shown) in not_with {
            if *option == Some(true) {
                return Err(exclusive("connect = false", shown));
            }
            *option = Some(false);
        }
    }
    let without = "slot_name = NONE";
    if given.slot_name != Some(None) {
        return Ok(());
    }
    for (option, on, off) in [
        (given.enabled, "enabled = true", "enabled = false"),
        (given.create_slot, "create_slot = true", "create_slot = false"),
    ] {
        match option {
            Some(true) => return Err(exclusive(without, on)),
            Some(false) => {}
            None => {
                let text = format!("subscription with {without} must also set {off}");
                return Err(SqlError::new(states::SYNTAX_ERROR, text));
            }
        }
    }
    Ok(())
}
