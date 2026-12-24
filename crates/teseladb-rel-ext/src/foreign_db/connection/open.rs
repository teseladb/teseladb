//! Opens a connection to another server: with which options, and who may.

use std::rc::Rc;

use teseladb_names::rel::foreign_db as names;
use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::foreign::{Mapping, Options, Server};
use teseladb_rel_catalog::lsyscache::get_database_name;
use teseladb_rel_core::remote::{self, Network, Remote, Served};
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_types::encode;

use super::super::options::{boolean, of_connection};
use super::link::Link;

const PASSWORD: &str = "password";
const APPLICATION_NAME: &str = "application_name";
const CLIENT_KEY: &str = "scram_client_key";
const SERVER_KEY: &str = "scram_server_key";
const REQUIRE_AUTH: &str = "require_auth";
/// The only way to come in that can use the keys of the client.
const KEYS_METHOD: &str = "scram-sha-256";

/// The value of an option that says yes or no, if it is there.
fn says(options: &Options, name: &str) -> SqlResult<Option<bool>> {
    let given = options.iter().find(|(known, _)| known == name);
    given.map(|(name, value)| boolean(name, Some(value))).transpose()
}

/// Whether an option of a server is on.
pub(super) fn is_on(server: &Server, name: &str, otherwise: bool) -> SqlResult<bool> {
    // The last one holds.
    let given = server.options.iter().rfind(|(known, _)| known == name);
    given.map_or(Ok(otherwise), |(name, value)| boolean(name, Some(value)))
}

/// `UserMappingPasswordRequired`
fn needs_password(user: &Mapping) -> SqlResult<bool> {
    Ok(says(&user.options, "password_required")?.unwrap_or(true))
}

/// `UseScramPassthrough`: whether the keys of the client are used, as the mapping says or else the server.
pub(super) fn passes_keys(server: &Server, user: &Mapping) -> SqlResult<bool> {
    const NAME: &str = "use_scram_passthrough";
    match says(&user.options, NAME)? {
        Some(on) => Ok(on),
        None => Ok(says(&server.options, NAME)?.unwrap_or(false)),
    }
}

/// `process_pgfdw_appname`: the name of the application with what its escapes stand for.
fn application_name(s: &mut Session, text: &str) -> SqlResult<String> {
    let mut name = String::with_capacity(text.len());
    let mut rest = text.chars();
    while let Some(c) = rest.next() {
        if c != '%' {
            name.push(c);
            continue;
        }
        let served = s.slot::<Served>().clone();
        const UNKNOWN: &str = "[unknown]";
        match rest.next() {
            Some('%') => name.push('%'),
            Some('a') => name.push_str(s.guc.get(APPLICATION_NAME).unwrap_or_default()),
            Some('c') => name.push_str(&format!("{:x}.{:x}", served.started, served.pid)),
            Some('C') => name.push_str(s.guc.get("cluster_name").unwrap_or_default()),
            Some('d') if served.user.is_some() => {
                let database = s.database;
                let database = get_database_name(s, database)?;
                name.push_str(database.as_deref().unwrap_or(UNKNOWN));
            }
            Some('p') => name.push_str(&served.pid.to_string()),
            Some('u') => name.push_str(served.user.as_deref().unwrap_or_default()),
            // One that is wrong gives nothing.
            _ => {}
        }
    }
    Ok(name)
}

fn is(option: &(String, String), name: &str) -> bool {
    option.0 == name
}

/// `construct_connection_params`: the options to connect with.
pub(super) fn parameters(
    s: &mut Session,
    server: &Server,
    user: &Mapping,
) -> SqlResult<Vec<(String, String)>> {
    let mut all = of_connection(&server.options);
    all.extend(of_connection(&user.options));
    // The last one of each name holds, so this one is over that of the server.
    if let Some(name) = s.guc.get(names::APPLICATION_NAME).filter(|name| !name.is_empty()) {
        all.push((APPLICATION_NAME.to_owned(), name.to_owned()));
    }
    // The last name that is not empty once its escapes are replaced.
    let mut at = all.len();
    while let Some(last) = all[..at].iter().rposition(|o| is(o, APPLICATION_NAME)) {
        at = last;
        let given = all[at].1.clone();
        if given.is_empty() {
            continue;
        }
        all[at].1 = application_name(s, &given)?;
        if !all[at].1.is_empty() {
            break;
        }
        all.remove(at);
    }
    all.push(("fallback_application_name".to_owned(), names::NAME.to_owned()));
    all.push(("client_encoding".to_owned(), "UTF8".to_owned()));
    if let Some((client, of_server)) = s.slot::<Served>().scram
        && passes_keys(server, user)?
    {
        all.push((CLIENT_KEY.to_owned(), encode::encode(&client, "base64")?));
        all.push((SERVER_KEY.to_owned(), encode::encode(&of_server, "base64")?));
        // No other way to come in is of use with them.
        all.push((REQUIRE_AUTH.to_owned(), KEYS_METHOD.to_owned()));
    }
    check(s, &all, user)?;
    Ok(all)
}

fn has_password(options: &[(String, String)]) -> bool {
    options.iter().any(|o| is(o, PASSWORD) && !o.1.is_empty())
}

/// `pgfdw_has_required_scram_options`: whether the keys are there and nothing the user gave is over them.
fn has_keys(s: &mut Session, options: &[(String, String)]) -> bool {
    let last = |name: &str| options.iter().rfind(|o| is(o, name)).map(|(_, value)| value.as_str());
    let filled = |name: &str| last(name).is_some_and(|value| !value.is_empty());
    s.slot::<Served>().scram.is_some()
        && filled(CLIENT_KEY)
        && filled(SERVER_KEY)
        && last(REQUIRE_AUTH) == Some(KEYS_METHOD)
}

fn prohibited() -> SqlError {
    let message = "password or GSSAPI delegated credentials required";
    SqlError::new(states::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED, message)
}

/// `check_conn_params`: who is not a superuser has to give a password, and not have the one of the server found for them.
fn check(s: &mut Session, options: &[(String, String)], user: &Mapping) -> SqlResult<()> {
    if is_superuser(s, user.user)?
        || has_password(options)
        || !needs_password(user)?
        || has_keys(s, options)
    {
        return Ok(());
    }
    let ways = "delegate GSSAPI credentials, provide a password, or enable SCRAM pass-through";
    Err(prohibited().detail(format!("Non-superusers must {ways} in user mapping.")))
}

/// `pgfdw_security_check`: the other server has to have asked for the password.
fn check_opened(
    s: &mut Session,
    options: &[(String, String)],
    user: &Mapping,
    remote: &dyn Remote,
) -> SqlResult<()> {
    if is_superuser(s, user.user)?
        || remote.delegation_used()
        || !needs_password(user)?
        || (remote.password_used() && has_password(options))
        || has_keys(s, options)
    {
        return Ok(());
    }
    let why = "if the server does not request a password or use GSSAPI with delegated credentials";
    let what = "authentication method must be changed or password_required=false set";
    Err(prohibited()
        .detail(format!("Non-superuser cannot connect {why}."))
        .hint(format!("Target server's {what} in the user mapping attributes.")))
}

/// `connect_pg_server`
pub(super) fn open(s: &mut Session, server: &Server, user: &Mapping) -> SqlResult<Rc<Link>> {
    let mut options = parameters(s, server, user)?;
    // Only the known ones go: a later one could do here what a role has no right to.
    if let Some((name, _)) =
        options.iter().find(|(name, _)| !remote::OPTIONS.iter().any(|known| known.name == name))
    {
        let message = format!("permission denied to set connection option \"{name}\"");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    // One without a value says nothing, and the one before it holds.
    options.retain(|(_, value)| !value.is_empty());
    let remote = Network::of(s)?.connect(s, &options)?.map_err(|why| {
        let message = format!("could not connect to server \"{}\"", server.name);
        SqlError::new(states::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION, message)
            .detail(why.trim_end_matches('\n'))
    })?;
    check_opened(s, &options, user, &*remote)?;
    let link = Link::new(remote);
    configure(s, &link)?;
    Ok(link)
}

/// `configure_remote_session`: what the values and the names of the statements mean there does not depend on its settings.
fn configure(s: &mut Session, link: &Link) -> SqlResult<()> {
    const WITH_INTERVALS: i32 = 80_400;
    const WITH_THREE_DIGITS: i32 = 90_000;
    let version = link.version();
    link.command(s, "SET search_path = pg_catalog")?;
    // Every server knows this zone, whatever its database of zones.
    link.command(s, "SET timezone = 'GMT'")?;
    link.command(s, "SET datestyle = ISO")?;
    if version >= WITH_INTERVALS {
        link.command(s, names::INTERVALS)?;
    }
    let digits = if version >= WITH_THREE_DIGITS { 3 } else { 2 };
    link.command(s, &format!("SET extra_float_digits = {digits}"))
}
