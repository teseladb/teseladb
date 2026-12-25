//! The limits of a database that only a superuser changes (036 FR-016): how much it holds, how many sessions it has, from
//! which networks they come and how many tokens a second its embeddings take. They are variables kept with
//! `ALTER DATABASE … SET`, or with `ALTER ROLE ALL SET` for the databases that have none of their own.

use core::net::IpAddr;
use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_catalog::bootstrap::BOOTSTRAP_SUPERUSER;
use teseladb_rel_catalog::lsyscache::get_database_name;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::{
    HashMap, Oid, Relation, Session, Severity, SqlError, SqlResult, functions, states,
};
use teseladb_rel_nodes::{AlterTableType, ConstrType, Node};
use teseladb_rel_store::table::is_system;
use teseladb_rel_types::inet::{self, Inet};

use crate::guc::{self, check::is_superuser, units};
use crate::start::{Of, Site, inet as address_of};

/// How much a database holds, in kilobytes; 0 is no limit.
pub(crate) const SIZE: &str = "teseladb.database_size_limit";
/// How many sessions it has in the whole cluster; -1 is no limit.
pub(crate) const CONNECTIONS: &str = "teseladb.database_connection_limit";
/// The networks its sessions come from; none is any.
pub(crate) const NETWORKS: &str = "teseladb.allowed_networks";
/// How many tokens a second its embeddings take in each node; 0 is no limit.
pub(crate) const TOKENS: &str = "teseladb.embedding_tokens_per_second";

/// Whether its statements come by the REST API.
pub(crate) const REST: &str = "teseladb.rest_enabled";
/// Whether its statements come by the MCP server.
pub(crate) const MCP: &str = "teseladb.mcp_enabled";

/// By which door of the HTTP port a statement comes, which a database may have closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Door {
    /// `POST /v1/sql` and its cursors.
    Rest,
    /// The `sql` tool of the MCP server.
    Mcp,
}

/// Fails if a database has a door closed, for whoever is no superuser.
pub(crate) fn is_open(s: &mut Session, door: Door, database: Oid) -> SqlResult<()> {
    let (variable, name) = match door {
        Door::Rest => (REST, "the REST API"),
        Door::Mcp => (MCP, "the MCP server"),
    };
    if guc::of_another(s, database, variable)?.as_deref() != Some("off") {
        return Ok(());
    }
    let of = get_database_name(s, database)?.unwrap_or_default();
    let message = format!("database \"{of}\" does not accept statements from {name}");
    let refused = SqlError::message(Severity::Fatal, states::INSUFFICIENT_PRIVILEGE, message);
    Err(refused.detail(format!("The parameter \"{variable}\" of the database is off.")))
}

/// How long what is known of a database is good for, in microseconds.
const LASTS: i64 = 30_000_000;
const KILOBYTE: i64 = 1024;
/// The catalog with the large objects, which are data of the clients.
const LARGE_OBJECT: Oid = Oid(2613);

/// What a core knows of a database.
#[derive(Clone, Copy, Debug, Default)]
struct Known {
    /// When it was looked at.
    at: i64,
    size_kb: i64,
    bytes: i64,
    tokens: i64,
}

/// What a core knows of its databases, which its sessions share.
#[derive(Default)]
pub struct Limits(RefCell<HashMap<Oid, Known>>);

#[derive(Default)]
struct Slot(Option<Rc<Limits>>);

/// Gives a session what its core knows.
pub(crate) fn attach(s: &mut Session, limits: Rc<Limits>) {
    s.slot::<Slot>().0 = Some(limits);
}

/// The number that a variable has for the database of the session.
fn number(s: &mut Session, name: &str) -> SqlResult<i64> {
    let value = guc::of_database(s, name)?;
    value.and_then(|v| v.parse().ok()).ok_or_else(|| SqlError::internal("a limit has no number"))
}

/// What `pg_database_size` gives, whoever asks.
fn size(s: &mut Session, database: Oid) -> SqlResult<i64> {
    let args = [Some(database.into())];
    let ask = functions::F_PG_DATABASE_SIZE_OID;
    let size = as_user(s, BOOTSTRAP_SUPERUSER, SecurityContext::default(), |s| {
        s.call(ask, Oid::INVALID, &args)
    })?;
    size.map_or(Ok(0), |size| size.as_i64())
}

/// What is known of the database of the session, looked at again if it is old.
fn known(s: &mut Session) -> SqlResult<Known> {
    let Some(limits) = s.slot::<Slot>().0.clone() else { return Ok(Known::default()) };
    let (database, now) = (s.database, s.env().now());
    let before = limits.0.borrow().get(&database).copied();
    if let Some(before) = before
        && (0..LASTS).contains(&(now - before.at))
    {
        return Ok(before);
    }
    if let Some(before) = before {
        // The other sessions go on with what there was while this one looks.
        limits.0.borrow_mut().insert(database, Known { at: now, ..before });
    }
    let looked = look(s, database, now);
    let mut all = limits.0.borrow_mut();
    match (&looked, before) {
        (Ok(looked), _) => all.insert(database, *looked),
        (Err(_), Some(before)) => all.insert(database, before),
        (Err(_), None) => None,
    };
    looked
}

fn look(s: &mut Session, database: Oid, at: i64) -> SqlResult<Known> {
    let (size_kb, tokens) = (number(s, SIZE)?, number(s, TOKENS)?);
    let bytes = if size_kb > 0 { size(s, database)? } else { 0 };
    Ok(Known { at, size_kb, bytes, tokens })
}

/// Fails if the database of the session has no room for more data. A foreign key that puts values to null or to those of
/// its table does it for whoever deletes or updates there, and goes on.
pub(crate) fn has_room(s: &mut Session) -> SqlResult<()> {
    let of = known(s)?;
    if of.size_kb <= 0
        || of.bytes <= of.size_kb.saturating_mul(KILOBYTE)
        || s.slot::<SecurityContext>().no_force_rls
    {
        return Ok(());
    }
    let role = s.session_user;
    if is_superuser(s, role)? {
        return Ok(());
    }
    let database = s.database;
    let name = get_database_name(s, database)?.unwrap_or_default();
    let limit = i32::try_from(of.size_kb).unwrap_or(i32::MAX);
    let limit = units::show_int(limit, Some(guc::table::Unit::Kb));
    let message = format!("database \"{name}\" is over its size limit");
    Err(SqlError::new(states::DISK_FULL, message)
        .detail(format!("The limit is {limit}."))
        .hint("Delete rows, or truncate or drop tables, to make room."))
}

/// The same before a row goes to a table: those of the catalogs and of the temporary tables are not counted.
pub(crate) fn has_room_in(s: &mut Session, rel: &Relation) -> SqlResult<()> {
    let is_counted = rel.oid == LARGE_OBJECT
        || !(is_system(rel) || rel.persistence == pg_class::RELPERSISTENCE_TEMP);
    if is_counted { has_room(s) } else { Ok(()) }
}

/// Whether a command makes an index, which takes room that no row says.
pub(crate) fn makes_index(command: &Node) -> bool {
    match command {
        Node::IndexStmt(_) => true,
        Node::AlterTableStmt(n) => n.cmds.iter().any(|cmd| {
            let Node::AlterTableCmd(cmd) = cmd else { return false };
            match (cmd.subtype, &cmd.def) {
                (AlterTableType::AtAddIndex, _) => true,
                (AlterTableType::AtAddConstraint, Some(Node::Constraint(def))) => matches!(
                    def.contype,
                    ConstrType::ConstrPrimary
                        | ConstrType::ConstrUnique
                        | ConstrType::ConstrExclusion
                ),
                _ => false,
            }
        }),
        _ => false,
    }
}

/// Whether the transaction of a session has rows locked that were there before it.
#[derive(Default)]
struct Holds(bool);

pub(crate) fn holds_rows(s: &mut Session, holds: bool) {
    s.slot::<Holds>().0 = holds;
}

/// Whether a session can wait for its turn without others that wait for the rows that it has locked.
pub fn holds_nobody_back(s: &mut Session) -> bool {
    !s.slot::<Holds>().0
}

/// How many tokens a second the embeddings of the session take in each node; 0 if there is no limit for it.
///
/// # Errors
///
/// The catalogs do not answer.
pub fn tokens_per_second(s: &mut Session) -> SqlResult<u64> {
    let tokens = known(s)?.tokens;
    let role = s.session_user;
    if tokens <= 0 || is_superuser(s, role)? { Ok(0) } else { Ok(tokens.unsigned_abs()) }
}

/// The networks of a list with commas between them, or the one that is not a network.
pub(crate) fn networks(list: &str) -> Result<Vec<Inet>, String> {
    if list.trim().is_empty() {
        return Ok(Vec::new());
    }
    let read = |one: &str| inet::parse(one.trim(), true).map_err(|_| one.trim().to_owned());
    list.split(',').map(read).collect()
}

/// Whether the database lets in who comes from an address, when it is no superuser.
pub(crate) fn lets_in(
    s: &mut Session,
    site: &dyn Site,
    name: &str,
    address: Option<IpAddr>,
) -> SqlResult<()> {
    let fatal = |code, message: String| SqlError::message(Severity::Fatal, code, message);
    let given = guc::of_database(s, NETWORKS)?.unwrap_or_default();
    let wrong = |one| SqlError::internal(format!("\"{one}\" is not a network"));
    let allowed = networks(&given).map_err(wrong)?;
    let is_of = |address: IpAddr| allowed.iter().any(|n| n.contains(&address_of(address)));
    if !allowed.is_empty() && !address.is_some_and(is_of) {
        let message = format!("database \"{name}\" does not accept connections from this address");
        let refused = fatal(states::INVALID_AUTHORIZATION_SPECIFICATION, message);
        return Err(match address {
            Some(address) => refused.detail(format!("The address is {}.", address.to_canonical())),
            None => refused,
        });
    }
    let limit = number(s, CONNECTIONS)?;
    if limit >= 0 && site.connections(Of::Database(s.database))? > limit {
        let message = format!("too many connections for database \"{name}\"");
        return Err(fatal(states::TOO_MANY_CONNECTIONS, message));
    }
    Ok(())
}

/// The check of the variable: what is wrong with a list, if something is.
pub(crate) fn check_networks(given: &str) -> Result<(), String> {
    networks(given)
        .map(|_| ())
        .map_err(|one| format!("\"{one}\" is not a network in CIDR notation."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_has_networks_of_both_versions() {
        assert_eq!(networks(" ").map(|all| all.len()), Ok(0));
        let all = networks("10.0.0.0/8, 192.168.1.7 ,2001:db8::/32").expect("networks");
        let has = |address: &str| {
            let address = address_of(address.parse().expect("an address"));
            all.iter().any(|network| network.contains(&address))
        };
        for (address, is_in) in [
            ("10.200.3.4", true),
            ("::ffff:10.200.3.4", true),
            ("11.0.0.1", false),
            ("192.168.1.7", true),
            ("192.168.1.8", false),
            ("2001:db8::1", true),
            ("2001:db9::1", false),
        ] {
            assert_eq!(has(address), is_in, "{address}");
        }
    }

    #[test]
    fn what_is_no_network_is_said() {
        for (list, wrong) in [("10.0.0.1/8", "10.0.0.1/8"), ("10.0.0.0/8,", ""), ("a, b", "a")] {
            assert_eq!(networks(list), Err(wrong.to_owned()), "{list}");
        }
        let said = check_networks("::1/200").expect_err("no network");
        assert_eq!(said, "\"::1/200\" is not a network in CIDR notation.");
    }
}
