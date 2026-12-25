//! Translated from the part of optimizer/util/plancat.c of the reference (see NOTICE) that knows that a table has no rows of
//! interest from the conditions its rows always meet.

use teseladb_rel_core::ids::{pg_class, pg_constraint};
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::partition::partition_qual;
use teseladb_rel_nodes::{Node, NullTest, NullTestType, RTEKind, from_text};
use teseladb_rel_parse::rewrite::expand_generated_columns;

use super::clauses::contain_mutable_functions;
use super::const_fold::eval_const_expressions;
use super::make::{ands_implicit, column_var};
use super::manip::change_var_nodes;
use super::plancat::find_not_null_columns;
use super::predtest::refuted_by;
use crate::info::rel::RelKind;
use crate::info::{Planner, RelId, RootId};
use crate::prep::qual::canonicalize_qual;

/// `relation_excluded_by_constraints`.
pub fn is_excluded(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<bool> {
    let conditions = p.st[rel].baserestrictinfo.iter();
    let conditions: Vec<_> = conditions.map(|r| p.st[*r].clause.clone()).collect();
    for clause in &conditions {
        if let Node::Const(c) = clause
            && !c.constvalue.as_ref().map_or(Ok(false), |v| v.as_bool())?
        {
            return Ok(true);
        }
    }
    let is_member = p.st[rel].kind == RelKind::OtherMember;
    let of_partition = match p.s.guc.get("constraint_exclusion").unwrap_or("partition") {
        "on" | "true" | "yes" | "1" => !is_member,
        "partition" if is_member => false,
        _ => return Ok(false),
    };
    let safe = immutable(p, conditions.clone())?;
    if refuted_by(p.s, &safe, &safe, true)? {
        return Ok(true);
    }
    let rte = p.st[root].rte(p.st[rel].relid)?;
    if rte.rtekind != RTEKind::RteRelation || conditions.is_empty() {
        return Ok(false);
    }
    let whole = !rte.inh || rte.relkind == pg_class::RELKIND_PARTITIONED_TABLE;
    let known = constraints(p, root, rel, whole, of_partition)?;
    let safe = immutable(p, known)?;
    refuted_by(p.s, &safe, &conditions, false)
}

fn immutable(p: &mut Planner<'_>, nodes: Vec<Node>) -> SqlResult<Vec<Node>> {
    let mut kept = Vec::with_capacity(nodes.len());
    for node in nodes {
        if !contain_mutable_functions(p.s, &node)? {
            kept.push(node);
        }
    }
    Ok(kept)
}

/// `get_relation_constraints`: what the rows of a table meet. `whole` is whether its columns without nulls count.
fn constraints(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    whole: bool,
    of_partition: bool,
) -> SqlResult<Vec<Node>> {
    let varno = p.st[rel].relid;
    let rte = p.st[root].rte(varno)?;
    let (relid, inh) = (rte.relid, rte.inh);
    let table = p.s.relation(relid)?;
    let mut found = Vec::new();
    if table.row.need(pg_class::RELCHECKS)?.as_i16()? > 0 {
        let filter = [(pg_constraint::CONRELID, relid.into())];
        let rows = p.s.catalog().known(p.s, pg_constraint::CONSTRAINT_RELATION_ID, &filter)?;
        let mut rows = rows.to_vec();
        rows.sort_by_cached_key(|row| row.str(pg_constraint::CONNAME).map(str::to_owned).ok());
        for row in rows {
            let is_check = row.char(pg_constraint::CONTYPE)? == pg_constraint::CONSTRAINT_CHECK;
            if !is_check
                || !row.bool(pg_constraint::CONVALIDATED)?
                || (row.bool(pg_constraint::CONNOINHERIT)? && inh)
            {
                continue;
            }
            let text = row.need(pg_constraint::CONBIN)?.as_str()?;
            let read = from_text::<Node>(text);
            let mut node = read.map_err(|e| SqlError::internal(format!("{e:?}")))?;
            change_var_nodes(&mut node, 1, varno, 0)?;
            let node = eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, node)?;
            found.extend(ands_implicit(Some(canonicalize_qual(p.s, node, true)?)));
        }
    }
    if whole {
        for column in find_not_null_columns(p, relid)?.iter() {
            let Some(at) = table.desc.attribute(column as i16) else { continue };
            let of = (at.type_oid, at.type_mod, at.collation);
            let test = NullTest {
                arg: Some(column_var(varno, column as i16, of)),
                nulltesttype: NullTestType::IsNotNull,
                argisrow: false,
                location: -1,
            };
            found.push(test.into());
        }
    }
    if of_partition {
        let bounds = partition_qual(p.s, relid)?;
        for node in bounds.iter() {
            let mut node = eval_const_expressions(p.s, None, None, node.clone())?;
            change_var_nodes(&mut node, 1, varno, 0)?;
            found.push(node);
        }
    }
    let mut found = Node::List(found);
    expand_generated_columns(p.s, &mut found, &table, varno)?;
    let Node::List(found) = found else { return Err(SqlError::internal("another node")) };
    Ok(found)
}
