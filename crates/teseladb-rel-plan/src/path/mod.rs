//! The ways to work out a relation (optimizer/path of the reference; see NOTICE).

pub mod all;
pub mod append;
pub mod bitmap;
mod cache;
pub mod clausesel;
pub mod cost;
pub mod cost_join;
mod dependencies;
pub mod eager;
pub mod ec_join;
pub mod equivclass;
mod extended_sel;
pub mod functions;
mod gin_cost;
pub mod group;
pub mod index;
pub mod index_cost;
mod index_expand;
pub mod index_match;
mod index_order;
pub mod joinpath;
pub mod joinrels;
pub mod keys;
pub mod make;
pub mod merge_keys;
pub mod method_cost;
pub mod ordered;
pub mod partjoin;
pub mod pushdown;
mod sample;
pub mod set_operation;
pub mod subquery;
pub mod tid;
pub mod unique;
pub mod window;

#[cfg(test)]
mod clausesel_tests;
