//! Translated from `GRANT`, `REVOKE` and `ALTER DEFAULT PRIVILEGES` of catalog/aclchk.c of the reference (see NOTICE): the
//! privileges of the objects (031).

mod defaults;
mod grant;
pub mod initial;
mod objects;
mod remove;
#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::{
    ALL_DATABASE, ALL_LARGE_OBJECT, ALL_PARAMETER, ALL_RELATION, ALL_SCHEMA, ALL_SEQUENCE, Acl,
    AclChange, AclItem, PUBLIC, grant_option_for, privilege_name, rolespec_oid,
};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_ALTER_SYSTEM, ACL_CONNECT, ACL_CREATE, ACL_CREATE_TEMP, ACL_DELETE, ACL_EXECUTE,
    ACL_INSERT, ACL_MAINTAIN, ACL_REFERENCES, ACL_SELECT, ACL_SET, ACL_TRIGGER, ACL_TRUNCATE,
    ACL_UPDATE, ACL_USAGE, AccessPriv, DropBehavior, GrantStmt, Node, ObjectType, RoleSpec,
    RoleSpecType,
};

pub use defaults::alter_default_privileges;
pub use grant::grant;
pub(crate) use remove::remove_role;

fn invalid(text: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_GRANT_OPERATION, text)
}

/// The privilege of a word of a command.
fn privilege(word: &str) -> SqlResult<u64> {
    Ok(match word {
        "insert" => ACL_INSERT,
        "select" => ACL_SELECT,
        "update" => ACL_UPDATE,
        "delete" => ACL_DELETE,
        "truncate" => ACL_TRUNCATE,
        "references" => ACL_REFERENCES,
        "trigger" => ACL_TRIGGER,
        "execute" => ACL_EXECUTE,
        "usage" => ACL_USAGE,
        "create" => ACL_CREATE,
        "temporary" | "temp" => ACL_CREATE_TEMP,
        "connect" => ACL_CONNECT,
        "set" => ACL_SET,
        "alter system" => ACL_ALTER_SYSTEM,
        "maintain" => ACL_MAINTAIN,
        _ => {
            let text = format!("unrecognized privilege type \"{word}\"");
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
    })
}

/// How a message writes a privilege.
fn written(bit: u64) -> SqlResult<&'static str> {
    if bit == ACL_CREATE_TEMP { Ok("TEMP") } else { privilege_name(bit) }
}

/// All the privileges of the objects of a kind, and how the errors of a command call them.
fn rights(kind: ObjectType) -> SqlResult<(u64, &'static str)> {
    use ObjectType as K;
    Ok(match kind {
        K::ObjectTable => (ALL_RELATION, "relation"),
        K::ObjectSequence => (ALL_SEQUENCE, "sequence"),
        K::ObjectDatabase => (ALL_DATABASE, "database"),
        K::ObjectDomain => (ACL_USAGE, "domain"),
        K::ObjectFunction => (ACL_EXECUTE, "function"),
        K::ObjectLanguage => (ACL_USAGE, "language"),
        K::ObjectLargeobject => (ALL_LARGE_OBJECT, "large object"),
        K::ObjectSchema => (ALL_SCHEMA, "schema"),
        K::ObjectProcedure => (ACL_EXECUTE, "procedure"),
        K::ObjectRoutine => (ACL_EXECUTE, "routine"),
        K::ObjectTablespace => (ACL_CREATE, "tablespace"),
        K::ObjectType => (ACL_USAGE, "type"),
        K::ObjectFdw => (ACL_USAGE, "foreign-data wrapper"),
        K::ObjectForeignServer => (ACL_USAGE, "foreign server"),
        K::ObjectParameterAcl => (ALL_PARAMETER, "parameter"),
        other => {
            let text = format!("unrecognized GrantStmt.objtype: {}", other as i32);
            return Err(SqlError::internal(text));
        }
    })
}

/// What a command gives or takes, and whom.
struct Change<'a> {
    gives: bool,
    kind: ObjectType,
    /// The privileges of the whole objects; `None` for all those they can have.
    privileges: Option<u64>,
    /// Those of some columns.
    columns: Vec<&'a AccessPriv>,
    grantees: Vec<Oid>,
    option: bool,
    grantor: Option<&'a RoleSpec>,
    behavior: DropBehavior,
}

impl<'a> Change<'a> {
    /// What a command says. `of_columns` is the error of the privileges of columns where there can be none.
    fn of(
        s: &mut Session,
        stmt: &'a GrantStmt,
        accepts: u64,
        of_columns: Option<&str>,
    ) -> SqlResult<Change<'a>> {
        let mut grantees = Vec::with_capacity(stmt.grantees.len());
        for role in &stmt.grantees {
            let Node::RoleSpec(role) = role else {
                return Err(SqlError::internal("a role is not one"));
            };
            grantees.push(match role.roletype {
                RoleSpecType::RolespecPublic => PUBLIC,
                _ => rolespec_oid(s, role, false)?,
            });
        }
        let noun = rights(stmt.objtype)?.1;
        let (mut bits, mut columns) = (0, Vec::new());
        for given in &stmt.privileges {
            let Node::AccessPriv(given) = given else {
                return Err(SqlError::internal("a privilege is not one"));
            };
            if !given.cols.is_empty() {
                if let Some(text) = of_columns {
                    return Err(invalid(text));
                }
                columns.push(&**given);
                continue;
            }
            let name = given.priv_name.as_deref();
            let bit = privilege(name.ok_or_else(|| {
                SqlError::internal("AccessPriv node must specify privilege or columns")
            })?)?;
            if bit & !accepts != 0 {
                return Err(invalid(format!(
                    "invalid privilege type {} for {noun}",
                    written(bit)?
                )));
            }
            bits |= bit;
        }
        Ok(Change {
            gives: stmt.is_grant,
            kind: stmt.objtype,
            privileges: (!stmt.privileges.is_empty()).then_some(bits),
            columns,
            grantees,
            option: stmt.grant_option,
            grantor: stmt.grantor.as_deref(),
            behavior: stmt.behavior,
        })
    }

    /// Taking from a role all it was given of the objects of a kind.
    fn take_all(kind: ObjectType, role: Oid) -> Change<'static> {
        Change {
            gives: false,
            kind,
            privileges: None,
            columns: Vec::new(),
            grantees: vec![role],
            option: false,
            grantor: None,
            behavior: DropBehavior::DropCascade,
        }
    }

    /// A list of privileges after the change: `merge_acl_with_grant`.
    fn merge(
        &self,
        s: &mut Session,
        list: &Acl,
        privileges: u64,
        grantor: Oid,
        owner: Oid,
    ) -> SqlResult<Acl> {
        let how = if self.gives { AclChange::Add } else { AclChange::Remove };
        let mut list = list.clone();
        for grantee in &self.grantees {
            if self.gives && self.option && *grantee == PUBLIC {
                return Err(invalid("grant options can only be granted to roles"));
            }
            let own = if self.gives || !self.option { privileges } else { 0 };
            let options = if !self.gives || self.option { privileges } else { 0 };
            let bits = own | grant_option_for(options);
            let item = AclItem { grantee: *grantee, grantor, bits };
            list = list.update(s, item, how, owner, self.behavior)?;
        }
        Ok(list)
    }
}
