//! Translated from the program that starts a cluster of the reference (see NOTICE), from where it can run statements: the
//! functions written in SQL, the views of the system and `information_schema`.
//!
//! The statements are those of the reference (`scripts/gen-rel-system-views.py`). They go through the stages of the
//! session, so it has to have them all.

use std::rc::Rc;

use teseladb_names::rel as names;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::{HashSet, Oid, Session, SqlResult};
use teseladb_rel_nodes::pipeline::{Collect, ParamTypes, Pipeline, TopLevel};
use teseladb_rel_nodes::{ACL_SELECT, CmdType, ObjectType, PlannedStmt, PlannedStmtOrigin};

use crate::bootstrap::{FIRST_UNPINNED, init_privilege, open_acl};
use crate::forms::{Form, PgClass, PgInitPrivs};
use crate::increment;

/// The functions of the first catalogs whose body is SQL.
pub const FUNCTIONS: &str = include_str!("generated/functions.sql");
/// The views of `pg_catalog`.
pub const VIEWS: &str = include_str!("generated/views.sql");
/// The schema of the standard.
pub const INFORMATION_SCHEMA: &str = include_str!("generated/information_schema.sql");
/// What of the standard there is.
pub const FEATURES: &str = include_str!("generated/features.sql");

/// The next identifier of an object of the system, while a cluster starts: they go before those of the users.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SystemOids(pub(crate) Option<Oid>);

/// Makes the functions, the views and `information_schema` of a new cluster, in the database of the session. `more` runs
/// between the views and the first privileges, which count for what it makes, and `last` once everything is there.
pub fn install(
    s: &mut Session,
    more: impl FnOnce(&mut Session) -> SqlResult<()>,
    last: impl FnOnce(&mut Session) -> SqlResult<()>,
) -> SqlResult<()> {
    let before: Vec<(&str, Option<String>)> = ["search_path", "allow_system_table_mods"]
        .into_iter()
        .map(|name| (name, s.guc.get(name).map(str::to_owned)))
        .collect();
    s.slot::<SystemOids>().0 = Some(FIRST_UNPINNED);
    let result = steps(s, more).and_then(|()| last(s));
    s.slot::<SystemOids>().0 = None;
    for (name, value) in before {
        match value {
            Some(value) => s.guc.set(name, &value),
            None => s.guc.clear(name),
        }
    }
    result
}

fn steps(s: &mut Session, more: impl FnOnce(&mut Session) -> SqlResult<()>) -> SqlResult<()> {
    s.guc.set("allow_system_table_mods", "on");
    s.guc.set("search_path", "pg_catalog");
    run(s, FUNCTIONS)?;
    run(s, VIEWS)?;
    more(s)?;
    privileges(s)?;
    run(s, INFORMATION_SCHEMA)?;
    let version = format!(
        "UPDATE information_schema.sql_implementation_info SET character_value = '{}' \
         WHERE implementation_info_name = 'DBMS VERSION'",
        standard_version(names::VERSION)
    );
    run(s, &version)?;
    run(s, FEATURES)
}

/// A version as the standard writes it: `##.##.####`, and what comes after the numbers.
fn standard_version(version: &str) -> String {
    let end = version.rfind(|c: char| c.is_ascii_digit()).map_or(0, |at| at + 1);
    let (numbers, letters) = version.split_at(end);
    let mut parts = numbers.split('.').map(|part| {
        let digits = part.find(|c: char| !c.is_ascii_digit()).unwrap_or(part.len());
        part[..digits].parse::<u32>().unwrap_or(0)
    });
    let mut next = || parts.next().unwrap_or(0);
    let (major, minor, micro) = (next(), next(), next());
    format!("{major:02}.{minor:02}.{micro:04}{letters}")
}

/// Runs the statements of a text, one after another. What they give is lost.
pub fn run(s: &mut Session, text: &str) -> SqlResult<()> {
    let stages = *s.slot::<Pipeline>();
    for raw in (stages.parse)(s, text)? {
        s.check()?;
        let query = (stages.analyze)(s, &raw, text, &mut ParamTypes::default())?;
        let mut dest = Collect::default();
        if query.command_type == CmdType::CmdUtility {
            let plan = PlannedStmt {
                command_type: CmdType::CmdUtility,
                can_set_tag: query.can_set_tag,
                utility_stmt: query.utility_stmt,
                stmt_location: raw.stmt_location,
                stmt_len: raw.stmt_len,
                plan_origin: PlannedStmtOrigin::PlanStmtInternal,
                ..PlannedStmt::default()
            };
            *s.slot::<TopLevel>() = TopLevel(false);
            (stages.utility)(s, &plan, text, Rc::from([]), &mut dest)?;
        } else {
            for query in (stages.rewrite)(s, query)? {
                let plan = Rc::new((stages.plan)(s, query, 0, None)?);
                let mut execution = (stages.execute)(s, plan, Rc::from([]))?;
                execution.run(s, true, 0, &mut dest)?;
                execution.finish(s)?;
            }
        }
        increment(s)?;
    }
    Ok(())
}

/// Lets everyone read the relations nobody said anything of, and remembers the privileges of those that are new.
fn privileges(s: &mut Session) -> SqlResult<()> {
    let catalog = s.catalog();
    let mut known: HashSet<Oid> = HashSet::default();
    for row in catalog.scan(s, PgInitPrivs::CATALOG, &[])?.iter() {
        let form = PgInitPrivs::of(row)?;
        if form.classoid == PgClass::CATALOG && form.objsubid == 0 {
            known.insert(form.objoid);
        }
    }
    for row in catalog.scan(s, PgClass::CATALOG, &[])?.iter() {
        let mut form = PgClass::of(row)?;
        let object = match form.relkind {
            pg_class::RELKIND_RELATION | pg_class::RELKIND_VIEW | pg_class::RELKIND_MATVIEW => {
                ObjectType::ObjectTable
            }
            pg_class::RELKIND_SEQUENCE => ObjectType::ObjectSequence,
            _ => continue,
        };
        if known.contains(&form.oid) {
            continue;
        }
        let acl = match form.relacl.clone() {
            Some(acl) => acl,
            None => {
                let acl = open_acl(object, form.relowner, ACL_SELECT)?;
                form.relacl = Some(acl.clone());
                catalog.update(s, PgClass::CATALOG, form.row())?;
                acl
            }
        };
        catalog.insert(s, PgInitPrivs::CATALOG, init_privilege(form.oid, acl))?;
    }
    increment(s)
}

#[cfg(test)]
mod tests;
