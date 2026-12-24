//! Translated from the functions `addRangeTableEntry…` of parser/parse_relation.c of the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::{pg_class, pg_type as t};
use teseladb_rel_core::trigger::TransitionTables;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, TupleDesc, states};
use teseladb_rel_nodes::typing::{Typed, describe, need};
use teseladb_rel_nodes::{
    ACL_SELECT, Alias, CmdType, JoinType, Node, Query, RTEKind, RTEPermissionInfo, RangeTblEntry,
    RangeTblRef, RangeVar, TableFunc, TableFuncType, TargetEntry,
};

use crate::analyze::state::{MAX_TARGETS, NsColumn, NsItem, ParseState};

/// The lock of a table that is read.
pub const ACCESS_SHARE: i32 = 1;
/// The lock of a table whose rows are locked.
pub const ROW_SHARE: i32 = 2;
/// The lock of a table whose rows are changed.
pub const ROW_EXCLUSIVE: i32 = 3;

/// The most columns of a join.
const MAX_JOIN_COLUMNS: usize = i16::MAX as usize;

fn name_of(alias: &Alias) -> &str {
    alias.aliasname.as_deref().unwrap_or_default()
}

/// The names of an entry without an alias.
fn named(name: &str) -> Alias {
    Alias { aliasname: Some(name.to_owned()), colnames: Vec::new() }
}

fn invalid(message: String) -> SqlError {
    SqlError::new(states::INVALID_COLUMN_REFERENCE, message)
}

/// The names of the columns of a relation: those of the alias first. A dropped column has an empty name, also in the alias.
pub(super) fn relation_aliases(
    desc: &TupleDesc,
    alias: Option<&mut Alias>,
    name: &str,
) -> SqlResult<Alias> {
    let mut names = named(name);
    let mut given = Vec::new();
    let mut kept = None;
    if let Some(alias) = alias {
        given = std::mem::take(&mut alias.colnames);
        kept = Some(&mut alias.colnames);
    }
    let count = given.len();
    let mut given = given.into_iter().peekable();
    let mut dropped = 0;
    for column in &desc.attributes {
        let (name, is_alias) = if column.dropped {
            dropped += 1;
            (Node::string(""), given.peek().is_some())
        } else if let Some(name) = given.next() {
            (name, true)
        } else {
            (Node::string(&*column.name), false)
        };
        if let Some(kept) = kept.as_mut().filter(|_| is_alias) {
            kept.push(name.clone());
        }
        names.colnames.push(name);
    }
    if given.next().is_some() {
        let columns = desc.len() - dropped;
        return Err(invalid(format!(
            "table \"{name}\" has {columns} columns available but {count} columns specified"
        )));
    }
    Ok(names)
}

/// The names of an entry whose columns are known by a list: those of the alias first. `wrong` makes the error of an alias
/// with too many from how many there are and how many were given.
fn list_aliases(
    alias: Option<&Alias>,
    name: &str,
    columns: Vec<Node>,
    wrong: impl FnOnce(&str, usize, usize) -> String,
) -> SqlResult<Alias> {
    let mut names = alias.cloned().unwrap_or_else(|| named(name));
    let (given, all) = (names.colnames.len(), columns.len());
    names.colnames.extend(columns.into_iter().skip(given));
    if given > all {
        return Err(invalid(wrong(name_of(&names), all, given)));
    }
    Ok(names)
}

fn table_wrong(name: &str, all: usize, given: usize) -> String {
    format!("table \"{name}\" has {all} columns available but {given} columns specified")
}

/// Puts an entry at the end of the range table and gives how the names see it.
pub(super) fn append(p: &mut ParseState<'_>, entry: RangeTblEntry, columns: &[Typed]) -> NsItem {
    let rtindex = p.top.rtable.len() as i32 + 1;
    let column = |(n, is): (usize, &Typed)| {
        if !is.oid.is_valid() {
            return NsColumn::default();
        }
        let attno = i16::try_from(n + 1).unwrap_or(i16::MAX);
        NsColumn {
            varno: rtindex,
            attno,
            type_oid: is.oid,
            typmod: is.modifier,
            collation: is.collation,
            varno_syn: rtindex as u32,
            attno_syn: attno,
            ..NsColumn::default()
        }
    };
    let names = entry.eref.as_deref().cloned().unwrap_or_default();
    p.top.rtable.push(entry);
    NsItem {
        names: Rc::new(names),
        rtindex,
        columns: columns.iter().enumerate().map(column).collect(),
        rel_visible: true,
        cols_visible: true,
        lateral_ok: true,
        ..NsItem::default()
    }
}

/// The types of the columns of a relation; a dropped one has none.
pub(super) fn desc_types(desc: &TupleDesc) -> Vec<Typed> {
    let column = |a: &teseladb_rel_core::Attribute| match a.dropped {
        true => Typed::default(),
        false => Typed { oid: a.type_oid, modifier: a.type_mod, collation: a.collation },
    };
    desc.attributes.iter().map(column).collect()
}

/// Leaves the types of the columns in an entry that has no other way to know them.
fn set_types(entry: &mut RangeTblEntry, columns: &[Typed]) {
    entry.coltypes = columns.iter().map(|c| Node::OidItem(c.oid)).collect();
    entry.coltypmods = columns.iter().map(|c| Node::IntItem(c.modifier)).collect();
    entry.colcollations = columns.iter().map(|c| Node::OidItem(c.collation)).collect();
}

/// The types three lists of a node say.
pub(crate) fn list_types(types: &[Node], typmods: &[Node], collations: &[Node]) -> Vec<Typed> {
    let oid = |n: &Node| match n {
        Node::OidItem(oid) => *oid,
        _ => Oid::INVALID,
    };
    let int = |n: &Node| match n {
        Node::IntItem(n) => *n,
        _ => -1,
    };
    let all = types.iter().zip(typmods).zip(collations);
    all.map(|((t, m), c)| Typed { oid: oid(t), modifier: int(m), collation: oid(c) }).collect()
}

/// Opens and locks a table a statement names. The error of one that does not exist says whether it is a query of `WITH`
/// that comes later.
pub fn open_table(
    s: &mut Session,
    p: &ParseState<'_>,
    var: &RangeVar,
    lock: i32,
) -> SqlResult<Rc<Relation>> {
    let placed = |e: SqlError| p.called_at(e, var.location);
    let how = Lookup { lock, missing_ok: true, ..Lookup::default() };
    let oid = range_var_relid(s, var, how, None).map_err(placed)?;
    let name = var.relname.as_deref().unwrap_or_default();
    if !oid.is_valid() {
        let missing = |name: &str| {
            SqlError::new(states::UNDEFINED_TABLE, format!("relation \"{name}\" does not exist"))
        };
        let error = match &var.schemaname {
            Some(schema) => SqlError::new(
                states::UNDEFINED_TABLE,
                format!("relation \"{schema}.{name}\" does not exist"),
            ),
            None if is_future_cte(p, name) => missing(name)
                .detail(format!(
                    "There is a WITH item named \"{name}\", but it cannot be referenced from this part of the query."
                ))
                .hint("Use WITH RECURSIVE, or re-order the WITH items to remove forward references."),
            None => missing(name),
        };
        return Err(placed(error));
    }
    let relation = s.relation(oid).map_err(placed)?;
    let is_table = !matches!(
        relation.kind,
        pg_class::RELKIND_INDEX
            | pg_class::RELKIND_PARTITIONED_INDEX
            | pg_class::RELKIND_COMPOSITE_TYPE
    );
    if !is_table {
        let message = format!("cannot open relation \"{}\"", relation.name);
        let error = SqlError::new(states::WRONG_OBJECT_TYPE, message);
        return Err(placed(error.detail(relkind_not_supported(relation.kind))));
    }
    Ok(relation)
}

fn is_future_cte(p: &ParseState<'_>, name: &str) -> bool {
    let levels = p.outer.iter().chain([&p.top]);
    levels.flat_map(|l| &l.future_ctes).any(|c| c == name)
}

/// Adds a table by its name.
pub fn add_table(
    s: &mut Session,
    p: &mut ParseState<'_>,
    var: &RangeVar,
    alias: Option<Alias>,
    inh: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    let name = alias.as_ref().map(name_of).or(var.relname.as_deref()).unwrap_or_default();
    let lock = if is_locked_name(p, Some(name)) { ROW_SHARE } else { ACCESS_SHARE };
    let relation = open_table(s, p, var, lock)?;
    let name = name.to_owned();
    add_named_relation(p, &relation, lock, alias, &name, inh, in_from)
}

/// Adds a relation that is open already.
pub fn add_relation(
    p: &mut ParseState<'_>,
    relation: &Relation,
    lock: i32,
    alias: Option<Alias>,
    inh: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    let name = alias.as_ref().map_or(relation.name.as_str(), name_of).to_owned();
    add_named_relation(p, relation, lock, alias, &name, inh, in_from)
}

fn add_named_relation(
    p: &mut ParseState<'_>,
    relation: &Relation,
    lock: i32,
    mut alias: Option<Alias>,
    name: &str,
    inh: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    let names = relation_aliases(&relation.desc, alias.as_mut(), name)?;
    p.top.permissions.push(RTEPermissionInfo {
        relid: relation.oid,
        inh,
        required_perms: ACL_SELECT,
        ..RTEPermissionInfo::default()
    });
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteRelation,
        alias: alias.map(Box::new),
        eref: Some(Box::new(names)),
        relid: relation.oid,
        inh,
        relkind: relation.kind,
        rellockmode: lock,
        perminfoindex: p.top.permissions.len() as u32,
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    Ok(append(p, entry, &desc_types(&relation.desc)))
}

/// Adds a query. Without an alias its name cannot be used, though its columns can.
pub fn add_subquery(
    s: &mut Session,
    p: &mut ParseState<'_>,
    query: Query,
    alias: Option<Alias>,
    lateral: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    let (mut columns, mut types) = (Vec::new(), Vec::new());
    for column in &query.target_list {
        let Node::TargetEntry(column) = column else { continue };
        if !column.resjunk {
            columns.push(Node::String(column.resname.clone().unwrap_or_default()));
            types.push(describe(s, need(column.expr.as_ref())?)?);
        }
    }
    let names = list_aliases(alias.as_ref(), "unnamed_subquery", columns, table_wrong)?;
    let visible = alias.is_some();
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteSubquery,
        subquery: Some(Box::new(query)),
        alias: alias.map(Box::new),
        eref: Some(Box::new(names)),
        lateral,
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    Ok(NsItem { rel_visible: visible, ..append(p, entry, &types) })
}

/// Adds an `XMLTABLE` or a `JSON_TABLE`.
pub fn add_table_function(
    p: &mut ParseState<'_>,
    function: TableFunc,
    alias: Option<Alias>,
    lateral: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    if function.colnames.len() > MAX_TARGETS {
        return Err(too_many_function_columns(p, function.location));
    }
    let is_xml = function.functype == TableFuncType::TftXmltable;
    let (name, what) = if is_xml { ("xmltable", "XMLTABLE") } else { ("json_table", "JSON_TABLE") };
    let wrong = |_: &str, all, given| {
        format!("{what} function has {all} columns available but {given} columns specified")
    };
    let names = list_aliases(alias.as_ref(), name, function.colnames.clone(), wrong)?;
    let types = list_types(&function.coltypes, &function.coltypmods, &function.colcollations);
    let mut entry = RangeTblEntry {
        rtekind: RTEKind::RteTablefunc,
        tablefunc: Some(Box::new(function)),
        alias: alias.map(Box::new),
        eref: Some(Box::new(names)),
        lateral,
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    set_types(&mut entry, &types);
    Ok(append(p, entry, &types))
}

pub(super) fn too_many_function_columns(p: &ParseState<'_>, location: i32) -> SqlError {
    let message = format!("functions in FROM can return at most {MAX_TARGETS} columns");
    p.error(states::TOO_MANY_COLUMNS, message, location)
}

/// Adds the rows of `VALUES`.
pub fn add_values(
    p: &mut ParseState<'_>,
    rows: Vec<Node>,
    types: &[Typed],
    alias: Option<Alias>,
    lateral: bool,
    in_from: bool,
) -> SqlResult<NsItem> {
    let columns = (1..=types.len()).map(|n| Node::String(format!("column{n}"))).collect();
    let wrong = |name: &str, all, given| {
        format!(
            "VALUES lists \"{name}\" have {all} columns available but {given} columns specified"
        )
    };
    let names = list_aliases(alias.as_ref(), "*VALUES*", columns, wrong)?;
    let mut entry = RangeTblEntry {
        rtekind: RTEKind::RteValues,
        values_lists: rows,
        alias: alias.map(Box::new),
        eref: Some(Box::new(names)),
        lateral,
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    set_types(&mut entry, types);
    Ok(append(p, entry, types))
}

/// What a join is made of.
#[derive(Debug, Default)]
pub struct JoinColumns {
    /// Its type.
    pub jointype: JoinType,
    /// How many columns are one for the two sides.
    pub merged: usize,
    /// The names of its columns.
    pub names: Vec<Node>,
    /// What each column is.
    pub columns: Vec<NsColumn>,
    /// Their expressions.
    pub vars: Vec<Node>,
    /// The columns of the left side, by their numbers.
    pub left: Vec<Node>,
    /// Those of the right side, 0 for the merged ones.
    pub right: Vec<Node>,
    /// The alias of `USING`.
    pub using_alias: Option<Alias>,
}

/// Adds a join.
pub fn add_join(
    p: &mut ParseState<'_>,
    join: JoinColumns,
    alias: Option<Alias>,
    in_from: bool,
) -> SqlResult<NsItem> {
    if join.vars.len() > MAX_JOIN_COLUMNS {
        let message = format!("joins can have at most {MAX_JOIN_COLUMNS} columns");
        return Err(SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message));
    }
    let wrong = |name: &str, all, given| {
        format!(
            "join expression \"{name}\" has {all} columns available but {given} columns specified"
        )
    };
    let names = list_aliases(alias.as_ref(), "unnamed_join", join.names, wrong)?;
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteJoin,
        jointype: join.jointype,
        joinmergedcols: join.merged as i32,
        joinaliasvars: join.vars,
        joinleftcols: join.left,
        joinrightcols: join.right,
        join_using_alias: join.using_alias.map(Box::new),
        alias: alias.map(Box::new),
        eref: Some(Box::new(names)),
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    Ok(NsItem { columns: join.columns.into(), ..append(p, entry, &[]) })
}

/// Adds a use of a query of `WITH`: the one at a place, some queries up.
pub fn add_cte(
    p: &mut ParseState<'_>,
    (up, place): (u32, usize),
    var: &RangeVar,
    in_from: bool,
) -> SqlResult<NsItem> {
    let cte = p.level(up).and_then(|l| l.ctes.get(place));
    let cte = cte.ok_or_else(|| SqlError::internal("a query of WITH is missing"))?;
    let name = cte.ctename.clone().unwrap_or_default();
    let self_reference = !matches!(cte.ctequery, Some(Node::Query(_)));
    if let Some(Node::Query(query)) = &cte.ctequery
        && query.command_type != CmdType::CmdSelect
        && query.returning_list.is_empty()
    {
        let message = format!("WITH query \"{name}\" does not have a RETURNING clause");
        return Err(p.error(states::FEATURE_NOT_SUPPORTED, message, var.location));
    }
    let alias = var.alias.clone();
    let mut types = list_types(&cte.ctecoltypes, &cte.ctecoltypmods, &cte.ctecolcollations);
    let mut names = list_aliases(alias.as_deref(), &name, cte.ctecolnames.clone(), table_wrong)?;
    // The columns of `SEARCH` and `CYCLE` come after the others and cannot be renamed.
    let mut hidden = 0;
    let mut add = |name: &Option<String>, is: Typed| {
        names.colnames.push(Node::String(name.clone().unwrap_or_default()));
        types.push(is);
        hidden += 1;
    };
    let plain = |oid| Typed { oid, modifier: -1, collation: Oid::INVALID };
    if let Some(search) = &cte.search_clause {
        let breadth = search.search_breadth_first;
        add(
            &search.search_seq_column,
            plain(if breadth { t::RECORDOID } else { t::RECORDARRAYOID }),
        );
    }
    if let Some(cycle) = &cte.cycle_clause {
        let mark = Typed {
            oid: cycle.cycle_mark_type,
            modifier: cycle.cycle_mark_typmod,
            collation: cycle.cycle_mark_collation,
        };
        add(&cycle.cycle_mark_column, mark);
        add(&cycle.cycle_path_column, plain(t::RECORDARRAYOID));
    }
    let mut entry = RangeTblEntry {
        rtekind: RTEKind::RteCte,
        ctename: Some(name),
        ctelevelsup: up,
        self_reference,
        alias,
        eref: Some(Box::new(names)),
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    set_types(&mut entry, &types);
    let mut item = append(p, entry, &types);
    // Inside the query itself `*` does not give them.
    if up > 0 && hidden > 0 {
        let shown = types.len() - hidden;
        let hide = |(n, c): (usize, &NsColumn)| NsColumn { dont_expand: n >= shown, ..c.clone() };
        item.columns = item.columns.iter().enumerate().map(hide).collect();
    }
    if !self_reference && let Some(cte) = p.level_mut(up)?.ctes.get_mut(place) {
        cte.cterefcount += 1;
    }
    Ok(item)
}

/// Adds the rows a trigger sees by a name, if there are any by that name.
pub fn add_transition(
    s: &mut Session,
    p: &mut ParseState<'_>,
    var: &RangeVar,
    in_from: bool,
) -> SqlResult<Option<NsItem>> {
    let given = var.relname.as_deref().unwrap_or_default();
    let tables = &s.slot::<TransitionTables>().0;
    let Some(table) = tables.iter().find(|t| t.name == given).cloned() else { return Ok(None) };
    let relation = s.relation(table.relation)?;
    let mut alias = var.alias.as_deref().cloned();
    let name = alias.as_ref().map_or(given, name_of).to_owned();
    let names = relation_aliases(&relation.desc, alias.as_mut(), &name)?;
    let types = desc_types(&relation.desc);
    let mut entry = RangeTblEntry {
        rtekind: RTEKind::RteNamedtuplestore,
        relid: table.relation,
        eref: Some(Box::new(names)),
        enrname: Some(given.to_owned()),
        enrtuples: table.rows.len() as f64,
        in_from_cl: in_from,
        ..RangeTblEntry::default()
    };
    // A dropped column has no modifier either.
    set_types(&mut entry, &types);
    Ok(Some(append(p, entry, &types)))
}

/// Adds the expressions that are grouped by.
pub fn add_group(
    s: &mut Session,
    p: &mut ParseState<'_>,
    columns: &[TargetEntry],
) -> SqlResult<NsItem> {
    let mut names = named("*GROUP*");
    let (mut exprs, mut types) = (Vec::new(), Vec::new());
    for column in columns {
        let expr = need(column.expr.as_ref())?;
        let name = column.resname.clone().unwrap_or_else(|| "?column?".to_owned());
        names.colnames.push(Node::String(name));
        types.push(describe(s, expr)?);
        exprs.push(expr.clone());
    }
    let entry = RangeTblEntry {
        rtekind: RTEKind::RteGroup,
        eref: Some(Box::new(names)),
        groupexprs: exprs,
        ..RangeTblEntry::default()
    };
    Ok(append(p, entry, &types))
}

/// Whether `FOR UPDATE` and the like lock the rows of a name; without a name, those of something without one.
pub fn is_locked_name(p: &ParseState<'_>, name: Option<&str>) -> bool {
    let named =
        |n: &Node| matches!(n, Node::RangeVar(v) if name.is_some() && v.relname.as_deref() == name);
    p.top.locked_from_parent
        || p.top.locking.iter().any(|c| c.locked_rels.is_empty() || c.locked_rels.iter().any(named))
}

/// Puts an entry in the items of `FROM` and lets its name and its columns be used.
pub fn add_item(
    p: &mut ParseState<'_>,
    item: &NsItem,
    in_join_list: bool,
    rel_visible: bool,
    cols_visible: bool,
) {
    if in_join_list {
        p.top.join_list.push(RangeTblRef { rtindex: item.rtindex }.into());
    }
    if rel_visible || cols_visible {
        p.top.namespace.push(NsItem {
            rel_visible,
            cols_visible,
            lateral_only: false,
            lateral_ok: true,
            ..item.clone()
        });
    }
}
