//! Translated from `get_relation_foreign_keys` of optimizer/util/plancat.c and `match_foreign_keys_to_quals` of
//! optimizer/plan/initsplan.c of the reference (see NOTICE): the foreign keys the conditions of a query follow, that say how
//! many rows a join gives.

use teseladb_rel_catalog::relcache::foreign_keys;
use teseladb_rel_core::SqlResult;
use teseladb_rel_nodes::{Node, RTEKind};

use super::deconstruct::two_args;
use crate::info::rel::{ForeignKeyColumn, ForeignKeyOptInfo, RelKind};
use crate::info::{Planner, RelId, RootId};
use crate::path::ec_join::class_of_columns;
use crate::util::catalog::commutator;

/// `get_relation_foreign_keys`, for all the tables of the query.
pub fn note_foreign_keys(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let tables = |node: &Node| match node {
        Node::RangeTblEntry(rte) if rte.rtekind == RTEKind::RteRelation => {
            Some((rte.relid, rte.inh))
        }
        _ => None,
    };
    let entries: Vec<_> = p.st[root].parse.rtable.iter().map(tables).collect();
    if entries.len() < 2 {
        return Ok(());
    }
    let mut found = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        let con_relid = i as i32 + 1;
        let Some((relation, false)) = entry else { continue };
        if p.st[root].base_rel_opt(con_relid).is_none() {
            continue;
        }
        for key in foreign_keys(p.s, *relation)? {
            if !key.conenforced {
                continue;
            }
            for (j, other) in entries.iter().enumerate() {
                if *other != Some((key.confrelid, false)) || i == j {
                    continue;
                }
                let places = key.conkey.iter().flatten().zip(key.confkey.iter().flatten());
                let places = places.zip(key.conpfeqop.iter().flatten());
                let columns = places.map(|((conkey, confkey), conpfeqop)| ForeignKeyColumn {
                    conkey: *conkey,
                    confkey: *confkey,
                    conpfeqop: *conpfeqop,
                    ..ForeignKeyColumn::default()
                });
                found.push(ForeignKeyOptInfo {
                    con_relid,
                    ref_relid: j as i32 + 1,
                    columns: columns.collect(),
                    ..ForeignKeyOptInfo::default()
                });
            }
        }
    }
    p.st[root].fkey_list = found;
    Ok(())
}

/// `match_foreign_keys_to_quals`: leaves the foreign keys all of whose columns have a condition.
pub fn match_foreign_keys(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let mut kept = Vec::new();
    for mut key in std::mem::take(&mut p.st[root].fkey_list) {
        let (con, other) = (key.con_relid, key.ref_relid);
        let base = |relid| {
            let rel = p.st[root].base_rel_opt(relid);
            rel.filter(|rel| p.st[*rel].kind == RelKind::Base)
        };
        let (Some(con_rel), Some(_)) = (base(con), base(other)) else { continue };
        let mut matched = 0;
        for column in &mut key.columns {
            let sides = ((con, column.conkey), (other, column.confkey));
            column.eclass = class_of_columns(p, root, sides.0, sides.1, column.conpfeqop)?;
            if let Some((ec, _)) = column.eclass {
                key.matched_ec += 1;
                key.const_ec += usize::from(p.st[ec].has_const);
                continue;
            }
            match_conditions(p, con_rel, sides, column)?;
            key.matched_ri += column.rinfos.len();
            matched += usize::from(!column.rinfos.is_empty());
        }
        if key.matched_ec + matched == key.columns.len() {
            kept.push(key);
        }
    }
    p.st[root].fkey_list = kept;
    Ok(())
}

/// The conditions that are not of a class and say that a column is equal to the one it refers to.
fn match_conditions(
    p: &mut Planner<'_>,
    rel: RelId,
    (con, other): ((i32, i16), (i32, i16)),
    column: &mut ForeignKeyColumn,
) -> SqlResult<()> {
    fn place(mut node: &Node) -> Option<(i32, i16)> {
        while let Node::RelabelType(e) = node {
            node = e.arg.as_ref()?;
        }
        match node {
            Node::Var(v) => Some((v.varno, v.varattno)),
            _ => None,
        }
    }
    for rinfo in p.st[rel].joininfo.clone() {
        let Some((op, left, right)) = two_args(&p.st[rinfo].clause) else { continue };
        let (opno, sides) = (op.opno, (place(left), place(right)));
        let wanted = if sides == (Some(other), Some(con)) {
            column.conpfeqop
        } else if sides == (Some(con), Some(other)) {
            commutator(p.s, column.conpfeqop)?
        } else {
            continue;
        };
        if opno == wanted {
            column.rinfos.push(rinfo);
        }
    }
    Ok(())
}
