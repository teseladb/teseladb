//! The relations, with their columns, their constraints and the values their columns take.

mod access;
mod add_column;
mod checks;
mod column_types;
mod columns;
mod constraint;
mod constraint_change;
mod create;
mod defaults;
mod define;
mod drop;
mod expression;
mod merge;
mod merge_column;
mod not_null;
pub mod on_commit;
mod space;
#[cfg(test)]
mod tests;
mod truncate;

pub(crate) use access::{not_a_system_catalog, owns_relation, temp_is_allowed};
pub(crate) use add_column::append_column;
pub use checks::{NewDefault, NewRules, add_rules};
pub use column_types::{ColumnUse, check_column_type, check_columns};
pub use columns::{build_column, compression_method, compression_name, storage_mode, storage_name};
pub(crate) use columns::{column_type, name_of, set_not_null};
pub use constraint::{
    ConstraintOwner, NewConstraint, choose_constraint_name, constraint_name_exists,
    constraint_name_is_used, create_constraint, relation_constraints,
};
pub use constraint_change::{
    drop_constraint, move_constraints, rename_constraint, set_parent_constraint,
};
pub(crate) use create::{COLUMN_VERSION, class_row};
pub use create::{NewRelation, create_relation, has_row_type, has_storage, has_table_method};
pub use defaults::{default_of, drop_default, remove_default, store_default};
pub use define::define_relation;
pub(crate) use define::{access_method, constraints};
pub use drop::{copy_statistics, drop_column, drop_relation, remove_statistics};
pub(crate) use expression::is_mutable;
pub use expression::{columns_of, cook_check, cook_default};
pub use merge::{Merged, Parents, merge_columns};
pub use not_null::{
    add_not_nulls, adjust_not_null, domain_not_null, not_null_by_name, not_null_column,
    not_null_of, not_nulls,
};
pub(crate) use space::{move_to_tablespace, moves_to_tablespace};
pub use truncate::{truncate, truncate_tables};

use teseladb_rel_core::Oid;
use teseladb_rel_nodes::Node;

/// What a constraint that is ready to be kept is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RuleKind {
    /// The default of a column, or the expression it is generated with.
    #[default]
    Default,
    /// `CHECK`.
    Check,
    /// `NOT NULL`.
    NotNull,
}

/// A constraint or a default with its expression ready to be kept.
#[derive(Clone, Debug, Default)]
pub struct Rule {
    /// What it is.
    pub kind: RuleKind,
    /// Its identifier, once it is in the catalogs.
    pub oid: Oid,
    /// Its name; a default has none.
    pub name: Option<String>,
    /// Its column; 0 for a `CHECK`.
    pub column: i16,
    /// Its expression.
    pub expr: Option<Node>,
    /// Whether it is enforced.
    pub enforced: bool,
    /// Whether the rows that are there are not looked at.
    pub skip_validation: bool,
    /// Whether the relation has it on its own.
    pub local: bool,
    /// From how many parents it comes.
    pub inherited: i16,
    /// Whether the children do not get it.
    pub no_inherit: bool,
}
