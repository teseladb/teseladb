//! Translated from rewrite/rowsecurity.c, `check_enable_rls` of utils/misc/rls.c and `setRuleCheckAsUser` of
//! rewrite/rewriteDefine.c of the reference (see NOTICE): what the policies of a table add to a query.

use teseladb_rel_catalog::acl::{has_bypassrls_privilege, has_privs_of_role, owner_check};
use teseladb_rel_catalog::forms::{Form, PgClass, PgPolicy};
use teseladb_rel_catalog::lsyscache::get_rel_name;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::security::SecurityContext;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::RowSecurity;
use teseladb_rel_nodes::{
    ACL_SELECT, ACL_UPDATE, BoolExpr, BoolExprType, CmdType, Flow, Node, OnConflictAction, Query,
    RTEPermissionInfo, RangeTblEntry, Visit, VisitorMut, WCOKind, WithCheckOption, from_text,
};
use teseladb_rel_plan::util::clauses::contain_sublink;
use teseladb_rel_plan::util::make::bool_const;
use teseladb_rel_plan::util::manip::change_var_nodes;

use super::{PUBLIC, command, policies};

/// Whether the policies of a table are for a user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `RLS_NONE`: the table does not have them on.
    None,
    /// `RLS_NONE_ENV`: they are not for this user, and can be for another.
    NotForUser,
    /// `RLS_ENABLED`: they are.
    Enabled,
}

/// Whether the policies of a table are for a user, or for the one of the session if it is the invalid one. With
/// `row_security` off it is an error that they are, unless `no_error`: `check_enable_rls`.
pub fn status(s: &mut Session, table: Oid, as_user: Oid, no_error: bool) -> SqlResult<Status> {
    let user = if as_user.is_valid() { as_user } else { s.user };
    if table.0 < Oid::FIRST_NORMAL.0 {
        return Ok(Status::None);
    }
    let Some(row) = s.lookup(CacheId::Reloid, &[table.into()])? else { return Ok(Status::None) };
    if !row.bool(pg_class::RELROWSECURITY)? {
        return Ok(Status::None);
    }
    if has_bypassrls_privilege(s, user)? {
        return Ok(Status::NotForUser);
    }
    let owner = owner_check(s, PgClass::CATALOG, table, user)?;
    // The checks of the foreign keys see all the rows of a table of their user.
    if owner
        && (!row.bool(pg_class::RELFORCEROWSECURITY)? || s.slot::<SecurityContext>().no_force_rls)
    {
        return Ok(Status::NotForUser);
    }
    if !no_error && !s.guc.on("row_security", true) {
        let name = get_rel_name(s, table)?.unwrap_or_default();
        let message =
            format!("query would be affected by row-level security policy for table \"{name}\"");
        let error = SqlError::new(states::INSUFFICIENT_PRIVILEGE, message);
        let hint = "To disable the policy for the table's owner, use ALTER TABLE NO FORCE ROW \
                    LEVEL SECURITY.";
        return Err(if owner { error.hint(hint) } else { error });
    }
    Ok(Status::Enabled)
}

/// A policy ready to be used.
#[derive(Clone)]
struct Policy {
    name: String,
    qual: Option<Node>,
    check: Option<Node>,
    sublinks: bool,
}

impl Policy {
    fn read(row: &PgPolicy) -> SqlResult<Policy> {
        let node = |text: &Option<String>| {
            let node = text.as_deref().map(from_text::<Node>).transpose();
            node.map_err(|e| SqlError::internal(e.to_string()))
        };
        let (qual, check) = (node(&row.polqual)?, node(&row.polwithcheck)?);
        let mut sublinks = false;
        for node in qual.iter().chain(&check) {
            sublinks |= contain_sublink(node)?;
        }
        Ok(Policy { name: row.polname.clone(), qual, check, sublinks })
    }

    /// What a row that is written has to meet. `using` asks for what one that is read does.
    fn written(&self, using: bool) -> Option<&Node> {
        self.check.as_ref().filter(|_| !using).or(self.qual.as_ref())
    }
}

/// The policies for a command and a user: with one that lets in a row it is enough, and it has to meet all the others.
#[derive(Default)]
struct Chosen {
    permissive: Vec<Policy>,
    restrictive: Vec<Policy>,
}

/// The table of an entry, with what the user has to be able to do with it.
struct Target<'a> {
    name: String,
    number: i32,
    user: Oid,
    permissions: &'a RTEPermissionInfo,
    rows: Vec<PgPolicy>,
    found: RowSecurity,
}

impl Target<'_> {
    fn asks(&self, permission: u64) -> bool {
        self.permissions.required_perms & permission != 0
    }

    /// `get_policies_for_relation`
    fn choose(&self, s: &mut Session, command: CmdType) -> SqlResult<Chosen> {
        let letter = match command {
            CmdType::CmdSelect => Some(command::SELECT),
            CmdType::CmdInsert => Some(command::INSERT),
            CmdType::CmdUpdate => Some(command::UPDATE),
            CmdType::CmdDelete => Some(command::DELETE),
            // A policy is for the actions of a MERGE, not for it.
            CmdType::CmdMerge => None,
            other => {
                let message = format!("unrecognized policy command type {}", other as i32);
                return Err(SqlError::internal(message));
            }
        };
        let mut chosen = Chosen::default();
        // The reference keeps them from the last name to the first, and orders only those that restrict.
        for row in self.rows.iter().rev() {
            if row.polcmd != command::ALL && Some(row.polcmd) != letter {
                continue;
            }
            if !is_for(s, &row.polroles, self.user)? {
                continue;
            }
            let policy = Policy::read(row)?;
            if row.polpermissive {
                chosen.permissive.push(policy);
            } else {
                chosen.restrictive.push(policy);
            }
        }
        chosen.restrictive.reverse();
        Ok(chosen)
    }

    /// The condition with the columns of this entry of the query.
    fn here(&self, condition: &Node) -> SqlResult<Node> {
        let mut condition = condition.clone();
        change_var_nodes(&mut condition, 1, self.number, 0)?;
        Ok(condition)
    }

    /// Any of the conditions.
    fn any(&self, mut conditions: Vec<Node>) -> SqlResult<Node> {
        if conditions.len() == 1 {
            return self.here(&conditions.remove(0));
        }
        let any = BoolExpr { boolop: BoolExprType::OrExpr, args: conditions, location: -1 };
        self.here(&any.into())
    }

    /// `add_security_quals`
    fn add_quals(&mut self, chosen: &Chosen) -> SqlResult<()> {
        let mut permissive = Vec::new();
        for policy in &chosen.permissive {
            if let Some(qual) = &policy.qual {
                permissive.push(qual.clone());
                self.found.sublinks |= policy.sublinks;
            }
        }
        if permissive.is_empty() {
            self.found.quals.push(bool_const(Some(false)));
            return Ok(());
        }
        for policy in &chosen.restrictive {
            if let Some(qual) = &policy.qual {
                let qual = self.here(qual)?;
                add_new(&mut self.found.quals, qual);
                self.found.sublinks |= policy.sublinks;
            }
        }
        let any = self.any(permissive)?;
        add_new(&mut self.found.quals, any);
        Ok(())
    }

    /// `add_with_check_options`
    fn add_checks(&mut self, kind: WCOKind, chosen: &Chosen, using: bool) -> SqlResult<()> {
        let relname = Some(self.name.clone());
        let option = |polname: Option<String>, qual: Node| -> Node {
            let relname = relname.clone();
            WithCheckOption { kind, relname, polname, qual: Some(qual), cascaded: false }.into()
        };
        let mut permissive = Vec::new();
        for policy in &chosen.permissive {
            if let Some(qual) = policy.written(using) {
                permissive.push(qual.clone());
                self.found.sublinks |= policy.sublinks;
            }
        }
        if permissive.is_empty() {
            self.found.checks.push(option(None, bool_const(Some(false))));
            return Ok(());
        }
        let any = self.any(permissive)?;
        add_new(&mut self.found.checks, option(None, any));
        for policy in &chosen.restrictive {
            if let Some(qual) = policy.written(using) {
                let qual = self.here(qual)?;
                add_new(&mut self.found.checks, option(Some(policy.name.clone()), qual));
                self.found.sublinks |= policy.sublinks;
            }
        }
        Ok(())
    }

    /// What the new rows of an `INSERT` or an `UPDATE` have to meet.
    fn written(&mut self, s: &mut Session, query: &Query, chosen: &Chosen) -> SqlResult<()> {
        let insert = query.command_type == CmdType::CmdInsert;
        let kind = if insert { WCOKind::WcoRlsInsertCheck } else { WCOKind::WcoRlsUpdateCheck };
        self.add_checks(kind, chosen, false)?;
        // The user would not see a row that comes back.
        if self.asks(ACL_SELECT) {
            let read = self.choose(s, CmdType::CmdSelect)?;
            self.add_checks(kind, &read, true)?;
        }
        let action = query.on_conflict.as_ref().map(|c| c.action);
        let updates = action == Some(OnConflictAction::OnconflictUpdate);
        if !insert || !(updates || action == Some(OnConflictAction::OnconflictSelect)) {
            return Ok(());
        }
        let (mut update, mut read) = (Chosen::default(), Chosen::default());
        // The row that was there fails the command if the user cannot change it or see it: it is not left out.
        if self.asks(ACL_UPDATE) {
            update = self.choose(s, CmdType::CmdUpdate)?;
            self.add_checks(WCOKind::WcoRlsConflictCheck, &update, true)?;
        }
        if self.asks(ACL_SELECT) {
            read = self.choose(s, CmdType::CmdSelect)?;
            self.add_checks(WCOKind::WcoRlsConflictCheck, &read, true)?;
        }
        if updates {
            self.add_checks(WCOKind::WcoRlsUpdateCheck, &update, false)?;
            if self.asks(ACL_SELECT) {
                self.add_checks(WCOKind::WcoRlsUpdateCheck, &read, true)?;
            }
        }
        Ok(())
    }

    /// What the rows of the actions of a `MERGE` have to meet, whichever they are.
    fn merged(&mut self, s: &mut Session, query: &Query) -> SqlResult<()> {
        let update = self.choose(s, CmdType::CmdUpdate)?;
        self.add_checks(WCOKind::WcoRlsMergeUpdateCheck, &update, true)?;
        self.add_checks(WCOKind::WcoRlsUpdateCheck, &update, false)?;
        let mut read = Chosen::default();
        if self.asks(ACL_SELECT) {
            read = self.choose(s, CmdType::CmdSelect)?;
            self.add_checks(WCOKind::WcoRlsUpdateCheck, &read, true)?;
        }
        let delete = self.choose(s, CmdType::CmdDelete)?;
        self.add_checks(WCOKind::WcoRlsMergeDeleteCheck, &delete, true)?;
        let insert = self.choose(s, CmdType::CmdInsert)?;
        self.add_checks(WCOKind::WcoRlsInsertCheck, &insert, false)?;
        if self.asks(ACL_SELECT) && !query.returning_list.is_empty() {
            self.add_checks(WCOKind::WcoRlsInsertCheck, &read, true)?;
        }
        Ok(())
    }
}

/// `list_append_unique`
fn add_new(list: &mut Vec<Node>, node: Node) {
    if !list.contains(&node) {
        list.push(node);
    }
}

/// `check_role_for_policy`
fn is_for(s: &mut Session, roles: &[Oid], user: Oid) -> SqlResult<bool> {
    if roles.first() == Some(&PUBLIC) {
        return Ok(true);
    }
    for role in roles {
        if has_privs_of_role(s, user, *role)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whose permissions the tables of the subqueries ask for: `setRuleCheckAsUser`.
struct CheckAs(Oid);

impl VisitorMut for CheckAs {
    fn node(&mut self, node: &mut Node) -> Flow {
        if let Node::RTEPermissionInfo(info) = node {
            info.check_as_user = self.0;
        }
        node.visit_children_mut(self)
    }
}

/// `getRTEPermissionInfo`
fn permissions<'q>(query: &'q Query, entry: &RangeTblEntry) -> SqlResult<&'q RTEPermissionInfo> {
    let (at, table) = (entry.perminfoindex, entry.relid);
    let found = (at as usize).checked_sub(1).and_then(|i| query.rteperminfos.get(i));
    let Some(Node::RTEPermissionInfo(found)) = found else {
        let message = format!("invalid perminfoindex {at} in RTE with relid {table}");
        return Err(SqlError::internal(message));
    };
    if found.relid != table {
        let other = found.relid;
        let message = format!(
            "permission info at index {at} (with relid={other}) does not match provided RTE (with relid={table})"
        );
        return Err(SqlError::internal(message));
    }
    Ok(found)
}

/// Gives what the policies add for the entry with a number, from 1, of a query: `get_row_security_policies`. The rewriting
/// of the queries calls it through the slot `hooks::Policies`.
pub fn secure(s: &mut Session, query: &Query, number: i32) -> SqlResult<RowSecurity> {
    let entry = usize::try_from(number - 1).ok().and_then(|i| query.rtable.get(i));
    let Some(Node::RangeTblEntry(entry)) = entry else {
        return Err(SqlError::internal(format!("the query has no entry {number}")));
    };
    let tables = [pg_class::RELKIND_RELATION, pg_class::RELKIND_PARTITIONED_TABLE];
    if !tables.contains(&entry.relkind) {
        return Ok(RowSecurity::default());
    }
    let permissions = permissions(query, entry)?;
    let as_user = permissions.check_as_user;
    match status(s, entry.relid, as_user, false)? {
        Status::None => return Ok(RowSecurity::default()),
        // Whoever runs it next can have policies.
        Status::NotForUser => return Ok(RowSecurity { depends: true, ..RowSecurity::default() }),
        Status::Enabled => {}
    }
    let mut target = Target {
        name: s.relation(entry.relid)?.name.to_string(),
        number,
        user: if as_user.is_valid() { as_user } else { s.user },
        permissions,
        rows: policies(s, entry.relid)?,
        found: RowSecurity { depends: true, ..RowSecurity::default() },
    };
    use CmdType::{CmdDelete, CmdInsert, CmdMerge, CmdSelect, CmdUpdate};
    let command = if number == query.result_relation { query.command_type } else { CmdSelect };
    // `SELECT … FOR UPDATE` only gives the rows the user could change.
    if command == CmdSelect && target.asks(ACL_UPDATE) {
        let update = target.choose(s, CmdUpdate)?;
        target.add_quals(&update)?;
    }
    let chosen = target.choose(s, command)?;
    if matches!(command, CmdSelect | CmdUpdate | CmdDelete) {
        target.add_quals(&chosen)?;
    }
    if matches!(command, CmdUpdate | CmdDelete | CmdMerge) && target.asks(ACL_SELECT) {
        let read = target.choose(s, CmdSelect)?;
        target.add_quals(&read)?;
    }
    match command {
        CmdInsert | CmdUpdate => target.written(s, query, &chosen)?,
        CmdMerge => target.merged(s, query)?,
        _ => {}
    }
    let mut found = target.found;
    // The visit never stops.
    let _ = found.quals.visit_mut(&mut CheckAs(as_user));
    let _ = found.checks.visit_mut(&mut CheckAs(as_user));
    Ok(found)
}
