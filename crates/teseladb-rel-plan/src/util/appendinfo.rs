//! Translated from optimizer/util/appendinfo.c of the reference (see NOTICE): the expressions over a table as those over each
//! of its children, and the columns that say which row is changed when the rows are of several tables.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::ids::pg_type::{OIDOID, RECORDOID};
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AppendRelInfo, CmdType, CoercionForm, ConvertRowtypeExpr, Node, ROWID_VAR, RowExpr, Var,
};

use super::make::{column_var, constant};
use super::walk::{Mutate, mutate, mutate_children};
use super::width::type_average_width;
use crate::foreign;
use crate::info::clause::OrClause;
use crate::info::target::{PathTarget, make_entry};
use crate::info::{Planner, RelId, Relids, RinfoId, RootId, RowIdentityVarInfo, State};
use crate::plan::initsplan::build_base_rel_tlists;

/// `TableOidAttributeNumber`: the column that says which table a row is of.
pub const TABLE_OID: i16 = -6;
/// `SelfItemPointerAttributeNumber`: the column that says which row it is.
pub const CTID: i16 = -1;

/// `make_append_rel_info`: which column of a child each one of its parent is.
pub fn make_append_rel_info(
    parent: &Relation,
    child: &Relation,
    parent_relid: i32,
    child_relid: i32,
) -> SqlResult<AppendRelInfo> {
    let mut info = AppendRelInfo {
        parent_relid: parent_relid as u32,
        child_relid: child_relid as u32,
        parent_reltype: parent.row.oid(pg_class::RELTYPE)?,
        child_reltype: child.row.oid(pg_class::RELTYPE)?,
        translated_vars: Vec::with_capacity(parent.desc.len()),
        num_child_cols: child.desc.len() as i32,
        parent_colnos: vec![0; child.desc.len()],
        parent_reloid: parent.oid,
    };
    // `make_inh_translation_list`. The columns are nearly always in the same places.
    let mut next = 0;
    for (i, column) in parent.desc.attributes.iter().enumerate() {
        if column.dropped {
            info.translated_vars.push(Node::Null);
            continue;
        }
        let is_it = |c: &teseladb_rel_core::Attribute| !c.dropped && c.name == column.name;
        let all = &child.desc.attributes;
        let place = if all.get(next).is_some_and(is_it) {
            next
        } else {
            all.iter().position(is_it).ok_or_else(|| {
                SqlError::internal(format!(
                    "could not find inherited attribute \"{}\" of relation \"{}\"",
                    column.name, child.name
                ))
            })?
        };
        let found = &all[place];
        let wrong = |what: &str| {
            SqlError::new(
                states::INVALID_COLUMN_DEFINITION,
                format!(
                    "attribute \"{}\" of relation \"{}\" does not match parent's {what}",
                    column.name, child.name
                ),
            )
        };
        if (column.type_oid, column.type_mod) != (found.type_oid, found.type_mod) {
            return Err(wrong("type"));
        }
        if column.collation != found.collation {
            return Err(wrong("collation"));
        }
        let of = (column.type_oid, column.type_mod, column.collation);
        info.translated_vars.push(column_var(child_relid, place as i16 + 1, of));
        info.parent_colnos[place] = i as i16 + 1;
        next = place + 1;
    }
    Ok(info)
}

/// The columns of the parents as those of the children.
struct Translate<'a, 'b> {
    p: &'a mut Planner<'b>,
    root: RootId,
    infos: &'a [Rc<AppendRelInfo>],
}

fn no_attribute(attno: i16, info: &AppendRelInfo) -> SqlError {
    let of = info.parent_reloid;
    SqlError::internal(format!("attribute {attno} of relation {of} does not exist"))
}

impl Translate<'_, '_> {
    fn var(&mut self, var: &mut Var) -> SqlResult<Option<Node>> {
        let parent = self.infos.iter().find(|i| i.parent_relid as i32 == var.varno);
        let Some(info) = parent.cloned() else {
            return if var.varno == ROWID_VAR { self.row_identity(var) } else { Ok(None) };
        };
        var.varno = info.child_relid as i32;
        var.varnosyn = 0;
        var.varattnosyn = 0;
        if var.varattno < 0 {
            return Ok(None);
        }
        let plain = || {
            if var.varreturningtype != Default::default() {
                return Err(SqlError::internal("failed to apply returningtype to a non-Var"));
            }
            if !var.varnullingrels.is_empty() {
                return Err(SqlError::internal("failed to apply nullingrels to a non-Var"));
            }
            Ok(())
        };
        if var.varattno > 0 {
            let of_child = info.translated_vars.get(var.varattno as usize - 1);
            let mut new = of_child
                .filter(|n| **n != Node::Null)
                .cloned()
                .ok_or_else(|| no_attribute(var.varattno, &info))?;
            match &mut new {
                Node::Var(v) => {
                    v.varreturningtype = var.varreturningtype;
                    v.varnullingrels = v.varnullingrels.union(&var.varnullingrels);
                }
                _ => plain()?,
            }
            return Ok(Some(new));
        }
        if info.child_reltype.is_valid() {
            if info.parent_reltype == info.child_reltype {
                return Ok(None);
            }
            // The whole row is made one of the parent.
            let whole = Var { vartype: info.child_reltype, ..var.clone() };
            let convert = ConvertRowtypeExpr {
                arg: Some(whole.into()),
                resulttype: info.parent_reltype,
                convertformat: CoercionForm::CoerceImplicitCast,
                location: -1,
            };
            return Ok(Some(convert.into()));
        }
        plain()?;
        let names = self.p.st[self.root].rte(info.parent_relid as i32)?.eref.as_ref();
        let row = RowExpr {
            args: info.translated_vars.clone(),
            row_typeid: var.vartype,
            row_format: CoercionForm::CoerceImplicitCast,
            colnames: names.map(|e| e.colnames.clone()).unwrap_or_default(),
            location: -1,
        };
        Ok(Some(row.into()))
    }

    /// A column that says which row it is, if the translation is to one of the tables that are written.
    fn row_identity(&mut self, var: &Var) -> SqlResult<Option<Node>> {
        let root = &self.p.st[self.root];
        let children = self.infos.iter().map(|i| i.child_relid as usize);
        let mut leaves = children.filter(|c| root.leaf_result_relids.contains(*c));
        let Some(leaf) = leaves.next() else { return Ok(None) };
        if leaves.next().is_some() {
            return Err(SqlError::internal("cannot translate to multiple leaf relids"));
        }
        let info = &root.row_identity_vars[var.varattno as usize - 1];
        if info.rowidrels.contains(leaf) {
            let (varnosyn, varattnosyn) = (0, 0);
            let found = info.rowidvar.clone();
            return Ok(Some(Var { varno: leaf as i32, varnosyn, varattnosyn, ..found }.into()));
        }
        // This table does not have it.
        constant(self.p.s, var.vartype, var.vartypmod, var.varcollid, None).map(|c| Some(c.into()))
    }
}

impl Mutate for Translate<'_, '_> {
    fn node(&mut self, node: &mut Node) -> SqlResult<()> {
        match node {
            Node::Var(var) => {
                if var.varlevelsup == 0
                    && let Some(new) = self.var(var)?
                {
                    *node = new;
                }
                return Ok(());
            }
            Node::CurrentOfExpr(e) => {
                if let Some(i) = self.infos.iter().find(|i| i.parent_relid == e.cvarno) {
                    e.cvarno = i.child_relid;
                }
                return Ok(());
            }
            _ => {}
        }
        mutate_children(node, self)?;
        if let Node::PlaceHolderVar(phv) = node
            && phv.phlevelsup == 0
        {
            phv.phrels = child_relids(&phv.phrels, self.infos);
        }
        Ok(())
    }
}

/// `adjust_appendrel_attrs`, of one expression.
pub fn adjust_attrs(
    p: &mut Planner<'_>,
    root: RootId,
    infos: &[Rc<AppendRelInfo>],
    node: &mut Node,
) -> SqlResult<()> {
    mutate(node, &mut Translate { p, root, infos })
}

/// The same of several.
pub fn adjust_all(
    p: &mut Planner<'_>,
    root: RootId,
    infos: &[Rc<AppendRelInfo>],
    nodes: &[Node],
) -> SqlResult<Vec<Node>> {
    let mut nodes = nodes.to_vec();
    nodes.iter_mut().try_for_each(|n| adjust_attrs(p, root, infos, n))?;
    Ok(nodes)
}

/// The same of what a path gives.
pub fn adjust_target(
    p: &mut Planner<'_>,
    root: RootId,
    infos: &[Rc<AppendRelInfo>],
    target: &PathTarget,
) -> SqlResult<PathTarget> {
    let exprs = adjust_all(p, root, infos, &target.exprs)?;
    Ok(PathTarget { exprs, ..target.clone() })
}

/// The same of a condition: what depends on the table is not known of the new one.
pub fn adjust_rinfo(
    p: &mut Planner<'_>,
    root: RootId,
    infos: &[Rc<AppendRelInfo>],
    rinfo: RinfoId,
) -> SqlResult<RinfoId> {
    fn arms(
        p: &mut Planner<'_>,
        root: RootId,
        infos: &[Rc<AppendRelInfo>],
        clause: &OrClause,
    ) -> SqlResult<OrClause> {
        let mut all = |list: &[OrClause]| -> SqlResult<Vec<_>> {
            list.iter().map(|c| arms(p, root, infos, c)).collect()
        };
        Ok(match clause {
            OrClause::Or(list) => OrClause::Or(all(list)?),
            OrClause::And(list) => OrClause::And(all(list)?),
            OrClause::Rinfo(id) => OrClause::Rinfo(adjust_rinfo(p, root, infos, *id)?),
        })
    }
    let mut new = p.st[rinfo].clone();
    adjust_attrs(p, root, infos, &mut new.clause)?;
    new.orclause = new.orclause.map(|c| arms(p, root, infos, &c)).transpose()?;
    for relids in [
        &mut new.clause_relids,
        &mut new.required_relids,
        &mut new.outer_relids,
        &mut new.left_relids,
        &mut new.right_relids,
    ] {
        *relids = child_relids(relids, infos);
    }
    new.eval_cost = None;
    (new.norm_selec, new.outer_selec) = (None, None);
    (new.left_em, new.right_em) = (None, None);
    new.scansel_cache.clear();
    (new.left_bucketsize, new.right_bucketsize) = (None, None);
    (new.left_mcvfreq, new.right_mcvfreq) = (None, None);
    Ok(p.st.add_rinfo(new))
}

/// The relations between a child and one it comes from at any depth, from the nearest to that one to the child.
fn descent(st: &State, child: RelId, parent: RelId) -> SqlResult<Vec<RelId>> {
    let mut steps = vec![child];
    let mut at = child;
    while st[at].parent != Some(parent) {
        at = st[at]
            .parent
            .ok_or_else(|| SqlError::internal("childrel is not a child of parentrel"))?;
        steps.push(at);
    }
    steps.reverse();
    Ok(steps)
}

/// `adjust_appendrel_attrs_multilevel`: an expression over a relation as one over a child of it at any depth.
pub fn adjust_attrs_multilevel(
    p: &mut Planner<'_>,
    root: RootId,
    node: &mut Node,
    child: RelId,
    parent: RelId,
) -> SqlResult<()> {
    for step in descent(p.st, child, parent)? {
        let infos = find_appinfos(p.st, root, &p.st[step].relids)?;
        adjust_attrs(p, root, &infos, node)?;
    }
    Ok(())
}

/// The same of a condition.
pub fn adjust_rinfo_multilevel(
    p: &mut Planner<'_>,
    root: RootId,
    mut rinfo: RinfoId,
    child: RelId,
    parent: RelId,
) -> SqlResult<RinfoId> {
    for step in descent(p.st, child, parent)? {
        let infos = find_appinfos(p.st, root, &p.st[step].relids)?;
        rinfo = adjust_rinfo(p, root, &infos, rinfo)?;
    }
    Ok(rinfo)
}

/// `adjust_child_relids`.
pub fn child_relids(relids: &Relids, infos: &[Rc<AppendRelInfo>]) -> Relids {
    let mut new = relids.clone();
    for info in infos {
        if relids.contains(info.parent_relid as usize) {
            new.remove(info.parent_relid as usize);
            new.insert(info.child_relid as usize);
        }
    }
    new
}

/// `adjust_child_relids_multilevel`.
pub fn child_relids_multilevel(
    st: &State,
    root: RootId,
    relids: &Relids,
    child: RelId,
    parent: RelId,
) -> SqlResult<Relids> {
    let mut relids = relids.clone();
    if !relids.overlaps(&st[parent].relids) {
        return Ok(relids);
    }
    for step in descent(st, child, parent)? {
        relids = child_relids(&relids, &find_appinfos(st, root, &st[step].relids)?);
    }
    Ok(relids)
}

/// `adjust_inherited_attnums`.
fn child_columns(columns: &[i32], info: &AppendRelInfo) -> SqlResult<Vec<i32>> {
    let of = |column: &i32| {
        let place = usize::try_from(*column).ok().and_then(|n| n.checked_sub(1));
        match place.and_then(|n| info.translated_vars.get(n)) {
            Some(Node::Var(v)) => Ok(i32::from(v.varattno)),
            _ => Err(no_attribute(*column as i16, info)),
        }
    };
    columns.iter().map(of).collect()
}

/// `adjust_inherited_attnums_multilevel`: the numbers of some columns of a table in a child of it at any depth.
pub fn child_columns_multilevel(
    st: &State,
    root: RootId,
    columns: &[i32],
    child: i32,
    top: i32,
) -> SqlResult<Vec<i32>> {
    let known = st[root].append_rels.get(child as usize).and_then(Option::as_ref);
    let info = known.ok_or_else(|| no_child(child))?;
    let parent = info.parent_relid as i32;
    if parent == top {
        return child_columns(columns, info);
    }
    child_columns(&child_columns_multilevel(st, root, columns, parent, top)?, info)
}

fn no_child(relid: i32) -> SqlError {
    SqlError::internal(format!("child rel {relid} not found in append_rel_array"))
}

/// `find_appinfos_by_relids`: how the columns go to the children in a set.
pub fn find_appinfos(
    st: &State,
    root: RootId,
    relids: &Relids,
) -> SqlResult<Vec<Rc<AppendRelInfo>>> {
    let mut found = Vec::with_capacity(relids.len());
    for relid in relids.iter() {
        match st[root].append_rels.get(relid).and_then(Option::as_ref) {
            Some(info) => found.push(info.clone()),
            // It is an outer join.
            None if st[root].base_rel_opt(relid as i32).is_none() => {}
            None => return Err(no_child(relid as i32)),
        }
    }
    Ok(found)
}

/// `find_childrel_parents`: the relations a child comes from, at any depth.
pub fn parents_of(st: &State, root: RootId, rel: RelId) -> Relids {
    let mut found = Relids::new();
    let mut at = st[rel].relid as usize;
    while let Some(info) = st[root].append_rels.get(at).and_then(Option::as_ref) {
        at = info.parent_relid as usize;
        found.insert(at);
    }
    found
}

/// The children of a relation of the range table, in the order they were found.
pub fn children_of(st: &State, root: RootId, parent: i32) -> Vec<Rc<AppendRelInfo>> {
    let r = &st[root];
    let of_it = r.append_rel_list.iter().filter(|i| i.parent_relid as i32 == parent);
    of_it.filter_map(|i| r.append_rels.get(i.child_relid as usize).cloned().flatten()).collect()
}

/// `add_row_identity_var`: a column that says which row of a table is written.
pub fn add_row_identity_var(
    p: &mut Planner<'_>,
    root: RootId,
    var: Var,
    rtindex: i32,
    name: &str,
) -> SqlResult<()> {
    let result = p.st[root].parse.result_relation;
    let add = |st: &mut State, var: Var| {
        let tlist = &mut st[root].processed_tlist;
        let entry = make_entry(var.into(), tlist.len() + 1, Some(name.into()), true);
        tlist.push(entry.into());
    };
    if rtindex == result {
        add(p.st, var);
        return Ok(());
    }
    // The tables that have the same share it, and the plan gives it in one column.
    let mut rowidvar = Var { varno: ROWID_VAR, ..var };
    let known = p.st[root].row_identity_vars.iter_mut().find(|i| i.rowidname == name);
    if let Some(known) = known {
        if known.rowidvar != rowidvar {
            let text = format!("conflicting uses of row-identity name \"{name}\"");
            return Err(SqlError::internal(text));
        }
        known.rowidrels.insert(rtindex as usize);
        return Ok(());
    }
    let info = RowIdentityVarInfo {
        rowidvar: rowidvar.clone(),
        rowidwidth: type_average_width(p.s, rowidvar.vartype, rowidvar.vartypmod)?,
        rowidname: name.into(),
        rowidrels: Relids::singleton(rtindex as usize),
    };
    p.st[root].row_identity_vars.push(info);
    rowidvar.varattno = p.st[root].row_identity_vars.len() as i16;
    add(p.st, rowidvar);
    Ok(())
}

/// A column of the system of a table, as the reference makes it.
pub fn system_column(varno: i32, attno: i16) -> SqlResult<Var> {
    let vartype = match attno {
        CTID => teseladb_rel_core::ids::pg_type::TIDOID,
        TABLE_OID => OIDOID,
        _ => return Err(SqlError::internal(format!("invalid system attribute number {attno}"))),
    };
    Ok(Var {
        varno,
        varattno: attno,
        vartype,
        vartypmod: -1,
        varnosyn: varno as u32,
        varattnosyn: attno,
        location: -1,
        ..Var::default()
    })
}

/// The name of the column with a whole row.
const WHOLE_ROW: &str = "wholerow";

/// `add_row_identity_columns`: which row of a table is changed or deleted.
pub fn add_row_identity_columns(
    p: &mut Planner<'_>,
    root: RootId,
    rtindex: i32,
    relation: &Rc<Relation>,
) -> SqlResult<()> {
    match relation.kind {
        pg_class::RELKIND_RELATION
        | pg_class::RELKIND_MATVIEW
        | pg_class::RELKIND_PARTITIONED_TABLE => {
            add_row_identity_var(p, root, system_column(rtindex, CTID)?, rtindex, "ctid")
        }
        pg_class::RELKIND_FOREIGN_TABLE => {
            let (mut columns, whole) = foreign::row_identity(p, root, rtindex, relation)?;
            // Its own columns can have the same one already.
            if whole && !columns.iter().any(|(_, name)| name == WHOLE_ROW) {
                let row = column_var(rtindex, 0, (RECORDOID, -1, Oid::INVALID));
                columns.push((row, WHOLE_ROW.into()));
            }
            for (node, name) in columns {
                let Node::Var(var) = node else {
                    return Err(SqlError::internal("the identity of a row is not a column"));
                };
                add_row_identity_var(p, root, *var, rtindex, &name)?;
            }
            Ok(())
        }
        // The rewriter has added the row of a view.
        _ => Ok(()),
    }
}

/// `distribute_row_identity_vars`: once the children are known, their common columns are asked of the table that is written.
pub fn distribute_row_identity_vars(p: &mut Planner<'_>, root: RootId) -> SqlResult<()> {
    let parse = &p.st[root].parse;
    let result = parse.result_relation;
    let writes =
        matches!(parse.command_type, CmdType::CmdUpdate | CmdType::CmdDelete | CmdType::CmdMerge);
    if !writes || !p.st[root].rte(result)?.inh {
        return Ok(());
    }
    if p.st[root].row_identity_vars.is_empty() {
        // Every child was left out, and the plan still needs the columns.
        let relation = p.s.relation(p.st[root].rte(result)?.relid)?;
        add_row_identity_columns(p, root, result, &relation)?;
        return build_base_rel_tlists(p, root);
    }
    let target = p.st[root].base_rel(result)?;
    for node in p.st[root].processed_tlist.clone() {
        if let Node::TargetEntry(e) = node
            && let Some(Node::Var(v)) = e.expr
            && v.varno == ROWID_VAR
        {
            Rc::make_mut(&mut p.st[target].reltarget).exprs.push(Node::Var(v));
        }
    }
    Ok(())
}

/// `get_translated_update_targetlist`: what is given for a child of the table that is written.
pub fn translated_update_targetlist(
    p: &mut Planner<'_>,
    root: RootId,
    relid: i32,
) -> SqlResult<(Vec<Node>, Vec<i32>)> {
    let r = &p.st[root];
    let (mut tlist, colnos) = (r.processed_tlist.clone(), r.update_colnos.clone());
    let result = r.parse.result_relation;
    if relid == result {
        return Ok((tlist, colnos));
    }
    let (child, parent) = (r.base_rel(relid)?, r.base_rel(result)?);
    for node in &mut tlist {
        adjust_attrs_multilevel(p, root, node, child, parent)?;
    }
    Ok((tlist, child_columns_multilevel(p.st, root, &colnos, relid, result)?))
}

/// The type of the rows of a table, for the column that is all of them.
pub fn row_type(s: &mut Session, relation: Oid) -> SqlResult<Oid> {
    let relation = s.relation(relation)?;
    let of = relation.row.oid(pg_class::RELTYPE)?;
    if of.is_valid() {
        return Ok(of);
    }
    Err(SqlError::new(
        states::WRONG_OBJECT_TYPE,
        format!("relation \"{}\" does not have a composite type", relation.name),
    ))
}
