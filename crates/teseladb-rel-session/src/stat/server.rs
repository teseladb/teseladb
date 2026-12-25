//! Translated from storage/ipc/signalfuncs.c, utils/adt/hbafuncs.c, utils/activity/wait_event_funcs.c,
//! utils/misc/pg_config.c and a part of utils/adt/misc.c of the reference (see NOTICE): the functions that tell or change
//! something of the server.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::rc::Rc;

use teseladb_names::rel;
use teseladb_rel_catalog::acl::{has_privs_of_role, is_superuser};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{CacheId, pg_authid, pg_database, pg_type};
use teseladb_rel_core::{
    Datum, FnCall, Oid, PgFn, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_nodes::hooks::StatementContext;
use teseladb_sqlwire::rel::hba::{Address, ClientCert, Kind, Method, Rule, Token, parse_lines};

use super::Given;
use crate::channel::{self, Stop};
use crate::logical;
use crate::node::activity::{self, now_one};
use crate::node::{Answer, Ask, peers};

/// The functions, by `prosrc`.
pub const FUNCTIONS: &[(&str, PgFn)] = &[
    ("pg_cancel_backend", cancel),
    ("pg_terminate_backend", terminate),
    ("pg_reload_conf", reload),
    ("pg_rotate_logfile", rotate),
    ("pg_hba_file_rules", rules),
    ("pg_ident_file_mappings", mappings),
    ("pg_get_wait_events", wait_events),
    ("pg_config", config),
    ("pg_postmaster_start_time", |s, _| Ok(Some(Datum::Int8(facts(s)?.started())))),
    ("pg_conf_load_time", |s, _| Ok(Some(Datum::Int8(facts(s)?.loaded())))),
    ("current_database", |s, _| {
        let database = s.database;
        let row = s.lookup(CacheId::Databaseoid, &[database.into()])?;
        row.map(|row| row.need(pg_database::DATNAME).cloned()).transpose()
    }),
    ("current_query", |s, _| Ok(s.slot::<StatementContext>().text.as_deref().map(Datum::text))),
    ("pg_sleep", sleep),
    // No node follows another by its files.
    ("pg_stat_get_wal_receiver", |_, _| Ok(None)),
    ("pg_current_logfile", log_file),
    ("pg_current_logfile_1arg", log_file),
];

/// The events that a session waits for, as the reference tells them: the kind, the name and what it is.
const EVENTS: &str = include_str!("wait_events.tsv");
/// What `pg_config` tells: how the reference was built, which is not written down here but for the version.
const CONFIG: [&str; 22] = [
    "BINDIR",
    "DOCDIR",
    "HTMLDIR",
    "INCLUDEDIR",
    "PKGINCLUDEDIR",
    "INCLUDEDIR-SERVER",
    "LIBDIR",
    "PKGLIBDIR",
    "LOCALEDIR",
    "MANDIR",
    "SHAREDIR",
    "SYSCONFDIR",
    "PGXS",
    "CONFIGURE",
    "CC",
    "CPPFLAGS",
    "CFLAGS",
    "CFLAGS_SL",
    "LDFLAGS",
    "LDFLAGS_EX",
    "LDFLAGS_SL",
    "LIBS",
];
/// How often to look whether a session ended, in milliseconds.
const LOOK: i64 = 100;
/// The longest that a sleep waits at once, in microseconds.
const LONGEST: i64 = 600_000_000;

/// What the node knows of itself.
pub trait Facts {
    /// When it started, in microseconds since 2000.
    fn started(&self) -> i64;
    /// When its settings were last read.
    fn loaded(&self) -> i64;
    /// The file of the rules of the connections and its text now, or why it cannot be read.
    fn rules(&self) -> SqlResult<(String, String)>;
}

#[derive(Default)]
struct Slot(Option<Rc<dyn Facts>>);

/// Gives a session its node.
pub fn attach(s: &mut Session, facts: Rc<dyn Facts>) {
    logical::admin::attach(s, facts.started());
    s.slot::<Slot>().0 = Some(facts);
}

fn facts(s: &mut Session) -> SqlResult<Rc<dyn Facts>> {
    s.slot::<Slot>().0.clone().ok_or_else(|| SqlError::internal("the session has no server"))
}

fn warn(s: &mut Session, text: String) {
    s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
}

/// Asks a session to stop something, if the user can: `pg_signal_backend`. Gives whether it was there.
fn signal(s: &mut Session, backend: i32, why: Stop, denied: &Denied) -> SqlResult<bool> {
    let missing = |s: &mut Session| {
        warn(s, format!("PID {backend} is not a {} backend process", rel::PRODUCT));
        Ok(false)
    };
    let Some(of) = now_one(s, backend)? else { return missing(s) };
    let user = s.user;
    let refuse = |detail: String| {
        Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, denied.message).detail(detail))
    };
    if !of.user.is_valid() || is_superuser(s, of.user)? {
        if !is_superuser(s, user)? {
            return refuse(denied.superuser.replace("%s", "SUPERUSER"));
        }
    } else {
        let signalers = Oid(pg_authid::ROLE_PG_SIGNAL_BACKEND as u32);
        if !has_privs_of_role(s, user, of.user)? && !has_privs_of_role(s, user, signalers)? {
            return refuse(denied.other.replace("%s", "pg_signal_backend"));
        }
    }
    let answers = peers(s)?.ask(&Ask::Stop(backend, why))?;
    if answers.contains(&Answer::Found(true)) {
        return Ok(true);
    }
    missing(s)
}

/// The words of a refusal.
struct Denied {
    message: &'static str,
    superuser: &'static str,
    other: &'static str,
}

fn cancel(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let denied = Denied {
        message: "permission denied to cancel query",
        superuser: "Only roles with the %s attribute may cancel queries of roles with the %s attribute.",
        other: "Only roles with privileges of the role whose query is being canceled or with privileges of the \"%s\" \
                role may cancel this query.",
    };
    Ok(Some(Datum::Bool(signal(s, call.arg_i32(0)?, Stop::Cancel, &denied)?)))
}

fn terminate(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    // The reference keeps 32 bits of it.
    let (backend, timeout) = (call.arg_i32(0)?, call.arg_i64(1)? as i32);
    if timeout < 0 {
        let message = "\"timeout\" must not be negative";
        return Err(SqlError::new(states::NUMERIC_VALUE_OUT_OF_RANGE, message));
    }
    let denied = Denied {
        message: "permission denied to terminate process",
        superuser: "Only roles with the %s attribute may terminate processes of roles with the %s attribute.",
        other: "Only roles with privileges of the role whose process is being terminated or with privileges of the \
                \"%s\" role may terminate this process.",
    };
    let done = signal(s, backend, Stop::Terminate, &denied)?;
    if !done || timeout == 0 {
        return Ok(Some(Datum::Bool(done)));
    }
    let mut left = i64::from(timeout);
    while left > 0 {
        if now_one(s, backend)?.is_none() {
            return Ok(Some(Datum::Bool(true)));
        }
        let time = left.min(LOOK);
        s.env().sleep(time.cast_unsigned() * 1000)?;
        left -= time;
    }
    let plural = if timeout == 1 { "" } else { "s" };
    warn(
        s,
        format!(
            "backend with PID {backend} did not terminate within {timeout} millisecond{plural}"
        ),
    );
    Ok(Some(Datum::Bool(false)))
}

fn reload(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    peers(s)?.tell(&Ask::Reload);
    Ok(Some(Datum::Bool(true)))
}

fn rotate(s: &mut Session, _: &mut FnCall<'_>) -> Given {
    warn(s, "rotation not possible because log collection not active".to_owned());
    Ok(Some(Datum::Bool(false)))
}

/// The node writes its log to its standard output and not to files.
fn log_file(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    if let Some(format) = call.arg_opt(0) {
        let format = format.as_str()?;
        if !["stderr", "csvlog", "jsonlog"].contains(&format) {
            let message = format!("log format \"{format}\" is not supported");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message)
                .hint("The supported log formats are \"stderr\", \"csvlog\", and \"jsonlog\"."));
        }
    }
    Ok(None)
}

fn sleep(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let seconds = call.arg(0)?.as_f64()?;
    let void = || Ok(Some(Datum::text("")));
    if seconds.is_nan() || seconds <= 0.0 {
        return void();
    }
    let time = (seconds * 1e6).ceil().min((i64::MAX / 2) as f64) as i64;
    let end = s.env().now().saturating_add(time);
    channel::tell(s);
    activity::note(s, |a| a.wait = Some(("Timeout".to_owned(), "PgSleep".to_owned())));
    let slept = sleep_until(s, end);
    activity::note(s, |a| a.wait = None);
    slept.and_then(|()| void())
}

fn sleep_until(s: &mut Session, end: i64) -> SqlResult<()> {
    loop {
        s.env().check()?;
        let left = end - s.env().now();
        if left <= 0 {
            return Ok(());
        }
        s.env().sleep(left.min(LONGEST).cast_unsigned())?;
    }
}

fn wait_events(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let line = |line: &str| {
        let text = |t: &str| Some(Datum::text(t.replace("{product}", rel::PRODUCT_LOWER)));
        Row(line.splitn(3, '\t').map(text).collect())
    };
    call.state.set.rows = Some(EVENTS.lines().map(line).collect());
    Ok(None)
}

fn config(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    let version = format!("{} {}", rel::PRODUCT, rel::VERSION);
    let row = |name, value: &str| Row(vec![Some(Datum::text(name)), Some(Datum::text(value))]);
    let mut rows: Vec<Row> = CONFIG.into_iter().map(|name| row(name, "not recorded")).collect();
    rows.push(row("VERSION", &version));
    call.state.set.rows = Some(rows);
    Ok(None)
}

/// An array of texts.
fn texts(s: &mut Session, texts: impl Iterator<Item = String>) -> SqlResult<Datum> {
    let layout = s.type_info(pg_type::TEXTOID)?.layout;
    Array::vector(pg_type::TEXTOID, texts.map(|t| Some(Datum::text(t))).collect()).to_datum(layout)
}

/// The mask of a network, at the top of its number.
fn mask_text(address: IpAddr, mask: u128) -> String {
    match address {
        IpAddr::V4(_) => Ipv4Addr::from((mask >> 96) as u32).to_string(),
        IpAddr::V6(_) => Ipv6Addr::from(mask).to_string(),
    }
}

/// The options of a rule, as `get_hba_options` puts them.
fn options(rule: &Rule) -> Vec<String> {
    let mut out = Vec::new();
    let mut add = |name: &str| {
        if let Some(value) = rule.option(name) {
            // What is only on or off is told when it is on.
            let value = match name {
                "ldaptls" if value != "1" => return,
                "ldaptls" => "true",
                _ => value,
            };
            out.push(format!("{name}={value}"));
        }
    };
    add("map");
    let cert = match rule.client_cert {
        ClientCert::Off => None,
        ClientCert::Ca => Some("verify-ca"),
        ClientCert::Full => Some("verify-full"),
    };
    if rule.method == Method::Ldap {
        for name in [
            "ldapserver",
            "ldapport",
            "ldapscheme",
            "ldaptls",
            "ldapprefix",
            "ldapsuffix",
            "ldapbasedn",
            "ldapbinddn",
            "ldapbindpasswd",
            "ldapsearchattribute",
            "ldapsearchfilter",
        ] {
            add(name);
        }
    }
    if rule.method == Method::OAuth {
        ["issuer", "scope", "validator"].into_iter().for_each(add);
    }
    if let Some(cert) = cert {
        let after_map = usize::from(rule.has_map());
        out.insert(after_map, format!("clientcert={cert}"));
    }
    out
}

fn rule_row(s: &mut Session, number: usize, file: &str, rule: &Rule) -> SqlResult<Row> {
    let names = |tokens: &[Token]| tokens.iter().map(|t| t.text.clone()).collect::<Vec<_>>();
    let int = |n: usize| Some(Datum::Int4(i32::try_from(n).unwrap_or(i32::MAX)));
    let (address, mask) = match &rule.address {
        // A local one has no address.
        _ if rule.kind == Kind::Local => (None, None),
        Address::All => (Some("all".to_owned()), None),
        Address::SameHost => (Some("samehost".to_owned()), None),
        Address::SameNet => (Some("samenet".to_owned()), None),
        Address::Name(name) => (Some(name.clone()), None),
        Address::Network(at, mask) => (Some(at.to_string()), Some(mask_text(*at, *mask))),
    };
    let options = options(rule);
    let kind = match rule.kind {
        Kind::Local => "local",
        Kind::Host => "host",
        Kind::Tls => "hostssl",
        Kind::Plain => "hostnossl",
    };
    let method = match rule.method {
        Method::Trust => "trust",
        Method::Reject => "reject",
        Method::Password => "password",
        Method::Md5 => "md5",
        Method::Scram => "scram-sha-256",
        Method::Ldap => "ldap",
        Method::Cert => "cert",
        Method::OAuth => "oauth",
    };
    Ok(Row(vec![
        int(number),
        Some(Datum::text(file)),
        int(rule.line),
        Some(Datum::text(kind)),
        Some(texts(s, names(&rule.databases).into_iter())?),
        Some(texts(s, names(&rule.roles).into_iter())?),
        address.map(Datum::text),
        mask.map(Datum::text),
        Some(Datum::text(method)),
        if options.is_empty() { None } else { Some(texts(s, options.into_iter())?) },
        None,
    ]))
}

fn rules(s: &mut Session, call: &mut FnCall<'_>) -> Given {
    let (file, text) = facts(s)?.rules()?;
    let mut rows = Vec::new();
    let mut number = 0;
    for (line, read) in parse_lines(&text) {
        match read {
            Ok(rule) => {
                number += 1;
                rows.push(rule_row(s, number, &file, &rule)?);
            }
            Err(e) => {
                let mut row = vec![None; 11];
                row[1] = Some(Datum::text(&file));
                row[2] = Some(Datum::Int4(i32::try_from(line).unwrap_or(i32::MAX)));
                row[10] = Some(Datum::text(&e.message));
                rows.push(Row(row));
            }
        }
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

/// The node has no file of maps of names, which is as if it had none in it.
fn mappings(_: &mut Session, call: &mut FnCall<'_>) -> Given {
    call.state.set.rows = Some(Vec::new());
    Ok(None)
}
