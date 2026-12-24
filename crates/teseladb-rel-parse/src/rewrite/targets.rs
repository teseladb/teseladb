//! Translated from rewriteTargetListIU, process_matched_tle and rewriteValuesRTE of rewrite/rewriteHandler.c of the
//! reference (see NOTICE): the columns an `INSERT` or an `UPDATE` writes, in the order of the table and with their
//! `DEFAULT`.

use teseladb_rel_core::ids::pg_attribute::{
    ATTRIBUTE_IDENTITY_ALWAYS, ATTRIBUTE_IDENTITY_BY_DEFAULT,
};
use teseladb_rel_core::ids::pg_class::RELKIND_VIEW;
use teseladb_rel_core::{Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::typing::expr_type;
use teseladb_rel_nodes::{
    Bitmapset, CmdType, CoerceToDomain, FieldStore, Node, OverridingKind, Query, RangeTblEntry,
    SubscriptingRef, TargetEntry,
};

use super::column::{attribute, column_default};
use super::rules::{InsteadTriggers, matching};
use crate::analyze::build::null_const;
use crate::analyze::coerce::coerce_null_to_domain;

/// The entry with the rows of an `INSERT … VALUES` of several rows, and its number.
pub(super) type Values<'a> = Option<(&'a RangeTblEntry, i32)>;

/// The columns of a list a command writes, in the order of the table: those it does not give with their default, and those
/// of the old row out. `unused` gets the columns of `VALUES` whose place a default takes.
pub(super) fn target_list(
    s: &mut Session,
    list: Vec<Node>,
    command: CmdType,
    overriding: OverridingKind,
    relation: &Relation,
    values: Values<'_>,
    unused: &mut Bitmapset,
) -> SqlResult<Vec<Node>> {
    let count = relation.desc.len();
    let mut columns: Vec<Option<TargetEntry>> = vec![None; count];
    let mut junk = Vec::new();
    for node in list {
        let Node::TargetEntry(mut given) = node else { continue };
        if given.resjunk {
            // The numbers of the ones that are not of the table come after its columns.
            given.resno = i16::try_from(count + junk.len() + 1).unwrap_or(i16::MAX);
            junk.push(Node::TargetEntry(given));
            continue;
        }
        let place = usize::try_from(given.resno - 1).ok().filter(|n| *n < count);
        let place = place.ok_or_else(|| {
            SqlError::internal(format!("bogus resno {} in targetlist", given.resno))
        })?;
        let column = &relation.desc.attributes[place];
        if column.dropped {
            continue;
        }
        columns[place] = Some(match columns[place].take() {
            None => *given,
            Some(prior) => merge_assignments(s, *given, prior, &column.name)?,
        });
    }
    let is_insert = command == CmdType::CmdInsert;
    let mut only_defaults = None;
    let mut found = Vec::with_capacity(count + junk.len());
    for ((given, column), resno) in columns.into_iter().zip(&relation.desc.attributes).zip(1i16..) {
        if column.dropped {
            continue;
        }
        let mut is_default = match &given {
            None => is_insert,
            Some(given) => matches!(given.expr, Some(Node::SetToDefault(_))),
        };
        if is_insert {
            let of_values = match (values, given.as_ref().and_then(|g| g.expr.as_ref())) {
                (Some((_, rti)), Some(Node::Var(var))) if var.varno == rti => {
                    usize::try_from(var.varattno).unwrap_or_default()
                }
                _ => 0,
            };
            // Whether the column of `VALUES` is `DEFAULT` in all the rows.
            let mut all_default = || {
                let Some((entry, _)) = values.filter(|_| of_values != 0) else { return false };
                only_defaults.get_or_insert_with(|| default_columns(entry)).contains(of_values)
            };
            if column.identity == ATTRIBUTE_IDENTITY_ALWAYS && !is_default {
                is_default = match overriding {
                    OverridingKind::OverridingUserValue => true,
                    OverridingKind::OverridingSystemValue => false,
                    OverridingKind::OverridingNotSet if all_default() => true,
                    OverridingKind::OverridingNotSet => {
                        return Err(not_default(&column.name, IDENTITY)
                            .hint("Use OVERRIDING SYSTEM VALUE to override."));
                    }
                };
            }
            is_default |= column.identity == ATTRIBUTE_IDENTITY_BY_DEFAULT
                && overriding == OverridingKind::OverridingUserValue;
            if column.generated != 0 && !is_default {
                if !all_default() {
                    return Err(not_default(&column.name, GENERATED));
                }
                is_default = true;
            }
            if of_values != 0 && is_default {
                unused.insert(of_values);
            }
        }
        if command == CmdType::CmdUpdate && given.is_some() && !is_default {
            let why = match column.identity {
                ATTRIBUTE_IDENTITY_ALWAYS => Some(IDENTITY),
                _ => (column.generated != 0).then_some(GENERATED),
            };
            if let Some(why) = why {
                let message = format!("column \"{}\" can only be updated to DEFAULT", column.name);
                return Err(always(message, &column.name, why));
            }
        }
        // The value of a generated column is computed when the row is written.
        if column.generated != 0 {
            continue;
        }
        if !is_default {
            found.extend(given.map(Node::from));
            continue;
        }
        let expr = match column_default(s, relation, resno)? {
            // The columns an `INSERT` does not give are null.
            None if is_insert => continue,
            None => coerce_null_to_domain(s, column.type_oid, column.type_mod, column.collation)?,
            Some(expr) => expr,
        };
        let resname = Some(column.name.to_string());
        let entry = TargetEntry { expr: Some(expr), resno, resname, ..TargetEntry::default() };
        found.push(entry.into());
    }
    found.append(&mut junk);
    Ok(found)
}

const IDENTITY: &str = "an identity column defined as GENERATED ALWAYS";
const GENERATED: &str = "a generated column";

fn always(message: String, name: &str, what: &str) -> SqlError {
    let detail = format!("Column \"{name}\" is {what}.");
    SqlError::new(states::GENERATED_ALWAYS, message).detail(detail)
}

fn not_default(name: &str, what: &str) -> SqlError {
    always(format!("cannot insert a non-DEFAULT value into column \"{name}\""), name, what)
}

/// `process_matched_tle`: two assignments to parts of one column, made one.
fn merge_assignments(
    s: &mut Session,
    given: TargetEntry,
    prior: TargetEntry,
    name: &str,
) -> SqlResult<TargetEntry> {
    let twice = || {
        let message = format!("multiple assignments to same column \"{name}\"");
        SqlError::new(states::SYNTAX_ERROR, message)
    };
    let TargetEntry { expr, .. } = given.clone();
    let (mut own, mut first) = (expr.ok_or_else(twice)?, prior.expr.ok_or_else(twice)?);
    let mut domain = None;
    if let (Node::CoerceToDomain(a), Node::CoerceToDomain(b)) = (&own, &first)
        && a.resulttype == b.resulttype
    {
        let (a, b) = (a.clone(), b.clone());
        own = a.arg.clone().ok_or_else(twice)?;
        first = b.arg.ok_or_else(twice)?;
        domain = Some(a);
    }
    let (Some(own_input), Some(mut bottom)) = (assigned(&own), assigned(&first)) else {
        return Err(twice());
    };
    if expr_type(s, &own)? != expr_type(s, &first)? {
        return Err(twice());
    }
    while let Some(next) = assigned(bottom) {
        bottom = next;
    }
    if bottom != own_input {
        return Err(twice());
    }
    let merged = match (own, first) {
        (Node::FieldStore(own), Node::FieldStore(mut first)) => {
            first.newvals.extend(own.newvals);
            first.fieldnums.extend(own.fieldnums);
            Node::FieldStore(first)
        }
        (Node::FieldStore(own), first) => FieldStore { arg: Some(first), ..*own }.into(),
        (Node::SubscriptingRef(own), first) => {
            SubscriptingRef { refexpr: Some(first), ..*own }.into()
        }
        _ => return Err(SqlError::internal("cannot happen")),
    };
    let expr = match domain {
        None => merged,
        Some(domain) => CoerceToDomain { arg: Some(merged), ..*domain }.into(),
    };
    Ok(TargetEntry { expr: Some(expr), ..given })
}

/// `get_assignment_input`: what an assignment to a part changes.
fn assigned(node: &Node) -> Option<&Node> {
    match node {
        Node::FieldStore(store) => store.arg.as_ref(),
        Node::SubscriptingRef(r) if r.refassgnexpr.is_some() => r.refexpr.as_ref(),
        _ => None,
    }
}

fn rows(entry: &RangeTblEntry) -> impl Iterator<Item = &[Node]> {
    entry.values_lists.iter().map(|row| match row {
        Node::List(row) => row.as_slice(),
        _ => &[],
    })
}

/// `findDefaultOnlyColumns`: the columns that are `DEFAULT` in all the rows.
fn default_columns(entry: &RangeTblEntry) -> Bitmapset {
    let of_row = |row: &[Node]| {
        let mut set = Bitmapset::new();
        for (column, n) in row.iter().zip(1..) {
            if matches!(column, Node::SetToDefault(_)) {
                set.insert(n);
            }
        }
        set
    };
    rows(entry).map(of_row).reduce(|a, b| a.intersect(&b)).unwrap_or_default()
}

/// `rewriteValuesRTE`: puts in the rows of an `INSERT` the defaults they ask for. `false` when some are left because the
/// table is a view that will be changed for its own table.
pub(super) fn value_defaults(
    s: &mut Session,
    query: &Query,
    entry: &mut RangeTblEntry,
    rti: i32,
    relation: &Relation,
    unused: &Bitmapset,
) -> SqlResult<bool> {
    if !rows(entry).flatten().any(|column| matches!(column, Node::SetToDefault(_))) {
        return Ok(true);
    }
    let count = rows(entry).next().map_or(0, <[Node]>::len);
    let mut numbers = vec![0i16; count];
    for node in &query.target_list {
        if let Node::TargetEntry(column) = node
            && let Some(Node::Var(var)) = &column.expr
            && var.varno == rti
            && let Some(number) =
                usize::try_from(var.varattno - 1).ok().and_then(|n| numbers.get_mut(n))
        {
            *number = column.resno;
        }
    }
    let is_changed_view = is_auto_updatable(s, query, relation)?;
    let mut all_replaced = true;
    let mut lists = std::mem::take(&mut entry.values_lists);
    for list in &mut lists {
        let Node::List(list) = list else { continue };
        for (n, column) in list.iter_mut().enumerate() {
            let Node::SetToDefault(default) = column else { continue };
            if unused.contains(n + 1) {
                let (oid, typmod) = (default.type_id, default.type_mod);
                *column = null_const(s, oid, typmod, default.collation)?.into();
                continue;
            }
            let number = numbers.get(n).copied().unwrap_or_default();
            if number == 0 {
                let message = format!("cannot set value in column {} to DEFAULT", n + 1);
                return Err(SqlError::internal(message));
            }
            let of = attribute(relation, number)?;
            let found = if of.dropped { None } else { column_default(s, relation, number)? };
            *column = match found {
                Some(expr) => expr,
                None if is_changed_view => {
                    all_replaced = false;
                    continue;
                }
                None => coerce_null_to_domain(s, of.type_oid, of.type_mod, of.collation)?,
            };
        }
    }
    entry.values_lists = lists;
    Ok(all_replaced)
}

/// Whether the table of an `INSERT` is a view that nothing but its own query says how to write.
fn is_auto_updatable(s: &mut Session, query: &Query, relation: &Relation) -> SqlResult<bool> {
    let insert = CmdType::CmdInsert;
    if relation.kind != RELKIND_VIEW || InsteadTriggers::of(s, relation)?.has(insert) {
        return Ok(false);
    }
    let rules = matching(s, insert, relation, query.result_relation, query, &mut false)?;
    Ok(!rules.iter().any(|rule| rule.is_instead && rule.qual.is_none()))
}

/// `rewriteValuesRTEToNulls`: puts nulls for the defaults that are left.
pub(super) fn value_nulls(s: &mut Session, entry: &mut RangeTblEntry) -> SqlResult<()> {
    for list in &mut entry.values_lists {
        let Node::List(list) = list else { continue };
        for column in list {
            if let Node::SetToDefault(default) = column {
                let (oid, typmod) = (default.type_id, default.type_mod);
                *column = null_const(s, oid, typmod, default.collation)?.into();
            }
        }
    }
    Ok(())
}
