//! The execution of a SQL statement (025 FR-027 to FR-036): the physical expressions and the operators, each a
//! state machine with one entry, `step`, that takes a budget of work and gives batches, asks for input, asks for a
//! disk operation or ends. No operator does I/O, reads the clock, starts a thread or shares anything between threads.
#![forbid(unsafe_code)]
#![cfg_attr(coverage, feature(coverage_attribute))]

pub mod aggregate;
pub mod attempt_node;
pub mod budget;
pub mod counters;
pub mod cut;
pub mod driver;
pub mod dynamic_targets;
pub mod error;
pub mod exchange;
pub mod expand;
pub mod filter;
pub mod fragment;
pub mod fragment_expr;
pub mod fragment_mark;
pub mod fragment_plan;
pub mod gates;
pub mod hold;
pub mod join;
pub mod keyed;
pub mod leaf;
pub mod limit;
pub mod memory;
pub mod operator;
/// The physical expressions: what gives a value for each row of a batch, and the aggregates and window functions over them.
pub mod physical_expr;
pub mod physical_planner;
pub mod project;
pub mod remote_end;
pub mod sort;
pub mod source;
pub mod spill;
pub mod spread_stages;
pub mod stage;
pub mod statement_mark;
pub mod statistics;
pub mod subquery;
pub mod topk;
pub mod union;
pub mod unnest;
pub mod vector_search;
pub mod window;
