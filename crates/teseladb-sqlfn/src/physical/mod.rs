//! The physical expressions the functions look into when they are planned: a column of the input, a literal and a
//! cast. The execution of the plan has the others; these are here because the functions name them, and the execution
//! is above the functions.

/// A column, a literal and a cast.
pub mod expressions {
    mod cast;
    mod column;
    mod literal;

    pub use cast::{CastExpr, cast, cast_with_options, cast_with_target_field};
    pub use column::{Column, col, with_new_schema};
    pub use literal::{Literal, lit};
}
pub use teseladb_sqlplan::physical_common::physical_expr::PhysicalExpr;
pub use teseladb_sqlplan::physical_common::sort_expr::PhysicalSortExpr;

/// What the functions use of the utilities of the physical expressions.
pub mod utils;
