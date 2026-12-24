//! What is done to a query before its paths are looked for.

pub mod agg;
pub mod functions;
pub mod jointree;
pub mod merge;
pub mod outer;
pub mod pullup;
pub mod qual;
pub mod results;
pub mod sublinks;
pub mod subqueries;
pub mod tlist;
