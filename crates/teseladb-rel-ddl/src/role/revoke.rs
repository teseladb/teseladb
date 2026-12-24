//! Taking memberships away, with those that depend on them.

use teseladb_rel_catalog::acl::role_name;
use teseladb_rel_catalog::dependency::delete_shared_records;
use teseladb_rel_catalog::forms::{Form, PgAuthMembers};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_auth_members;
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, states};

use super::members::{GrantOptions, Member, Of, grantor, grants, lock_members};
use crate::rows::{erase, save};

/// What is done with a membership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Nothing,
    TakeAdmin,
    TakeInherit,
    TakeSet,
    Delete,
}

/// What a `REVOKE` does with each membership of a role.
pub(super) struct Plan {
    grants: Vec<(PgAuthMembers, Action)>,
}

impl Plan {
    pub(super) fn new(grants: Vec<PgAuthMembers>) -> Plan {
        Plan { grants: grants.into_iter().map(|grant| (grant, Action::Nothing)).collect() }
    }

    /// Whether a role still administers the other by a membership nothing is done with.
    pub(super) fn administers(&self, member: Oid) -> bool {
        let still = |(g, a): &(PgAuthMembers, Action)| {
            *a == Action::Nothing && g.member == member && g.admin_option
        };
        self.grants.iter().any(still)
    }

    /// Takes away one that a role gave another, or an option of it. `false` when there is none: `plan_single_revoke`.
    fn take(
        &mut self,
        member: Oid,
        by: Oid,
        options: &GrantOptions,
        cascade: bool,
    ) -> SqlResult<bool> {
        let same = |(g, _): &(PgAuthMembers, Action)| g.member == member && g.grantor == by;
        let Some(at) = self.grants.iter().position(same) else { return Ok(false) };
        // Nothing depends on these two options.
        if options.inherit.is_some() {
            self.grants[at].1 = Action::TakeInherit;
        } else if options.set.is_some() {
            self.grants[at].1 = Action::TakeSet;
        } else {
            self.take_with_others(at, options.admin.is_some(), cascade)?;
        }
        Ok(true)
    }

    /// Takes away all those of a role, with what depends on them: `plan_member_revoke`.
    pub(super) fn take_all(&mut self, member: Oid) -> SqlResult<()> {
        for at in 0..self.grants.len() {
            if self.grants[at].0.member == member {
                self.take_with_others(at, false, true)?;
            }
        }
        Ok(())
    }

    /// `plan_recursive_revoke`.
    fn take_with_others(&mut self, at: usize, only_admin: bool, cascade: bool) -> SqlResult<()> {
        let (admin, member) = (self.grants[at].0.admin_option, self.grants[at].0.member);
        let done = self.grants[at].1;
        if done == Action::Delete || done == Action::TakeAdmin && only_admin {
            return Ok(());
        }
        if !only_admin {
            self.grants[at].1 = Action::Delete;
        }
        if !admin {
            return Ok(());
        }
        if only_admin {
            self.grants[at].1 = Action::TakeAdmin;
        }
        // It may administer the role by another way.
        if self.administers(member) {
            return Ok(());
        }
        for other in 0..self.grants.len() {
            let (grant, action) = &self.grants[other];
            if grant.grantor != member || *action == Action::Delete {
                continue;
            }
            if !cascade {
                let text = "dependent privileges exist";
                return Err(SqlError::new(states::DEPENDENT_OBJECTS_STILL_EXIST, text)
                    .hint("Use CASCADE to revoke them too."));
            }
            self.take_with_others(other, false, cascade)?;
        }
        Ok(())
    }
}

/// Takes the row of a membership away.
pub(super) fn delete(s: &mut Session, grant: &PgAuthMembers) -> SqlResult<()> {
    let catalog = PgAuthMembers::CATALOG;
    delete_shared_records(s, ObjectAddress::new(catalog, grant.oid))?;
    erase(s, catalog, &[(pg_auth_members::OID, grant.oid.into())]).map(drop)
}

/// Takes some roles out of another, or some options from them: `DelRoleMems`.
pub(super) fn remove_members(
    s: &mut Session,
    of: Of<'_>,
    members: &[Member],
    by: Oid,
    options: &GrantOptions,
    cascade: bool,
) -> SqlResult<()> {
    let user = s.user;
    let by = grantor(s, user, of.role, by, false)?;
    lock_members(s, of.role)?;
    let mut plan = Plan::new(grants(s, of.role)?);
    for member in members {
        if !plan.take(member.role, by, options, cascade)? {
            let by = role_name(s, by)?;
            let text = format!(
                "role \"{}\" has not been granted membership in role \"{}\" by role \"{by}\"",
                member.name, of.name
            );
            s.notice(SqlError::message(Severity::Warning, states::WARNING, text));
        }
    }
    for (grant, action) in plan.grants {
        match action {
            Action::Nothing => {}
            Action::Delete => delete(s, &grant)?,
            Action::TakeAdmin => save(s, &PgAuthMembers { admin_option: false, ..grant })?,
            Action::TakeInherit => save(s, &PgAuthMembers { inherit_option: false, ..grant })?,
            Action::TakeSet => save(s, &PgAuthMembers { set_option: false, ..grant })?,
        }
    }
    increment(s)
}
