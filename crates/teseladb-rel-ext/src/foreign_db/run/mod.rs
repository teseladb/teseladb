//! What the executor asks of the tables of another server.

mod direct;
pub mod import;
mod sample;
mod scan;
mod shape;
mod statistics;
mod write;

use std::rc::Rc;

use teseladb_rel_catalog::foreign::{mapping, server, table};
use teseladb_rel_catalog::lsyscache::get_namespace_name;
use teseladb_rel_core::quote::quote_identifier;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_exec::foreign::{
    ForeignAccess, ForeignCall, ForeignChange, ForeignChangeExplain, ForeignChanges,
    ForeignExplain, ForeignFact, ForeignRows, ForeignWrites,
};
use teseladb_rel_nodes::{CmdType, ForeignScan};

use super::ForeignDb;
use super::connection::{Link, connection};
use super::options;
use super::plan::modify::{Private, Whole};
use super::plan::node;
use shape::{Senders, Shape, range_table};

const REMOTE_SQL: &str = "Remote SQL";

/// The connection of a user to the server of a table.
fn link_of(s: &mut Session, user: Oid, relation: Oid, prepares: bool) -> SqlResult<Rc<Link>> {
    let of = table(s, relation)?.server;
    let user = mapping(s, user, of)?;
    connection(s, &user, prepares)
}

/// `get_batch_size_option`: how many rows go at once.
fn batch_size(s: &mut Session, relation: &Relation) -> SqlResult<usize> {
    let of = table(s, relation.oid)?;
    let from = server(s, of.server)?;
    let size = match sample::chosen(&from.options, &of.options, "batch_size") {
        Some(size) => options::count(s, size)?,
        None => None,
    };
    Ok(size.and_then(|size| usize::try_from(size).ok()).unwrap_or(1))
}

fn scan(s: &mut Session, call: &ForeignCall<'_>) -> SqlResult<scan::Scan> {
    let plan = call.plan;
    let private = node::Private::of(&plan.fdw_private)?;
    let of = match call.relation {
        Some(relation) => relation.oid,
        None => {
            let first = plan.fs_base_relids.iter().next().and_then(|n| i32::try_from(n).ok());
            let rte = first.and_then(|first| range_table(call.range, first));
            rte.ok_or_else(|| SqlError::internal("a foreign join without tables"))?.relid
        }
    };
    let link = link_of(s, call.user, of, false)?;
    let shape = match call.relation {
        Some(relation) => {
            let scan = Some((call.range, plan.scan.scanrelid as i32));
            Shape::of_table(s, relation, &private.retrieved, scan)?
        }
        None => Shape::of_scan(s, &plan.fdw_scan_tlist, call.range, &private.retrieved)?,
    };
    let with = scan::Opening {
        link,
        sql: private.sql,
        senders: Senders::of_exprs(s, &plan.fdw_exprs)?,
        parameters: call.parameters.to_vec(),
        size: private.fetch_size,
        shape,
    };
    Ok(scan::Scan::new(s, with, call.asynchronous))
}

impl ForeignAccess for ForeignDb {
    fn open(&self, s: &mut Session, call: &ForeignCall<'_>) -> SqlResult<Box<dyn ForeignRows>> {
        let Some(changed) = call.changed else { return Ok(Box::new(scan(s, call)?)) };
        let link = link_of(s, call.user, changed.oid, false)?;
        Ok(Box::new(direct::DirectChange::new(s, link, call)?))
    }

    /// `IsForeignRelUpdatable`
    fn changes(
        &self,
        s: &mut Session,
        relation: &Rc<Relation>,
    ) -> SqlResult<Option<ForeignChanges>> {
        let of = table(s, relation.oid)?;
        let from = server(s, of.server)?;
        // Of the same option given twice the last one stands.
        let given = from.options.iter().chain(&of.options).rfind(|(name, _)| name == "updatable");
        let all = match given {
            Some((name, value)) => options::boolean(name, Some(value))?,
            None => true,
        };
        Ok(Some(ForeignChanges { inserts: all, updates: all, deletes: all }))
    }

    fn change(
        &self,
        s: &mut Session,
        what: &ForeignChange<'_>,
    ) -> SqlResult<Box<dyn ForeignWrites>> {
        let link = link_of(s, what.user, what.table.relation.oid, true)?;
        let batch = match what.operation {
            CmdType::CmdInsert => batch_size(s, &what.table.relation)?,
            _ => 1,
        };
        Ok(Box::new(write::RowWrites::new(s, link, what, batch)?))
    }

    /// `ExplainForeignScan` and `ExplainDirectModify`
    fn explain(
        &self,
        s: &mut Session,
        asked: &ForeignExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        let plan = asked.plan;
        let mut facts = Vec::new();
        let sql = match plan.operation {
            CmdType::CmdSelect | CmdType::CmdUnknown => {
                let private = node::Private::of(&plan.fdw_private)?;
                if let Some(name) = &private.name {
                    let relations = relations(s, asked, plan, name)?;
                    facts.push(("Relations".to_owned(), ForeignFact::Text(relations)));
                }
                private.sql
            }
            _ => Whole::of(&plan.fdw_private)?.sql,
        };
        if asked.verbose {
            facts.push((REMOTE_SQL.to_owned(), ForeignFact::Text(sql)));
        }
        Ok(facts)
    }

    /// `ExplainForeignModify`
    fn explain_change(
        &self,
        s: &mut Session,
        asked: &ForeignChangeExplain<'_>,
    ) -> SqlResult<Vec<(String, ForeignFact)>> {
        if !asked.verbose {
            return Ok(Vec::new());
        }
        let sql = Private::of(asked.private)?.change.sql;
        let mut facts = vec![(REMOTE_SQL.to_owned(), ForeignFact::Text(sql))];
        if asked.operation == CmdType::CmdInsert {
            let size = if asked.one_by_one { 1 } else { batch_size(s, asked.relation)? };
            let size = i64::try_from(size).unwrap_or(i64::MAX);
            facts.push(("Batch Size".to_owned(), ForeignFact::Integer(size, "")));
        }
        Ok(facts)
    }
}

/// The name of a join with those of its tables in the place of their numbers. The plan can have moved the numbers since it was
/// written, all of them as much.
fn relations(
    s: &mut Session,
    asked: &ForeignExplain<'_>,
    plan: &ForeignScan,
    name: &str,
) -> SqlResult<String> {
    let parts: Vec<&str> = name.split_inclusive(|c: char| !c.is_ascii_digit()).collect();
    let least = parts.iter().filter_map(|part| number_at(part)).map(|(number, _)| number).min();
    let first = plan.fs_base_relids.iter().next().and_then(|n| i32::try_from(n).ok());
    let moved = first.unwrap_or(0) - least.unwrap_or(0);
    let mut text = String::new();
    for part in parts {
        let Some((number, rest)) = number_at(part) else {
            text.push_str(part);
            continue;
        };
        text.push_str(&name_in(s, asked, number + moved)?);
        text.push_str(rest);
    }
    Ok(text)
}

/// The number at the start of a text, and what is after it.
fn number_at(part: &str) -> Option<(i32, &str)> {
    let digits = part.trim_end_matches(|c: char| !c.is_ascii_digit());
    digits.parse().ok().map(|number| (number, &part[digits.len()..]))
}

/// The name of a table and the one the statement gives it, as `ExplainTargetRel` writes them.
fn name_in(s: &mut Session, asked: &ForeignExplain<'_>, number: i32) -> SqlResult<String> {
    let missing = || SqlError::internal("a foreign join of a table that is not in the statement");
    let rte = range_table(asked.range, number).ok_or_else(missing)?;
    let relation = s.relation(rte.relid)?;
    let own = quote_identifier(s, &relation.name);
    let mut text = if asked.verbose {
        let schema = get_namespace_name(s, relation.namespace)?.unwrap_or_default();
        format!("{}.{own}", quote_identifier(s, &schema))
    } else {
        own
    };
    let at = usize::try_from(number).ok().and_then(|n| n.checked_sub(1));
    let given = at.and_then(|at| asked.names.get(at)).and_then(Option::as_deref);
    let given = given.or_else(|| rte.eref.as_ref().and_then(|e| e.aliasname.as_deref()));
    if let Some(given) = given.filter(|given| *given != relation.name) {
        text.push(' ');
        text.push_str(&quote_identifier(s, given));
    }
    Ok(text)
}
