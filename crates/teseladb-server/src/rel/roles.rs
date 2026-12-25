//! The roles of SQL for the administration port.

use teseladb_rel_catalog::acl::{has_privs_of_role, is_superuser, role_oid};
use teseladb_rel_core::ids::pg_authid;
use teseladb_rel_core::{CacheId, Oid, Session, SqlResult};
use teseladb_rel_store::online::alone;

use crate::admin_roles::Needs;

/// Whether the role `name` has what `needs` asks.
///
/// # Errors
///
/// The node does not have its databases yet, or cannot read them.
pub(crate) fn allows(name: &str, needs: Needs) -> Result<bool, String> {
    let side = super::side::here().ok_or("this node does not have the port of SQL open")?;
    if !side.node.ready.load(std::sync::atomic::Ordering::Acquire) {
        return Err("the database system is starting up".to_owned());
    }
    let read = side.session().and_then(|(_, mut s)| alone(&mut s, |s| has(s, name, needs)));
    read.map_err(|e| e.message)
}

fn has(s: &mut Session, name: &str, needs: Needs) -> SqlResult<bool> {
    let role = role_oid(s, name, true)?;
    if !role.is_valid() || !logs_in(s, role)? {
        return Ok(false);
    }
    let of: &[i32] = match needs {
        Needs::Superuser => return is_superuser(s, role),
        Needs::Node => return Ok(false),
        Needs::Monitor => &[pg_authid::ROLE_PG_MONITOR],
        Needs::Backup => &[pg_authid::ROLE_PG_READ_ALL_DATA, pg_authid::ROLE_PG_CHECKPOINT],
    };
    for other in of {
        if !has_privs_of_role(s, role, Oid(*other as u32))? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn logs_in(s: &mut Session, role: Oid) -> SqlResult<bool> {
    let row = s.lookup(CacheId::Authoid, &[role.into()])?;
    row.map_or(Ok(false), |r| r.bool(pg_authid::ROLCANLOGIN))
}
