//! What the rest of the planner uses to look at expressions and to change them.

pub mod acl;
pub mod appendinfo;
pub mod arbiter;
pub mod bipartite;
mod cast;
pub mod catalog;
pub mod childjoin;
pub mod clauses;
pub mod const_fold;
pub mod cost;
pub mod exclude;
pub mod expr;
pub mod flatten;
pub mod helper;
pub mod inherit;
pub mod joininfo;
pub mod joinrel;
pub mod knapsack;
pub mod make;
pub mod manip;
pub mod nonnull;
pub mod opfamily;
pub mod orclauses;
pub mod parallel;
pub mod partmerge;
pub mod partprune;
pub mod placeholder;
pub mod plancat;
pub mod predtest;
mod range_support;
pub mod relnode;
pub mod replace;
pub mod restrict;
pub mod saop;
pub mod simplify;
pub mod support;
pub mod typcache;
pub mod var;
pub mod walk;
pub mod width;

#[cfg(test)]
mod plancat_tests;
