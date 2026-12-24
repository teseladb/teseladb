//! Translated from src/backend/commands/functioncmds.c of the reference (see NOTICE): `DO`.

use teseladb_rel_catalog::acl::{self, AclResult};
use teseladb_rel_core::ids::pg_language;
use teseladb_rel_core::{CacheId, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_USAGE, DefElem, DoStmt, Node, ObjectType};

use crate::dispatch;
use crate::language::at_level;

/// The language of a block that does not say one.
const DEFAULT_LANGUAGE: &str = "plpgsql";

/// The error of an option given twice.
fn repeated(option: &DefElem, text: &str) -> SqlError {
    let message = "conflicting or redundant options";
    SqlError::new(states::SYNTAX_ERROR, message).at(text, option.location)
}

/// Runs a `DO`. One that is `atomic` cannot end the transaction.
pub fn execute(s: &mut Session, block: &DoStmt, text: &str, atomic: bool) -> SqlResult<()> {
    let (mut body, mut language) = (None, None);
    for option in &block.args {
        let Node::DefElem(option) = option else {
            return Err(SqlError::internal("an option of DO is not one"));
        };
        let place = match option.defname.as_deref() {
            Some("as") => &mut body,
            Some("language") => &mut language,
            name => {
                let name = name.unwrap_or_default();
                return Err(SqlError::internal(format!("option \"{name}\" not recognized")));
            }
        };
        if place.is_some() {
            return Err(repeated(option, text));
        }
        *place = option.arg.as_ref().and_then(Node::as_string);
    }
    let body =
        body.ok_or_else(|| SqlError::new(states::SYNTAX_ERROR, "no inline code specified"))?;
    let name = language.unwrap_or(DEFAULT_LANGUAGE);
    let Some(row) = s.lookup(CacheId::Langname, &[name.into()])? else {
        let message = format!("language \"{name}\" does not exist");
        let error = SqlError::new(states::UNDEFINED_OBJECT, message);
        let is_known = s.functions().extensions().iter().any(|e| e.name == name);
        let hint = "Use CREATE EXTENSION to load the language into the database.";
        return Err(if is_known { error.hint(hint) } else { error });
    };
    let user = s.user;
    let allowed = if row.bool(pg_language::LANPLTRUSTED)? {
        let (catalog, oid) = (pg_language::LANGUAGE_RELATION_ID, row.oid(pg_language::OID)?);
        acl::object_check(s, catalog, oid, user, ACL_USAGE)?
    } else if acl::is_superuser(s, user)? {
        AclResult::Ok
    } else {
        AclResult::NoPrivilege
    };
    acl::require(allowed, ObjectType::ObjectLanguage, name)?;
    let inline = row.oid(pg_language::LANINLINE)?;
    if !inline.is_valid() {
        let message = format!("language \"{name}\" does not support inline code execution");
        return Err(SqlError::unsupported(message));
    }
    let body = body.to_owned();
    at_level(s, atomic, |s| dispatch::call_inline(s, inline, body))
}
