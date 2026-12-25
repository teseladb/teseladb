//! Translated from `ExecCheckpoint` of postmaster/checkpointer.c of the reference (see NOTICE). What a transaction writes is
//! on the disk of its nodes before it is confirmed, so there is nothing left to write when someone asks for it.

use teseladb_rel_catalog::acl::has_privs_of_role;
use teseladb_rel_core::ids::pg_authid;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_ddl::define::{boolean, string};
use teseladb_rel_nodes::{CheckPointStmt, Node};

use crate::stat;

/// Checks the options and the user, and counts it.
pub(super) fn run(s: &mut Session, command: &CheckPointStmt, text: &str) -> SqlResult<()> {
    for option in &command.options {
        let Node::DefElem(option) = option else { continue };
        let name = option.defname.as_deref().unwrap_or_default();
        let wrong = match name {
            "mode" => match string(s, option)?.as_str() {
                "spread" | "fast" => continue,
                mode => {
                    format!("unrecognized value for CHECKPOINT option \"mode\": \"{mode}\"")
                }
            },
            "flush_unlogged" => {
                boolean(s, option)?;
                continue;
            }
            _ => format!("unrecognized CHECKPOINT option \"{name}\""),
        };
        return Err(SqlError::new(states::SYNTAX_ERROR, wrong).at(text, option.location));
    }
    let (user, allowed) = (s.user, Oid(pg_authid::ROLE_PG_CHECKPOINT as u32));
    if !has_privs_of_role(s, user, allowed)? {
        let text = "permission denied to execute CHECKPOINT command";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).detail(
            "Only roles with privileges of the \"pg_checkpoint\" role may execute this command.",
        ));
    }
    stat::checkpoint(s);
    Ok(())
}
