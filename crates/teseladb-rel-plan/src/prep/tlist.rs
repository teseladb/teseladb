//! Translated from optimizer/prep/preptlist.c of the reference (see NOTICE): the target list a statement that writes needs from
//! its plan.

use teseladb_rel_core::ids::pg_type::{INT4OID, TYPTYPE_DOMAIN, TYPTYPMOD};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::row::Attribute;
use teseladb_rel_core::{Oid, SqlError, SqlResult};
use teseladb_rel_nodes::{CmdType, CoerceToDomain, CoercionForm, Node, RTEKind, RowMarkType};

use super::merge::add_action_columns;
use crate::info::target::{entry, make_entry};
use crate::info::{Planner, RootId};
use crate::plan::initsplan::ALL_VARS;
use crate::util::appendinfo::{CTID, TABLE_OID, add_row_identity_columns, system_column};
use crate::util::const_fold::eval_const_expressions;
use crate::util::make::{constant, whole_row_var};
use crate::util::var::pull_var_clauses;

/// `preprocess_targetlist`.
pub fn preprocess_targetlist(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let r = &p.st[root];
    let (command, result) = (r.parse.command_type, r.parse.result_relation);
    let mut tlist = r.parse.target_list.clone();
    if result != 0 {
        let target = r.rte(result)?.clone();
        if target.rtekind != RTEKind::RteRelation {
            return Err(SqlError::internal("result relation must be a regular relation"));
        }
        let relation = p.s.relation(target.relid)?;
        match command {
            CmdType::CmdInsert => tlist = expand_insert(p, root, tlist, &relation)?,
            CmdType::CmdUpdate => p.st[root].update_colnos = extract_update_colnos(&mut tlist),
            _ => {}
        }
        let changes =
            matches!(command, CmdType::CmdUpdate | CmdType::CmdDelete | CmdType::CmdMerge);
        if changes && !target.inh {
            p.st[root].processed_tlist = tlist;
            add_row_identity_columns(p, root, result, &relation)?;
            tlist = std::mem::take(&mut p.st[root].processed_tlist);
        }
        if command == CmdType::CmdMerge {
            add_action_columns(p, root, &mut tlist, &relation)?;
        }
    }
    for mark in p.st[root].row_marks.clone() {
        if mark.rti != mark.prti {
            continue;
        }
        if mark.all_mark_types & !(1 << RowMarkType::RowMarkCopy as i32) != 0 {
            let name = format!("ctid{}", mark.rowmark_id);
            let node = system_column(mark.rti as i32, CTID)?.into();
            tlist.push(make_entry(node, tlist.len() + 1, Some(name), true).into());
        }
        if mark.all_mark_types & (1 << RowMarkType::RowMarkCopy as i32) != 0 {
            let rte = p.st[root].rte(mark.rti as i32)?.clone();
            let name = format!("wholerow{}", mark.rowmark_id);
            let node = whole_row_var(p.s, &rte, mark.rti as i32)?;
            tlist.push(make_entry(node, tlist.len() + 1, Some(name), true).into());
        }
        if mark.is_parent {
            let name = format!("tableoid{}", mark.rowmark_id);
            let node = system_column(mark.rti as i32, TABLE_OID)?.into();
            tlist.push(make_entry(node, tlist.len() + 1, Some(name), true).into());
        }
    }
    let parse = &p.st[root].parse;
    if !parse.returning_list.is_empty() && parse.rtable.len() > 1 {
        // What comes from the other tables is taken from the plan.
        for node in pull_var_clauses(&parse.returning_list, ALL_VARS)? {
            let ours = matches!(&node, Node::Var(v) if v.varno == result);
            let known = tlist.iter().filter_map(entry).any(|e| e.expr.as_ref() == Some(&node));
            if !ours && !known {
                tlist.push(make_entry(node, tlist.len() + 1, None, true).into());
            }
        }
    }
    p.st[root].processed_tlist = tlist;
    Ok(())
}

/// `extract_update_targetlist_colnos`: the columns an `UPDATE` changes; the entries are left numbered in a row.
pub fn extract_update_colnos(tlist: &mut [Node]) -> Vec<i32> {
    let mut columns = Vec::new();
    for (i, node) in tlist.iter_mut().enumerate() {
        let Node::TargetEntry(e) = node else { continue };
        if !e.resjunk {
            columns.push(e.resno.into());
        }
        e.resno = i as i16 + 1;
    }
    columns
}

/// `expand_insert_targetlist`: a value for every column, in the order of the table.
pub(super) fn expand_insert(
    p: &mut Planner<'_>,
    root: RootId,
    tlist: Vec<Node>,
    relation: &Relation,
) -> SqlResult<Vec<Node>> {
    let mut made = Vec::with_capacity(relation.desc.len());
    let mut given = tlist.into_iter().peekable();
    for (i, column) in relation.desc.attributes.iter().enumerate() {
        let is_this = |node: &Node| {
            entry(node).is_some_and(|e| !e.resjunk && usize::from(e.resno as u16) == i + 1)
        };
        if let Some(node) = given.next_if(is_this) {
            made.push(node);
            continue;
        }
        let expr = missing_value(p, root, column)?;
        made.push(make_entry(expr, i + 1, Some(column.name.to_string()), false).into());
    }
    for mut node in given {
        let Node::TargetEntry(e) = &mut node else { continue };
        if !e.resjunk {
            return Err(SqlError::internal("targetlist is not sorted correctly"));
        }
        e.resno = made.len() as i16 + 1;
        made.push(node);
    }
    Ok(made)
}

/// The null of a column nobody gives a value to; its default was put there before.
fn missing_value(p: &mut Planner<'_>, root: RootId, column: &Attribute) -> SqlResult<Node> {
    if column.dropped {
        return Ok(constant(p.s, INT4OID, -1, Oid::INVALID, None)?.into());
    }
    let info = p.s.type_info(column.type_oid)?;
    let mut base_mod = column.type_mod;
    let is_domain = info.kind == TYPTYPE_DOMAIN;
    let mut under = info;
    while under.kind == TYPTYPE_DOMAIN {
        // The modifier is that of the type the last domain is over.
        base_mod = under.row.need(TYPTYPMOD)?.as_i32()?;
        under = p.s.type_info(under.base)?;
    }
    let null: Node = constant(p.s, under.oid, base_mod, column.collation, None)?.into();
    // One that is generated is worked out later, when its domain is looked at too.
    if !is_domain || column.generated != 0 {
        return Ok(null);
    }
    let domain = CoerceToDomain {
        arg: Some(null),
        resulttype: column.type_oid,
        resulttypmod: -1,
        // The analysis would put it, and here there is none after.
        resultcollid: Oid::INVALID,
        coercionformat: CoercionForm::CoerceImplicitCast,
        location: -1,
    };
    eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, domain.into())
}
