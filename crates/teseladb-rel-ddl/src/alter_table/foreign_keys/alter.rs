//! `ALTER CONSTRAINT` about when a constraint is looked at, and whether it is. Translated from commands/tablecmds.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::forms::{PgConstraint, PgTrigger};
use teseladb_rel_catalog::inherit::{all_inheritors, parents};
use teseladb_rel_catalog::lsyscache::{get_rel_name, get_rel_relkind};
use teseladb_rel_core::catalog_data::functions as f;
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_TABLE, RELKIND_RELATION};
use teseladb_rel_core::ids::pg_constraint::{CONSTRAINT_CHECK, CONSTRAINT_FOREIGN};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::tables::open_oid;
use teseladb_rel_nodes::ATAlterConstraint;
use teseladb_rel_nodes::pipeline::Pipeline;

use super::super::drop_constraint::{constraint_named, no_constraint};
use super::super::{Checked, Work, invalid_table, without_only};
use super::write::{action_triggers, check_triggers, copies, drop_triggers, key_triggers};
use super::{KeyCheck, enqueue};
use crate::rows::{save, stored};

/// Changes a constraint as a command says; `false` if it was that way already.
pub(in super::super) fn alter(
    s: &mut Session,
    work: &mut Work<'_>,
    of: &Relation,
    form: &PgConstraint,
    how: &ATAlterConstraint,
    recurse: bool,
) -> SqlResult<bool> {
    if !how.alter_enforceability {
        return defer(s, of, form, how, recurse, work.mode);
    }
    match form.contype {
        CONSTRAINT_FOREIGN => {
            let mut waiting = Vec::new();
            let ends = (form.conrelid, form.confrelid);
            let mut run = Enforcing { waiting: &mut waiting, how, ends, mode: work.mode };
            let changed = run.enforce(s, form, [Oid::INVALID; 2], [Oid::INVALID; 2])?;
            enqueue(s, work, waiting)?;
            Ok(changed)
        }
        CONSTRAINT_CHECK => enforce_check(s, work, form, how, recurse, None),
        _ => Ok(false),
    }
}

/// The change of whether a foreign key is enforced, in it and in its copies.
struct Enforcing<'a> {
    waiting: &'a mut Vec<KeyCheck>,
    how: &'a ATAlterConstraint,
    /// The two tables of the first one.
    ends: (Oid, Oid),
    mode: i32,
}

impl Enforcing<'_> {
    /// `actions` and `checks` are the triggers of the key this one is a copy of.
    fn enforce(
        &mut self,
        s: &mut Session,
        form: &PgConstraint,
        actions: [Oid; 2],
        checks: [Oid; 2],
    ) -> SqlResult<bool> {
        s.check_stack()?;
        let enforced = self.how.is_enforced;
        let table = open_oid(s, form.conrelid, self.mode)?;
        let changed = form.conenforced != enforced;
        if changed {
            let mut new =
                PgConstraint { conenforced: enforced, convalidated: enforced, ..form.clone() };
            if self.how.alter_deferrability {
                new.condeferrable = self.how.deferrable;
                new.condeferred = self.how.initdeferred;
            }
            save(s, &new)?;
        }
        let partitioned = table.kind == RELKIND_PARTITIONED_TABLE
            || get_rel_relkind(s, form.confrelid)? == RELKIND_PARTITIONED_TABLE;
        let none = [Oid::INVALID; 2];
        if !enforced {
            // The copies go first: their triggers depend on those of this one.
            if partitioned {
                self.enforce_copies(s, form.oid, none, none)?;
            }
            drop_triggers(s, form.oid, None)?;
            return Ok(changed);
        }
        if !changed {
            return Ok(false);
        }
        let (mut own_actions, mut own_checks) = (none, none);
        if form.conrelid == self.ends.0 {
            own_actions = action_triggers(s, form, form.oid, actions)?;
        }
        if form.confrelid == self.ends.1 {
            own_checks = check_triggers(s, form, form.oid, checks)?;
            if table.kind == RELKIND_RELATION {
                self.waiting.push(KeyCheck::of(form, false));
            }
        }
        if partitioned {
            self.enforce_copies(s, form.oid, own_actions, own_checks)?;
        }
        Ok(true)
    }

    fn enforce_copies(
        &mut self,
        s: &mut Session,
        of: Oid,
        actions: [Oid; 2],
        checks: [Oid; 2],
    ) -> SqlResult<()> {
        for copy in copies(s, of)? {
            self.enforce(s, &copy, actions, checks)?;
        }
        Ok(())
    }
}

/// Changes when a foreign key and its copies are looked at.
fn defer(
    s: &mut Session,
    of: &Relation,
    form: &PgConstraint,
    how: &ATAlterConstraint,
    recurse: bool,
    mode: i32,
) -> SqlResult<bool> {
    s.check_stack()?;
    let (condeferrable, condeferred) = (how.deferrable, how.initdeferred);
    if form.condeferrable == condeferrable && form.condeferred == condeferred {
        return Ok(false);
    }
    save(s, &PgConstraint { condeferrable, condeferred, ..form.clone() })?;
    for trigger in key_triggers(s, form.oid)? {
        // What an action does to the other rows never waits.
        let waits = [
            f::F_RI_FKEY_NOACTION_DEL,
            f::F_RI_FKEY_NOACTION_UPD,
            f::F_RI_FKEY_CHECK_INS,
            f::F_RI_FKEY_CHECK_UPD,
        ];
        if waits.contains(&trigger.tgfoid) {
            let (tgdeferrable, tginitdeferred) = (condeferrable, condeferred);
            save(s, &PgTrigger { tgdeferrable, tginitdeferred, ..trigger })?;
        }
    }
    if recurse
        && (of.kind == RELKIND_PARTITIONED_TABLE
            || get_rel_relkind(s, form.confrelid)? == RELKIND_PARTITIONED_TABLE)
    {
        for copy in copies(s, form.oid)? {
            let table = open_oid(s, copy.conrelid, mode)?;
            defer(s, &table, &copy, how, recurse, mode)?;
        }
    }
    Ok(true)
}

fn condition_text(s: &mut Session, of: &PgConstraint) -> SqlResult<String> {
    let kept = of.conbin.as_deref();
    let kept = kept.ok_or_else(|| SqlError::internal("a constraint has no expression"))?;
    let condition = stored(kept)?;
    let deparse = s.slot::<Pipeline>().deparse;
    deparse(s, &condition, of.conrelid, false)
}

/// The parent whose constraint of the same name is enforced and stays so. `changing` are the ones that stop being enforced
/// with the same command.
fn enforced_parent(
    s: &mut Session,
    table: &Relation,
    form: &PgConstraint,
    changing: &[Oid],
) -> SqlResult<Option<Oid>> {
    s.check_stack()?;
    if form.coninhcount <= 0 {
        return Ok(None);
    }
    for link in parents(s, table.oid)? {
        let Some(theirs) = constraint_named(s, link.inhparent, &form.conname)? else { continue };
        if theirs.contype != CONSTRAINT_CHECK || theirs.connoinherit || !theirs.conenforced {
            continue;
        }
        if theirs.condeferrable != form.condeferrable
            || theirs.condeferred != form.condeferred
            || condition_text(s, &theirs)? != condition_text(s, form)?
        {
            return Err(SqlError::internal(format!(
                "child table \"{}\" has different definition for check constraint \"{}\"",
                table.name, theirs.conname
            )));
        }
        let is_partition = table.row.bool(teseladb_rel_core::ids::pg_class::RELISPARTITION)?;
        if !is_partition && changing.contains(&theirs.oid) {
            let parent = s.relation(link.inhparent)?;
            if enforced_parent(s, &parent, &theirs, changing)?.is_none() {
                continue;
            }
        }
        return Ok(Some(link.inhparent));
    }
    Ok(None)
}

/// Changes whether a condition is enforced, in a table and in its children. `changing` is there for a child.
fn enforce_check(
    s: &mut Session,
    work: &mut Work<'_>,
    form: &PgConstraint,
    how: &ATAlterConstraint,
    recurse: bool,
    changing: Option<&[Oid]>,
) -> SqlResult<bool> {
    s.check_stack()?;
    let table = s.relation(form.conrelid)?;
    let (name, recursing) = (&form.conname, changing.is_some());
    let mut target = how.is_enforced;
    let is_partition = table.row.bool(teseladb_rel_core::ids::pg_class::RELISPARTITION)?;
    if !target
        && (!recursing || !is_partition)
        && let Some(parent) = enforced_parent(s, &table, form, changing.unwrap_or_default())?
    {
        if !recursing {
            let parent = get_rel_name(s, parent)?.unwrap_or_default();
            let text = format!("cannot mark inherited constraint \"{name}\" as NOT ENFORCED");
            return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text).detail(format!(
                "The matching constraint on parent table \"{parent}\" is ENFORCED."
            )));
        }
        target = true;
    }
    if recursing && how.is_enforced && form.conenforced && !form.convalidated {
        let table = &table.name;
        let text = format!(
            "constraint \"{name}\" conflicts with NOT VALID constraint on child table \"{table}\""
        );
        return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text).hint(format!(
            "You may need to use ALTER TABLE ... VALIDATE CONSTRAINT on table \"{table}\" first."
        )));
    }
    let changed = form.conenforced != target;
    if changed {
        save(s, &PgConstraint { conenforced: target, convalidated: target, ..form.clone() })?;
    }
    if (!how.is_enforced || changed) && !recursing && !form.connoinherit {
        let mut below = all_inheritors(s, table.oid, work.mode)?;
        below.retain(|(child, _)| *child != table.oid);
        if !recurse && !below.is_empty() {
            let text = "constraint must be altered on child tables too";
            return Err(without_only(invalid_table(text)));
        }
        let mut own = Vec::with_capacity(below.len());
        for (child, _) in below {
            let child = s.relation(child)?;
            let form = constraint_named(s, child.oid, name)?;
            own.push(form.ok_or_else(|| no_constraint(name, &child))?);
        }
        let mut changing = Vec::new();
        if !how.is_enforced {
            changing.push(form.oid);
            changing.extend(own.iter().map(|c| c.oid));
        }
        for form in own {
            enforce_check(s, work, &form, how, false, Some(&changing))?;
        }
    }
    if table.kind == RELKIND_RELATION && !form.conenforced && target {
        let kept = form.conbin.as_deref();
        let kept = kept.ok_or_else(|| SqlError::internal("a constraint has no expression"))?;
        let check = Checked { name: name.clone(), condition: stored(kept)? };
        let at = work.entry(s, &table)?;
        work.tables[at].checks.push(check);
    }
    Ok(changed)
}
