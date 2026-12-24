//! The functions that show and close the connections.

use teseladb_rel_catalog::acl::role_name;
use teseladb_rel_catalog::foreign::{mapping, server, server_oid};
use teseladb_rel_core::ids::pg_user_mapping;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, Oid, Row, Session, Severity, SqlError, SqlResult, states,
};

use super::{Connections, open, refresh};

/// The connections, as the first version of the function gives them.
pub fn first_connections(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    connections(s, call, false)
}

/// The connections, as the last version gives them.
pub fn last_connections(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    connections(s, call, true)
}

/// Closes the connections to a server.
pub fn disconnect_one(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let of = server_oid(s, call.arg_str(0)?, false)?;
    Ok(Some(disconnect(s, Some(of))?.into()))
}

/// Closes all of them.
pub fn disconnect_all(s: &mut Session, _: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(disconnect(s, None)?.into()))
}

/// The name of a server, if it is still there.
fn name_of(s: &mut Session, oid: Oid) -> SqlResult<Option<String>> {
    if s.lookup(CacheId::Foreignserveroid, &[oid.into()])?.is_none() {
        return Ok(None);
    }
    Ok(Some(server(s, oid)?.name))
}

/// The role of a mapping, if it is still there: `MappingUserName`.
fn user_of(s: &mut Session, mapping: Oid) -> SqlResult<Option<String>> {
    let Some(row) = s.lookup(CacheId::Usermappingoid, &[mapping.into()])? else { return Ok(None) };
    let role = row.oid(pg_user_mapping::UMUSER)?;
    Ok(Some(if role.is_valid() { role_name(s, role)? } else { "public".to_owned() }))
}

/// The open connections. The last version says more of each one.
fn connections(s: &mut Session, call: &mut FnCall<'_>, says_all: bool) -> SqlResult<Option<Datum>> {
    let checks = says_all && call.arg(0)?.as_bool()?;
    refresh(s)?;
    let open: Vec<_> = s
        .slot::<Connections>()
        .all
        .iter()
        .filter_map(|e| Some((e.link.clone()?, e.server, e.mapping, e.stale, e.depth > 0)))
        .collect();
    let mut rows = Vec::with_capacity(open.len());
    for (link, server, mapping, stale, used) in open {
        let name = name_of(s, server)?.map(|name| Datum::text(&name));
        let valid = Some(Datum::from(!stale));
        if !says_all {
            rows.push(Row(vec![name, valid]));
            continue;
        }
        let user = user_of(s, mapping)?.map(|name| Datum::text(&name));
        let closed = if checks { Some(link.is_cut().into()) } else { None };
        let pid = link.ask(0, |remote| remote.pid());
        rows.push(Row(vec![name, user, valid, Some(used.into()), closed, Some(pid.into())]));
    }
    call.state.set.rows = Some(rows);
    Ok(None)
}

/// `disconnect_cached_connections`: closes the connections to a server or all of them, but those the transaction uses.
fn disconnect(s: &mut Session, of: Option<Oid>) -> SqlResult<bool> {
    refresh(s)?;
    let mut closed = false;
    for at in 0..s.slot::<Connections>().all.len() {
        let entry = &mut s.slot::<Connections>().all[at];
        if entry.link.is_none() || of.is_some_and(|of| of != entry.server) {
            continue;
        }
        if entry.depth == 0 {
            entry.close();
            closed = true;
            continue;
        }
        let server = entry.server;
        let what = match name_of(s, server)? {
            Some(name) => format!("connection for server \"{name}\""),
            None => "dropped server connection".to_owned(),
        };
        let text = format!("cannot close {what} because it is still in use");
        s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
    }
    Ok(closed)
}

/// The text of a connection, whose values are always between quotes.
pub fn connection(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let (user, server) = (call.arg_oid(0)?, server(s, call.arg_oid(1)?)?);
    let mapping = mapping(s, user, server.oid)?;
    // The process of a subscription has no client whose keys to use.
    if open::passes_keys(&server, &mapping)? {
        let of = "SCRAM pass-through authentication is not supported for subscription connections";
        let name = role_name(s, user)?;
        let whose = format!("The foreign server or user mapping for user \"{name}\"");
        return Err(SqlError::unsupported(of)
            .detail(format!("{whose} has \"use_scram_passthrough\" enabled."))
            .hint("Store a password in the user mapping instead."));
    }
    let quoted = |(name, value): &(String, String)| {
        let value = value.replace('\\', "\\\\").replace('\'', "\\'");
        format!("{name} = '{value}'")
    };
    let options: Vec<_> = open::parameters(s, &server, &mapping)?.iter().map(quoted).collect();
    Ok(Some(Datum::text(options.join(" "))))
}
