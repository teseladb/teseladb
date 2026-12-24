//! Translated from parser/parse_relation.c of the reference (see NOTICE): the names of the tables and of their columns, and
//! the entries of the range table.

mod add;
mod expand;
mod function;
mod missing;

use teseladb_rel_catalog::bootstrap::SYSTEM_COLUMNS;
use teseladb_rel_catalog::lsyscache::get_relname_relid;
use teseladb_rel_catalog::namespace::lookup_namespace_no_error;
use teseladb_rel_core::ids::{CacheId, pg_class};
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    ACL_SELECT, Alias, CommonTableExpr, RTEKind, RangeTblEntry, Var, VarReturningType,
};

use super::kind::ExprKind;
use super::state::{NsItem, ParseState};

pub(crate) use add::list_types;
pub use add::{
    ACCESS_SHARE, JoinColumns, ROW_EXCLUSIVE, ROW_SHARE, add_cte, add_group, add_item, add_join,
    add_relation, add_subquery, add_table, add_table_function, add_transition, add_values,
    is_locked_name, open_table,
};
pub(crate) use expand::shown_columns;
pub use expand::{
    Expansion, attribute_name, entry_columns, expand_item, is_dropped, whole_row, whole_row_ref,
};
pub use function::{FromFunction, add_function};
pub use missing::{missing_column, missing_relation};

/// The number before that of the first system column, which the sets of columns are counted from.
pub const FIRST_LOW_INVALID_ATTRIBUTE: i16 = -7;
/// The number of the column that says which table a row is of.
const TABLE_OID: i16 = -6;

/// The place of a column in a set of columns.
pub fn column_member(attno: i16) -> usize {
    usize::try_from(i32::from(attno) - i32::from(FIRST_LOW_INVALID_ATTRIBUTE)).unwrap_or_default()
}

/// The entry of a name of a table, with how many queries up it is.
pub fn find_item(
    s: &mut Session,
    p: &ParseState<'_>,
    schema: Option<&str>,
    name: &str,
    location: i32,
) -> SqlResult<Option<(NsItem, u32)>> {
    let mut relation = None;
    if let Some(schema) = schema {
        // A schema that does not exist is no error here: the caller says what is missing.
        let schema = lookup_namespace_no_error(s, schema)?;
        if !schema.is_valid() {
            return Ok(None);
        }
        let oid = get_relname_relid(s, name, schema)?;
        if !oid.is_valid() {
            return Ok(None);
        }
        relation = Some(oid);
    }
    for up in 0..=p.outer.len() as u32 {
        let found = match relation {
            Some(oid) => item_of_relation(p, up, oid, location)?,
            None => item_of_name(p, up, name, location)?,
        };
        if let Some(item) = found {
            return Ok(Some((item.clone(), up)));
        }
    }
    Ok(None)
}

/// `scanNameSpaceForRefname`: the entry of a name in the query that is `up` queries up.
pub(crate) fn item_of_name<'p>(
    p: &'p ParseState<'_>,
    up: u32,
    name: &str,
    location: i32,
) -> SqlResult<Option<&'p NsItem>> {
    let Some(level) = p.level(up) else { return Ok(None) };
    let mut found = None;
    for item in &level.namespace {
        if !item.rel_visible || (item.lateral_only && !level.lateral_active) {
            continue;
        }
        if item.names.aliasname.as_deref() != Some(name) {
            continue;
        }
        if found.is_some() {
            let message = format!("table reference \"{name}\" is ambiguous");
            return Err(p.error(states::AMBIGUOUS_ALIAS, message, location));
        }
        check_lateral(p, up, item, location)?;
        found = Some(item);
    }
    Ok(found)
}

fn item_of_relation<'p>(
    p: &'p ParseState<'_>,
    up: u32,
    relation: Oid,
    location: i32,
) -> SqlResult<Option<&'p NsItem>> {
    let Some(level) = p.level(up) else { return Ok(None) };
    let mut found = None;
    for item in &level.namespace {
        let hidden = !item.rel_visible
            || (item.lateral_only && !level.lateral_active)
            || item.returning != VarReturningType::VarReturningDefault;
        if hidden {
            continue;
        }
        let entry = level.entry(item.rtindex)?;
        // An alias hides the name of the table.
        if entry.rtekind != RTEKind::RteRelation || entry.relid != relation || entry.alias.is_some()
        {
            continue;
        }
        if found.is_some() {
            let message = format!("table reference {relation} is ambiguous");
            return Err(p.error(states::AMBIGUOUS_ALIAS, message, location));
        }
        check_lateral(p, up, item, location)?;
        found = Some(item);
    }
    Ok(found)
}

/// The query of `WITH` a name stands for, with how many queries up it is and its place there.
pub fn find_cte(p: &ParseState<'_>, name: &str) -> Option<(u32, usize)> {
    (0..=p.outer.len() as u32).find_map(|up| {
        let ctes = &p.level(up)?.ctes;
        Some((up, ctes.iter().position(|c| c.ctename.as_deref() == Some(name))?))
    })
}

/// The query of `WITH` an entry reads.
pub fn cte_of_entry<'p>(
    p: &'p ParseState<'_>,
    entry: &RangeTblEntry,
    up: u32,
) -> SqlResult<&'p CommonTableExpr> {
    let name = entry.ctename.as_deref().unwrap_or_default();
    let level = p.level(entry.ctelevelsup + up);
    let level =
        level.ok_or_else(|| SqlError::internal(format!("bad levelsup for CTE \"{name}\"")))?;
    let found = level.ctes.iter().find(|c| c.ctename.as_deref() == Some(name));
    found.ok_or_else(|| SqlError::internal(format!("could not find CTE \"{name}\"")))
}

/// Fails when two lists of entries have a visible name in common. Two tables of different schemas can have the same.
pub fn check_conflicts(p: &ParseState<'_>, one: &[NsItem], other: &[NsItem]) -> SqlResult<()> {
    let plain =
        |entry: &RangeTblEntry| entry.rtekind == RTEKind::RteRelation && entry.alias.is_none();
    for a in one.iter().filter(|i| i.rel_visible) {
        for b in other.iter().filter(|i| i.rel_visible) {
            if a.names.aliasname != b.names.aliasname {
                continue;
            }
            let (x, y) = (p.top.entry(a.rtindex)?, p.top.entry(b.rtindex)?);
            if plain(x) && plain(y) && x.relid != y.relid {
                continue;
            }
            let name = a.names.aliasname.as_deref().unwrap_or_default();
            let message = format!("table name \"{name}\" specified more than once");
            return Err(SqlError::new(states::DUPLICATE_ALIAS, message));
        }
    }
    Ok(())
}

fn check_lateral(p: &ParseState<'_>, up: u32, item: &NsItem, location: i32) -> SqlResult<()> {
    if !item.lateral_only || item.lateral_ok {
        return Ok(());
    }
    let name = item.names.aliasname.as_deref().unwrap_or_default();
    let message = format!("invalid reference to FROM-clause entry for table \"{name}\"");
    let error = p.error(states::INVALID_COLUMN_REFERENCE, message, location);
    let target = p.level(up).and_then(|level| level.target_item.as_ref());
    Err(if target.is_some_and(|t| t.rtindex == item.rtindex) {
        error.hint(format!(
            "There is an entry for table \"{name}\", but it cannot be referenced from this part of the query."
        ))
    } else {
        error.detail("The combining JOIN type must be INNER or LEFT for a LATERAL reference.")
    })
}

/// The number of a system column, or `None` for another name.
pub fn system_column(name: &str) -> Option<i16> {
    SYSTEM_COLUMNS.iter().find(|c| c.0 == name).map(|c| c.2)
}

/// The number of a column of a relation by its name.
pub fn column_number(relation: &Relation, name: &str, system: bool) -> Option<i16> {
    let found = relation.desc.attributes.iter().position(|a| !a.dropped && &*a.name == name);
    match found {
        Some(place) => i16::try_from(place + 1).ok(),
        None if system => system_column(name),
        None => None,
    }
}

/// The number of a column of an entry, or `None`. `see` gets every column it has.
fn scan_columns(
    s: &mut Session,
    p: &ParseState<'_>,
    entry: &RangeTblEntry,
    names: &Alias,
    column: &str,
    location: i32,
    see: &mut dyn FnMut(&str, i16) -> SqlResult<()>,
) -> SqlResult<Option<i16>> {
    let mut found = None;
    for (n, name) in names.colnames.iter().enumerate() {
        let name = name.as_string().unwrap_or_default();
        let number = i16::try_from(n + 1).unwrap_or(i16::MAX);
        if name == column {
            if found.is_some() {
                let message = format!("column reference \"{column}\" is ambiguous");
                return Err(p.error(states::AMBIGUOUS_COLUMN, message, location));
            }
            found = Some(number);
        }
        see(name, number)?;
    }
    if found.is_some() {
        return Ok(found);
    }
    if entry.rtekind == RTEKind::RteRelation
        && entry.relkind != pg_class::RELKIND_COMPOSITE_TYPE
        && let Some(number) = system_column(column)
        && s.lookup(CacheId::Attnum, &[entry.relid.into(), number.into()])?.is_some()
    {
        // A view has none.
        return Ok(Some(number));
    }
    Ok(None)
}

/// A column of an entry by its name, or `None`. The privilege to read it is asked for.
pub fn find_item_column(
    s: &mut Session,
    p: &mut ParseState<'_>,
    item: &NsItem,
    up: u32,
    column: &str,
    location: i32,
) -> SqlResult<Option<Var>> {
    let entry = p.entry(item.rtindex, up)?;
    let found = scan_columns(s, p, entry, &item.names, column, location, &mut |_, _| Ok(()))?;
    let Some(number) = found else { return Ok(None) };
    let is_system = number < 0 && number != TABLE_OID;
    let message = match p.top.expr_kind {
        ExprKind::CheckConstraint if is_system => {
            Some(format!("system column \"{column}\" reference in check constraint is invalid"))
        }
        ExprKind::GeneratedColumn if is_system => {
            Some(format!("cannot use system column \"{column}\" in column generation expression"))
        }
        ExprKind::MergeWhen if is_system => {
            Some(format!("cannot use system column \"{column}\" in MERGE WHEN condition"))
        }
        _ => None,
    };
    if let Some(message) = message {
        return Err(p.error(states::INVALID_COLUMN_REFERENCE, message, location));
    }
    let mut var = match SYSTEM_COLUMNS.iter().find(|c| c.2 == number) {
        Some((_, vartype, _)) => Var {
            varno: item.rtindex,
            varattno: number,
            vartype: *vartype,
            vartypmod: -1,
            varnosyn: item.rtindex as u32,
            varattnosyn: number,
            ..Var::default()
        },
        None => {
            let known = item.columns.get(number as usize - 1).filter(|c| c.varno != 0);
            let Some(known) = known else {
                let name = item.names.aliasname.as_deref().unwrap_or_default();
                let message = format!("column \"{column}\" of relation \"{name}\" does not exist");
                return Err(SqlError::new(states::UNDEFINED_COLUMN, message));
            };
            known.var()
        }
    };
    var.varlevelsup = up;
    var.location = location;
    var.varreturningtype = item.returning;
    var.varnullingrels = p.nulling_rels(var.varno, up);
    mark_read(p, &var)?;
    Ok(Some(var))
}

/// The column a name alone stands for, or `None`. `local` looks only in the query in analysis.
pub fn find_column(
    s: &mut Session,
    p: &mut ParseState<'_>,
    column: &str,
    local: bool,
    location: i32,
) -> SqlResult<Option<Var>> {
    let last = if local { 0 } else { p.outer.len() as u32 };
    for up in 0..=last {
        let Some(level) = p.level(up) else { break };
        let active = level.lateral_active;
        let visible = |i: &&NsItem| i.cols_visible && (!i.lateral_only || active);
        let items: Vec<NsItem> = level.namespace.iter().filter(visible).cloned().collect();
        let mut result: Option<Var> = None;
        for item in &items {
            let Some(var) = find_item_column(s, p, item, up, column, location)? else { continue };
            if result.is_some() {
                let message = format!("column reference \"{column}\" is ambiguous");
                return Err(p.error(states::AMBIGUOUS_COLUMN, message, location));
            }
            check_lateral(p, up, item, location)?;
            result = Some(var);
        }
        if result.is_some() {
            return Ok(result);
        }
    }
    Ok(None)
}

/// Asks for the privilege to read a column; the number 0 is the whole row.
pub fn mark_read(p: &mut ParseState<'_>, var: &Var) -> SqlResult<()> {
    let level = p.level_mut(var.varlevelsup)?;
    // The row of a join is those of its two sides.
    let mut pending = vec![(var.varno, var.varattno)];
    while let Some((varno, attno)) = pending.pop() {
        match level.entry(varno)?.rtekind {
            RTEKind::RteRelation => {
                let permission = level.permission(varno)?;
                permission.required_perms |= ACL_SELECT;
                permission.selected_cols.insert(column_member(attno));
            }
            // The columns of a join are those of its tables, which were marked when they were found.
            RTEKind::RteJoin if attno == 0 => {
                let sides = level.joins.get(varno as usize - 1).copied().flatten();
                let (left, right) = sides.ok_or_else(|| {
                    SqlError::internal("could not find JoinExpr for whole-row reference")
                })?;
                pending.extend([(left, 0), (right, 0)]);
            }
            _ => {}
        }
    }
    Ok(())
}
