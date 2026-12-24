//! The language of SQL (028): the scanner, the grammar, the analysis, the rewriting and the text of a query.
#![forbid(unsafe_code)]

pub mod analyze;
pub mod deparse;
mod grammar;
pub mod jumble;
pub mod lexer;
pub mod rewrite;

// The sessions of the tests of this crate and of its binaries are made by the same file.
#[cfg(test)]
extern crate self as teseladb_rel_parse;

use teseladb_rel_core::{FnTable, Session, SqlResult};
use teseladb_rel_nodes::explain::Explaining;
use teseladb_rel_nodes::hooks::{Coercer, ParseContext};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, RawStmt, TypeName};

pub use analyze::type_name::{find_type, type_text};
pub use grammar::raw_parse;
pub use teseladb_rel_nodes::hooks::RawParseMode;

/// Leaves in a new session the stages of this crate and the conversions between types that others ask it for.
pub fn prepare(session: &mut Session) {
    *session.slot::<Coercer>() = Coercer(analyze::coerce::coercer);
    analyze::utility::install(session);
    let explaining = session.slot::<Explaining>();
    explaining.texts = deparse::plan_texts;
    explaining.identify = jumble::identify;
    let stages = session.slot::<Pipeline>();
    stages.parse = parse;
    stages.analyze = analyze::statement::analyze;
    stages.rewrite = rewrite::rewrite;
    stages.deparse = deparse::deparse;
    stages.parse_type = parse_type;
    stages.find_type = find_type;
    stages.type_text = type_text;
}

/// Registers the functions of SQL of this crate.
pub fn register(table: &mut FnTable) {
    deparse::register(table);
}

/// The statements of a text, for `Pipeline::parse`. What the text is comes from the `ParseContext` of the session.
pub fn parse(s: &mut Session, text: &str) -> SqlResult<Vec<RawStmt>> {
    let mode = s.slot::<ParseContext>().mode;
    let statement = |node| match node {
        Node::RawStmt(raw) => *raw,
        // The name of a type comes alone.
        node => RawStmt { stmt: Some(node), ..RawStmt::default() },
    };
    Ok(raw_parse(s, text, mode)?.into_iter().map(statement).collect())
}

/// The name of a type written on its own, for `Pipeline::parse_type`.
pub fn parse_type(s: &mut Session, text: &str) -> SqlResult<TypeName> {
    analyze::type_name::string_to_type_name(s, text)
}
