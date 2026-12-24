//! The commands that define objects (031).
#![forbid(unsafe_code)]

mod access_method;
pub mod acl;
pub mod aggregate;
pub mod alter;
mod alter_table;
mod collation;
pub mod comment;
mod conversion;
mod database;
pub mod define;
pub mod drop;
pub mod extension;
mod facts;
mod foreign;
mod heap;
pub mod index;
pub mod links;
mod names;
pub mod opclass;
pub mod operator;
pub mod publication;
pub mod reloptions;
pub mod restricted;
mod role;
mod rows;
pub mod rule;
pub mod schema;
pub mod sec_label;
pub mod sequence;
mod statistics;
pub mod table;
pub mod tablespace;
#[cfg(test)]
mod testing;
mod text_search;
pub mod types;
mod utility;
pub mod view;

pub use alter_table::alter_table;
pub use names::make_object_name;
pub use utility::process_utility;

use teseladb_rel_catalog::dependency::Droppers;
use teseladb_rel_core::ids::{
    pg_attrdef, pg_class, pg_constraint, pg_extension, pg_operator, pg_rewrite, pg_statistic_ext,
    pg_ts_config, pg_type,
};
use teseladb_rel_core::{FnTable, Oid, Session};
use teseladb_rel_nodes::definitions::{CommandFacts, WrittenCommands};
use teseladb_rel_parse::deparse::{constraint_command, index_command, statistics_command};

/// Adds the functions of SQL of this crate.
pub fn register(table: &mut FnTable) {
    table.add(extension::FUNCTIONS);
    table.add(collation::FUNCTIONS);
    table.add(facts::FUNCTIONS);
    table.add(database::FUNCTIONS);
    table.add(tablespace::FUNCTIONS);
}

/// Says in the slot of the session how the objects of this crate go.
pub fn install(s: &mut Session) {
    let droppers = &mut s.slot::<Droppers>().by_catalog;
    droppers.insert(pg_class::RELATION_RELATION_ID, table::drop_relation);
    droppers.insert(pg_type::TYPE_RELATION_ID, |s, of, _| types::drop_type(s, of.object));
    droppers
        .insert(pg_attrdef::ATTR_DEFAULT_RELATION_ID, |s, of, _| table::drop_default(s, of.object));
    droppers.insert(pg_constraint::CONSTRAINT_RELATION_ID, |s, of, _| {
        table::drop_constraint(s, of.object)
    });
    droppers.insert(pg_extension::EXTENSION_RELATION_ID, |s, of, _| {
        extension::drop_extension(s, of.object)
    });
    droppers.insert(pg_rewrite::REWRITE_RELATION_ID, |s, of, _| rule::drop_rule(s, of.object));
    droppers.insert(pg_operator::OPERATOR_RELATION_ID, |s, of, _| {
        operator::drop_operator(s, of.object)
    });
    droppers.insert(pg_ts_config::TSCONFIG_RELATION_ID, |s, of, _| text_search::drop_config(s, of));
    droppers.insert(pg_statistic_ext::STATISTIC_EXT_RELATION_ID, |s, of, _| {
        statistics::drop_statistics(s, of.object)
    });
    publication::install(s);
    let links = s.slot::<teseladb_rel_lang::links::Links>();
    links.clone_index = index::clone_for_partition;
    links.clone_foreign_keys = alter_table::queue_clones;
    links.detach_foreign_keys = alter_table::detach_keys;
    links.drop_identity = alter_table::remove_from_part;
    links.define_relation = |s, stmt, kind| {
        let relation = table::define_relation(s, stmt, kind, Oid::INVALID, "")?;
        teseladb_rel_catalog::increment(s)?;
        reloptions::check_toast(s, &stmt.options).map(|()| relation)
    };
    links.store_view_query = |s, view, query| view::store_query(s, view, query.clone(), false);
    links.shell_type = types::create_shell;
    links.new_heap = heap::new_heap;
    links.swap_heap = heap::swap_heap;
    *s.slot::<WrittenCommands>() = WrittenCommands {
        constraint: constraint_command,
        index: index_command,
        statistics: statistics_command,
    };
    *s.slot::<CommandFacts>() = CommandFacts {
        free_name: index::choose_relation_name,
        sequence_options: sequence::sequence_options,
        written_options: |options| Ok(reloptions::written(options)),
    };
}
