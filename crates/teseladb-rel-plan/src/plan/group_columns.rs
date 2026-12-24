//! Translated from `remove_useless_groupby_columns` of optimizer/plan/initsplan.c of the reference (see NOTICE): the columns of a
//! `GROUP BY` that others already settle.

use std::collections::BTreeMap;

use teseladb_rel_catalog::lsyscache::collations_agree_on_equality;
use teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
use teseladb_rel_core::{Oid, SqlResult};
use teseladb_rel_nodes::{Bitmapset, Node, RTEKind};

use crate::info::rel::IndexOptInfo;
use crate::info::{Planner, Relids, RootId};
use crate::path::keys::group_clause;
use crate::util::opfamily::merge_families;

/// A column of the clause: `GroupByColInfo`.
struct Column {
    attno: i16,
    families: Vec<Oid>,
    collation: Oid,
}

/// `remove_useless_groupby_columns`: when the columns of a unique index are in the clause, the others of its table are not
/// needed.
pub fn remove_useless_columns(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let clauses = p.st[root].processed_group_clause.clone();
    if clauses.len() < 2 || !p.st[root].parse.grouping_sets.is_empty() {
        return Ok(());
    }
    let mut columns: BTreeMap<i32, Vec<Column>> = BTreeMap::new();
    let mut nullable = Relids::new();
    let mut places = Vec::with_capacity(clauses.len());
    for clause in &clauses {
        let clause = group_clause(clause)?;
        let targets = &p.st[root].parse.target_list;
        let expr = targets.iter().find_map(|node| match node {
            Node::TargetEntry(e) if e.ressortgroupref == clause.tle_sort_group_ref => {
                e.expr.as_ref()
            }
            _ => None,
        });
        let Some(Node::Var(v)) = expr else {
            places.push(None);
            continue;
        };
        if v.varlevelsup > 0 {
            places.push(None);
            continue;
        }
        places.push(Some((v.varno, v.varattno)));
        if !v.varnullingrels.is_empty() {
            nullable.insert(v.varno as usize);
        }
        let (relid, attno, collation) = (v.varno, v.varattno, v.varcollid);
        let families = merge_families(p.s, clause.eqop)?;
        columns.entry(relid).or_default().push(Column { attno, families, collation });
    }
    let mut settled: BTreeMap<i32, Bitmapset> = BTreeMap::new();
    for (relid, columns) in columns.iter().filter(|(_, columns)| columns.len() > 1) {
        let rte = p.st[root].rte(*relid)?;
        if rte.rtekind != RTEKind::RteRelation
            || (rte.inh && rte.relkind != RELKIND_PARTITIONED_TABLE)
        {
            continue;
        }
        let rel = p.st[root].base_rel(*relid)?;
        // Those of the system have negative numbers and are never in an index.
        let all: std::collections::BTreeSet<i16> = columns.iter().map(|c| c.attno).collect();
        let mut best: Option<Bitmapset> = None;
        for index in p.st[rel].indexlist.clone() {
            let fewer = best.as_ref().is_none_or(|b| index.nkeycolumns < b.len());
            let nullable = nullable.contains(*relid as usize);
            let not_null = p.st[rel].notnullattnums.clone();
            if let Some(keys) = keys_of(p, &index, columns, &not_null, nullable)?
                && fewer
                && keys.len() < all.len()
            {
                best = Some(keys);
            }
        }
        settled.extend(best.map(|keys| (*relid, keys)));
    }
    if settled.is_empty() {
        return Ok(());
    }
    let is_needed = |place: &Option<(i32, i16)>| {
        let Some((relid, attno)) = place else { return true };
        let Some(keys) = settled.get(relid) else { return true };
        usize::try_from(*attno).is_ok_and(|attno| keys.contains(attno))
    };
    let kept = clauses.into_iter().zip(&places).filter(|(_, place)| is_needed(place));
    let kept = kept.map(|(clause, _)| clause).collect();
    p.st[root].processed_group_clause = kept;
    Ok(())
}

/// The columns of a unique index, if all of them are in the clause with the same equality.
fn keys_of(
    p: &mut Planner<'_>,
    index: &IndexOptInfo,
    columns: &[Column],
    not_null: &Bitmapset,
    nullable: bool,
) -> SqlResult<Option<Bitmapset>> {
    if !index.unique || !index.immediate || !index.indpred.is_empty() || !index.indexprs.is_empty()
    {
        return Ok(None);
    }
    let mut keys = Bitmapset::new();
    for i in 0..index.nkeycolumns {
        let key = index.indexkeys[i];
        let Ok(place) = usize::try_from(key) else { return Ok(None) };
        if (!index.nullsnotdistinct || nullable) && !not_null.contains(place) {
            return Ok(None);
        }
        let mut found = false;
        for column in columns.iter().filter(|c| c.attno == key) {
            found = column.families.contains(&index.opfamily[i])
                && collations_agree_on_equality(p.s, index.indexcollations[i], column.collation)?;
            if found {
                break;
            }
        }
        if !found {
            return Ok(None);
        }
        keys.insert(place);
    }
    Ok(Some(keys))
}
