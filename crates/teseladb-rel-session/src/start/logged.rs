//! Translated from libpq/auth.c, tcop/backend_startup.c, `PerformAuthentication` of utils/init/postinit.c and
//! `log_disconnections` of the reference (see NOTICE): the connections that go to the log of the node.

use teseladb_rel_core::session::SystemUser;
use teseladb_rel_core::{Session, Severity, SqlError, states};
use teseladb_sqlwire::rel::hba::{Method, Rule};
use teseladb_sqlwire::rel::start::{Replication, Startup};

use super::Client;
use crate::node::activity;
use crate::{channel, guc};

const MICROS: i64 = 1_000_000;

/// The part of a start that can go to the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Aspect {
    Receipt,
    Authentication,
    Authorization,
    Durations,
}

/// What the end of a connection says of it.
#[derive(Clone, Debug, Default)]
struct Connected {
    user: String,
    database: String,
    from: String,
    started: i64,
    /// When the client was accepted.
    accepted: i64,
}

/// The slot of the connection, once it was accepted.
#[derive(Clone, Debug, Default)]
struct Known(Option<Connected>);

/// Whether `log_connections` names a part of the start.
fn is_wanted(s: &mut Session, aspect: Aspect) -> bool {
    let words = guc::split(s.guc.get("log_connections").unwrap_or_default());
    words.unwrap_or_default().iter().any(|word| {
        let word = word.to_ascii_lowercase();
        match (&*word, aspect) {
            ("all", _)
            | ("receipt", Aspect::Receipt)
            | ("authentication", Aspect::Authentication)
            | ("authorization", Aspect::Authorization)
            | ("setup_durations", Aspect::Durations) => true,
            ("on" | "true" | "yes" | "1", aspect) => aspect != Aspect::Durations,
            _ => false,
        }
    })
}

/// The client is not told: only the log of the node.
fn say(s: &mut Session, text: String) {
    if let Ok(channel) = channel::of(s) {
        let said = SqlError::message(Severity::Log, states::SUCCESSFUL_COMPLETION, text);
        channel.port().log(&said);
    }
}

/// The host of a client, and its port after `before`.
fn from(client: &Client, before: &str) -> String {
    match client.address {
        Some(address) => format!("host={}{before}{}", address.to_canonical(), client.port),
        None => "host=[local]".to_owned(),
    }
}

/// A connection came.
pub(super) fn received(s: &mut Session, client: &Client) {
    let started = channel::of(s).map_or(0, |c| c.port().now());
    let from = from(client, " port=");
    if is_wanted(s, Aspect::Receipt) {
        say(s, format!("connection received: {from}"));
    }
    s.slot::<Known>().0 = Some(Connected { from, started, ..Connected::default() });
}

/// The name of a method in the rules.
pub(super) fn name(method: Method) -> &'static str {
    match method {
        Method::Trust => "trust",
        Method::Reject => "reject",
        Method::Password => "password",
        Method::Md5 => "md5",
        Method::Scram => "scram-sha-256",
        Method::Ldap => "ldap",
        Method::Cert => "cert",
        Method::OAuth => "oauth",
    }
}

/// Who the client proved to be, which is not always its role; `None` when its rule asks for nothing: `set_authn_id`.
pub(super) fn identity(rule: &Rule, user: &str, certificate: Option<&str>) -> Option<String> {
    let part = |name| rule.option(name).unwrap_or_default();
    match rule.method {
        Method::Trust | Method::Reject => None,
        Method::Cert => Some(certificate.unwrap_or(user).to_owned()),
        Method::Ldap => Some(format!("{}{user}{}", part("ldapprefix"), part("ldapsuffix"))),
        Method::Password | Method::Md5 | Method::Scram | Method::OAuth => Some(user.to_owned()),
    }
}

/// The client proved who it is, or its rule asks for nothing.
pub(super) fn authenticated(
    s: &mut Session,
    rule: &Rule,
    startup: &Startup,
    identity: Option<String>,
) {
    let now = channel::of(s).map_or(0, |c| c.port().now());
    if let Some(known) = &mut s.slot::<Known>().0 {
        (known.user, known.database) = (startup.user.clone(), startup.database.clone());
        known.accepted = now;
    }
    if is_wanted(s, Aspect::Authentication) {
        let (who, user) = match &identity {
            Some(identity) => ("identity", identity),
            None => ("user", &startup.user),
        };
        let (method, line) = (name(rule.method), rule.line);
        say(
            s,
            format!(
                "connection authenticated: {who}=\"{user}\" method={method} (pg_hba.conf:{line})"
            ),
        );
    }
    s.slot::<SystemUser>().0 = identity.map(|id| format!("{}:{id}", name(rule.method)));
    if is_wanted(s, Aspect::Authorization) {
        let mut text = if startup.replication == Replication::No {
            format!("connection authorized: user={} database={}", startup.user, startup.database)
        } else {
            format!("replication connection authorized: user={}", startup.user)
        };
        let application = startup.settings.iter().find(|(name, _)| name == "application_name");
        if let Some((_, name)) = application {
            text.push_str(&format!(" application_name={}", guc::clean_ascii(name)));
        }
        let mut encryption = None;
        activity::note(s, |a| encryption = a.encryption.clone());
        if let Some(e) = encryption {
            let (version, cipher, bits) = (e.version, e.cipher, e.bits);
            text.push_str(&format!(
                " SSL enabled (protocol={version}, cipher={cipher}, bits={bits})"
            ));
        }
        say(s, text);
    }
}

/// The session takes statements.
pub(super) fn ready(s: &mut Session) {
    if !is_wanted(s, Aspect::Durations) {
        return;
    }
    let Some(known) = s.slot::<Known>().0.clone() else { return };
    let now = channel::of(s).map_or(0, |c| c.port().now());
    let millis = |from: i64, to: i64| to.saturating_sub(from).max(0) as f64 / 1000.0;
    let (total, proved) = (millis(known.started, now), millis(known.started, known.accepted));
    // A connection has no process of its own to start.
    say(
        s,
        format!(
            "connection ready: setup total={total:.3} ms, fork=0.000 ms, authentication={proved:.3} ms"
        ),
    );
}

/// The connection ends.
pub(crate) fn ended(s: &mut Session) {
    let Some(known) = s.slot::<Known>().0.take() else { return };
    if known.user.is_empty() || !s.guc.on("log_disconnections", false) {
        return;
    }
    let took = channel::of(s).map_or(0, |c| c.port().now()).saturating_sub(known.started).max(0);
    let (seconds, millis) = (took / MICROS, took % MICROS / 1000);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    let Connected { user, database, from, .. } = known;
    say(
        s,
        format!(
            "disconnection: session time: {hours}:{minutes:02}:{seconds:02}.{millis:03} user={user} database={database} {from}"
        ),
    );
}
