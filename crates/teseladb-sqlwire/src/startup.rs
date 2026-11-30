//! The start of a connection of the BI protocol (025 FR-069, `contracts/bi-wire.md`, "Conexión"): what the start
//! message says of the user, the database and the session, and the parameters the node announces.

use crate::errors::{SqlError, sqlstate};
use crate::messages::Backend;

/// The database whose users authenticate when the start names none (`-c auth_source=<db>` changes it).
pub const DEFAULT_AUTH_SOURCE: &str = "admin";
/// The answer to a request of TLS the node takes.
pub const TLS_YES: u8 = b'S';
/// The answer to a request of TLS or of GSS encryption the node does not take.
pub const ENCRYPTION_NO: u8 = b'N';
pub use teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION;

/// What the start of a session says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupParams {
    /// The user's name.
    pub user: String,
    /// The default database of the names without one; `None` when the start names none or names the tools'
    /// default ([`teseladb_names::SQL_WIRE_DEFAULT_DATABASE`]).
    pub database: Option<String>,
    /// The database the user authenticates against.
    pub auth_source: String,
    /// The client's name for itself.
    pub application_name: Option<String>,
    /// The other parameters of the start and of its `options`, in their order, for the session to keep.
    pub settings: Vec<(String, String)>,
}

impl StartupParams {
    /// Reads the parameters of a start message.
    pub fn from_params(params: &[(String, String)]) -> Result<StartupParams, SqlError> {
        let mut user = None;
        let mut database = None;
        let mut application_name = None;
        let mut auth_source = DEFAULT_AUTH_SOURCE.to_owned();
        let mut settings = Vec::new();
        for (name, value) in params {
            match name.as_str() {
                "user" => user = Some(value.clone()),
                "database" => database = Some(value.clone()),
                // Announced, and kept by the session so that `SHOW application_name` gives it back.
                "application_name" => {
                    application_name = Some(value.clone());
                    settings.push((name.clone(), value.clone()));
                }
                "options" => {
                    for (option, setting) in options(value)? {
                        if option == "auth_source" {
                            auth_source = setting;
                        } else {
                            settings.push((option, setting));
                        }
                    }
                }
                // UTF8 only: the reader of the start message refused any other.
                "client_encoding" => {}
                _ => settings.push((name.clone(), value.clone())),
            }
        }
        let user = user.filter(|u| !u.is_empty()).ok_or_else(|| {
            SqlError::fatal(
                sqlstate::INVALID_AUTHORIZATION,
                "no user name in the start of the connection",
            )
        })?;
        let database =
            database.filter(|d| !d.is_empty() && d != teseladb_names::SQL_WIRE_DEFAULT_DATABASE);
        Ok(StartupParams { user, database, auth_source, application_name, settings })
    }

    /// The parameters the node announces after the authentication, in the order the contract lists them.
    pub fn parameter_status(&self, node_version: &str, time_zone: &str) -> Vec<Backend> {
        let status = |name: &str, value: &str| Backend::ParameterStatus {
            name: name.to_owned(),
            value: value.to_owned(),
        };
        vec![
            status(
                "server_version",
                &format!("{ANNOUNCED_SERVER_VERSION} (TeselaDB {node_version})"),
            ),
            status("server_encoding", "UTF8"),
            status("client_encoding", "UTF8"),
            status("DateStyle", "ISO, YMD"),
            status("TimeZone", time_zone),
            status("integer_datetimes", "on"),
            status("standard_conforming_strings", "on"),
            status("application_name", self.application_name.as_deref().unwrap_or("")),
        ]
    }
}

/// The settings of the parameter `options`: `-c name=value`, `-cname=value` and `--name=value`, separated by
/// spaces, a backslash keeping the space after it.
fn options(text: &str) -> Result<Vec<(String, String)>, SqlError> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => word.extend(chars.next()),
            c if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    let mut out = Vec::new();
    let mut iter = words.into_iter();
    while let Some(w) = iter.next() {
        let setting = if w == "-c" {
            iter.next()
        } else {
            w.strip_prefix("--").or_else(|| w.strip_prefix("-c")).map(str::to_owned)
        };
        let bad = || {
            SqlError::fatal(
                sqlstate::INVALID_AUTHORIZATION,
                format!("invalid option in the start: {text}"),
            )
        };
        let setting = setting.ok_or_else(bad)?;
        let (name, value) = setting.split_once('=').ok_or_else(bad)?;
        out.push((name.replace('-', "_"), value.to_owned()));
    }
    Ok(out)
}
