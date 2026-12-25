//! Translated from what replication/logical/worker.c of the reference (see NOTICE) does with the rows that come: they are
//! added, changed and taken away in the tables here, and in the partition that each one belongs to.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{
    class_check, member_can_set_role, relation_kind, require, role_name, role_name_opt,
};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_catalog::namespace::is_other_temp_namespace;
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_TABLE, RELOWNER, RELPERSISTENCE_TEMP};
use teseladb_rel_core::security::{SecurityContext, as_user};
use teseladb_rel_core::services::{RowLock, StoredRow};
use teseladb_rel_core::{
    Attribute, Datum, Oid, Relation, Row, Session, Severity, SqlError, SqlResult, states,
};
use teseladb_rel_ddl::links::Links;
use teseladb_rel_ddl::table::truncate_tables;
use teseladb_rel_exec::{
    Applied, ReplicaWriter, check_subscription_target, find_by_index, find_by_scan, truncating,
};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{
    ACL_DELETE, ACL_INSERT, ACL_SELECT, ACL_TRUNCATE, ACL_UPDATE, DropBehavior, Node,
};

use super::Worker;
use super::conflict::{Conflict, Rows, report, stamp};
use super::relation::Entry;
use crate::encoding::{self, Encoding};
use crate::links;
use crate::logical::not_now;
use crate::logical::proto::Value;

/// The owner of a table.
pub(super) fn owner(rel: &Relation) -> SqlResult<Oid> {
    rel.row.oid(RELOWNER)
}

/// Runs something as the owner of a table, whose triggers and functions are of its own: `SwitchToUntrustedUser`.
pub(super) fn as_owner<T>(
    s: &mut Session,
    owner: Oid,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    let user = s.user;
    if !member_can_set_role(s, user, owner)? {
        let (from, to) = (role_name(s, user)?, role_name(s, owner)?);
        let text = format!("role \"{from}\" cannot SET ROLE to \"{to}\"");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text));
    }
    let restricted = !member_can_set_role(s, owner, user)?;
    as_user(s, owner, SecurityContext { restricted, ..SecurityContext::default() }, run)
}

/// Fails unless the user can do something to a table, all of whose rows are seen: `TargetPrivilegesCheck`.
pub(super) fn check_privileges(s: &mut Session, rel: &Relation, mode: u64) -> SqlResult<()> {
    let user = s.user;
    let result = class_check(s, rel.oid, user, mode)?;
    require(result, relation_kind(rel.kind), &rel.name)?;
    if !(links::of(s).row_security)(s, rel.oid)? {
        return Ok(());
    }
    let who = role_name_opt(s, user)?.unwrap_or_default();
    Err(SqlError::unsupported(format!(
        "user \"{who}\" cannot replicate into relation with row-level security enabled: \"{}\"",
        rel.name
    )))
}

/// Fails if what comes does not say which row is changed: `check_relation_updatable`.
fn check_updatable(entry: &Entry) -> SqlResult<()> {
    if entry.local.kind == RELKIND_PARTITIONED_TABLE || entry.updatable {
        return Ok(());
    }
    let table = format!("\"{}.{}\"", entry.remote.schema, entry.remote.name);
    Err(not_now(if entry.is_identity {
        format!(
            "publisher did not send replica identity column expected by the logical replication target relation {table}"
        )
    } else {
        format!(
            "logical replication target relation {table} has neither REPLICA IDENTITY index nor PRIMARY KEY and published relation does not have REPLICA IDENTITY FULL"
        )
    }))
}

/// Fails if a partition cannot take the changes of the table of the publisher.
fn check_target(s: &mut Session, entry: &Entry, leaf: &Relation) -> SqlResult<()> {
    let schema = get_namespace_name(s, leaf.namespace)?.unwrap_or_default();
    check_subscription_target(s, leaf.oid, entry.remote.kind, (&schema, &leaf.name))
}

/// The value that came for a column.
fn came(values: &[Value], at: usize) -> SqlResult<&Value> {
    let count = values.len();
    values.get(at).ok_or_else(|| {
        let columns = if count == 1 { "column" } else { "columns" };
        let text = format!(
            "logical replication column {} not found in tuple: only {count} {columns} received",
            at + 1
        );
        SqlError::new(states::PROTOCOL_VIOLATION, text)
    })
}

/// Reads a value with the function of the type of its column.
fn read(s: &mut Session, column: &Attribute, value: &Value, at: usize) -> SqlResult<Option<Datum>> {
    let (given, place) = match value {
        Value::Null | Value::Unchanged => return Ok(None),
        Value::Text(text) => (Datum::text(&encoding::to_server(s, Encoding::default(), text)?), 0),
        Value::Binary(bytes) => (Datum::bytes(&bytes[..]), 2),
    };
    let info = s.type_info(column.type_oid)?;
    let element = if info.element.is_valid() { info.element } else { column.type_oid };
    let args = [Some(given), Some(element.into()), Some(Datum::Int4(column.type_mod))];
    s.call(info.io[place], Oid::INVALID, &args).map_err(|e| {
        let is_long = place == 2
            && e.code == states::INVALID_BINARY_REPRESENTATION
            && e.message == "incorrect binary data format";
        if !is_long {
            return e;
        }
        let text = format!("incorrect binary data format in logical replication column {}", at + 1);
        SqlError { message: text, ..e }
    })
}

/// The columns that an update changes: those that come, even with the value they had.
fn changed(entry: &Entry, values: &[Value]) -> SqlResult<Vec<i16>> {
    let mut out = Vec::new();
    for (i, there) in entry.columns.iter().enumerate() {
        if let Some(there) = there
            && *came(values, *there)? != Value::Unchanged
        {
            out.push(i as i16 + 1);
        }
    }
    Ok(out)
}

/// A row of a partition with the columns of the table it is of.
fn to_root(leaf: &Relation, root: &Relation, row: &Row) -> Row {
    let find = |name: &str| {
        let at = leaf.desc.attributes.iter().position(|a| !a.dropped && &*a.name == name)?;
        row.0[at].clone()
    };
    let of = |a: &Attribute| if a.dropped { None } else { find(&a.name) };
    Row(root.desc.attributes.iter().map(of).collect())
}

/// Where the rows of a partitioned table go.
struct Router {
    root: Rc<Entry>,
    writer: ReplicaWriter,
}

impl Worker {
    /// The table of a change, or none when it is not for this worker.
    fn open(&mut self, s: &mut Session, remote: Oid, mode: i32) -> SqlResult<Option<Rc<Entry>>> {
        let entry = self.tables.open(s, self.of.oid, remote, mode)?;
        Ok(self.applies_to(&entry).then_some(entry))
    }

    /// Runs something as the owner of a table, unless the subscription says it is not so.
    fn on<T>(
        &mut self,
        s: &mut Session,
        entry: &Entry,
        run: impl FnOnce(&mut Worker, &mut Session) -> SqlResult<T>,
    ) -> SqlResult<T> {
        self.context.relation = Some(entry.remote.clone());
        let done = if self.of.subrunasowner {
            run(self, s)?
        } else {
            as_owner(s, owner(&entry.local)?, |s| run(self, s))?
        };
        self.context.relation = None;
        Ok(done)
    }

    /// Reads a value, and remembers which one meanwhile for the errors.
    fn value(
        &mut self,
        s: &mut Session,
        column: &Attribute,
        value: &Value,
        at: usize,
    ) -> SqlResult<Option<Datum>> {
        self.context.column = Some(at);
        let value = read(s, column, value, at)?;
        self.context.column = None;
        Ok(value)
    }

    /// A row that came, with nulls where nothing did: `slot_store_data`.
    fn row(&mut self, s: &mut Session, entry: &Entry, values: &[Value]) -> SqlResult<Row> {
        let empty = Row(vec![None; entry.columns.len()]);
        self.fill(s, entry, &empty, values, false)
    }

    /// A row with what came for it: `slot_modify_data`.
    fn fill(
        &mut self,
        s: &mut Session,
        entry: &Entry,
        before: &Row,
        values: &[Value],
        keeps: bool,
    ) -> SqlResult<Row> {
        let mut row = before.clone();
        for (i, column) in entry.local.desc.attributes.iter().enumerate() {
            let Some(at) = entry.columns[i] else { continue };
            let value = came(values, at)?;
            if !(keeps && *value == Value::Unchanged) {
                row.0[i] = self.value(s, column, value, at)?;
            }
        }
        Ok(row)
    }

    pub fn insert(&mut self, s: &mut Session, remote: Oid, values: &[Value]) -> SqlResult<()> {
        let Some(entry) = self.open(s, remote, lock::ROW_EXCLUSIVE)? else { return Ok(()) };
        self.on(s, &entry, |w, s| {
            let row = w.row(s, &entry, values)?;
            let row = with_defaults(s, &entry, row)?;
            if entry.local.kind != RELKIND_PARTITIONED_TABLE {
                return w.insert_into(s, &entry.local, &row);
            }
            let mut writer = ReplicaWriter::new(s, &entry.local)?;
            let (leaf, row) = writer.partition(s, row)?;
            check_target(s, &entry, &leaf)?;
            w.insert_into(s, &leaf, &row)?;
            writer.finish(s)
        })
    }

    fn insert_into(&mut self, s: &mut Session, rel: &Rc<Relation>, row: &Row) -> SqlResult<()> {
        check_privileges(s, rel, ACL_INSERT)?;
        let mut writer = ReplicaWriter::new(s, rel)?;
        let done = writer.insert(s, row)?;
        let rows = Rows { remote: Some(row), ..Rows::default() };
        self.no_conflict(s, rel, done, (Conflict::InsertExists, rows))?;
        writer.finish(s)
    }

    /// Fails if a row was not written because its key was already there.
    fn no_conflict(
        &self,
        s: &mut Session,
        rel: &Relation,
        done: Applied,
        (of, rows): (Conflict, Rows<'_>),
    ) -> SqlResult<()> {
        let Applied::Conflicts(found) = done else { return Ok(()) };
        let of = if found.len() > 1 { Conflict::MultipleUnique } else { of };
        Err(report(s, self.of.oid, (Severity::Error, of), rel, rows, &found)?)
    }

    /// Leaves a conflict in the log.
    fn reports(
        &self,
        s: &mut Session,
        rel: &Relation,
        (of, rows): (Conflict, Rows<'_>),
        found: Option<&StoredRow>,
    ) -> SqlResult<()> {
        let found = found
            .map(|row| teseladb_rel_exec::Conflicting { index: Oid::INVALID, row: row.clone() });
        let what = (Severity::Log, of);
        let said = report(s, self.of.oid, what, rel, rows, found.as_slice())?;
        s.notice(self.context.within(said));
        Ok(())
    }

    /// The row here that a change is about: `FindReplTupleInLocalRel`.
    fn find(
        &mut self,
        s: &mut Session,
        entry: &Entry,
        search: &Row,
    ) -> SqlResult<Option<StoredRow>> {
        let rel = &entry.local;
        check_privileges(s, rel, ACL_SELECT)?;
        match entry.index {
            Some(index) => find_by_index(s, rel, index, entry.is_identity, RowLock::Update, search),
            None => find_by_scan(s, rel, RowLock::Update, search),
        }
    }

    /// Whether another origin, or somebody here, was the last to write a row.
    fn is_of_other(&self, s: &mut Session, row: &StoredRow) -> SqlResult<bool> {
        Ok(stamp(s, row)?.is_some_and(|(_, origin)| Oid(origin.into()) != self.origin))
    }

    /// The table a row is looked for in, which for a partitioned one is the partition of the row.
    fn target(
        &mut self,
        s: &mut Session,
        entry: &Rc<Entry>,
        search: Row,
    ) -> SqlResult<(Rc<Entry>, Row, Option<Router>)> {
        if entry.local.kind != RELKIND_PARTITIONED_TABLE {
            return Ok((entry.clone(), search, None));
        }
        let mut writer = ReplicaWriter::new(s, &entry.local)?;
        let (leaf, search) = writer.partition(s, search)?;
        check_target(s, entry, &leaf)?;
        let part = self.tables.partition(s, entry, &leaf)?;
        check_updatable(&part)?;
        Ok((part, search, Some(Router { root: entry.clone(), writer })))
    }

    pub fn update(
        &mut self,
        s: &mut Session,
        remote: Oid,
        old: Option<&[Value]>,
        new: &[Value],
    ) -> SqlResult<()> {
        let Some(entry) = self.open(s, remote, lock::ROW_EXCLUSIVE)? else { return Ok(()) };
        self.context.relation = Some(entry.remote.clone());
        check_updatable(&entry)?;
        self.on(s, &entry, |w, s| {
            changed(&entry, new)?;
            let search = w.row(s, &entry, old.unwrap_or(new))?;
            let (part, search, mut router) = w.target(s, &entry, search)?;
            w.change(s, &part, &search, new, router.as_mut())?;
            router.map_or(Ok(()), |router| router.writer.finish(s))
        })
    }

    fn change(
        &mut self,
        s: &mut Session,
        entry: &Entry,
        search: &Row,
        new: &[Value],
        router: Option<&mut Router>,
    ) -> SqlResult<()> {
        let (rel, columns) = (&entry.local, changed(entry, new)?);
        let found = self.find(s, entry, search)?;
        let is_of_other = match &found {
            Some(found) => self.is_of_other(s, found)?,
            None => true,
        };
        if is_of_other {
            let remote = self.row(s, entry, new)?;
            let rows = Rows { search: Some(search), remote: Some(&remote), changed: &columns };
            let of = match &found {
                Some(_) => Conflict::UpdateOriginDiffers,
                None => Conflict::UpdateMissing,
            };
            self.reports(s, rel, (of, rows), found.as_ref())?;
        }
        let Some(found) = found else { return Ok(()) };
        let row = self.fill(s, entry, &found.row, new, true)?;
        if let Some(Router { root, writer }) = router {
            let (to, moved) = writer.partition(s, to_root(rel, &root.local, &row))?;
            if to.oid != rel.oid {
                check_target(s, root, &to)?;
                delete_from(s, rel, &found)?;
                return self.insert_into(s, &to, &moved);
            }
        }
        check_privileges(s, rel, ACL_UPDATE)?;
        let mut writer = ReplicaWriter::new(s, rel)?;
        let done = writer.update(s, &found, &row, &columns)?;
        let rows = Rows { search: Some(&found.row), remote: Some(&row), changed: &columns };
        self.no_conflict(s, rel, done, (Conflict::UpdateExists, rows))?;
        writer.finish(s)
    }

    pub fn delete(&mut self, s: &mut Session, remote: Oid, old: &[Value]) -> SqlResult<()> {
        let Some(entry) = self.open(s, remote, lock::ROW_EXCLUSIVE)? else { return Ok(()) };
        self.context.relation = Some(entry.remote.clone());
        check_updatable(&entry)?;
        self.on(s, &entry, |w, s| {
            let search = w.row(s, &entry, old)?;
            let (part, search, router) = w.target(s, &entry, search)?;
            let rows = Rows { search: Some(&search), ..Rows::default() };
            match w.find(s, &part, &search)? {
                None => w.reports(s, &part.local, (Conflict::DeleteMissing, rows), None)?,
                Some(found) => {
                    if w.is_of_other(s, &found)? {
                        let what = (Conflict::DeleteOriginDiffers, rows);
                        w.reports(s, &part.local, what, Some(&found))?;
                    }
                    delete_from(s, &part.local, &found)?;
                }
            }
            router.map_or(Ok(()), |router| router.writer.finish(s))
        })
    }

    /// Leaves some tables empty. What the publisher emptied besides comes in the message too, so nothing else is here.
    pub fn truncate(
        &mut self,
        s: &mut Session,
        tables: &[Oid],
        restart_sequences: bool,
    ) -> SqlResult<()> {
        let mut all: Vec<Oid> = Vec::new();
        for remote in tables {
            let Some(entry) = self.open(s, *remote, lock::ACCESS_EXCLUSIVE)? else { continue };
            check_privileges(s, &entry.local, ACL_TRUNCATE)?;
            all.push(entry.local.oid);
            if entry.local.kind != RELKIND_PARTITIONED_TABLE {
                continue;
            }
            for (child, _) in all_inheritors(s, entry.local.oid, lock::ACCESS_EXCLUSIVE)? {
                if all.contains(&child) {
                    continue;
                }
                let child = s.relation(child)?;
                if child.persistence == RELPERSISTENCE_TEMP
                    && is_other_temp_namespace(s, child.namespace)?
                {
                    continue;
                }
                check_privileges(s, &child, ACL_TRUNCATE)?;
                all.push(child.oid);
            }
        }
        if all.is_empty() {
            return Ok(());
        }
        let runs = if self.of.subrunasowner { truncating } else { truncating_as_owners };
        let links = s.slot::<Links>();
        let before = std::mem::replace(&mut links.truncate_triggers, runs);
        let done = truncate_tables(s, all, DropBehavior::DropRestrict, restart_sequences);
        s.slot::<Links>().truncate_triggers = before;
        done
    }
}

/// Runs what empties some tables with the triggers of each one as its owner.
fn truncating_as_owners(
    s: &mut Session,
    tables: &[Rc<Relation>],
    work: &mut dyn FnMut(&mut Session) -> SqlResult<()>,
) -> SqlResult<()> {
    let Some(first) = tables.first() else { return work(s) };
    let (user, of) = (s.user, owner(first)?);
    let (mut own, mut others) = (Vec::new(), Vec::new());
    for table in tables {
        if owner(table)? == of { &mut own } else { &mut others }.push(table.clone());
    }
    as_owner(s, of, |s| {
        truncating(s, &own, &mut |s| {
            let back = SecurityContext::default();
            as_user(s, user, back, |s| truncating_as_owners(s, &others, work))
        })
    })
}

fn delete_from(s: &mut Session, rel: &Rc<Relation>, row: &StoredRow) -> SqlResult<()> {
    check_privileges(s, rel, ACL_DELETE)?;
    let mut writer = ReplicaWriter::new(s, rel)?;
    // A trigger may leave the row where it is.
    let _: Applied = writer.delete(s, row)?;
    writer.finish(s)
}

/// The defaults of the columns that the publisher does not have.
fn defaults(s: &mut Session, entry: &Entry) -> SqlResult<Vec<(usize, Node)>> {
    let mut all = Vec::new();
    if entry.local.desc.attributes.len() == entry.remote.columns.len() {
        return Ok(all);
    }
    let prepare = s.slot::<Pipeline>().prepare;
    for (i, column) in entry.local.desc.attributes.iter().enumerate() {
        if column.dropped || column.generated != 0 || entry.columns[i].is_some() {
            continue;
        }
        if let Some(default) = (links::of(s).column_default)(s, &entry.local, i as i16 + 1)? {
            all.push((i, prepare(s, default)?));
        }
    }
    Ok(all)
}

/// Gives the columns that the publisher does not have their default: `slot_fill_defaults`.
fn with_defaults(s: &mut Session, entry: &Entry, mut row: Row) -> SqlResult<Row> {
    if entry.defaults.get().is_none() {
        let all = defaults(s, entry)?;
        let _ = entry.defaults.set(all);
    }
    for (i, default) in entry.defaults.get().into_iter().flatten() {
        row.0[*i] = (s.slot::<Pipeline>().evaluate)(s, default, &Row::default())?;
    }
    Ok(row)
}
