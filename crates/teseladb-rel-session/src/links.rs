//! What the session needs of other crates and no service nor stage gives. The node sets it in the slot of the session, as it
//! does with the stages of [`Pipeline`](teseladb_rel_nodes::pipeline::Pipeline).

use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, RTEPermissionInfo};

/// The functions.
#[derive(Clone, Copy)]
pub struct Links {
    /// 028: an argument of `EXECUTE`, whose number comes first, as an expression of a type.
    pub argument: fn(&mut Session, usize, &Node, Oid, &str) -> SqlResult<Node>,
    /// 035: whether a plan can be read backward.
    pub reads_backward: fn(&mut Session, &Node) -> SqlResult<bool>,
    /// 031: the session forgets the last values it took of the sequences.
    pub reset_sequences: fn(&mut Session) -> SqlResult<()>,
    /// 028: the default of a column, from its own or from its type, as an expression of the type of the column.
    pub column_default: fn(&mut Session, &Relation, i16) -> SqlResult<Option<Node>>,
    /// 035: fails if the role of the session lacks some privilege on a relation and its columns.
    pub check_permissions: fn(&mut Session, &RTEPermissionInfo) -> SqlResult<()>,
    /// 028: whether the policies of a relation are for the role of the session. It fails when `row_security` is off.
    pub row_security: fn(&mut Session, Oid) -> SqlResult<bool>,
    /// 032: whether the subtransaction in course made a table, or left it empty.
    pub is_new_table: fn(&mut Session, &Relation) -> SqlResult<bool>,
    /// 031: what the temporary tables asked for when a transaction ends.
    pub before_commit: fn(&mut Session) -> SqlResult<()>,
}

fn absent<T>() -> SqlResult<T> {
    Err(SqlError::internal("the links of the session are not set"))
}

impl Default for Links {
    fn default() -> Links {
        Links {
            argument: |_, _, _, _, _| absent(),
            reads_backward: |_, _| Ok(false),
            reset_sequences: |_| absent(),
            column_default: |_, _, _| absent(),
            check_permissions: |_, _| absent(),
            row_security: |_, _| absent(),
            is_new_table: |_, _| absent(),
            before_commit: |_| Ok(()),
        }
    }
}

/// The links of a session.
pub fn of(s: &mut Session) -> Links {
    *s.slot::<Links>()
}
