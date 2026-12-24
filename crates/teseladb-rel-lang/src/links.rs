//! What this crate asks of the definition of tables and indexes and of the session, whose crates depend on this one or do
//! not know it: a slot of the session they fill.

use std::rc::Rc;

use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::Params;
use teseladb_rel_nodes::{CreateStmt, ExecuteStmt, PlannedStmt, Query};

/// The pieces of the other crates.
#[derive(Clone, Copy)]
pub struct Links {
    /// 031: makes in a table the partition of an index of its partitioned table (the first argument), with its constraint if
    /// the index is of one (the third, or 0): `generateClonedIndexStmt` and `DefineIndex`.
    pub clone_index: fn(&mut Session, Oid, Oid, Oid) -> SqlResult<()>,
    /// 031: gives to a new partition (the second argument) the foreign keys of its table and those that point to it:
    /// `CloneForeignKeyConstraints`.
    pub clone_foreign_keys: fn(&mut Session, Oid, Oid) -> SqlResult<()>,
    /// 031: leaves a partition with foreign keys of its own when it stops being one of a table (the first argument): the part
    /// of `DetachPartitionFinalize` about them.
    pub detach_foreign_keys: fn(&mut Session, Oid, Oid) -> SqlResult<()>,
    /// 028: the condition a partition gives to its rows, over the columns of an alias, or an empty text when it has none:
    /// `pg_get_partconstrdef_string`.
    pub partition_text: fn(&mut Session, Oid, &str) -> SqlResult<String>,
    /// 031: takes out the identity of a column of a table that was a partition: `ATExecDropIdentity`.
    pub drop_identity: fn(&mut Session, Oid, i16) -> SqlResult<()>,
    /// 031: makes a relation of a kind, a table or a materialized view, whose columns have their types and their collations
    /// already: `DefineRelation`. It checks the options of its values out of line too.
    pub define_relation: fn(&mut Session, &CreateStmt, u8) -> SqlResult<Oid>,
    /// 031: writes the query of a materialized view as its rule: `StoreViewQuery`.
    pub store_view_query: fn(&mut Session, Oid, &Query) -> SqlResult<()>,
    /// 031: makes an empty table with the columns of another, to fill it and swap them: `make_new_heap`. It is called
    /// `pg_temp_<oid>`. If its persistence is that of the temporary ones, it is in their schema and in their tablespace.
    pub new_heap: fn(&mut Session, Oid, u8) -> SqlResult<Oid>,
    /// 031: gives to a relation the rows of the table made for it, builds its indexes and drops that table:
    /// `finish_heap_swap` with `is_internal` and `reindex`.
    pub swap_heap: fn(&mut Session, Oid, Oid, u8) -> SqlResult<()>,
    /// 036: the plan of a prepared statement and the values of its parameters, worked out with those of the command. It has
    /// to be one `SELECT` (`42809` «prepared statement is not a SELECT»): the part of `ExecuteQuery` for `CREATE TABLE AS`.
    pub prepared_select: PreparedSelect,
    /// 031: declares a type of a schema (the first identifier) and of an owner without defining it, and gives its
    /// identifier: `TypeShellMake`. The function that reads the values of a type comes before the type.
    pub shell_type: fn(&mut Session, &str, Oid, Oid) -> SqlResult<Oid>,
}

/// The type of [`Links::prepared_select`]: the last argument is the text of the command.
pub type PreparedSelect =
    fn(&mut Session, &ExecuteStmt, &Params, &str) -> SqlResult<(Rc<PlannedStmt>, Params)>;

fn absent<T>() -> SqlResult<T> {
    Err(SqlError::internal("the session has no definition of tables"))
}

impl Default for Links {
    fn default() -> Links {
        Links {
            clone_index: |_, _, _, _| absent(),
            clone_foreign_keys: |_, _, _| absent(),
            detach_foreign_keys: |_, _, _| absent(),
            partition_text: |_, _, _| {
                Err(SqlError::internal("the session does not write conditions"))
            },
            drop_identity: |_, _, _| absent(),
            define_relation: |_, _, _| absent(),
            store_view_query: |_, _, _| absent(),
            new_heap: |_, _, _| absent(),
            swap_heap: |_, _, _, _| absent(),
            shell_type: |_, _, _, _| absent(),
            prepared_select: |_, _, _, _| {
                Err(SqlError::internal("the session has no prepared statements"))
            },
        }
    }
}
