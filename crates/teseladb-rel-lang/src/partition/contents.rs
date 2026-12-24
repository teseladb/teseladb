//! Translated from `check_default_partition_contents` of partitioning/partbounds.c, `get_proposed_default_constraint` of
//! catalog/partition.c and, of commands/tablecmds.c of the reference (see NOTICE), `PartConstraintImpliedByRelConstraint`,
//! `QueuePartitionConstraintValidation` and the check of the rows of `ATRewriteTable`: that the rows of a table meet the
//! constraint its place as a partition gives it.

use std::rc::Rc;

use teseladb_rel_catalog::forms::PgConstraint;
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock::ACCESS_EXCLUSIVE;
use teseladb_rel_catalog::relcache::constraints;
use teseladb_rel_core::ids::{pg_class, pg_constraint as con};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::{Direction, ScanSpec, WaitPolicy};
use teseladb_rel_core::{Oid, Session, Severity, SqlError, SqlResult, states};
use teseladb_rel_nodes::hooks::Prover;
use teseladb_rel_nodes::partition::{bound_qual, map_by_name, map_variables, partition_desc};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, NullTest, NullTestType, PartitionBoundSpec, Var, from_text};
use teseladb_rel_plan::prep::qual::canonicalize_qual;
use teseladb_rel_plan::util::const_fold::{eval_const_expressions, fix_opfuncids};
use teseladb_rel_plan::util::make::{ands_explicit, ands_implicit, not_clause};

/// The rows of a table that have to be read to know that they meet the constraint of its partition. `ALTER TABLE` reads
/// each table once, with this and with all else it has to look at.
#[derive(Clone, Debug)]
pub struct Validation {
    /// The table.
    pub table: Oid,
    /// The constraint, over the table as relation 1.
    pub constraint: Node,
    /// Whether it is the one a new partition leaves to the default partition.
    pub of_default: bool,
}

/// What the default partition cannot have once there is another with this constraint.
pub fn default_constraint(s: &mut Session, others: Vec<Node>) -> SqlResult<Vec<Node>> {
    let refused = not_clause(ands_explicit(others));
    let refused = eval_const_expressions(s, None, None, refused)?;
    Ok(ands_implicit(Some(canonicalize_qual(s, refused, true)?)))
}

/// Changes the columns of a relation in some conditions for those of another, by their names.
pub fn map_to(s: &mut Session, mut quals: Vec<Node>, to: Oid, from: Oid) -> SqlResult<Vec<Node>> {
    if quals.is_empty() {
        return Ok(quals);
    }
    let (from, to) = (s.relation(from)?, s.relation(to)?);
    let map = map_by_name(s, &to.desc, &from.desc, false)?;
    map_variables(&mut quals, 1, &map, to.row.oid(pg_class::RELTYPE)?)?;
    Ok(quals)
}

/// Whether what a table already checks of its rows is enough for them to meet some conditions.
pub fn implied(s: &mut Session, table: &Relation, wanted: &[Node]) -> SqlResult<bool> {
    let own = constraints(s, table.oid)?;
    let pending = |c: &PgConstraint, number| {
        c.contype == con::CONSTRAINT_NOTNULL
            && !c.convalidated
            && c.conkey.as_ref().is_some_and(|k| k.contains(&number))
    };
    let mut known = Vec::new();
    for (i, column) in table.desc.attributes.iter().enumerate() {
        let number = i as i16 + 1;
        if !column.not_null || column.dropped || own.iter().any(|c| pending(c, number)) {
            continue;
        }
        let var = Var {
            varno: 1,
            varattno: number,
            vartype: column.type_oid,
            vartypmod: column.type_mod,
            varcollid: column.collation,
            varnosyn: 1,
            varattnosyn: number,
            location: -1,
            ..Var::default()
        };
        known.push(Node::from(NullTest {
            arg: Some(var.into()),
            nulltesttype: NullTestType::IsNotNull,
            argisrow: false,
            location: -1,
        }));
    }
    for check in own.iter().filter(|c| c.contype == con::CONSTRAINT_CHECK && c.convalidated) {
        let Some(text) = &check.conbin else { continue };
        let expr = from_text::<Node>(text).map_err(|e| SqlError::internal(e.to_string()))?;
        let expr = eval_const_expressions(s, None, None, expr)?;
        known.extend(ands_implicit(Some(canonicalize_qual(s, expr, true)?)));
    }
    let prove = s.slot::<Prover>().0;
    prove(s, wanted, &known, true)
}

fn told(s: &mut Session, table: &Relation, of_default: bool) {
    let name = &table.name;
    let text = if of_default {
        format!(
            "updated partition constraint for default partition \"{name}\" is implied by existing constraints"
        )
    } else {
        format!("partition constraint for table \"{name}\" is implied by existing constraints")
    };
    s.notice(SqlError::message(Severity::Debug(1), states::SUCCESSFUL_COMPLETION, text));
}

/// Adds the tables, a table or its partitions, whose rows have to be read to know that they meet these conditions.
pub fn validations(
    s: &mut Session,
    table: Oid,
    conditions: Vec<Node>,
    of_default: bool,
    into: &mut Vec<Validation>,
) -> SqlResult<()> {
    s.check_stack()?;
    let relation = s.relation(table)?;
    if implied(s, &relation, &conditions)? {
        told(s, &relation, of_default);
        return Ok(());
    }
    if relation.kind == pg_class::RELKIND_RELATION {
        let constraint = ands_explicit(conditions);
        into.push(Validation { table, constraint, of_default });
    } else if relation.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        for partition in partition_desc(s, table, true)?.oids.clone() {
            s.txn().lock_table(s, partition, ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
            let own = map_to(s, conditions.clone(), partition, table)?;
            validations(s, partition, own, of_default, into)?;
        }
    }
    Ok(())
}

/// Reads the rows of a table and fails with this error if one does not meet a constraint. A null is met.
fn check_rows(
    s: &mut Session,
    table: &Rc<Relation>,
    constraint: &Node,
    error: impl FnOnce() -> SqlError,
) -> SqlResult<()> {
    let mut constraint = eval_const_expressions(s, None, None, constraint.clone())?;
    fix_opfuncids(s, &mut constraint)?;
    let evaluate = s.slot::<Pipeline>().evaluate;
    let mut scan = s.store().scan(s, table, ScanSpec::default())?;
    while let Some(stored) = scan.next(s, Direction::Forward)? {
        if let Some(met) = evaluate(s, &constraint, &stored.row)?
            && !met.as_bool()?
        {
            return Err(error());
        }
        s.check()?;
    }
    Ok(())
}

fn violated(s: &mut Session, table: &Relation, message: String) -> SqlResult<SqlError> {
    let schema = teseladb_rel_catalog::lsyscache::get_namespace_name(s, table.namespace)?;
    let error = SqlError::new(states::CHECK_VIOLATION, message).table(table.name.clone());
    Ok(match schema {
        Some(schema) => error.schema(schema),
        None => error,
    })
}

fn default_message(name: &str) -> String {
    format!(
        "updated partition constraint for default partition \"{name}\" would be violated by some row"
    )
}

impl Validation {
    /// Reads the rows.
    pub fn check(&self, s: &mut Session) -> SqlResult<()> {
        let table = s.relation(self.table)?;
        let message = if self.of_default {
            default_message(&table.name)
        } else {
            format!("partition constraint of relation \"{}\" is violated by some row", table.name)
        };
        let error = violated(s, &table, message)?;
        // The rows of a transaction that ended after this one began count too.
        let snapshot = s.txn().statement_snapshot(s)?;
        s.txn().push_snapshot(s, snapshot);
        let result = check_rows(s, &table, &self.constraint, || error);
        s.txn().pop_snapshot(s);
        result
    }
}

/// Fails if the default partition of a table has a row of a new partition.
pub fn check_default_contents(
    s: &mut Session,
    parent: Oid,
    default: Oid,
    spec: &PartitionBoundSpec,
) -> SqlResult<()> {
    let others = bound_qual(s, parent, spec)?;
    let conditions = default_constraint(s, others)?;
    let conditions = map_to(s, conditions, default, parent)?;
    let of_default = s.relation(default)?;
    if implied(s, &of_default, &conditions)? {
        told(s, &of_default, true);
        return Ok(());
    }
    let tables = if of_default.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        all_inheritors(s, default, ACCESS_EXCLUSIVE)?.into_iter().map(|t| t.0).collect()
    } else {
        vec![default]
    };
    for oid in tables {
        let table = s.relation(oid)?;
        let own = if oid == default {
            conditions.clone()
        } else {
            let own = map_to(s, conditions.clone(), oid, default)?;
            if implied(s, &table, &own)? {
                told(s, &table, true);
                continue;
            }
            own
        };
        if table.kind != pg_class::RELKIND_RELATION {
            if table.kind == pg_class::RELKIND_FOREIGN_TABLE {
                let text = format!(
                    "skipped scanning foreign table \"{}\" which is a partition of default partition \"{}\"",
                    table.name, of_default.name
                );
                let severity = Severity::Warning;
                s.notice(SqlError::message(severity, states::CHECK_VIOLATION, text));
            }
            continue;
        }
        let error = violated(s, &of_default, default_message(&of_default.name))?;
        check_rows(s, &table, &ands_explicit(own), || error)?;
    }
    Ok(())
}
