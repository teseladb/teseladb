//! Who proves who it is without the messages of a connection: a request of the HTTP port (036 FR-002, FR-013). The rule is
//! the one that a connection of the same client would have, and so is what it asks for.

use teseladb_rel_core::ids::{pg_authid, pg_database};
use teseladb_rel_core::{CacheId, Datum, Session, SqlError, SqlResult, states};
use teseladb_sqlwire::rel::auth::{Exchange, Given, Next};
use teseladb_sqlwire::rel::cancel::{BackendId, CancelKey};
use teseladb_sqlwire::rel::hba::{Method, Rule};
use teseladb_sqlwire::rel::password;
use teseladb_sqlwire::rel::start::Startup;

use super::{Client, Login, Site, fatal};
use crate::limits::{self, Door};
use crate::{dispatch, guc};

/// That a client proved to be its role, with the credential of a rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proof(Rule);

impl Proof {
    /// Whether it lets the client in by a rule: the same one, or one that asks for the same thing. What a certificate has to
    /// say is looked at each time, and the password of a role is only one.
    fn covers(&self, rule: &Rule) -> bool {
        let by_secret = |m| matches!(m, Method::Password | Method::Md5 | Method::Scram);
        let (own, other) = (self.0.method, rule.method);
        *rule == self.0
            || by_secret(own) && by_secret(other)
            || own == other && matches!(own, Method::Cert | Method::Trust)
    }
}

impl Login {
    /// [`Login::begin`] for a client that proved who it is before, and is asked nothing. Without a proof its rule has to let
    /// anybody in.
    pub(crate) fn begin_proved(
        &mut self,
        s: &mut Session,
        site: &dyn Site,
        client: Client,
        proof: Option<&Proof>,
    ) -> SqlResult<()> {
        let (exchange, _) = self.starts(s, site, client)?;
        let rule = exchange.rule();
        if !proof.map_or(rule.method == Method::Trust, |proof| proof.covers(rule)) {
            let message = format!(
                "line {} of pg_hba.conf asks for a credential that did not come",
                rule.line
            );
            return Err(fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message));
        }
        self.exchange = Some(exchange);
        self.follow(s, site, Next::Accepted(Vec::new())).map(drop)
    }
}

/// The databases that take connections, the first one before the others.
fn databases(s: &mut Session, first: &str) -> SqlResult<Vec<String>> {
    let mut names = vec![first.to_owned()];
    for row in s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &[])? {
        let name = row.need(pg_database::DATNAME)?.as_str()?.to_owned();
        if row.bool(pg_database::DATALLOWCONN)? && name != first {
            names.push(name);
        }
    }
    Ok(names)
}

/// Why a role cannot start a session, if it cannot.
fn is_shut(s: &mut Session, role: &str) -> SqlResult<Option<SqlError>> {
    let message = match s.lookup(CacheId::Authname, &[Datum::text(role)])? {
        None => format!("role \"{role}\" does not exist"),
        Some(row) if !row.bool(pg_authid::ROLCANLOGIN)? => {
            format!("role \"{role}\" is not permitted to log in")
        }
        Some(_) => return Ok(None),
    };
    Ok(Some(fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message)))
}

/// Fails if the database that a role names does not take its statements by a door. The start of its session says it of one
/// that is not there.
fn passes(s: &mut Session, role: &str, database: &str, door: Door) -> SqlResult<()> {
    let row = s.lookup(CacheId::Authname, &[Datum::text(role)])?;
    if row.is_some_and(|row| row.bool(pg_authid::ROLSUPER).unwrap_or(false)) {
        return Ok(());
    }
    let filter = [(pg_database::DATNAME, Datum::text(database))];
    let rows = s.catalog().scan(s, pg_database::DATABASE_RELATION_ID, &filter)?;
    match rows.first() {
        Some(row) => {
            let database = row.oid(pg_database::OID)?;
            limits::is_open(s, door, database)
        }
        None => Ok(()),
    }
}

/// Whether what a client gives is what its rule asks for.
fn is_good(site: &dyn Site, exchange: &mut Exchange, user: &str, given: &Given) -> SqlResult<()> {
    if exchange.rule().method == Method::Trust
        && site.asks_nobody()
        && !matches!(given, Given::Token(_))
    {
        return Ok(());
    }
    let next = exchange.given(given)?;
    let rule = exchange.rule();
    let good = match next {
        Next::Accepted(_) => true,
        Next::CheckDirectory(password) => site.check_directory(rule, user, &password)?,
        Next::CheckToken(token) => site.check_token(rule, user, &token)?,
        Next::Ask(_) => false,
    };
    if good { Ok(()) } else { Err(exchange.failed()) }
}

/// Whether a client is who it says, by the rule of the node for a connection like its own: the proof for its session, or
/// why not, which is only for the log. A client that names no database needs the rule of one of them, whichever it is; `first`
/// is the first one that is tried.
///
/// # Errors
///
/// Its database does not take statements by its door, or the catalogs do not answer.
pub fn proves(
    s: &mut Session,
    site: &dyn Site,
    startup: &Startup,
    client: &Client,
    (given, first): (&Given, &str),
    door: Option<Door>,
) -> SqlResult<Result<Proof, SqlError>> {
    let user = &startup.user;
    let mut why = None;
    let mut met: Vec<(Exchange, Option<String>)> = Vec::new();
    let shut = dispatch::in_transaction(s, |s| {
        guc::start_cluster(s)?;
        let named = &startup.database;
        let names = if named.is_empty() { databases(s, first)? } else { vec![named.clone()] };
        for database in names {
            let startup = Startup { database, ..startup.clone() };
            let key = CancelKey { backend: BackendId(0), secret: Vec::new() };
            let mut login = Login::new(startup, key);
            match login.meet(s, site, client.clone())? {
                Ok((exchange, _)) if met.iter().all(|(m, _)| m.rule() != exchange.rule()) => {
                    met.push((exchange, login.reason));
                }
                Ok(_) => {}
                Err(e) => why = Some(e),
            }
        }
        is_shut(s, user)
    })?;
    for (mut exchange, reason) in met {
        let e = match (is_good(site, &mut exchange, user, given), &shut) {
            (Ok(()), None) => {
                if let Some(door) = door {
                    dispatch::in_transaction(s, |s| passes(s, user, &startup.database, door))?;
                }
                return Ok(Ok(Proof(exchange.rule().clone())));
            }
            (Ok(()), Some(shut)) => shut.clone(),
            (Err(e), _) => match reason {
                Some(reason) => e.detail(reason),
                None => e,
            },
        };
        // The password of the role is the same for every rule that asks for it.
        let is_password = e.code == states::INVALID_PASSWORD;
        why = Some(e);
        if is_password {
            break;
        }
    }
    let why = why.unwrap_or_else(|| SqlError::internal("no rule was looked for"));
    if let Given::Password(given) = given
        && why.code != states::INVALID_PASSWORD
    {
        // The time of a refusal does not say which one it is.
        let _ = core::hint::black_box(password::verify_password(user, password::NOBODY, given));
    }
    Ok(Err(why))
}
