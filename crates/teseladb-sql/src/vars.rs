//! The variables of a session (025 FR-077, data-model.md §2, contracts/bi-wire.md).
//!
//! These variables have an effect: the default database of the names without one, the time zone of the session's
//! values, the most time a statement may take, and the search of vector indexes (`vector_index_scan`,
//! `vector_candidates` and `vector_read_at`, 026 FR-053). An option of the planner (`teseladb.<section>.<option>`) takes
//! only a value of its type, refused in the original's words otherwise. Any other variable, such as those BI
//! connectors set when they connect, is kept without an effect and `SHOW` gives it back. Names are not case sensitive. `RESET` takes a
//! variable back to the value the session started with.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use teseladb_columns::array::timezone::Tz;
use teseladb_sqlplan::common::SqlError;
use teseladb_sqlplan::common::config::ConfigOptions;

/// The default database of the names without one.
pub const DATABASE: &str = "database";

/// The time zone of the session's values.
pub const TIME_ZONE: &str = "timezone";

/// The most time a statement may take, `0` for no limit.
pub const STATEMENT_TIMEOUT: &str = "statement_timeout";

/// The time zone of a session that set none.
pub const DEFAULT_TIME_ZONE: &str = "UTC";

/// The statement timeout of a session that set none: no limit.
const DEFAULT_STATEMENT_TIMEOUT: &str = "0";

/// Whether an `ORDER BY` a vector distance with a `LIMIT` searches the column's vector index (026 FR-053): `on` or
/// `off`.
pub const VECTOR_INDEX_SCAN: &str = "vector_index_scan";

/// The candidates the search of each range takes for such an order (026 FR-053); `0`, the default, takes ten times
/// the rows the order keeps, within the bounds of `numCandidates`.
pub const VECTOR_CANDIDATES: &str = "vector_candidates";

/// The mark a statement with a vector search reads at (026 FR-042, FR-053): `latest`, which waits for the embedding
/// mark to reach the statement's, or `indexed`, the embedding mark.
pub const VECTOR_READ_AT: &str = "vector_read_at";

/// [`VECTOR_READ_AT`] that waits for the embedding mark to reach the statement's mark, the default.
pub const VECTOR_READ_AT_LATEST: &str = "latest";

/// [`VECTOR_READ_AT`] that reads the whole statement at the mark the vector indexes already embedded (026 FR-043).
pub const VECTOR_READ_AT_INDEXED: &str = "indexed";

/// The values of [`VECTOR_READ_AT`].
pub const VECTOR_READ_AT_VALUES: [&str; 2] = [VECTOR_READ_AT_LATEST, VECTOR_READ_AT_INDEXED];

/// The planner's options the vector variables are, each with its variable.
const VECTOR_OPTIONS: [(&str, &str); 2] = [
    (VECTOR_INDEX_SCAN, "teseladb.optimizer.vector_index_scan"),
    (VECTOR_CANDIDATES, "teseladb.optimizer.vector_candidates"),
];

/// The variables with an effect, each with its default: [`Vars::all`] always lists them.
const WITH_EFFECT: [(&str, &str); 5] = [
    (STATEMENT_TIMEOUT, DEFAULT_STATEMENT_TIMEOUT),
    (TIME_ZONE, DEFAULT_TIME_ZONE),
    (VECTOR_CANDIDATES, "0"),
    (VECTOR_INDEX_SCAN, "on"),
    (VECTOR_READ_AT, VECTOR_READ_AT_LATEST),
];

/// The other names of the time zone: the protocol's, `SET TIME ZONE`'s and the planner's option.
const TIME_ZONE_NAMES: [&str; 4] =
    ["time zone", "time.zone", "teseladb.execution.time_zone", "timezone"];

/// A value a variable does not take.
#[derive(Debug)]
pub enum VarError {
    /// A value a variable of the session does not take.
    Value {
        /// The variable.
        name: String,
        /// The value refused.
        value: String,
    },
    /// A value an option of the planner (`teseladb.<section>.<option>`) does not take, refused in the planner's
    /// words, as the original refuses it: `Error setting config <name>` caused by the parse error of the option's
    /// type or the values it allows.
    Option(SqlError),
}

impl fmt::Display for VarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VarError::Value { name, value } => {
                write!(f, "invalid value for parameter \"{name}\": \"{value}\"")
            }
            VarError::Option(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for VarError {}

impl From<VarError> for SqlError {
    /// The error of the statement: a planner option's own error as it is, a session variable's as a configuration
    /// error.
    fn from(error: VarError) -> Self {
        match error {
            VarError::Value { .. } => SqlError::Configuration(error.to_string()),
            VarError::Option(error) => error,
        }
    }
}

/// The variables of a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Vars {
    start: BTreeMap<String, String>,
    values: BTreeMap<String, String>,
}

/// The name a variable is kept under: lower case, and one name for the time zone.
pub fn canonical_name(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    if TIME_ZONE_NAMES.contains(&lower.as_str()) {
        return TIME_ZONE.to_owned();
    }
    match VECTOR_OPTIONS.iter().find(|(_, option)| *option == lower) {
        Some((variable, _)) => (*variable).to_owned(),
        None => lower,
    }
}

/// The boolean of a value of [`VECTOR_INDEX_SCAN`], as the BI protocol writes one: `on`, `off`, `true` or `false`,
/// in any case.
fn switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" => Some(true),
        "off" | "false" => Some(false),
        _ => None,
    }
}

/// The milliseconds of a time such as `0`, `1500`, `1500ms`, `30s`, `5min` or `1h` (a number alone is
/// milliseconds).
pub fn parse_duration_ms(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse().ok()?;
    let scale = match unit.trim() {
        "" | "ms" => 1,
        "s" => 1_000,
        "min" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    number.checked_mul(scale)
}

/// Whether `name` (canonical) is an option the planner keeps, `teseladb.<section>.<option>`.
fn is_planner_option(name: &str) -> bool {
    name.starts_with(PLANNER_OPTION_PREFIX)
        && ConfigOptions::default().entries().iter().any(|entry| entry.key == name)
}

/// The prefix of the planner's options.
const PLANNER_OPTION_PREFIX: &str = "teseladb.";

/// Whether `value` is a value variable `name` (canonical) takes. An option of the planner is checked as the planner
/// sets it: by its type (`true`/`false`, a number of its width, one of the values of an enumeration) with the
/// original's words. A name under the planner's prefix that the planner does not keep (the original's options the
/// node does not read, D-204) is kept without an effect, as any other variable.
///
/// A name or a value with a NUL is refused whatever the variable: a NUL ends a string of the BI protocol, so such a
/// value would be announced cut (`ParameterStatus`) or cut the message that carries it. The refusal writes the NUL
/// as `\0`, so that its own message carries none.
fn check(name: &str, value: &str) -> Result<(), VarError> {
    let refused = || VarError::Value { name: without_nul(name), value: without_nul(value) };
    if name.contains('\0') || value.contains('\0') {
        return Err(refused());
    }
    match name {
        TIME_ZONE => Tz::from_str(value).map(drop).map_err(|_| refused()),
        STATEMENT_TIMEOUT => parse_duration_ms(value).map(drop).ok_or_else(refused),
        VECTOR_INDEX_SCAN => switch(value).map(drop).ok_or_else(refused),
        VECTOR_CANDIDATES => value.trim().parse::<usize>().map(drop).map_err(|_| refused()),
        VECTOR_READ_AT if VECTOR_READ_AT_VALUES.contains(&value.trim()) => Ok(()),
        VECTOR_READ_AT => Err(refused()),
        DATABASE if value.is_empty() => Err(refused()),
        _ if is_planner_option(name) => {
            ConfigOptions::default().set(name, value).map_err(VarError::Option)
        }
        _ => Ok(()),
    }
}

/// `text` with each NUL written as `\0`.
fn without_nul(text: &str) -> String {
    text.replace('\0', "\\0")
}

impl Vars {
    /// The variables of a session that starts with `start`, such as the settings of a connection.
    pub fn new(start: impl IntoIterator<Item = (String, String)>) -> Result<Self, VarError> {
        let mut values = BTreeMap::new();
        for (name, value) in start {
            let name = canonical_name(&name);
            check(&name, &value)?;
            values.insert(name, value);
        }
        Ok(Self { start: values.clone(), values })
    }

    /// Sets `name` to `value`.
    pub fn set(&mut self, name: &str, value: &str) -> Result<(), VarError> {
        let name = canonical_name(name);
        check(&name, value)?;
        self.values.insert(name, value.to_owned());
        Ok(())
    }

    /// The value of `name`: the one set, else its default for the variables with an effect or the value the protocol
    /// reports for it (`standard_conforming_strings`, `server_version`...).
    pub fn get(&self, name: &str) -> Option<&str> {
        let name = canonical_name(name);
        match self.values.get(&name) {
            Some(value) => Some(value),
            None => default_of(&name),
        }
    }

    /// Every variable with its value, by name: those with an effect and the protocol's settings always, the others
    /// once set. It lists what `get` answers, as the protocol's `SHOW ALL` does (025 contracts/bi-wire.md).
    pub fn all(&self) -> Vec<(&str, &str)> {
        let mut all: BTreeMap<&str, &str> =
            self.values.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        for (name, default) in WITH_EFFECT.iter().chain(PROTOCOL_SETTINGS.iter()) {
            all.entry(name).or_insert(default);
        }
        all.into_iter().collect()
    }

    /// Takes `name` back to its start value.
    pub fn reset(&mut self, name: &str) {
        let name = canonical_name(name);
        match self.start.get(&name) {
            Some(value) => self.values.insert(name, value.clone()),
            None => self.values.remove(&name),
        };
    }

    /// Takes every variable back to its start value.
    pub fn reset_all(&mut self) {
        self.values = self.start.clone();
    }

    /// The default database of the names without one, if the session has one.
    pub fn database(&self) -> Option<&str> {
        self.values.get(DATABASE).map(String::as_str)
    }

    /// The time zone of the session's values.
    pub fn time_zone(&self) -> &str {
        self.values.get(TIME_ZONE).map_or(DEFAULT_TIME_ZONE, String::as_str)
    }

    /// The most milliseconds a statement may take, `None` for no limit.
    pub fn statement_timeout_ms(&self) -> Option<u64> {
        self.values.get(STATEMENT_TIMEOUT).and_then(|v| parse_duration_ms(v)).filter(|ms| *ms > 0)
    }

    /// Gives `options`, the planner's options of a statement of the session, what its variables set of them: the
    /// search of vector indexes and its candidates (026 FR-053).
    ///
    /// # Errors
    ///
    /// None for values [`Vars::set`] took; an option the planner refuses otherwise.
    pub fn planner_options(&self, options: &mut ConfigOptions) -> Result<(), SqlError> {
        for (variable, option) in VECTOR_OPTIONS {
            let Some(value) = self.values.get(variable) else { continue };
            let value = match switch(value) {
                Some(on) if variable == VECTOR_INDEX_SCAN => on.to_string(),
                _ => value.trim().to_owned(),
            };
            options.set(option, &value)?;
        }
        Ok(())
    }
}

/// What the node is, as the BI protocol's connectors read it with `SHOW` or `current_setting` when they connect (the
/// SQL toolkit behind several BI tools runs `SHOW standard_conforming_strings` and fails on an error): the values the
/// start of a session announces and the protocol's fixed settings. A session may `SET` them without an effect.
const PROTOCOL_SETTINGS: [(&str, &str); 11] = [
    ("server_version", teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION),
    ("server_encoding", "UTF8"),
    ("client_encoding", "UTF8"),
    ("datestyle", "ISO, YMD"),
    ("intervalstyle", teseladb_names::SQL_WIRE_INTERVAL_STYLE),
    ("integer_datetimes", "on"),
    ("standard_conforming_strings", "on"),
    ("application_name", ""),
    // The SQL of the node only reads (FR-022): a connector that asks is told so.
    ("transaction_read_only", "on"),
    ("default_transaction_read_only", "on"),
    ("max_identifier_length", "63"),
];

/// The value of a variable that was not set: the default of one with an effect, or what the protocol reports.
fn default_of(name: &str) -> Option<&'static str> {
    WITH_EFFECT.iter().chain(PROTOCOL_SETTINGS.iter()).find(|(n, _)| *n == name).map(|(_, v)| *v)
}
