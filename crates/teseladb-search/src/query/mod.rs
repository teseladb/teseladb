//! Query execution: scoring, top-k retrieval and term expansion.

pub mod bm25;
pub mod fuzzy;
pub mod late_interaction;
pub(crate) mod paginate;
pub mod postings;
pub mod regex;
pub mod search;
pub(crate) mod sort;
pub mod top;
pub mod vector_search;
pub mod wand;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod explain_tests;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod sort_tests;
