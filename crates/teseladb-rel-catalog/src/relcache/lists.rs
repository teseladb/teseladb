//! What a relation has in other catalogs, read when it is asked for.

use teseladb_rel_core::ids::{pg_class, pg_constraint as con, pg_index, pg_statistic_ext as ext};
use teseladb_rel_core::relation::{IndexInfo, Relation};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::{Node, from_text};

use crate::forms::{Form, PgConstraint, PgIndex};
use crate::lsyscache::{get_op_opfamily_strategy, get_opclass_family, get_opcode};

/// The constraints of a relation.
pub fn constraints(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgConstraint>> {
    let filter = [(con::CONRELID, relation.into())];
    let rows = s.catalog().known(s, con::CONSTRAINT_RELATION_ID, &filter)?;
    rows.iter().map(|r| PgConstraint::of(r)).collect()
}

/// The foreign keys of a relation.
pub fn foreign_keys(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgConstraint>> {
    let mut keys = constraints(s, relation)?;
    keys.retain(|c| c.contype == con::CONSTRAINT_FOREIGN);
    Ok(keys)
}

/// The statistics objects of a relation, in the order of their identifiers.
pub fn statistics_objects(s: &mut Session, relation: Oid) -> SqlResult<Vec<Oid>> {
    let filter = [(ext::STXRELID, relation.into())];
    let rows = s.catalog().known(s, ext::STATISTIC_EXT_RELATION_ID, &filter)?;
    let mut found = rows.iter().map(|r| r.oid(ext::OID)).collect::<SqlResult<Vec<_>>>()?;
    found.sort_unstable();
    Ok(found)
}

fn tree(text: Option<&str>) -> SqlResult<Vec<Node>> {
    let Some(text) = text else { return Ok(Vec::new()) };
    let node =
        from_text(text).map_err(|e| SqlError::internal(format!("a tree of an index: {e}")))?;
    Ok(match node {
        Node::List(nodes) => nodes,
        node => vec![node],
    })
}

/// The expressions of an index as they are kept: whoever plans them folds their constants.
pub fn index_expressions(index: &IndexInfo) -> SqlResult<Vec<Node>> {
    tree(PgIndex::of(&index.row)?.indexprs.as_deref())
}

/// The condition of an index over a part of its table, as conditions that are all met.
pub fn index_predicate(index: &IndexInfo) -> SqlResult<Vec<Node>> {
    tree(PgIndex::of(&index.row)?.indpred.as_deref())
}

/// The index of the primary key and the one that tells the rows of a relation apart for a replica; the invalid
/// identifier for the one it does not have.
pub fn key_indexes(s: &mut Session, relation: &Relation) -> SqlResult<(Oid, Oid)> {
    let filter = [(pg_index::INDRELID, relation.oid.into())];
    let rows = s.catalog().known(s, pg_index::INDEX_RELATION_ID, &filter)?;
    let (mut primary, mut deferrable, mut chosen) = (Oid::INVALID, false, Oid::INVALID);
    let partitioned = relation.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    for row in rows.iter() {
        let i = PgIndex::of(row)?;
        if !i.indislive || !i.indisunique || i.indpred.is_some() {
            continue;
        }
        if i.indisprimary && (i.indisvalid || partitioned) {
            (primary, deferrable) = (i.indexrelid, !i.indimmediate);
        }
        if i.indimmediate && i.indisvalid && i.indisreplident {
            chosen = i.indexrelid;
        }
    }
    let replica = match relation.row.char(pg_class::RELREPLIDENT)? {
        pg_class::REPLICA_IDENTITY_DEFAULT if !deferrable => primary,
        pg_class::REPLICA_IDENTITY_INDEX => chosen,
        _ => Oid::INVALID,
    };
    Ok((primary, replica))
}

/// How a column of an index with exclusion is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exclusion {
    /// The operator.
    pub operator: Oid,
    /// Its function.
    pub function: Oid,
    /// What it means for the family of the column.
    pub strategy: i16,
}

/// How the columns of an index with exclusion are compared.
pub fn exclusion_info(s: &mut Session, relation: &Relation) -> SqlResult<Vec<Exclusion>> {
    let name = &relation.name;
    let index = relation
        .index
        .clone()
        .ok_or_else(|| SqlError::internal(format!("relation \"{name}\" is not an index")))?;
    let mut own = constraints(s, relation.table)?;
    own.retain(|c| {
        let key = [con::CONSTRAINT_PRIMARY, con::CONSTRAINT_UNIQUE].contains(&c.contype);
        let excludes = c.contype == con::CONSTRAINT_EXCLUSION || c.conperiod && key;
        excludes && c.conindid == relation.oid
    });
    let operators = match own.as_slice() {
        [] => Err(format!("exclusion constraint record missing for rel {name}")),
        [one] => one.conexclop.clone().ok_or_else(|| format!("null conexclop for rel {name}")),
        _ => Err(format!("unexpected exclusion constraint record found for rel {name}")),
    };
    let operators = operators.map_err(SqlError::internal)?;
    if operators.len() != index.key_columns {
        return Err(SqlError::internal("conexclop is not a 1-D Oid array"));
    }
    let mut found = Vec::with_capacity(operators.len());
    for (operator, class) in operators.into_iter().zip(&index.classes) {
        let family = get_opclass_family(s, *class)?;
        let strategy = get_op_opfamily_strategy(s, operator, family)?;
        if strategy == 0 {
            return Err(SqlError::internal(format!(
                "could not find strategy for operator {operator} in family {family}"
            )));
        }
        found.push(Exclusion { operator, function: get_opcode(s, operator)?, strategy });
    }
    Ok(found)
}
