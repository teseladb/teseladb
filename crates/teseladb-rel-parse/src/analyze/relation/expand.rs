//! Translated from expandRTE, expandNSItemAttrs, get_rte_attribute_name and get_rte_attribute_is_dropped of
//! parser/parse_relation.c, makeWholeRowVar of nodes/makefuncs.c and transformWholeRowRef of parser/parse_expr.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::lsyscache::{
    get_attname, get_rel_name, get_rel_type_id, type_is_rowtype,
};
use teseladb_rel_core::ids::{CacheId, pg_attribute, pg_type as t};
use teseladb_rel_core::result_type::ResultClass;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::typing::{Typed, describe, expr_type, need};
use teseladb_rel_nodes::{
    ACL_SELECT, CoercionForm, Node, RTEKind, RangeTblEntry, RangeTblFunction, RowExpr, TargetEntry,
    Var, VarReturningType,
};

use super::add::list_types;
use super::mark_read;
use crate::analyze::build::null_const;
use crate::analyze::result::expr_result_type;
use crate::analyze::state::{NsItem, ParseState};

/// What the columns of an entry are given with.
#[derive(Clone, Copy, Debug, Default)]
pub struct Expansion {
    /// The place of the entry in the range table.
    pub rtindex: i32,
    /// How many queries up it is.
    pub up: u32,
    /// Whether the columns are of the old or the new row.
    pub returning: VarReturningType,
    /// Where they were written.
    pub location: i32,
    /// Whether the dropped columns are given too, as nulls without a name.
    pub dropped: bool,
}

impl Expansion {
    fn var(&self, number: usize, is: Typed) -> Var {
        let varattno = i16::try_from(number).unwrap_or(i16::MAX);
        Var {
            varno: self.rtindex,
            varattno,
            vartype: is.oid,
            vartypmod: is.modifier,
            varcollid: is.collation,
            varlevelsup: self.up,
            varreturningtype: self.returning,
            varnosyn: self.rtindex as u32,
            varattnosyn: varattno,
            location: self.location,
            ..Var::default()
        }
    }
}

/// The columns of an entry of a range table, with their names.
pub fn entry_columns(
    s: &mut Session,
    entry: &RangeTblEntry,
    how: Expansion,
) -> SqlResult<Vec<(String, Node)>> {
    let names: Vec<String> = entry
        .eref
        .iter()
        .flat_map(|a| &a.colnames)
        .map(|n| n.as_string().unwrap_or_default().to_owned())
        .collect();
    let name = |n: usize| names.get(n).cloned().unwrap_or_default();
    let mut found = Vec::with_capacity(names.len());
    match entry.rtekind {
        RTEKind::RteRelation => {
            let desc = s.relation(entry.relid)?.desc.clone();
            desc_columns(s, &desc, desc.len(), 0, &names, how, &mut found)?;
        }
        RTEKind::RteSubquery => {
            let query = entry.subquery.as_deref();
            let list = query.map(|q| q.target_list.as_slice()).unwrap_or_default();
            for (n, column) in shown_columns(list).enumerate() {
                let is = describe(s, need(column.expr.as_ref())?)?;
                found.push((name(n), how.var(n + 1, is).into()));
            }
        }
        RTEKind::RteFunction => {
            let mut done = 0;
            for function in &entry.functions {
                let Node::RangeTblFunction(function) = function else { continue };
                function_columns(s, function, done, &names, how, &mut found)?;
                done += function.funccolcount as usize;
            }
            if entry.funcordinality {
                let is = Typed { oid: t::INT8OID, modifier: -1, collation: Oid::INVALID };
                let var = Var { location: -1, ..how.var(done + 1, is) };
                found.push((names.last().cloned().unwrap_or_default(), var.into()));
            }
        }
        RTEKind::RteJoin => {
            for (n, var) in entry.joinaliasvars.iter().enumerate() {
                match var {
                    Node::Null if how.dropped => found.push(dropped_column(s)?),
                    Node::Null => {}
                    Node::Var(v) => {
                        let var = Var {
                            varlevelsup: how.up,
                            varreturningtype: how.returning,
                            location: how.location,
                            ..(**v).clone()
                        };
                        found.push((name(n), var.into()));
                    }
                    other => {
                        let is = describe(s, other)?;
                        found.push((name(n), how.var(n + 1, is).into()));
                    }
                }
            }
        }
        RTEKind::RteTablefunc
        | RTEKind::RteValues
        | RTEKind::RteCte
        | RTEKind::RteNamedtuplestore => {
            let types = list_types(&entry.coltypes, &entry.coltypmods, &entry.colcollations);
            for (n, is) in types.into_iter().enumerate() {
                if is.oid.is_valid() {
                    found.push((name(n), how.var(n + 1, is).into()));
                } else if how.dropped {
                    found.push(dropped_column(s)?);
                }
            }
        }
        // They have no columns a statement can name.
        RTEKind::RteResult | RTEKind::RteGroup => {}
    }
    Ok(found)
}

/// The columns of a list that are of the row, and not only for its order.
pub(crate) fn shown_columns(list: &[Node]) -> impl Iterator<Item = &TargetEntry> {
    list.iter().filter_map(|n| match n {
        Node::TargetEntry(column) if !column.resjunk => Some(&**column),
        _ => None,
    })
}

fn dropped_column(s: &mut Session) -> SqlResult<(String, Node)> {
    Ok((String::new(), null_const(s, t::INT4OID, -1, Oid::INVALID)?.into()))
}

fn desc_columns(
    s: &mut Session,
    desc: &TupleDesc,
    count: usize,
    offset: usize,
    names: &[String],
    how: Expansion,
    found: &mut Vec<(String, Node)>,
) -> SqlResult<()> {
    for (n, column) in desc.attributes.iter().take(count).enumerate() {
        if column.dropped {
            if how.dropped {
                found.push(dropped_column(s)?);
            }
            continue;
        }
        let name = names.get(offset + n).cloned().unwrap_or_else(|| column.name.to_string());
        let (oid, modifier) = (column.type_oid, column.type_mod);
        let is = Typed { oid, modifier, collation: column.collation };
        found.push((name, how.var(offset + n + 1, is).into()));
    }
    Ok(())
}

fn function_columns(
    s: &mut Session,
    function: &RangeTblFunction,
    offset: usize,
    names: &[String],
    how: Expansion,
    found: &mut Vec<(String, Node)>,
) -> SqlResult<()> {
    let name = |n: usize| names.get(offset + n).cloned().unwrap_or_default();
    if !function.funccolnames.is_empty() {
        let types = list_types(
            &function.funccoltypes,
            &function.funccoltypmods,
            &function.funccolcollations,
        );
        let columns = types.into_iter().enumerate();
        found.extend(columns.map(|(n, is)| (name(n), how.var(offset + n + 1, is).into())));
        return Ok(());
    }
    let expr = need(function.funcexpr.as_ref())?;
    let result = expr_result_type(s, expr)?;
    match (result.class, result.desc) {
        (ResultClass::Composite | ResultClass::CompositeDomain, Some(desc)) => {
            let count = function.funccolcount as usize;
            desc_columns(s, &desc, count, offset, names, how, found)
        }
        (ResultClass::Scalar, _) => {
            let is = Typed { oid: result.oid, ..describe(s, expr)? };
            found.push((name(0), how.var(offset + 1, is).into()));
            Ok(())
        }
        _ => Err(SqlError::internal("function in FROM has unsupported return type")),
    }
}

/// The columns `*` gives of an entry, each with its name. The privilege to read them is asked for.
pub fn expand_item(
    p: &mut ParseState<'_>,
    item: &NsItem,
    up: u32,
    location: i32,
) -> SqlResult<Vec<(String, Var)>> {
    let columns = p.columns_of(item, up, location);
    let level = p.level_mut(up)?;
    if level.entry(item.rtindex)?.rtekind == RTEKind::RteRelation {
        // Also for a table without columns.
        level.permission(item.rtindex)?.required_perms |= ACL_SELECT;
    }
    for (_, var) in &columns {
        mark_read(p, var)?;
    }
    Ok(columns)
}

/// The name of a column of an entry, as its alias says it.
pub fn attribute_name(s: &mut Session, entry: &RangeTblEntry, attno: i16) -> SqlResult<String> {
    if attno == 0 {
        return Ok("*".to_owned());
    }
    let nth = |alias: &Option<Box<teseladb_rel_nodes::Alias>>| {
        let place = usize::try_from(attno).ok()?.checked_sub(1)?;
        alias.as_deref()?.colnames.get(place)?.as_string().map(str::to_owned)
    };
    if let Some(name) = nth(&entry.alias) {
        return Ok(name);
    }
    if entry.rtekind == RTEKind::RteRelation {
        return Ok(get_attname(s, entry.relid, attno, false)?.unwrap_or_default());
    }
    nth(&entry.eref).ok_or_else(|| {
        let name = entry.eref.as_deref().and_then(|a| a.aliasname.as_deref()).unwrap_or_default();
        SqlError::internal(format!("invalid attnum {attno} for rangetable entry {name}"))
    })
}

/// Whether a column of an entry was dropped after the query was kept.
pub fn is_dropped(s: &mut Session, entry: &RangeTblEntry, attno: i16) -> SqlResult<bool> {
    let place = usize::try_from(attno).ok().and_then(|n| n.checked_sub(1));
    let invalid = || SqlError::internal(format!("invalid varattno {attno}"));
    let missing = || {
        let name = entry.eref.as_deref().and_then(|a| a.aliasname.as_deref()).unwrap_or_default();
        let message = format!("column {attno} of relation \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_COLUMN, message)
    };
    Ok(match entry.rtekind {
        RTEKind::RteRelation => {
            let row = s.lookup(CacheId::Attnum, &[entry.relid.into(), attno.into()])?;
            let row = row.ok_or_else(|| {
                SqlError::internal(format!(
                    "cache lookup failed for attribute {attno} of relation {}",
                    entry.relid
                ))
            })?;
            row.bool(pg_attribute::ATTISDROPPED)?
        }
        RTEKind::RteNamedtuplestore => {
            let of = place.and_then(|n| entry.coltypes.get(n)).ok_or_else(invalid)?;
            !matches!(of, Node::OidItem(oid) if oid.is_valid())
        }
        RTEKind::RteJoin => {
            let of = place.and_then(|n| entry.joinaliasvars.get(n)).ok_or_else(invalid)?;
            matches!(of, Node::Null)
        }
        RTEKind::RteFunction => {
            let place = place.ok_or_else(missing)?;
            let mut done = 0;
            for function in &entry.functions {
                let Node::RangeTblFunction(function) = function else { continue };
                let count = function.funccolcount as usize;
                if place < done + count {
                    if !function.funccolnames.is_empty() {
                        return Ok(false);
                    }
                    let found = expr_result_type(s, need(function.funcexpr.as_ref())?)?;
                    let column = found.desc.and_then(|d| d.attributes.get(place - done).cloned());
                    return Ok(column.is_some_and(|c| c.dropped));
                }
                done += count;
            }
            if entry.funcordinality && place == done {
                return Ok(false);
            }
            return Err(missing());
        }
        RTEKind::RteResult => return Err(missing()),
        _ => false,
    })
}

/// The whole row of an entry. That of a function that gives one value is the value if `scalar` allows it.
pub fn whole_row(
    s: &mut Session,
    entry: &RangeTblEntry,
    rtindex: i32,
    up: u32,
    scalar: bool,
) -> SqlResult<Var> {
    let how = Expansion { rtindex, up, location: -1, ..Expansion::default() };
    let row = |oid| Typed { oid, modifier: -1, collation: Oid::INVALID };
    let of_relation = |s: &mut Session| {
        let oid = get_rel_type_id(s, entry.relid)?;
        if oid.is_valid() {
            return Ok(oid);
        }
        let name = get_rel_name(s, entry.relid)?.unwrap_or_default();
        let message = format!("relation \"{name}\" does not have a composite type");
        Err(SqlError::new(states::WRONG_OBJECT_TYPE, message))
    };
    let of_function = || match entry.functions.first() {
        Some(Node::RangeTblFunction(f)) => need(f.funcexpr.as_ref()),
        _ => Err(SqlError::internal("a function of FROM is missing")),
    };
    Ok(match entry.rtekind {
        RTEKind::RteRelation => {
            let oid = of_relation(s)?;
            how.var(0, row(oid))
        }
        // The query of a view that was expanded.
        RTEKind::RteSubquery if entry.relid.is_valid() => {
            let oid = of_relation(s)?;
            how.var(0, row(oid))
        }
        RTEKind::RteSubquery if !entry.functions.is_empty() => {
            let oid = expr_type(s, of_function()?)?;
            let is_row = type_is_rowtype(s, oid)?;
            how.var(0, row(if is_row { oid } else { t::RECORDOID }))
        }
        RTEKind::RteFunction if !entry.funcordinality && entry.functions.len() == 1 => {
            let is = describe(s, of_function()?)?;
            if type_is_rowtype(s, is.oid)? {
                how.var(0, row(is.oid))
            } else if scalar {
                how.var(1, Typed { modifier: -1, ..is })
            } else {
                how.var(0, row(t::RECORDOID))
            }
        }
        _ => how.var(0, row(t::RECORDOID)),
    })
}

/// The expression of the name of a table used as a value.
pub fn whole_row_ref(
    s: &mut Session,
    p: &mut ParseState<'_>,
    item: &NsItem,
    up: u32,
    location: i32,
) -> SqlResult<Node> {
    if !item.partial {
        let mut var = whole_row(s, p.entry(item.rtindex, up)?, item.rtindex, up, true)?;
        var.varreturningtype = item.returning;
        var.location = location;
        var.varnullingrels = p.nulling_rels(var.varno, up);
        mark_read(p, &var)?;
        return Ok(var.into());
    }
    // The alias of `USING` has only the first columns of the join.
    let returning = item.returning;
    let how = Expansion { rtindex: item.rtindex, up, returning, location, dropped: false };
    let columns = entry_columns(s, p.entry(item.rtindex, up)?, how)?;
    let count = item.names.colnames.len();
    Ok(RowExpr {
        args: columns.into_iter().take(count).map(|(_, var)| var).collect(),
        row_typeid: t::RECORDOID,
        row_format: CoercionForm::CoerceImplicitCast,
        colnames: item.names.colnames.clone(),
        location,
    }
    .into())
}
