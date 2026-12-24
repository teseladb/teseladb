//! The functions, the triggers and the procedural language (037).
#![forbid(unsafe_code)]

pub mod call;
pub mod cast;
pub mod context;
pub mod dispatch;
pub mod do_block;
#[cfg(test)]
mod double;
pub mod event_trigger;
pub mod foreign_key;
pub mod foreign_server;
pub mod function_ddl;
pub mod inheritance;
pub mod language;
pub mod links;
pub mod matview;
mod operator_text;
pub mod partition;
pub mod plpgsql;
pub mod policy;
pub mod rows;
pub mod sql_fn;
pub mod tables;
pub mod transpose;
pub mod trigger_ddl;
pub mod types;
pub mod utility;

use teseladb_rel_catalog::dependency::Droppers;
use teseladb_rel_catalog::events::CommandWatch;
use teseladb_rel_catalog::forms::{Form, PgPolicy, PgProc, PgTrigger};
use teseladb_rel_core::extension::SettingChecks;
use teseladb_rel_core::trigger::KeyChanges;
use teseladb_rel_core::{FnTable, Session};
use teseladb_rel_nodes::definitions::Definitions;
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::hooks::{Languages, Policies, SqlBody, SqlTable};

/// Adds the functions of this crate to the table.
pub fn register(table: &mut FnTable) {
    table.add(dispatch::VALIDATORS);
    table.add(partition::FUNCTIONS);
    table.add(event_trigger::FUNCTIONS);
    table.add(policy::FUNCTIONS);
    table.add(foreign_key::FUNCTIONS);
    table.add(foreign_server::FUNCTIONS);
    table.add_extension(&plpgsql::extension::EXTENSION);
}

/// Sets in a session what this crate gives to the others.
pub fn prepare(s: &mut Session) {
    *s.slot::<Languages>() = Languages(dispatch::call);
    *s.slot::<SqlBody>() = SqlBody(Some(sql_fn::body));
    *s.slot::<SqlTable>() = SqlTable(Some(sql_fn::table));
    *s.slot::<Policies>() = Policies(policy::secure);
    *s.slot::<KeyChanges>() = foreign_key::CHANGES;
    s.slot::<Definitions>().partition_bound = partition::transform_bound;
    s.slot::<CommandWatch>().collect = Some(event_trigger::collect);
    let explaining = s.slot::<Explaining>();
    explaining.table_exists = matview::table_exists;
    explaining.new_table = matview::new_table;
    let droppers = s.slot::<Droppers>();
    droppers.watch = Some(event_trigger::dropped);
    droppers
        .by_catalog
        .insert(PgTrigger::CATALOG, |s, trigger, _| trigger_ddl::remove(s, trigger.object));
    droppers.by_catalog.insert(PgPolicy::CATALOG, |s, gone, _| policy::remove(s, gone.object));
    droppers.by_catalog.insert(PgProc::CATALOG, |s, gone, _| function_ddl::remove(s, gone.object));
    s.slot::<SettingChecks>().0.extend(plpgsql::extension::CHECKS);
}
