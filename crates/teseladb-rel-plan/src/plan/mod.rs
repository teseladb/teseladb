//! From the query to its plan (optimizer/plan of the reference; see NOTICE).

pub mod analyzejoins;
pub mod create;
mod create_append;
mod create_bitmap;
mod create_gather;
pub mod create_join;
mod create_scan;
mod create_set_operation;
pub mod create_sort;
pub mod ctes;
pub mod deconstruct;
mod exists_any;
pub mod expressions;
mod flat_rtable;
pub mod foreign_keys;
pub mod group_columns;
pub mod group_conflicts;
pub(crate) mod group_parts;
pub mod grouping;
pub mod grouping_sets;
#[cfg(test)]
mod grouping_tests;
pub mod initsplan;
pub mod limit;
pub mod min_max;
pub mod outer_join;
pub mod outer_params;
pub mod params;
pub mod planmain;
pub mod planner;
mod presorted;
pub mod refs;
pub mod reparam;
pub mod row_marks;
pub mod self_joins;
pub mod set_functions;
mod set_operations;
pub mod subplans;
pub mod subselect;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;
pub mod windows;
