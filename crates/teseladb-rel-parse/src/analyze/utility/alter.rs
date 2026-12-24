//! Translated from `transformAlterTableStmt` and `transformPartitionCmd` of parser/parse_utilcmd.c of the reference (see
//! NOTICE): `ALTER TABLE`, step by step, with the steps and the commands that the new columns and constraints bring.

use std::rc::Rc;

use teseladb_rel_catalog::dependency::identity_sequence;
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::lsyscache::{
    get_attnum, get_atttype, get_namespace_name, get_rel_name, get_rel_namespace,
};
use teseladb_rel_core::ids::pg_class::{
    RELKIND_FOREIGN_TABLE, RELKIND_INDEX, RELKIND_PARTITIONED_INDEX, RELKIND_PARTITIONED_TABLE,
    RELKIND_RELATION,
};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{AlterTableParts, Definitions};
use teseladb_rel_nodes::{
    AlterSeqStmt, AlterTableCmd, AlterTableStmt, AlterTableType, ColumnDef, ConstrType, Constraint,
    IndexStmt, Node, PartitionBoundSpec, PartitionCmd, RangeVar,
};

use super::expression::{index, see_relation};
use super::table::{Table, add_constraint_step, skip_validation};
use super::{option, type_name_of};
use crate::analyze::expr::transform_expr;
use crate::analyze::kind::ExprKind;
use crate::analyze::state::ParseState;
use crate::analyze::type_name::typename_type;
use crate::grammar::build::range_var;

/// `ALTER TABLE`, for `Definitions::alter_table`.
pub(super) fn alter_table(
    s: &mut Session,
    relation: Oid,
    stmt: &AlterTableStmt,
    text: &str,
) -> SqlResult<AlterTableParts> {
    let mut p = ParseState { text: Some(text), ..ParseState::default() };
    see_relation(s, &mut p, relation, None, true, false)?;
    let relation = s.relation(relation)?;
    let is_foreign = relation.kind == RELKIND_FOREIGN_TABLE;
    let command = if is_foreign { "ALTER FOREIGN TABLE" } else { "ALTER TABLE" };
    let name = stmt.relation.as_deref().cloned().unwrap_or_default();
    let mut alter = Alter {
        table: Table {
            is_foreign,
            is_partitioned: relation.kind == RELKIND_PARTITIONED_TABLE,
            existing: Some(Rc::clone(&relation)),
            ..Table::new(p, command, name)
        },
        relation,
        text,
        steps: Vec::with_capacity(stmt.cmds.len()),
        skip_validation: true,
    };
    for step in &stmt.cmds {
        let Node::AlterTableCmd(step) = step else {
            let message = format!("unrecognized node type: {}", step.tag());
            return Err(SqlError::internal(message));
        };
        alter.add(s, step)?;
    }
    alter.finish(s)?;
    let Alter { table, steps, .. } = alter;
    let stmt = AlterTableStmt {
        relation: stmt.relation.clone(),
        cmds: steps,
        objtype: stmt.objtype,
        missing_ok: stmt.missing_ok,
    };
    Ok(AlterTableParts { before: table.before, stmt, after: table.after })
}

/// An `ALTER TABLE` while its steps are analysed.
struct Alter<'a> {
    /// What its new columns and constraints leave.
    table: Table<'a>,
    /// The table as it is.
    relation: Rc<Relation>,
    /// The text of the command.
    text: &'a str,
    /// The steps to run.
    steps: Vec<Node>,
    /// Whether the rows there are meet the new foreign keys, because the only columns they can be of are new and null.
    skip_validation: bool,
}

/// What a step defines, which has to be of its kind.
macro_rules! definition {
    ($step:expr, $kind:ident) => {
        match &mut $step.def {
            Some(Node::$kind(def)) => def,
            other => return Err(wrong_definition(other.as_ref())),
        }
    };
}

fn wrong_definition(def: Option<&Node>) -> SqlError {
    let tag = def.map_or("none", Node::tag);
    SqlError::internal(format!("unrecognized node type: {tag}"))
}

/// The name of a sequence, for the commands that change it.
fn sequence_name(s: &mut Session, sequence: Oid) -> SqlResult<RangeVar> {
    let schema = get_rel_namespace(s, sequence)?;
    let schema = get_namespace_name(s, schema)?;
    Ok(range_var(schema, get_rel_name(s, sequence)?, -1))
}

fn alter_identity(s: &mut Session, sequence: Oid, options: Vec<Node>) -> SqlResult<Node> {
    let sequence = Some(Box::new(sequence_name(s, sequence)?));
    Ok(AlterSeqStmt { sequence, options, for_identity: true, missing_ok: false }.into())
}

impl Alter<'_> {
    fn add(&mut self, s: &mut Session, step: &AlterTableCmd) -> SqlResult<()> {
        use AlterTableType::*;
        let mut step = step.clone();
        match step.subtype {
            AtAddColumn => {
                let column = definition!(step, ColumnDef);
                self.table.add_column(s, (**column).clone())?;
                let made = self.table.columns.last();
                let made = made.ok_or_else(|| SqlError::internal("the new column went away"))?;
                // The rows get a value, so the constraints of the column have to be looked at in them.
                if made.raw_default.is_some() {
                    self.skip_validation = false;
                }
                **column = made.clone();
            }
            AtAddConstraint => {
                let constraint = definition!(step, Constraint);
                if constraint.contype == ConstrType::ConstrForeign {
                    self.skip_validation = false;
                }
                // It becomes a step when all of them are known.
                return self.table.add_constraint((**constraint).clone());
            }
            AtAlterColumnType => {
                let name = step.name.clone().unwrap_or_default();
                let column = definition!(step, ColumnDef);
                self.change_type(s, &name, column)?;
            }
            AtAddIdentity => {
                let name = step.name.clone().unwrap_or_default();
                let made = definition!(step, Constraint);
                let mut column = ColumnDef {
                    colname: step.name.clone(),
                    identity: made.generated_when,
                    ..ColumnDef::default()
                };
                let number = self.need_column(s, &name)?;
                let of_type = get_atttype(s, self.relation.oid, number)?;
                let options = std::mem::take(&mut made.options);
                self.table.add_new_identity(s, &mut column, of_type, options)?;
                step.def = Some(column.into());
            }
            AtSetIdentity => {
                let name = step.name.clone().unwrap_or_default();
                let options = std::mem::take(definition!(step, List));
                step.def = Some(Node::List(self.set_identity(s, &name, options)?));
            }
            AtAttachPartition | AtDetachPartition => {
                let partition = definition!(step, PartitionCmd);
                partition.bound = self.partition_bound(s, partition)?;
            }
            _ => {}
        }
        self.steps.push(step.into());
        Ok(())
    }

    /// The number of a column of the table.
    fn need_column(&self, s: &mut Session, name: &str) -> SqlResult<i16> {
        let number = get_attnum(s, self.relation.oid, name)?;
        if number != 0 {
            return Ok(number);
        }
        let table = &self.relation.name;
        let message = format!("column \"{name}\" of relation \"{table}\" does not exist");
        Err(SqlError::new(states::UNDEFINED_COLUMN, message))
    }

    /// `ALTER COLUMN … TYPE`: its `USING`, and the sequence of an identity column, which is of the type of the column.
    fn change_type(
        &mut self,
        s: &mut Session,
        name: &str,
        column: &mut ColumnDef,
    ) -> SqlResult<()> {
        if let Some(expr) = &column.raw_default {
            let kind = ExprKind::AlterColTransform;
            column.cooked_default = Some(transform_expr(s, &mut self.table.p, expr.clone(), kind)?);
        }
        // That of a partition changes with the one of its partitioned table.
        if PgClass::of(&self.relation.row)?.relispartition {
            return Ok(());
        }
        let number = self.need_column(s, name)?;
        let own = usize::try_from(number - 1).ok();
        let is_identity =
            own.and_then(|i| self.relation.desc.attributes.get(i)).is_some_and(|a| a.identity != 0);
        if is_identity {
            let sequence = identity_sequence(s, self.relation.oid, number, false)?;
            let of_type = column.type_name.as_ref();
            let of_type = of_type.ok_or_else(|| SqlError::internal("a column has no type"))?;
            let of_type = typename_type(s, of_type, self.table.p.text)?.0.oid;
            let options = vec![option("as", type_name_of(of_type, -1).into())];
            self.table.before.push(alter_identity(s, sequence, options)?);
        }
        Ok(())
    }

    /// `ALTER COLUMN … SET` of an identity column: the options of its sequence go to it, and what is left is of the column.
    fn set_identity(
        &mut self,
        s: &mut Session,
        name: &str,
        options: Vec<Node>,
    ) -> SqlResult<Vec<Node>> {
        let of_column = |n: &Node| match n {
            Node::DefElem(option) => option.defname.as_deref() == Some("generated"),
            _ => false,
        };
        let (of_column, of_sequence) = options.into_iter().partition(of_column);
        let number = self.need_column(s, name)?;
        // The error of a column that is not an identity one is given when the step is run.
        let sequence = identity_sequence(s, self.relation.oid, number, true)?;
        if sequence.is_valid() {
            self.table.before.push(alter_identity(s, sequence, of_sequence)?);
        }
        Ok(of_column)
    }

    /// `transformPartitionCmd`: the bound of a partition, once it is known that the table or the index has them.
    fn partition_bound(
        &self,
        s: &mut Session,
        partition: &PartitionCmd,
    ) -> SqlResult<Option<Box<PartitionBoundSpec>>> {
        let name = &self.relation.name;
        let message = match (self.relation.kind, &partition.bound) {
            (RELKIND_PARTITIONED_TABLE, Some(bound)) => {
                let transform = s.slot::<Definitions>().partition_bound;
                let made = transform(s, self.relation.oid, bound, self.text)?;
                return Ok(Some(Box::new(made)));
            }
            (RELKIND_PARTITIONED_TABLE | RELKIND_PARTITIONED_INDEX, None) => return Ok(None),
            (RELKIND_PARTITIONED_INDEX, Some(_)) => {
                format!("\"{name}\" is not a partitioned table")
            }
            (RELKIND_RELATION, _) => format!("table \"{name}\" is not partitioned"),
            (RELKIND_INDEX, _) => format!("index \"{name}\" is not partitioned"),
            _ => {
                let message = format!("\"{name}\" is not a partitioned table or index");
                return Err(SqlError::internal(message));
            }
        };
        Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message))
    }

    /// The steps of the constraints: those of the indexes, and after them the others.
    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        let indexes = self.table.make_indexes(s)?;
        if self.skip_validation {
            skip_validation(&mut self.table.foreign_keys);
        }
        for stmt in &indexes {
            let stmt = index(s, self.relation.oid, stmt, self.text)?;
            self.steps.push(index_step(stmt));
        }
        let constraints: [&mut Vec<Constraint>; 3] =
            [&mut self.table.checks, &mut self.table.not_nulls, &mut self.table.foreign_keys];
        for list in constraints {
            self.steps.extend(std::mem::take(list).into_iter().map(add_constraint_step));
        }
        Ok(())
    }
}

/// The step that makes an index, or a constraint of one that is there.
fn index_step(stmt: IndexStmt) -> Node {
    let subtype = if stmt.index_oid.is_valid() {
        AlterTableType::AtAddIndexConstraint
    } else {
        AlterTableType::AtAddIndex
    };
    AlterTableCmd { subtype, def: Some(stmt.into()), ..AlterTableCmd::default() }.into()
}
