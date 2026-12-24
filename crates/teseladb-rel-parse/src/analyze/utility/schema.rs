//! Translated from `transformCreateSchemaStmtElements` and what it calls in parser/parse_utilcmd.c of the reference (see
//! NOTICE): the commands inside `CREATE SCHEMA`, in an order in which each finds what it names.

use teseladb_rel_core::ids::pg_class::RELPERSISTENCE_TEMP;
use teseladb_rel_core::{Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterTableStmt, ConstrType, Constraint, CreateStmt, Node, ObjectType, RangeVar,
};

use super::attributes::gather;
use super::table::add_constraint_step;
use crate::analyze::state::ParseState;

/// The commands of each kind.
#[derive(Default)]
struct Elements {
    sequences: Vec<Node>,
    tables: Vec<Node>,
    views: Vec<Node>,
    indexes: Vec<Node>,
    triggers: Vec<Node>,
    grants: Vec<Node>,
    foreign_keys: Vec<Node>,
}

/// The commands inside `CREATE SCHEMA`, for `Definitions::schema_elements`.
pub(super) fn schema_elements(
    _: &mut Session,
    elements: &[Node],
    schema: &str,
    text: &str,
) -> SqlResult<Vec<Node>> {
    let p = &ParseState { text: Some(text), ..ParseState::default() };
    let mut made = Elements::default();
    for element in elements.iter().cloned() {
        let mut element = element;
        let (relation, list) = match &mut element {
            Node::CreateSeqStmt(stmt) => (&mut stmt.sequence, &mut made.sequences),
            Node::CreateStmt(stmt) => (&mut stmt.relation, &mut made.tables),
            Node::ViewStmt(stmt) => (&mut stmt.view, &mut made.views),
            Node::IndexStmt(stmt) => (&mut stmt.relation, &mut made.indexes),
            Node::CreateTrigStmt(stmt) => (&mut stmt.relation, &mut made.triggers),
            Node::GrantStmt(_) => {
                made.grants.push(element);
                continue;
            }
            other => {
                let message = format!("unrecognized node type: {}", other.tag());
                return Err(SqlError::internal(message));
            }
        };
        set_schema(p, relation.as_deref_mut(), schema)?;
        if let Node::CreateStmt(stmt) = &mut element {
            take_foreign_keys(p, stmt, &mut made.foreign_keys)?;
        }
        list.push(element);
    }
    let lists = [
        made.sequences,
        made.tables,
        made.views,
        made.indexes,
        made.triggers,
        made.grants,
        made.foreign_keys,
    ];
    Ok(lists.into_iter().flatten().collect())
}

/// `setSchemaNameRV`: puts the schema in the name of an object, which cannot say another.
fn set_schema(p: &ParseState<'_>, name: Option<&mut RangeVar>, schema: &str) -> SqlResult<()> {
    let name = name.ok_or_else(|| SqlError::internal("an object of a schema has no name"))?;
    let own = name.schemaname.get_or_insert_with(|| schema.to_owned());
    if own != schema {
        let message = format!(
            "CREATE specifies a schema ({own}) different from the one being created ({schema})"
        );
        return Err(p.error(states::INVALID_SCHEMA_DEFINITION, message, name.location));
    }
    if name.relpersistence == RELPERSISTENCE_TEMP {
        let message = "cannot create temporary relation in non-temporary schema";
        return Err(p.error(states::INVALID_TABLE_DEFINITION, message, name.location));
    }
    Ok(())
}

/// `transformCreateSchemaCreateTable`: takes the foreign keys out of a table, to be added when all of them are there.
fn take_foreign_keys(
    p: &ParseState<'_>,
    stmt: &mut CreateStmt,
    foreign_keys: &mut Vec<Node>,
) -> SqlResult<()> {
    let relation = stmt.relation.clone();
    let mut take = |constraint: Constraint| {
        let step = AlterTableStmt {
            relation: relation.clone(),
            cmds: vec![add_constraint_step(constraint)],
            objtype: ObjectType::ObjectTable,
            ..AlterTableStmt::default()
        };
        foreign_keys.push(step.into());
    };
    for element in std::mem::take(&mut stmt.table_elts) {
        match element {
            Node::Constraint(c) if c.contype == ConstrType::ConstrForeign => take(*c),
            Node::ColumnDef(mut column) => {
                for constraint in gather(p, std::mem::take(&mut column.constraints))? {
                    if constraint.contype != ConstrType::ConstrForeign {
                        column.constraints.push(constraint.into());
                        continue;
                    }
                    let name = column.colname.as_deref().unwrap_or_default();
                    take(Constraint { fk_attrs: vec![Node::string(name)], ..constraint });
                }
                stmt.table_elts.push(Node::ColumnDef(column));
            }
            other => stmt.table_elts.push(other),
        }
    }
    Ok(())
}
