//! Translated from `infer_arbiter_indexes` of optimizer/util/plancat.c and `IsIndexCompatibleAsArbiter` of catalog/index.c of
//! the reference (see NOTICE): the indexes whose duplicates are those of an `ON CONFLICT`.

use std::rc::Rc;

use teseladb_rel_core::ids::{CacheId, pg_class, pg_constraint, pg_index, pg_opclass};
use teseladb_rel_core::relation::{IndexInfo, Relation};
use teseladb_rel_core::{Oid, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Bitmapset, InferenceElem, Node, OnConflictAction, OnConflictExpr};

use super::const_fold::eval_const_expressions;
use super::make::{ands_explicit, ands_implicit};
use super::plancat::expressions;
use super::predtest::implied_by;
use crate::info::rel::FIRST_LOW_INVALID_ATTRIBUTE;
use crate::info::{Planner, RootId};

/// The place of a column in a set of them, where those of the system have one too.
fn place_of(attnum: i16) -> usize {
    (attnum - FIRST_LOW_INVALID_ATTRIBUTE) as usize
}

/// An index of the table, with its families and the types they work on.
struct Candidate {
    oid: Oid,
    info: Rc<IndexInfo>,
    /// The family of each column of the key, and the type its class takes.
    families: Vec<(Oid, Oid)>,
    partitioned: bool,
}

fn family_of(p: &mut Planner<'_>, class: Oid) -> SqlResult<(Oid, Oid)> {
    let row = p.s.need(CacheId::Claoid, &[class.into()])?;
    Ok((row.oid(pg_opclass::OPCFAMILY)?, row.oid(pg_opclass::OPCINTYPE)?))
}

impl Candidate {
    fn open(p: &mut Planner<'_>, table: &Relation, oid: Oid) -> SqlResult<Candidate> {
        let index = p.s.relation(oid)?;
        let missing = || SqlError::internal(format!("\"{}\" is not an index", index.name));
        let info = index.index.clone().ok_or_else(missing)?;
        let of = |class: &Oid| family_of(p, *class);
        let families = info.classes.iter().map(of).collect::<SqlResult<_>>()?;
        let partitioned = table.kind == pg_class::RELKIND_PARTITIONED_TABLE;
        Ok(Candidate { oid, info, families, partitioned })
    }

    fn is(&self, column: i16) -> SqlResult<bool> {
        self.info.row.bool(column)
    }

    /// Whether it takes part: it is kept up to date, and one that is over partitions has all of them.
    fn takes_part(&self) -> SqlResult<bool> {
        Ok(self.is(pg_index::INDISREADY)? && (!self.partitioned || self.valid()?))
    }

    fn valid(&self) -> SqlResult<bool> {
        self.is(pg_index::INDISVALID)
    }

    /// `IsIndexCompatibleAsArbiter`: whether it finds the same duplicates as another.
    fn is_like(&self, other: &Candidate) -> SqlResult<bool> {
        if self.is(pg_index::INDISEXCLUSION)? || other.is(pg_index::INDISEXCLUSION)? {
            return Ok(false);
        }
        for flag in [pg_index::INDISUNIQUE, pg_index::INDIMMEDIATE, pg_index::INDNULLSNOTDISTINCT] {
            if self.is(flag)? != other.is(flag)? {
                return Ok(false);
            }
        }
        let keys = |c: &Candidate| c.info.columns[..c.info.key_columns].to_vec();
        let families = |c: &Candidate| c.families.iter().map(|f| f.0).collect::<Vec<_>>();
        let written = |c: &Candidate, column| c.info.row.get(column).cloned();
        Ok(keys(self) == keys(other)
            && self.info.collations == other.info.collations
            && families(self) == families(other)
            && written(self, pg_index::INDEXPRS) == written(other, pg_index::INDEXPRS)
            && written(self, pg_index::INDPRED) == written(other, pg_index::INDPRED))
    }

    /// `infer_collation_opclass_match`: whether a column has the collation and the class an element asks for.
    fn has(&self, p: &mut Planner<'_>, elem: &InferenceElem, exprs: &[Node]) -> SqlResult<bool> {
        let (collation, class) = (elem.infercollid, elem.inferopclass);
        if !collation.is_valid() && !class.is_valid() {
            return Ok(true);
        }
        let family = if class.is_valid() { Some(family_of(p, class)?) } else { None };
        let mut exprs = exprs.iter();
        for (i, key) in self.info.columns[..self.info.key_columns].iter().enumerate() {
            let expr = if *key == 0 { exprs.next() } else { None };
            if family.is_some_and(|f| f != self.families[i])
                || (collation.is_valid() && collation != self.info.collations[i])
            {
                continue;
            }
            let same = match (&elem.expr, key) {
                (wanted, 0) => expr.is_some() && wanted.as_ref() == expr,
                (Some(Node::Var(v)), key) => v.varattno == *key,
                _ => false,
            };
            if same {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// What the clause names: the columns of the table and the expressions.
struct Wanted {
    columns: Bitmapset,
    exprs: Vec<Node>,
}

fn elements(conflict: &OnConflictExpr) -> impl Iterator<Item = &InferenceElem> {
    conflict.arbiter_elems.iter().filter_map(|node| match node {
        Node::InferenceElem(elem) => Some(&**elem),
        _ => None,
    })
}

fn wanted(conflict: &OnConflictExpr) -> SqlResult<Wanted> {
    let mut wanted = Wanted { columns: Bitmapset::new(), exprs: Vec::new() };
    for elem in elements(conflict) {
        match &elem.expr {
            Some(Node::Var(v)) if v.varattno == 0 => {
                return Err(SqlError::new(
                    states::FEATURE_NOT_SUPPORTED,
                    "whole row unique index inference specifications are not supported",
                ));
            }
            Some(Node::Var(v)) => {
                wanted.columns.insert(place_of(v.varattno));
            }
            Some(expr) => wanted.exprs.push(expr.clone()),
            None => {}
        }
    }
    Ok(wanted)
}

/// Whether a unique index has the columns and the expressions of the clause, and its rows are those of it.
fn matches(
    p: &mut Planner<'_>,
    root: RootId,
    index: &Candidate,
    conflict: &OnConflictExpr,
    wanted: &Wanted,
) -> SqlResult<bool> {
    let relid = p.st[root].parse.result_relation;
    let exprs = expressions(p, root, &index.info.row, pg_index::INDEXPRS, relid)?;
    let mut columns = Bitmapset::new();
    let mut others = Vec::new();
    let mut rest = exprs.iter();
    for key in &index.info.columns[..index.info.key_columns] {
        if *key != 0 {
            columns.insert(place_of(*key));
            continue;
        }
        // After its simplification an expression can be a column.
        match rest.next().ok_or_else(|| SqlError::internal("wrong number of index expressions"))? {
            Node::Var(v) if v.varattno != 0 => {
                columns.insert(place_of(v.varattno));
            }
            expr => others.push(expr),
        }
    }
    if columns != wanted.columns {
        return Ok(false);
    }
    for elem in elements(conflict) {
        if !index.has(p, elem, &exprs)? {
            return Ok(false);
        }
        let is_seen = matches!(elem.expr, Some(Node::Var(_)))
            || elem.infercollid.is_valid()
            || elem.inferopclass.is_valid();
        if !is_seen && !elem.expr.as_ref().is_some_and(|expr| exprs.contains(expr)) {
            return Ok(false);
        }
    }
    if !others.iter().all(|expr| wanted.exprs.contains(expr)) {
        return Ok(false);
    }
    let mut predicate = expressions(p, root, &index.info.row, pg_index::INDPRED, relid)?;
    if !predicate.is_empty() {
        let all = ands_explicit(predicate);
        let all = eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, all)?;
        predicate = ands_implicit(Some(all));
    }
    let given = match &conflict.arbiter_where {
        Some(Node::List(quals)) => quals.clone(),
        other => other.iter().cloned().collect(),
    };
    implied_by(p.s, &predicate, &given, false)
}

/// The index of the constraint the clause names.
fn index_of(p: &mut Planner<'_>, constraint: Oid) -> SqlResult<Oid> {
    let row = p.s.lookup(CacheId::Constroid, &[constraint.into()])?;
    let index = row.map_or(Ok(Oid::INVALID), |row| row.oid(pg_constraint::CONINDID))?;
    if !index.is_valid() {
        let message = "constraint in ON CONFLICT clause has no associated index";
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    Ok(index)
}

/// `infer_arbiter_indexes`.
pub fn infer_arbiter_indexes(
    p: &mut Planner<'_>,
    root: RootId,
    conflict: &OnConflictExpr,
) -> SqlResult<Vec<Oid>> {
    if conflict.arbiter_elems.is_empty() && !conflict.constraint.is_valid() {
        return Ok(Vec::new());
    }
    let relid = p.st[root].rte(p.st[root].parse.result_relation)?.relid;
    let table = p.s.relation(relid)?;
    let wanted = wanted(conflict)?;
    let open = |oid: &Oid| Candidate::open(p, &table, *oid);
    let indexes = table.indexes.iter().map(open).collect::<SqlResult<Vec<_>>>()?;
    let named = if conflict.constraint.is_valid() {
        let oid = index_of(p, conflict.constraint)?;
        let missing =
            || SqlError::internal(format!("could not find index {oid} of ON CONFLICT constraint"));
        Some(indexes.iter().find(|i| i.oid == oid).ok_or_else(missing)?)
    } else {
        None
    };
    let mut found: Vec<&Candidate> = Vec::new();
    for index in &indexes {
        if !index.takes_part()? {
            continue;
        }
        let serves = match named {
            Some(named) if named.oid == index.oid => {
                refuse_exclusion(index, conflict.action)?;
                true
            }
            Some(named) => named.is_like(index)?,
            None => {
                index.info.unique
                    && !index.is(pg_index::INDISEXCLUSION)?
                    && matches(p, root, index, conflict, &wanted)?
            }
        };
        if serves {
            found.push(index);
        }
    }
    for index in &found {
        if index.valid()? {
            return Ok(found.iter().map(|i| i.oid).collect());
        }
    }
    Err(SqlError::new(
        states::INVALID_COLUMN_REFERENCE,
        "there is no unique or exclusion constraint matching the ON CONFLICT specification",
    ))
}

fn refuse_exclusion(index: &Candidate, action: OnConflictAction) -> SqlResult<()> {
    let clause = match action {
        OnConflictAction::OnconflictUpdate => "ON CONFLICT DO UPDATE",
        OnConflictAction::OnconflictSelect => "ON CONFLICT DO SELECT",
        _ => return Ok(()),
    };
    if !index.is(pg_index::INDISEXCLUSION)? {
        return Ok(());
    }
    let message = format!("{clause} not supported with exclusion constraints");
    Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
}
