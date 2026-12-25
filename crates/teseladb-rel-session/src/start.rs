//! Translated from utils/init/postinit.c, from `InitializeSessionUserId` of utils/init/miscinit.c and from
//! `get_role_password` of libpq/crypt.c of the reference (see NOTICE): a connection becomes a session. Its role proves who
//! it is by the rule that fits it, and then the role and the database let it in.
//!
//! The session is made before, with no role and in no database: only the catalogs that all the databases share are read
//! until the client is who it says.

mod logged;
mod proof;

pub use proof::Proof;
pub(crate) use proof::proves;

use core::net::{IpAddr, SocketAddr};
use std::cell::RefCell;

use teseladb_rel_catalog::acl;
use teseladb_rel_catalog::lock::ROW_EXCLUSIVE;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_core::ids::{pg_authid, pg_database};
use teseladb_rel_core::remote::Served;
use teseladb_rel_core::{
    CacheId, Datum, Oid, Row, Session, Severity, SqlError, SqlResult, functions, states,
};
use teseladb_rel_txn::xact::block;
use teseladb_rel_types::inet::{Connection, Inet};
use teseladb_sqlwire::rel::auth::{CertNames, Exchange, Known, Next, no_rule};
use teseladb_sqlwire::rel::cancel::CancelKey;
use teseladb_sqlwire::rel::frame::Message;
use teseladb_sqlwire::rel::hba::{self, Lookup, Peer, Rule};
use teseladb_sqlwire::rel::out::{self, AuthRequest};
use teseladb_sqlwire::rel::password;
use teseladb_sqlwire::rel::start::{self, Replication, Startup};
use teseladb_sqlwire::rel::tag;

use crate::encoding::Encoding;
use crate::{channel, dispatch, guc, limits, stat};

/// `ACL_CONNECT`.
const CONNECT: u64 = 1 << 11;
/// The limit of connections of a database that was being dropped.
const INVALID_LIMIT: i32 = -2;
/// The collation `C`.
const C_COLLATION: Oid = Oid(950);
const MICROS: i64 = 1_000_000;
/// The seconds from 1970 to 2000.
const UNIX_TO_2000: i64 = 946_684_800;
const MINUTE: i64 = 60;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// Whose connections are counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Of {
    /// Of a role.
    Role(Oid),
    /// Of a database.
    Database(Oid),
}

/// What the node says to a connection that starts.
pub trait Site {
    /// The rules of the node, in order.
    fn rules(&self) -> Vec<Rule>;
    /// How many connections there are in the cluster, with this one, once it counts among them.
    fn connections(&self, of: Of) -> SqlResult<i64>;
    /// This connection is of a role and of a database from now on.
    fn count(&self, role: Oid, database: Oid) -> SqlResult<()>;
    /// How many more connections the node takes.
    fn places(&self) -> i64;
    /// Whether an address is of a host, by its name.
    fn is_at(&self, address: IpAddr, name: &str) -> bool;
    /// The addresses of the node with the bits of their networks.
    fn interfaces(&self) -> Vec<(IpAddr, u8)>;
    /// Whether the directory of a rule takes a password.
    fn check_directory(&self, rule: &Rule, user: &str, password: &str) -> SqlResult<bool>;
    /// Whether the issuer of a rule takes a token.
    fn check_token(&self, rule: &Rule, user: &str, token: &str) -> SqlResult<bool>;
    /// Whether the node was started without security: where a rule lets anybody in, whoever says which role it is comes in
    /// as that one, whatever else it gives.
    fn asks_nobody(&self) -> bool {
        false
    }
}

/// Where a connection comes from and what it brings.
#[derive(Clone, Debug, Default)]
pub struct Client {
    /// Its address; `None` for a local one.
    pub address: Option<IpAddr>,
    /// Its port.
    pub port: u16,
    /// The address and the port it connected to.
    pub server: Option<SocketAddr>,
    /// Whether it is encrypted.
    pub encrypted: bool,
    /// Its certificate, if it gave a valid one.
    pub certificate: Option<CertNames>,
    /// The hash of the certificate of the node.
    pub binding: Option<Vec<u8>>,
    /// The random part of the node in the exchange.
    pub nonce: String,
    /// What makes up the salt of the roles that are not there.
    pub decoy_key: [u8; 32],
}

/// What follows in a start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// The client has to answer.
    Wait,
    /// The session takes statements.
    Ready,
}

/// A connection that becomes a session.
pub struct Login {
    startup: Startup,
    key: CancelKey,
    exchange: Option<Exchange>,
    /// The notices of the start, which go after the client is accepted.
    warnings: Vec<SqlError>,
    /// Why the secret of the role is no good, for the log.
    reason: Option<String>,
    /// The address of the client.
    address: Option<IpAddr>,
    /// The whole name of the certificate of the client.
    whole: Option<String>,
    /// Whether the role is a superuser, once it is known.
    superuser: bool,
    /// By which door of the HTTP port it comes, if it is not a connection.
    pub(crate) door: Option<limits::Door>,
}

#[cold]
fn fatal(code: teseladb_rel_core::SqlState, message: impl Into<String>) -> SqlError {
    SqlError::message(Severity::Fatal, code, message)
}

/// An address as a value has it, with a whole mask.
pub(crate) fn inet(address: IpAddr) -> Inet {
    match address.to_canonical() {
        IpAddr::V4(a) => Inet::v4(a.octets()),
        IpAddr::V6(a) => Inet { is_v6: true, bits: 128, address: a.octets() },
    }
}

/// What the rules ask, over the catalogs. What cannot be known does not fit.
struct Reader<'a> {
    s: RefCell<&'a mut Session>,
    site: &'a dyn Site,
}

impl Lookup for Reader<'_> {
    fn is_member(&self, role: &str, group: &str) -> bool {
        let s = &mut **self.s.borrow_mut();
        let mut found = || {
            let (role, group) = (acl::role_oid(s, role, true)?, acl::role_oid(s, group, true)?);
            Ok::<_, SqlError>(
                role.is_valid()
                    && group.is_valid()
                    && acl::is_member_of_role_nosuper(s, role, group)?,
            )
        };
        found().unwrap_or(false)
    }

    fn fits(&self, expression: &str, text: &str) -> bool {
        let args = [Some(Datum::text(text)), Some(Datum::text(expression))];
        let found = self.s.borrow_mut().call(functions::F_TEXTREGEXEQ, C_COLLATION, &args);
        matches!(found, Ok(Some(v)) if v.as_bool().unwrap_or(false))
    }

    fn is_at(&self, address: IpAddr, name: &str) -> bool {
        self.site.is_at(address, name)
    }

    fn interfaces(&self) -> Vec<(IpAddr, u8)> {
        self.site.interfaces()
    }
}

/// Runs something in a transaction of its own.
fn in_transaction<T>(
    s: &mut Session,
    f: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    block::start_transaction_command(s)?;
    let value = f(s)?;
    block::commit_transaction_command(s)?;
    Ok(value)
}

/// How long is left of something, in its largest unit.
fn left_in_words(seconds: i64) -> Option<String> {
    let units = [(DAY, "day"), (HOUR, "hour"), (MINUTE, "minute")];
    let (size, unit) = units.into_iter().find(|(size, _)| seconds >= *size)?;
    let n = seconds / size;
    Some(format!("{n} {unit}{}", if n == 1 { "" } else { "s" }))
}

/// The connection of a session ends: tells the log, if it was asked for.
pub(crate) fn ended(s: &mut Session) {
    logged::ended(s);
}

impl Login {
    /// The start of a connection that said what it wants.
    pub fn new(startup: Startup, key: CancelKey) -> Login {
        Login {
            startup,
            key,
            exchange: None,
            warnings: Vec::new(),
            reason: None,
            address: None,
            whole: None,
            superuser: false,
            door: None,
        }
    }

    /// Whether its client is a superuser, once it is in.
    pub fn is_superuser(&self) -> bool {
        self.superuser
    }

    /// The database the client asked for.
    pub fn database(&self) -> &str {
        &self.startup.database
    }

    /// The name of the method of its rule, once it has one.
    pub fn method(&self) -> Option<&'static str> {
        self.exchange.as_ref().map(|exchange| logged::name(exchange.rule().method))
    }

    /// Asks the client for what its rule needs.
    pub fn begin(
        &mut self,
        s: &mut Session,
        site: &dyn Site,
        client: Client,
    ) -> SqlResult<Progress> {
        let (exchange, next) = self.starts(s, site, client)?;
        self.exchange = Some(exchange);
        self.follow(s, site, next)
    }

    /// The session is of a client from now on, whose rule is found.
    fn starts(
        &mut self,
        s: &mut Session,
        site: &dyn Site,
        client: Client,
    ) -> SqlResult<(Exchange, Next)> {
        channel::of(s)?.statement_started();
        *s.slot::<Connection>() = Connection {
            client: client.address.map(|a| (inet(a), client.port)),
            server: client
                .server
                .filter(|_| client.address.is_some())
                .map(|a| (inet(a.ip()), a.port())),
        };
        self.address = client.address;
        self.whole = client.certificate.as_ref().and_then(|names| names.whole.clone());
        let met = in_transaction(s, |s| {
            guc::start_cluster(s)?;
            logged::received(s, &client);
            self.meet(s, site, client)
        });
        met.flatten().map_err(as_fatal)
    }

    /// The method of the rule that fits a client, which is not told of it yet, or the error for it.
    fn meet(
        &mut self,
        s: &mut Session,
        site: &dyn Site,
        client: Client,
    ) -> SqlResult<SqlResult<(Exchange, Next)>> {
        let startup = self.startup.clone();
        let peer = Peer {
            address: client.address,
            encrypted: client.encrypted,
            user: &startup.user,
            database: &startup.database,
            replication: startup.replication,
        };
        let rules = site.rules();
        let reader = Reader { s: RefCell::new(&mut *s), site };
        let Some(rule) = hba::find(&rules, &peer, &reader) else { return Ok(Err(no_rule(&peer))) };
        let secret = self.secret(s)?;
        let known = Known {
            secret: secret.as_deref(),
            certificate: client.certificate,
            binding: client.binding,
            nonce: client.nonce,
            decoy_key: client.decoy_key,
        };
        Ok(Exchange::new(rule, &peer, known))
    }

    /// Goes on with the answer of the client.
    pub fn answer(&mut self, s: &mut Session, site: &dyn Site, m: &Message) -> SqlResult<Progress> {
        if m.tag != tag::AUTH {
            let message = format!("expected password response, got message type {}", m.tag);
            return Err(fatal(states::PROTOCOL_VIOLATION, message));
        }
        let next = match self.exchange()?.answer(&m.body) {
            Ok(next) => next,
            Err(e) => return Err(self.explained(s, e)),
        };
        self.follow(s, site, next)
    }

    fn exchange(&mut self) -> SqlResult<&mut Exchange> {
        self.exchange.as_mut().ok_or_else(|| SqlError::internal("the client did not start"))
    }

    /// Tells only the log why the secret was no good.
    fn explained(&mut self, s: &mut Session, e: SqlError) -> SqlError {
        if let (Some(reason), Ok(channel)) = (self.reason.take(), channel::of(s)) {
            channel.port().log(&SqlError::message(Severity::Log, e.code, reason));
        }
        e
    }

    fn follow(&mut self, s: &mut Session, site: &dyn Site, next: Next) -> SqlResult<Progress> {
        let mut next = next;
        let user = self.startup.user.clone();
        loop {
            let good = match next {
                Next::Ask(request) => {
                    let channel = channel::of(s)?;
                    channel.write(s, |out| out::authentication(out, &request))?;
                    channel.flush(s)?;
                    return Ok(Progress::Wait);
                }
                Next::Accepted(requests) => {
                    if self.exchange()?.by_md5() && s.guc.on("md5_password_warnings", true) {
                        let message = "authenticated with an MD5-encrypted password";
                        let warning =
                            SqlError::message(Severity::Warning, states::WARNING, message);
                        self.warnings.push(warning.detail(password::deprecated()));
                    }
                    let channel = channel::of(s)?;
                    for request in requests.iter().chain([&AuthRequest::Ok]) {
                        channel.write(s, |out| out::authentication(out, request))?;
                    }
                    let rule = self.exchange()?.rule().clone();
                    let identity = logged::identity(&rule, &user, self.whole.as_deref());
                    logged::authenticated(s, &rule, &self.startup, identity);
                    self.enter(s, site).map_err(as_fatal)?;
                    return Ok(Progress::Ready);
                }
                Next::CheckDirectory(password) => {
                    let rule = self.exchange()?.rule().clone();
                    site.check_directory(&rule, &user, &password)?
                }
                Next::CheckToken(token) => {
                    let rule = self.exchange()?.rule().clone();
                    site.check_token(&rule, &user, &token)?
                }
            };
            next = self.exchange()?.checked(good)?;
        }
    }

    /// The secret of the role, if it has one that is good now.
    fn secret(&mut self, s: &mut Session) -> SqlResult<Option<String>> {
        let role = &self.startup.user;
        let Some(row) = s.lookup(CacheId::Authname, &[Datum::text(role)])? else {
            self.reason = Some(format!("Role \"{role}\" does not exist."));
            return Ok(None);
        };
        let Some(secret) = row.get(pg_authid::ROLPASSWORD) else {
            self.reason = Some(format!("User \"{role}\" has no password assigned."));
            return Ok(None);
        };
        let secret = secret.as_str()?.to_owned();
        let Some(until) = row.get(pg_authid::ROLVALIDUNTIL) else { return Ok(Some(secret)) };
        let (until, now) = (until.as_i64()?, s.env().now());
        if until < now {
            self.reason = Some(format!("User \"{role}\" has an expired password."));
            return Ok(None);
        }
        let left = until.saturating_sub(now) / MICROS;
        if left < s.guc.int("password_expiration_warning_threshold", 7 * DAY) {
            let time = left_in_words(left).unwrap_or_else(|| "less than 1 minute".to_owned());
            let detail = format!("The password for role \"{role}\" will expire in {time}.");
            let message = "role password will expire soon";
            let warning = SqlError::message(Severity::Warning, states::WARNING, message);
            self.warnings.push(warning.detail(detail));
        }
        Ok(Some(secret))
    }

    /// The role and the database let the client in, and it is told of its session.
    fn enter(&mut self, s: &mut Session, site: &dyn Site) -> SqlResult<()> {
        in_transaction(s, |s| self.enter_database(s, site))?;
        if s.database.is_valid() {
            let now = s.env().now();
            stat::connected(s, now);
            stat::meter::connected(s, &self.startup.database);
        }
        *s.slot::<Served>() = Served {
            pid: self.key.backend.0,
            started: s.env().now().div_euclid(MICROS) + UNIX_TO_2000,
            user: Some(self.startup.user.clone()),
            scram: self.exchange.as_ref().and_then(Exchange::keys),
        };
        for warning in std::mem::take(&mut self.warnings) {
            s.notice(warning);
        }
        guc::report_changes(s)?;
        let channel = channel::of(s)?;
        channel.write(s, |out| out::backend_key(out, &self.key))?;
        // Nobody catches an error of theirs: it ends the session.
        teseladb_rel_lang::event_trigger::login(s)
            .map_err(|e| SqlError { severity: Severity::Fatal, ..e })?;
        logged::ready(s);
        dispatch::ready(s)
    }

    fn enter_database(&mut self, s: &mut Session, site: &dyn Site) -> SqlResult<()> {
        let name = self.startup.user.clone();
        let role = s.lookup(CacheId::Authname, &[Datum::text(&name)])?.ok_or_else(|| {
            let message = format!("role \"{name}\" does not exist");
            fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message)
        })?;
        let oid = role.oid(pg_authid::OID)?;
        (s.user, s.session_user) = (oid, oid);
        if !role.bool(pg_authid::ROLCANLOGIN)? {
            let message = format!("role \"{name}\" is not permitted to log in");
            return Err(fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message));
        }
        let is_superuser = role.bool(pg_authid::ROLSUPER)?;
        self.superuser = is_superuser;
        site.count(oid, Oid::INVALID)?;
        let limit = i64::from(role.need(pg_authid::ROLCONNLIMIT)?.as_i32()?);
        if limit >= 0 && !is_superuser && site.connections(Of::Role(oid))? > limit {
            let message = format!("too many connections for role \"{name}\"");
            return Err(fatal(states::TOO_MANY_CONNECTIONS, message));
        }
        if !is_superuser {
            check_places(s, site, oid)?;
        }
        if self.startup.replication != Replication::No
            && !is_superuser
            && !role.bool(pg_authid::ROLREPLICATION)?
        {
            let message = "permission denied to start WAL sender";
            let detail =
                "Only roles with the REPLICATION attribute may start a WAL sender process.";
            return Err(fatal(states::INSUFFICIENT_PRIVILEGE, message).detail(detail));
        }
        if self.startup.replication != Replication::No {
            dispatch::replicate(s);
        }
        if self.startup.replication != Replication::Physical {
            let found = open_database(s, &self.startup.database)?.oid(pg_database::OID)?;
            // Whoever drops it or copies it either sees this session or has ended by now, and then it is looked for again.
            let address = ObjectAddress::new(pg_database::DATABASE_RELATION_ID, found);
            lock_object(s, address, ROW_EXCLUSIVE)?;
            let gone = |e: SqlError| match e.code {
                states::UNDEFINED_DATABASE => {
                    e.detail("It seems to have just been dropped or renamed.")
                }
                _ => e,
            };
            let database = open_database(s, &self.startup.database).map_err(gone)?;
            s.database = database.oid(pg_database::OID)?;
            if s.database != found {
                return Err(gone(no_database(&self.startup.database)));
            }
            site.count(oid, s.database)?;
            self.check_database(s, site, &database, is_superuser)?;
            let number = database.need(pg_database::ENCODING)?.as_i32()?;
            let encoding = Encoding::numbered(number).unwrap_or_default().name();
            for (name, value, context) in [
                ("server_encoding", encoding, guc::Context::Internal),
                ("client_encoding", encoding, guc::Context::Backend),
                // The blocks are always read with their sum.
                ("data_checksums", "on", guc::Context::Internal),
            ] {
                let source = guc::Source::DynamicDefault;
                guc::set_at_start(s, name, value, context, source)?;
            }
        }
        guc::start(s, &name, &self.settings()?)?;
        if is_superuser || !s.database.is_valid() {
            return Ok(());
        }
        if let Some(door) = self.door {
            limits::is_open(s, door, s.database)?;
        }
        limits::lets_in(s, site, &self.startup.database, self.address)
    }

    fn check_database(
        &self,
        s: &mut Session,
        site: &dyn Site,
        row: &Row,
        is_superuser: bool,
    ) -> SqlResult<()> {
        let (name, oid) = (&self.startup.database, s.database);
        if !row.bool(pg_database::DATALLOWCONN)? {
            let message = format!("database \"{name}\" is not currently accepting connections");
            return Err(fatal(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
        }
        if is_superuser {
            return Ok(());
        }
        let user = s.user;
        let catalog = pg_database::DATABASE_RELATION_ID;
        if acl::object_check(s, catalog, oid, user, CONNECT)? != acl::AclResult::Ok {
            let message = format!("permission denied for database \"{name}\"");
            let denied = fatal(states::INSUFFICIENT_PRIVILEGE, message);
            return Err(denied.detail("User does not have CONNECT privilege."));
        }
        let limit = i64::from(row.need(pg_database::DATCONNLIMIT)?.as_i32()?);
        if limit >= 0 && site.connections(Of::Database(oid))? > limit {
            let message = format!("too many connections for database \"{name}\"");
            return Err(fatal(states::TOO_MANY_CONNECTIONS, message));
        }
        Ok(())
    }

    /// The variables of the client: first those of `options`.
    fn settings(&self) -> SqlResult<Vec<(String, String)>> {
        let mut settings = match &self.startup.options {
            Some(options) => start::switches(options)?,
            None => Vec::new(),
        };
        settings.extend(self.startup.settings.iter().cloned());
        Ok(settings)
    }

    /// What the client asked for.
    pub fn startup(&self) -> &Startup {
        &self.startup
    }
}

/// An error while a session starts ends it.
fn as_fatal(e: SqlError) -> SqlError {
    SqlError { severity: e.severity.max(Severity::Fatal), ..e }
}

/// The last places of the node are for some roles.
fn check_places(s: &mut Session, site: &dyn Site, role: Oid) -> SqlResult<()> {
    let of_superusers = s.guc.int("superuser_reserved_connections", 3);
    let reserved = s.guc.int("reserved_connections", 0);
    let places = site.places();
    if of_superusers + reserved <= 0 || places >= of_superusers + reserved {
        return Ok(());
    }
    let kept = "remaining connection slots are reserved for roles with";
    if places < of_superusers {
        let message = format!("{kept} the SUPERUSER attribute");
        return Err(fatal(states::TOO_MANY_CONNECTIONS, message));
    }
    let allowed = teseladb_rel_catalog::known::ROLE_PG_USE_RESERVED_CONNECTIONS;
    if !acl::has_privs_of_role(s, role, allowed)? {
        let message = format!("{kept} privileges of the \"pg_use_reserved_connections\" role");
        return Err(fatal(states::TOO_MANY_CONNECTIONS, message));
    }
    Ok(())
}

fn no_database(name: &str) -> SqlError {
    fatal(states::UNDEFINED_DATABASE, format!("database \"{name}\" does not exist"))
}

/// The row of a database by its name.
fn open_database(s: &mut Session, name: &str) -> SqlResult<Row> {
    let filter = [(pg_database::DATNAME, Datum::text(name))];
    let rows = s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &filter)?;
    let Some(row) = rows.into_iter().next() else {
        return Err(no_database(name));
    };
    if row.need(pg_database::DATCONNLIMIT)?.as_i32()? == INVALID_LIMIT {
        let message = format!("cannot connect to invalid database \"{name}\"");
        let hint = "Use DROP DATABASE to drop invalid databases.";
        return Err(fatal(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message).hint(hint));
    }
    Ok((*row).clone())
}

#[cfg(test)]
mod tests;
