//! What depends on a column whose type or expression changes, and is made again. Translated from
//! `RememberAllDependentForRebuilding` and `ATPostAlterTypeCleanup` of commands/tablecmds.c of the reference (see NOTICE).
//!
//! The reference keeps the files of an index whose entries stay the same; here an index is always made again.

use teseladb_rel_catalog::dependency::{Deletion, drop_objects, index_constraint, rows_on};
use teseladb_rel_catalog::describe::{attrdef_column, description};
use teseladb_rel_catalog::forms::{
    Form, PgAttrdef, PgClass, PgConstraint, PgDescription, PgIndex, PgPolicy, PgProc,
    PgPublicationRel, PgRewrite, PgStatisticExt, PgTrigger,
};
use teseladb_rel_catalog::lsyscache::{
    get_attname, get_base_type, get_constraint_index, get_index_isclustered, get_index_isreplident,
    get_namespace_name, get_rel_name, get_rel_relkind, get_typ_typrelid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_class::{
    RELKIND_INDEX, RELKIND_PARTITIONED_INDEX, RELKIND_SEQUENCE, REPLICA_IDENTITY_INDEX,
};
use teseladb_rel_core::ids::pg_constraint::{CONSTRAINT_CHECK, CONSTRAINT_NOTNULL};
use teseladb_rel_core::ids::{pg_description, pg_statistic_ext};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::definitions::{Definitions, WrittenCommands};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{
    AlterDomainType, AlterTableCmd, AlterTableStmt, AlterTableType, CommentStmt, ConstrType,
    IndexStmt, Node, ObjectType, ReplicaIdentityStmt, TypeName,
};

use super::{Pass, Work, malformed};
use crate::index::table_of;
use crate::rows::{constraint, forms, stored};
use crate::statistics::define_statistics;
use crate::table::{columns_of, relation_constraints};
use crate::types::add_again;
use crate::utility::run_inner;

/// What a table has to make again, with the commands that do it.
#[derive(Debug, Default)]
pub(super) struct Remembered {
    constraints: Vec<(Oid, String)>,
    indexes: Vec<(Oid, String)>,
    /// With their owner.
    statistics: Vec<(Oid, String, Oid)>,
    /// The index that was the identity of the rows for the replicas.
    replica: Option<String>,
    /// The index the table was last clustered by.
    cluster: Option<String>,
}

fn remember_index_uses(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    index: Oid,
) -> SqlResult<()> {
    let table = work.tables[at].table;
    if get_index_isreplident(s, index)? {
        if work.tables[at].remembered.replica.is_some() {
            return Err(SqlError::internal(format!(
                "relation {table} has multiple indexes marked as replica identity"
            )));
        }
        work.tables[at].remembered.replica = get_rel_name(s, index)?;
    }
    if get_index_isclustered(s, index)? {
        if work.tables[at].remembered.cluster.is_some() {
            let text = format!("relation {table} has multiple clustered indexes");
            return Err(SqlError::internal(text));
        }
        work.tables[at].remembered.cluster = get_rel_name(s, index)?;
    }
    Ok(())
}

fn remember_constraint(s: &mut Session, work: &mut Work<'_>, at: usize, oid: Oid) -> SqlResult<()> {
    if work.tables[at].remembered.constraints.iter().any(|c| c.0 == oid) {
        return Ok(());
    }
    let write = s.slot::<WrittenCommands>().constraint;
    let command = write(s, oid)?;
    let kept = &mut work.tables[at].remembered.constraints;
    if constraint(s, oid)?.contype == CONSTRAINT_NOTNULL {
        // A primary key is made after the columns take no nulls.
        kept.insert(0, (oid, command));
    } else {
        kept.push((oid, command));
    }
    let index = get_constraint_index(s, oid)?;
    if index.is_valid() {
        remember_index_uses(s, work, at, index)?;
    }
    Ok(())
}

fn remember_index(s: &mut Session, work: &mut Work<'_>, at: usize, oid: Oid) -> SqlResult<()> {
    if work.tables[at].remembered.indexes.iter().any(|i| i.0 == oid) {
        return Ok(());
    }
    let of = index_constraint(s, oid)?;
    if of.is_valid() {
        return remember_constraint(s, work, at, of);
    }
    let write = s.slot::<WrittenCommands>().index;
    let command = write(s, oid)?;
    work.tables[at].remembered.indexes.push((oid, command));
    remember_index_uses(s, work, at, oid)
}

fn statistics_row(s: &mut Session, oid: Oid) -> SqlResult<PgStatisticExt> {
    let found = forms::<PgStatisticExt>(s, &[(pg_statistic_ext::OID, oid.into())])?.pop();
    let text = format!("cache lookup failed for statistics object {oid}");
    found.ok_or_else(|| SqlError::internal(text))
}

/// Finds what depends on a column and has to be made again, or fails if something cannot be.
pub(super) fn remember_dependents(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    kind: AlterTableType,
    of: &Relation,
    number: i16,
    name: &str,
) -> SqlResult<()> {
    let changes_type = kind == AlterTableType::AtAlterColumnType;
    for row in rows_on(s, ObjectAddress::column(of.oid, number))? {
        let user = ObjectAddress { catalog: row.classid, object: row.objid, sub: row.objsubid };
        let used_by = |what: &str| format!("cannot alter type of a column used {what}");
        let what = match user.catalog {
            c if c == PgClass::CATALOG => match get_rel_relkind(s, user.object)? {
                RELKIND_INDEX | RELKIND_PARTITIONED_INDEX => {
                    remember_index(s, work, at, user.object)?;
                    continue;
                }
                // That of an identity or a serial, which has a type of its own.
                RELKIND_SEQUENCE => continue,
                _ => return Err(unexpected(s, user)?),
            },
            c if c == PgConstraint::CATALOG => {
                remember_constraint(s, work, at, user.object)?;
                continue;
            }
            c if c == PgStatisticExt::CATALOG => {
                let known =
                    work.tables[at].remembered.statistics.iter().any(|k| k.0 == user.object);
                if !known {
                    let write = s.slot::<WrittenCommands>().statistics;
                    let command = write(s, user.object)?;
                    let owner = statistics_row(s, user.object)?.stxowner;
                    let kept = &mut work.tables[at].remembered.statistics;
                    kept.push((user.object, command, owner));
                }
                continue;
            }
            c if c == PgAttrdef::CATALOG => {
                let column = attrdef_column(s, user.object)?;
                if changes_type && column != Some(ObjectAddress::column(of.oid, number)) {
                    let column = column.unwrap_or_default();
                    let other = get_attname(s, column.object, column.sub as i16, false)?;
                    let other = other.unwrap_or_default();
                    return Err(SqlError::unsupported(used_by("by a generated column")).detail(
                        format!("Column \"{name}\" is used by generated column \"{other}\"."),
                    ));
                }
                continue;
            }
            c if c == PgProc::CATALOG => "by a function or procedure",
            c if c == PgRewrite::CATALOG => "by a view or rule",
            c if c == PgTrigger::CATALOG => "in a trigger definition",
            c if c == PgPolicy::CATALOG => "in a policy definition",
            c if c == PgPublicationRel::CATALOG => "by a publication WHERE clause",
            _ => return Err(unexpected(s, user)?),
        };
        if changes_type {
            let user = description(s, user, false)?.unwrap_or_default();
            let detail = format!("{user} depends on column \"{name}\".");
            return Err(SqlError::unsupported(used_by(what)).detail(detail));
        }
    }
    Ok(())
}

fn unexpected(s: &mut Session, of: ObjectAddress) -> SqlResult<SqlError> {
    let of = description(s, of, false)?.unwrap_or_default();
    Ok(SqlError::internal(format!("unexpected object depending on column: {of}")))
}

/// The same with what uses the whole row, which depends on no column.
pub(super) fn remember_whole_row(
    s: &mut Session,
    work: &mut Work<'_>,
    at: usize,
    of: &Relation,
) -> SqlResult<()> {
    let has_row = |kept: &str| Ok::<_, SqlError>(columns_of(&stored(kept)?).contains(&0));
    for rule in relation_constraints(s, of.oid)? {
        if rule.contype != CONSTRAINT_CHECK {
            continue;
        }
        let Some(kept) = &rule.conbin else {
            return Err(SqlError::internal(format!("null conbin for relation \"{}\"", of.name)));
        };
        if has_row(kept)? {
            remember_constraint(s, work, at, rule.oid)?;
        }
    }
    for index in &of.indexes {
        let relation = s.relation(*index)?;
        let Some(info) = &relation.index else { continue };
        let row = PgIndex::of(&info.row)?;
        for kept in [&row.indexprs, &row.indpred].into_iter().flatten() {
            if has_row(kept)? {
                remember_index(s, work, at, *index)?;
                break;
            }
        }
    }
    Ok(())
}

/// Puts in the queue what makes again what was remembered, and drops it.
pub(super) fn make_again(s: &mut Session, work: &mut Work<'_>, at: usize) -> SqlResult<()> {
    let kept = std::mem::take(&mut work.tables[at].remembered);
    let (own, rewrite) = (work.tables[at].table, work.tables[at].rewrite != 0);
    let mut gone = Vec::new();
    let lock_other = |s: &mut Session, table: Oid, mode: i32| {
        if table == own {
            return Ok(());
        }
        s.txn().lock_table(s, table, mode, WaitPolicy::Block).map(|_| ())
    };
    for (oid, command) in &kept.constraints {
        let form = constraint(s, *oid)?;
        let mut table = form.conrelid;
        if !table.is_valid() {
            // One of a domain over a row.
            let base = get_base_type(s, form.contypid)?;
            table = get_typ_typrelid(s, base)?;
            if !table.is_valid() {
                return Err(SqlError::internal(format!(
                    "could not identify relation associated with constraint {oid}"
                )));
            }
        }
        gone.push(ObjectAddress::new(PgConstraint::CATALOG, *oid));
        // An inherited one comes back with that of the parent.
        if form.conislocal {
            lock_other(s, table, lock::ACCESS_EXCLUSIVE)?;
            Again { old: *oid, table, form: Some(&form), owner: Oid::INVALID, rewrite }
                .queue(s, work, command)?;
        }
    }
    for (oid, command) in &kept.indexes {
        let table = table_of(s, *oid)?;
        lock_other(s, table, lock::ACCESS_EXCLUSIVE)?;
        Again { old: *oid, table, form: None, owner: Oid::INVALID, rewrite }
            .queue(s, work, command)?;
        gone.push(ObjectAddress::new(PgClass::CATALOG, *oid));
    }
    for (oid, command, owner) in &kept.statistics {
        let table = statistics_row(s, *oid)?.stxrelid;
        lock_other(s, table, lock::SHARE_UPDATE_EXCLUSIVE)?;
        Again { old: *oid, table, form: None, owner: *owner, rewrite }.queue(s, work, command)?;
        gone.push(ObjectAddress::new(PgStatisticExt::CATALOG, *oid));
    }
    let queue = &mut work.tables[at].passes[Pass::OldConstraint as usize];
    if kept.replica.is_some() {
        let stmt =
            ReplicaIdentityStmt { identity_type: REPLICA_IDENTITY_INDEX, name: kept.replica };
        queue.push(step(AlterTableType::AtReplicaIdentity, stmt.into()));
    }
    if kept.cluster.is_some() {
        queue.push(AlterTableCmd {
            subtype: AlterTableType::AtClusterOn,
            name: kept.cluster,
            ..AlterTableCmd::default()
        });
    }
    drop_objects(s, &gone, Deletion { internal: true, ..Deletion::default() })
}

fn step(subtype: AlterTableType, def: Node) -> AlterTableCmd {
    AlterTableCmd { subtype, def: Some(def), ..AlterTableCmd::default() }
}

fn comment_of(s: &mut Session, catalog: Oid, object: Oid) -> SqlResult<Option<String>> {
    let filter = [
        (pg_description::OBJOID, object.into()),
        (pg_description::CLASSOID, catalog.into()),
        (pg_description::OBJSUBID, 0i32.into()),
    ];
    Ok(forms::<PgDescription>(s, &filter)?.pop().map(|d| d.description))
}

/// An object that is made again: `ATPostAlterTypeParse`.
struct Again<'a> {
    old: Oid,
    table: Oid,
    form: Option<&'a PgConstraint>,
    owner: Oid,
    rewrite: bool,
}

impl Again<'_> {
    /// Analyses the command and puts what it does in the queue of its table.
    fn queue(&self, s: &mut Session, work: &mut Work<'_>, command: &str) -> SqlResult<()> {
        let parse = s.slot::<Pipeline>().parse;
        let mut ready = Vec::new();
        for raw in parse(s, command)? {
            let definitions = *s.slot::<Definitions>();
            match raw.stmt {
                Some(Node::IndexStmt(stmt)) => {
                    let stmt = (definitions.index)(s, self.table, &stmt, command)?;
                    ready.push(stmt.into());
                }
                Some(Node::AlterTableStmt(stmt)) => {
                    let parts = (definitions.alter_table)(s, self.table, &stmt, command)?;
                    ready.extend(parts.before);
                    ready.push(parts.stmt.into());
                    ready.extend(parts.after);
                }
                Some(Node::CreateStatsStmt(stmt)) => {
                    let mut stmt = (definitions.statistics)(s, self.table, &stmt, command)?;
                    stmt.owner = self.owner;
                    ready.push(stmt.into());
                }
                Some(other) => ready.push(other),
                None => {}
            }
        }
        let table = s.relation(self.table)?;
        let at = work.entry(s, &table)?;
        for node in ready {
            match node {
                Node::IndexStmt(stmt) => self.index(s, work, at, *stmt, self.old)?,
                Node::AlterTableStmt(stmt) => self.steps(s, work, at, *stmt)?,
                Node::AlterDomainStmt(stmt) => {
                    if stmt.subtype != AlterDomainType::AdAddConstraint {
                        let text = format!("unexpected statement subtype: {}", stmt.subtype as i32);
                        return Err(SqlError::internal(text));
                    }
                    let name = match &stmt.def {
                        Some(Node::Constraint(rule)) => rule.conname.clone(),
                        _ => None,
                    };
                    let names = stmt.type_name.clone();
                    let queue = &mut work.tables[at].passes[Pass::OldConstraint as usize];
                    queue.push(step(AlterTableType::AtReAddDomainConstraint, (*stmt).into()));
                    let domain =
                        TypeName { names, typemod: -1, location: -1, ..TypeName::default() };
                    let object = vec![domain.into(), Node::string(name.unwrap_or_default())];
                    let kind = ObjectType::ObjectDomconstraint;
                    self.comment(s, work, at, Pass::OldConstraint, kind, object)?;
                }
                Node::CreateStatsStmt(mut stmt) => {
                    stmt.stxcomment = comment_of(s, PgStatisticExt::CATALOG, self.old)?;
                    let queue = &mut work.tables[at].passes[Pass::Other as usize];
                    queue.push(step(AlterTableType::AtReAddStatistics, (*stmt).into()));
                }
                other => {
                    let text = format!("unexpected statement type: {}", other.tag());
                    return Err(SqlError::internal(text));
                }
            }
        }
        Ok(())
    }

    fn index(
        &self,
        s: &mut Session,
        work: &mut Work<'_>,
        at: usize,
        mut stmt: IndexStmt,
        old: Oid,
    ) -> SqlResult<()> {
        stmt.reset_default_tblspc = true;
        stmt.idxcomment = comment_of(s, PgClass::CATALOG, old)?;
        let queue = &mut work.tables[at].passes[Pass::OldIndex as usize];
        queue.push(step(AlterTableType::AtReAddIndex, stmt.into()));
        Ok(())
    }

    fn steps(
        &self,
        s: &mut Session,
        work: &mut Work<'_>,
        at: usize,
        stmt: AlterTableStmt,
    ) -> SqlResult<()> {
        for made in super::steps(&stmt)? {
            match (made.subtype, made.def) {
                (AlterTableType::AtAddIndex, Some(Node::IndexStmt(stmt))) => {
                    let index = get_constraint_index(s, self.old)?;
                    let name = stmt.idxname.clone();
                    self.index(s, work, at, *stmt, index)?;
                    self.constraint_comment(s, work, at, Pass::OldIndex, name)?;
                }
                (AlterTableType::AtAddConstraint, Some(Node::Constraint(mut rule))) => {
                    rule.old_pktable_oid = self.form.map(|f| f.confrelid).unwrap_or_default();
                    if rule.contype == ConstrType::ConstrForeign
                        && !self.rewrite
                        && work.tables[at].rewrite == 0
                    {
                        let old = self.form.and_then(|f| f.conpfeqop.as_deref());
                        let old = old.unwrap_or_default().iter();
                        rule.old_conpfeqop = old.map(|o| Node::OidItem(*o)).collect();
                    }
                    rule.reset_default_tblspc = true;
                    let name = rule.conname.clone();
                    let queue = &mut work.tables[at].passes[Pass::OldConstraint as usize];
                    let mut again = step(AlterTableType::AtReAddConstraint, (*rule).into());
                    again.recurse = made.recurse;
                    queue.push(again);
                    if name.is_some() {
                        self.constraint_comment(s, work, at, Pass::OldConstraint, name)?;
                    }
                }
                (kind, _) => {
                    let text = format!("unexpected statement subtype: {}", kind as i32);
                    return Err(SqlError::internal(text));
                }
            }
        }
        Ok(())
    }

    fn constraint_comment(
        &self,
        s: &mut Session,
        work: &mut Work<'_>,
        at: usize,
        pass: Pass,
        name: Option<String>,
    ) -> SqlResult<()> {
        let table = s.relation(self.table)?;
        let schema = get_namespace_name(s, table.namespace)?.unwrap_or_default();
        let object = [schema, table.name.to_string(), name.unwrap_or_default()];
        let object = object.into_iter().map(Node::string).collect();
        self.comment(s, work, at, pass, ObjectType::ObjectTabconstraint, object)
    }

    /// Gives the new constraint the comment of the old one: `RebuildConstraintComment`.
    fn comment(
        &self,
        s: &mut Session,
        work: &mut Work<'_>,
        at: usize,
        pass: Pass,
        objtype: ObjectType,
        object: Vec<Node>,
    ) -> SqlResult<()> {
        let comment = comment_of(s, PgConstraint::CATALOG, self.old)?;
        if comment.is_some() {
            let stmt = CommentStmt { objtype, object: Some(Node::List(object)), comment };
            let queue = &mut work.tables[at].passes[pass as usize];
            queue.push(step(AlterTableType::AtReAddComment, stmt.into()));
        }
        Ok(())
    }
}

/// Runs a step that makes again something that is not of the table: statistics, a constraint of a domain or a comment.
pub(super) fn again(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<ObjectAddress> {
    // Who made them could, whatever the user can now.
    match step.def.as_ref().ok_or_else(|| malformed(step.subtype))? {
        Node::CreateStatsStmt(stmt) => {
            define_statistics(s, of.oid, stmt, false)?;
            increment(s)?;
        }
        Node::AlterDomainStmt(stmt) => {
            add_again(s, stmt)?;
            increment(s)?;
        }
        command => run_inner(s, command.clone(), "")?,
    }
    Ok(ObjectAddress::new(PgClass::CATALOG, of.oid))
}
