//! The rules of a query and the changes they make to it.

mod action;
mod column;
mod define;
mod locks;
mod manip;
mod query;
mod replace;
mod retrieve;
mod rules;
mod search_cycle;
mod target_view;
mod targets;
mod view;

pub use column::*;
pub(crate) use define::define_rule;
pub use locks::acquire_rewrite_locks;
pub(crate) use locks::{ACCESS_EXCLUSIVE, open};
pub use manip::*;
pub use query::rewrite;
pub use replace::*;
pub use rules::*;
pub use view::*;
