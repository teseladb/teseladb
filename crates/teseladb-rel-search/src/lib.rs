//! The extension `tesela_search` (038): indexes of texts and values on the search of 011, the operator `@@@` and the functions
//! that write queries and read their results. `contracts/search-sql.md` says what each one does.
#![forbid(unsafe_code)]

mod build;
mod embed;
mod entry;
mod filter;
mod index;
mod options;
mod query;
mod results;
mod rrf;

use teseladb_rel_core::{Extension, PgFn, SqlError, states};

pub use embed::{Models, SessionModels, Use};
pub use index::TextIndex;

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "tesela_search",
    control: include_str!("../sql/tesela_search.control"),
    scripts: &[("1.0", include_str!("../sql/tesela_search--1.0.sql"))],
    library: "tesela_search",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("tesela_search_handler", index::handler),
    ("tesela_query_in", query::input),
    ("tesela_query_out", query::output),
    ("tesela_matches", results::matches),
    ("tesela_score", results::score),
    ("tesela_highlight", results::highlight),
    ("tesela_facets_step", results::facets_step),
    ("tesela_facets_end", results::facets_end),
    ("tesela_parse", build::parse),
    ("tesela_match", build::any_or_all),
    ("tesela_phrase", build::phrase),
    ("tesela_prefix", build::prefix),
    ("tesela_fuzzy", build::fuzzy),
    ("tesela_more_like", build::more_like),
    ("tesela_term", build::term),
    ("tesela_range", build::range),
    ("tesela_exists", build::exists),
    ("tesela_boolean", build::boolean),
    ("tesela_boost", build::boost),
    ("tesela_semantic", build::semantic),
    ("tesela_embed", embed::embed),
    ("tesela_rerank", embed::rerank),
    ("tesela_rrf", rrf::rrf),
];

/// The error of a query, of an option or of a value that is wrong.
fn wrong(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, message.into())
}
