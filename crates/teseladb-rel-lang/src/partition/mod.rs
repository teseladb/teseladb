//! The partitions of a table: their bounds, checked when they are made, and how a table becomes a partition of another and
//! stops being one (037 FR-006). What reads them is in `teseladb_rel_nodes::partition`.

mod attach;
mod bounds;
mod check;
mod contents;
mod create;
mod detach;
mod functions;
mod index;
mod key;

pub use attach::attach;
pub use bounds::{range_bound_text, transform_bound};
pub use check::check_new_bound;
pub use contents::{Validation, check_default_contents, implied};
pub use create::{define_bound, store_bound};
pub use detach::{detach, detach_finalize};
pub use functions::FUNCTIONS;
pub use index::{
    attach_index, ensure_indexes, index_constraint, same_index, set_constraint_parent,
    set_index_parent, validate_whole,
};
pub use key::{PARTITION_MAX_KEYS, check_usage_of_types, define_key, remove_key};

#[cfg(test)]
mod tests {
    /// The keys, the bounds, the attachments, the indexes and the inheritance answer as the reference.
    #[test]
    fn the_commands_of_partitions_and_inheritance_answer_as_the_reference() {
        crate::double::shell::compare(include_str!("partition.txt"));
    }
}
