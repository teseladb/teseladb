//! Translated from optimizer/util/inherit.c of the reference (see NOTICE): a table with children, or a `UNION ALL`, as
//! several relations whose rows go one after the other.

use std::rc::Rc;

use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::namespace::is_other_temp_namespace;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{SqlError, SqlResult};
use teseladb_rel_nodes::{
    Alias, AppendRelInfo, Node, PlanRowMark, RTEKind, RangeTblEntry, RowMarkType,
};

use super::appendinfo::{
    CTID, TABLE_OID, add_row_identity_columns, add_row_identity_var, adjust_attrs, children_of,
    make_append_rel_info, system_column,
};
use super::clauses::contain_volatile_functions;
use super::const_fold::eval_const_expressions;
use super::make::{ands_implicit, whole_row_var};
use super::partprune::plan_time_partitions;
use super::plancat::find_not_null_columns;
use super::relnode::{NO_SECURITY, build_simple_rel};
use super::restrict::{RestrictPlace, make_restrictinfo};
use super::var::contain_vars_of_level;
use crate::info::rel::RelKind;
use crate::info::target::make_entry;
use crate::info::{Planner, RelId, Relids, RootId};
use crate::plan::deconstruct::quals_of;
use crate::plan::initsplan::add_vars_to_targetlist;
use crate::plan::row_marks::row_mark_type;

/// The bit of the marks that copy the row.
const COPY: i32 = 1 << RowMarkType::RowMarkCopy as i32;

/// `add_other_rels_to_query`: the children of the relations that have them.
pub fn add_other_rels(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let r = &p.st[root];
    let rels: Vec<_> = r.base_rels().filter(|id| p.st[*id].kind == RelKind::Base).collect();
    for rel in rels {
        if p.st[root].rte(p.st[rel].relid)?.inh {
            expand(p, root, rel)?;
        }
    }
    Ok(())
}

/// The mark of a relation of the query, by its place in the list.
fn mark_of(p: &Planner<'_>, root: RootId, rti: i32) -> Option<usize> {
    p.st[root].row_marks.iter().position(|m| m.rti as i32 == rti)
}

/// `expand_inherited_rtentry`.
fn expand(p: &mut Planner<'_>, root: RootId, rel: RelId) -> SqlResult<()> {
    let rti = p.st[rel].relid;
    let rte = p.st[root].rte(rti)?.clone();
    if rte.rtekind == RTEKind::RteSubquery {
        return expand_appendrel_subquery(p, root, rel, rti);
    }
    let parent = p.s.relation(rte.relid)?;
    let mark = mark_of(p, root, rti);
    let before = mark.map(|m| {
        let mark = &mut p.st[root].row_marks[m];
        (std::mem::replace(&mut mark.is_parent, true), mark.all_mark_types)
    });
    if parent.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        expand_partitioned(p, root, rel, &parent, mark)?;
    } else {
        for (child, _) in all_inheritors(p.s, parent.oid, rte.rellockmode)? {
            let table = p.s.relation(child)?;
            if child != parent.oid && is_of_another_session(p, &table)? {
                continue;
            }
            let child = expand_child(p, root, (rti, &rte, &parent), mark, &table)?;
            build_simple_rel(p, root, child, Some(rel))?;
        }
    }
    let (Some(mark), Some((was_parent, before))) = (mark, before) else { return Ok(()) };
    let mark = p.st[root].row_marks[mark].clone();
    add_mark_columns(p, root, &mark, before, was_parent)
}

/// `RELATION_IS_OTHER_TEMP`.
fn is_of_another_session(p: &mut Planner<'_>, relation: &Relation) -> SqlResult<bool> {
    Ok(relation.persistence == pg_class::RELPERSISTENCE_TEMP
        && is_other_temp_namespace(p.s, relation.namespace)?)
}

/// The columns the marks of the children need and that of their parent did not.
fn add_mark_columns(
    p: &mut Planner<'_>,
    root: RootId,
    mark: &PlanRowMark,
    before: i32,
    was_parent: bool,
) -> SqlResult<()> {
    let (rti, id, now) = (mark.rti as i32, mark.rowmark_id, mark.all_mark_types);
    let mut vars: Vec<(Node, String)> = Vec::new();
    if now & !COPY != 0 && before & !COPY == 0 {
        vars.push((system_column(rti, CTID)?.into(), format!("ctid{id}")));
    }
    if now & COPY != 0 && before & COPY == 0 {
        let rte = p.st[root].rte(rti)?.clone();
        vars.push((whole_row_var(p.s, &rte, rti)?, format!("wholerow{id}")));
    }
    if !was_parent {
        vars.push((system_column(rti, TABLE_OID)?.into(), format!("tableoid{id}")));
    }
    let tlist = &mut p.st[root].processed_tlist;
    for (var, name) in &vars {
        tlist.push(make_entry(var.clone(), tlist.len() + 1, Some(name.clone()), true).into());
    }
    let vars: Vec<Node> = vars.into_iter().map(|(var, _)| var).collect();
    add_vars_to_targetlist(p, root, &vars, &Relids::singleton(0))
}

/// `expand_partitioned_rtentry`: only the partitions that can have rows the query wants are made.
fn expand_partitioned(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    parent: &Rc<Relation>,
    mark: Option<usize>,
) -> SqlResult<()> {
    p.s.check_stack()?;
    let Some(part) = p.st[rel].part.clone() else {
        return Err(SqlError::internal("a partitioned table without what is known of it"));
    };
    let count = part.desc.oids.len();
    if count == 0 {
        return Ok(());
    }
    let mut live = plan_time_partitions(p, rel)?;
    p.st[rel].live_parts = live.clone();
    p.st[rel].part_rels = vec![None; count];
    let rti = p.st[rel].relid;
    let rte = p.st[root].rte(rti)?.clone();
    for i in live.clone().iter() {
        let oid = part.desc.oids[i];
        p.s.txn().lock_table(p.s, oid, rte.rellockmode, WaitPolicy::Block)?;
        // It may have been dropped since its parent was looked at.
        let Some(table) = p.s.catalog().relation(p.s, oid)? else {
            live.remove(i);
            p.st[rel].live_parts = live.clone();
            continue;
        };
        if is_of_another_session(p, &table)? {
            return Err(SqlError::internal(
                "temporary relation from another session found as partition",
            ));
        }
        let child = expand_child(p, root, (rti, &rte, parent), mark, &table)?;
        let child = build_simple_rel(p, root, child, Some(rel))?;
        p.st[rel].part_rels[i] = Some(child);
        let relids = p.st[rel].all_partrels.union(&p.st[child].relids);
        p.st[rel].all_partrels = relids;
        if table.kind == pg_class::RELKIND_PARTITIONED_TABLE {
            expand_partitioned(p, root, child, &table, mark)?;
        }
    }
    Ok(())
}

/// `expand_single_inheritance_child`: a child in the range table. Gives its number.
fn expand_child(
    p: &mut Planner<'_>,
    root: RootId,
    (parent_rti, parent_rte, parent): (i32, &RangeTblEntry, &Relation),
    mark: Option<usize>,
    child: &Rc<Relation>,
) -> SqlResult<i32> {
    let partitioned = child.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    let rti = p.st[root].parse.rtable.len() as i32 + 1;
    if child.oid != parent.oid {
        find_not_null_columns(p, child.oid)?;
    }
    let info = make_append_rel_info(parent, child, parent_rti, rti)?;
    let names = parent_rte.eref.as_ref();
    // The columns have the names the query gives to those of the parent.
    let given = names.map(|e| &e.colnames[..]).unwrap_or_default();
    let name = |(i, column): (usize, &teseladb_rel_core::Attribute)| -> Node {
        let of_parent = usize::try_from(info.parent_colnos[i]).ok().and_then(|n| n.checked_sub(1));
        match of_parent.and_then(|n| given.get(n)) {
            _ if column.dropped => Node::String(String::new()),
            Some(name) => name.clone(),
            None => Node::String(column.name.to_string()),
        }
    };
    let alias = Box::new(Alias {
        aliasname: names.and_then(|e| e.aliasname.clone()),
        colnames: child.desc.attributes.iter().enumerate().map(name).collect(),
    });
    let rte = RangeTblEntry {
        relid: child.oid,
        relkind: child.kind,
        inh: partitioned,
        security_quals: Vec::new(),
        perminfoindex: 0,
        alias: Some(alias.clone()),
        eref: Some(alias),
        ..parent_rte.clone()
    };
    p.st[root].parse.rtable.push(rte.clone().into());
    note_child(p, root, info);
    if let Some(mark) = mark {
        let top = p.st[root].row_marks[mark].clone();
        let mark_type = row_mark_type(p.s, &rte, top.strength)?;
        let all_mark_types = 1 << mark_type as i32;
        p.st[root].row_marks[mark].all_mark_types |= all_mark_types;
        p.st[root].row_marks.push(PlanRowMark {
            rti: rti as u32,
            prti: top.rti,
            mark_type,
            all_mark_types,
            is_parent: partitioned,
            ..top
        });
    }
    if p.st[root].all_result_relids.contains(parent_rti as usize) {
        p.st[root].all_result_relids.insert(rti as usize);
        if !partitioned {
            p.st[root].leaf_result_relids.insert(rti as usize);
            add_row_identity_var(p, root, system_column(rti, TABLE_OID)?, rti, "tableoid")?;
            add_row_identity_columns(p, root, rti, child)?;
        }
    }
    Ok(rti)
}

/// Keeps how the columns of a parent go to a child found now.
fn note_child(p: &mut Planner<'_>, root: RootId, info: AppendRelInfo) {
    let r = &mut p.st[root];
    r.append_rel_list.push(info.clone());
    let at = info.child_relid as usize;
    if r.append_rels.len() <= at {
        r.append_rels.resize(at + 1, None);
    }
    r.append_rels[at] = Some(Rc::new(info));
}

/// `expand_appendrel_subquery`: the parts of a `UNION ALL`, which are in the range table already.
fn expand_appendrel_subquery(
    p: &mut Planner<'_>,
    root: RootId,
    rel: RelId,
    rti: i32,
) -> SqlResult<()> {
    for info in children_of(p.st, root, rti) {
        let relid = info.child_relid as i32;
        let child = build_simple_rel(p, root, relid, Some(rel))?;
        if p.st[root].rte(relid)?.inh {
            expand(p, root, child)?;
        }
    }
    Ok(())
}

/// `apply_child_basequals`: the conditions of a parent over a child. `false` when one of them never holds there.
pub fn apply_child_basequals(
    p: &mut Planner<'_>,
    root: RootId,
    parent: RelId,
    child: RelId,
    info: &Rc<AppendRelInfo>,
) -> SqlResult<bool> {
    let mut quals = Vec::new();
    let mut least = NO_SECURITY;
    for rinfo in p.st[parent].baserestrictinfo.clone() {
        let of = &p.st[rinfo];
        let place = RestrictPlace {
            is_pushed_down: of.is_pushed_down,
            has_clone: of.has_clone,
            is_clone: of.is_clone,
            security_level: of.security_level,
            ..RestrictPlace::default()
        };
        let mut clause = of.clause.clone();
        adjust_attrs(p, root, std::slice::from_ref(info), &mut clause)?;
        let clause = eval_const_expressions(p.s, Some(&mut p.st.view(root)), None, clause)?;
        if let Node::Const(c) = &clause {
            if c.constvalue.as_ref().map_or(Ok(false), |v| v.as_bool())? {
                continue;
            }
            return Ok(false);
        }
        for one in ands_implicit(Some(clause)) {
            let pseudoconstant =
                !contain_vars_of_level(&one, 0)? && !contain_volatile_functions(p.s, &one)?;
            p.st[root].has_pseudo_constant_quals |= pseudoconstant;
            let place = RestrictPlace { pseudoconstant, ..place.clone() };
            quals.push(make_restrictinfo(p, root, one, &place)?);
            least = least.min(place.security_level);
        }
    }
    // A view under a `UNION ALL` can have conditions that go before those of the query.
    let security = p.st[root].rte(p.st[child].relid)?.security_quals.clone();
    for (level, quals_of_level) in security.into_iter().enumerate() {
        let security_level = level as u32;
        for one in quals_of(Some(quals_of_level)) {
            let place =
                RestrictPlace { is_pushed_down: true, security_level, ..RestrictPlace::default() };
            quals.push(make_restrictinfo(p, root, one, &place)?);
            least = least.min(security_level);
        }
    }
    p.st[child].baserestrictinfo = quals;
    p.st[child].baserestrict_min_security = least;
    Ok(true)
}
