//! The triggers that ran. Translated from `ExplainPrintTriggers` of commands/explain.c of the reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{get_constraint_name, get_rel_name};
use teseladb_rel_core::{Oid, Session, SqlResult};
use teseladb_rel_nodes::instrument::{Report, TriggerReport};
use teseladb_rel_nodes::{Node, PlannedStmt};

use super::format::Output;
use super::state::Options;
use super::usage::millis;

/// The tables a statement names to be changed, in their order.
fn changed(stmt: &PlannedStmt) -> Vec<Oid> {
    let table = |at: usize| match stmt.rtable.get(at.wrapping_sub(1)) {
        Some(Node::RangeTblEntry(entry)) => Some(entry.relid),
        _ => None,
    };
    stmt.result_relation_relids.iter().filter_map(table).collect()
}

/// `report_triggers`.
fn one(
    s: &mut Session,
    out: &mut Output,
    o: &Options,
    trigger: &TriggerReport,
    names_table: bool,
) -> SqlResult<()> {
    let table = get_rel_name(s, trigger.relation)?.unwrap_or_default();
    let constraint = match trigger.constraint.is_valid() {
        true => get_constraint_name(s, trigger.constraint)?,
        false => None,
    };
    let (name, time, calls) = (&trigger.name, millis(trigger.time), trigger.calls);
    out.open("Trigger", None, true);
    if out.is_text() {
        out.push("Trigger");
        if o.verbose || constraint.is_none() {
            out.push(&format!(" {name}"));
        }
        if let Some(constraint) = &constraint {
            out.push(&format!(" for constraint {constraint}"));
        }
        if names_table {
            out.push(&format!(" on {table}"));
        }
        let time = if o.timing { format!("time={time:.3} ") } else { String::new() };
        out.push(&format!(": {time}calls={calls}\n"));
    } else {
        out.string("Trigger Name", name);
        if let Some(constraint) = &constraint {
            out.string("Constraint Name", constraint);
        }
        out.string("Relation", &table);
        if o.timing {
            out.float("Time", Some("ms"), time, 3);
        }
        out.number("Calls", None, calls);
    }
    out.close("Trigger", true);
    Ok(())
}

/// Writes them, with their table when there may be a doubt: the tables of the statement first, then the partitions the rows
/// went to, and then those a constraint changed.
pub(super) fn print(
    s: &mut Session,
    out: &mut Output,
    o: &Options,
    stmt: &PlannedStmt,
    report: &Report,
) -> SqlResult<()> {
    let tables = changed(stmt);
    let place = |of: &TriggerReport| tables.iter().position(|t| *t == of.relation);
    let mut triggers: Vec<&TriggerReport> =
        report.triggers.iter().filter(|t| t.calls > 0).collect();
    let names_table = tables.len() > 1 || triggers.iter().any(|t| place(t).is_none());
    triggers.sort_by_key(|t| (place(t).unwrap_or(usize::MAX), t.relation.0, t.name.clone()));
    out.open("Triggers", Some("Triggers"), false);
    for trigger in triggers {
        one(s, out, o, trigger, names_table)?;
    }
    out.close("Triggers", false);
    Ok(())
}
