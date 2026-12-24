//! The options of the wrapper, of its servers, of their users and of their tables: translated from option.c.

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::lsyscache::get_oid;
use teseladb_rel_catalog::namespace::split_identifiers;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{
    pg_attribute, pg_foreign_server, pg_foreign_table, pg_type, pg_user_mapping,
};
use teseladb_rel_core::levenshtein::closest_match;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::remote::{self, RemoteOption, Shown};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, Session, Severity, SqlError, SqlResult, SqlState, states,
};
use teseladb_rel_nodes::hooks::WrittenNumbers;

const SERVER: Oid = pg_foreign_server::FOREIGN_SERVER_RELATION_ID;
const USER: Oid = pg_user_mapping::USER_MAPPING_RELATION_ID;
const TABLE: Oid = pg_foreign_table::FOREIGN_TABLE_RELATION_ID;
const COLUMN: Oid = pg_attribute::ATTRIBUTE_RELATION_ID;

/// The most changes between a name and the one it is taken for.
const MOST_CHANGES: u32 = 4;

/// What the value of an option can be, when it can be told without anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Any,
    Boolean,
    Cost,
    Count,
    Extensions,
    Password,
    Sampling,
    Key,
}

/// The options that are not of a connection, where each one can be and what it takes.
const OWN: &[(&str, &[Oid], Value)] = &[
    ("schema_name", &[TABLE], Value::Any),
    ("table_name", &[TABLE], Value::Any),
    ("column_name", &[COLUMN], Value::Any),
    ("use_remote_estimate", &[SERVER, TABLE], Value::Boolean),
    ("fdw_startup_cost", &[SERVER], Value::Cost),
    ("fdw_tuple_cost", &[SERVER], Value::Cost),
    ("extensions", &[SERVER], Value::Extensions),
    ("updatable", &[SERVER, TABLE], Value::Boolean),
    ("truncatable", &[SERVER, TABLE], Value::Boolean),
    ("fetch_size", &[SERVER, TABLE], Value::Count),
    ("batch_size", &[SERVER, TABLE], Value::Count),
    ("async_capable", &[SERVER, TABLE], Value::Boolean),
    ("parallel_commit", &[SERVER], Value::Boolean),
    ("parallel_abort", &[SERVER], Value::Boolean),
    ("keep_connections", &[SERVER], Value::Boolean),
    ("password_required", &[USER], Value::Password),
    ("analyze_sampling", &[SERVER, TABLE], Value::Sampling),
    ("import_stats", &[SERVER, TABLE], Value::Boolean),
    ("use_scram_passthrough", &[SERVER, USER], Value::Boolean),
    // These are of a connection, and a user can have them too.
    ("sslcert", &[USER], Value::Key),
    ("sslkey", &[USER], Value::Key),
    ("gssdelegation", &[USER], Value::Any),
];

/// Where an option of a connection can be; `None` when it is not for a person to give, or this side sets it.
fn place(option: &RemoteOption) -> Option<Oid> {
    let hidden = option.shown == Shown::Internal
        || option.name.starts_with("oauth_")
        || matches!(option.name, "fallback_application_name" | "client_encoding");
    let of_user = option.name == "user" || option.shown == Shown::Secret;
    (!hidden).then_some(if of_user { USER } else { SERVER })
}

/// The names that an object of a catalog can have, in the order of the reference.
fn valid(catalog: Oid) -> impl Iterator<Item = &'static str> {
    let of_connection =
        remote::OPTIONS.iter().filter(move |o| place(o) == Some(catalog)).map(|o| o.name);
    let own = OWN.iter().filter(move |(_, places, _)| places.contains(&catalog));
    of_connection.chain(own.map(|(name, ..)| *name))
}

/// Whether an option is one of a connection.
fn is_of_connection(name: &str) -> bool {
    remote::OPTIONS.iter().any(|o| o.name == name && place(o).is_some())
}

/// `ExtractConnectionOptions`: those that open a connection.
pub fn of_connection(options: &[(String, String)]) -> Vec<(String, String)> {
    options.iter().filter(|(name, _)| is_of_connection(name)).cloned().collect()
}

/// The options as they are given, each `name=text` or only the name.
fn written(given: &Datum) -> SqlResult<Vec<(String, Option<String>)>> {
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("a text has no layout"))?;
    let given = Array::from_datum(given, layout)?;
    let of = |option: &Datum| {
        let option = option.as_str()?;
        Ok(match option.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (option.to_owned(), None),
        })
    };
    given.values.iter().flatten().map(of).collect()
}

fn wrong(code: SqlState, message: String) -> SqlError {
    SqlError::new(code, message)
}

fn invalid(message: String) -> SqlError {
    wrong(states::INVALID_PARAMETER_VALUE, message)
}

/// `defGetBoolean` of the text of an option.
pub fn boolean(name: &str, value: Option<&str>) -> SqlResult<bool> {
    match value.map(str::to_ascii_lowercase).as_deref() {
        None | Some("true" | "on") => Ok(true),
        Some("false" | "off") => Ok(false),
        _ => Err(wrong(states::SYNTAX_ERROR, format!("{name} requires a Boolean value"))),
    }
}

/// A cost, as `parse_real` reads it.
pub fn cost(s: &mut Session, text: &str) -> SqlResult<Option<f64>> {
    (s.slot::<WrittenNumbers>().real)(text)
}

/// A number of rows, as `parse_int` reads it.
pub fn count(s: &mut Session, text: &str) -> SqlResult<Option<i32>> {
    (s.slot::<WrittenNumbers>().int)(text)
}

fn unknown(name: &str, catalog: Oid) -> SqlResult<SqlError> {
    let error = wrong(states::FDW_INVALID_OPTION_NAME, format!("invalid option \"{name}\""));
    if valid(catalog).next().is_none() {
        return Ok(error.hint("There are no valid options in this context."));
    }
    Ok(match closest_match(name, valid(catalog), MOST_CHANGES)? {
        Some(near) => error.hint(format!("Perhaps you meant the option \"{near}\".")),
        None => error,
    })
}

fn check(
    s: &mut Session,
    catalog: Oid,
    name: &str,
    value: Option<&str>,
    takes: Value,
) -> SqlResult<()> {
    let text = || {
        let message = || format!("{name} requires a parameter");
        value.ok_or_else(|| wrong(states::SYNTAX_ERROR, message()))
    };
    let superuser_only = |message: &str, options: &str| {
        let hint = format!(
            "User mappings with the {options} may only be created or modified by the superuser."
        );
        Err(wrong(states::INSUFFICIENT_PRIVILEGE, message.to_owned()).hint(hint))
    };
    let user = s.user;
    match takes {
        Value::Any => {}
        Value::Boolean => {
            boolean(name, value)?;
        }
        Value::Cost => {
            let text = text()?;
            let message = || format!("invalid value for floating point option \"{name}\": {text}");
            if cost(s, text)?.ok_or_else(|| invalid(message()))? < 0.0 {
                let what = "must be a floating point value greater than or equal to zero";
                return Err(invalid(format!("\"{name}\" {what}")));
            }
        }
        Value::Count => {
            let text = text()?;
            let message = || format!("invalid value for integer option \"{name}\": {text}");
            if count(s, text)?.ok_or_else(|| invalid(message()))? <= 0 {
                let what = "must be an integer value greater than zero";
                return Err(invalid(format!("\"{name}\" {what}")));
            }
        }
        Value::Extensions => {
            extensions(s, text()?, true)?;
        }
        Value::Password => {
            // Anybody can take it away: the user it was of is not known here.
            if !boolean(name, value)? && !is_superuser(s, user)? {
                let options = "password_required option set to false";
                return superuser_only("password_required=false is superuser-only", options);
            }
        }
        Value::Key => {
            if catalog == USER && !is_superuser(s, user)? {
                let options = "sslcert or sslkey options set";
                return superuser_only("sslcert and sslkey are superuser-only", options);
            }
        }
        Value::Sampling => {
            let text = text()?;
            if Sampling::of(text).is_none() {
                let message = format!("invalid value for string option \"{name}\": {text}");
                return Err(invalid(message));
            }
        }
    }
    Ok(())
}

/// The validator of the wrapper.
pub fn validate(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (given, catalog) = (written(call.arg(0)?)?, call.arg_oid(1)?);
    for (name, value) in given {
        if !valid(catalog).any(|known| known == name) {
            return Err(unknown(&name, catalog)?);
        }
        if let Some((_, _, takes)) = OWN.iter().find(|(own, ..)| *own == name) {
            check(s, catalog, &name, value.as_deref(), *takes)?;
        }
    }
    Ok(None)
}

/// `ExtractExtensionList`: the extensions of a list of names. Those that are not there are left out.
pub fn extensions(s: &mut Session, list: &str, warns: bool) -> SqlResult<Vec<Oid>> {
    let names = split_identifiers(list, ',').ok_or_else(|| {
        invalid("parameter \"extensions\" must be a list of extension names".to_owned())
    })?;
    let mut found = Vec::with_capacity(names.len());
    for name in names {
        let extension = get_oid(s, CacheId::Extensionname, &[name.as_str().into()])?;
        if extension.is_valid() {
            found.push(extension);
        } else if warns {
            let text = format!("extension \"{name}\" is not installed");
            s.notice(SqlError::message(Severity::Warning, states::UNDEFINED_OBJECT, text));
        }
    }
    Ok(found)
}

/// How `ANALYZE` takes some rows of a table there: `PgFdwSamplingMethod`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    /// All the rows come and are chosen here.
    Off,
    /// By the version of the other server.
    Auto,
    /// With a condition on `random()`.
    Random,
    /// `TABLESAMPLE SYSTEM`
    System,
    /// `TABLESAMPLE BERNOULLI`
    Bernoulli,
}

impl Sampling {
    /// The one an option names.
    pub fn of(text: &str) -> Option<Sampling> {
        Some(match text {
            "off" => Sampling::Off,
            "auto" => Sampling::Auto,
            "random" => Sampling::Random,
            "system" => Sampling::System,
            "bernoulli" => Sampling::Bernoulli,
            _ => return None,
        })
    }
}
