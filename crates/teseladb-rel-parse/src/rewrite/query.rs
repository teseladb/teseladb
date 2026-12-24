//! Translated from RewriteQuery and QueryRewrite of rewrite/rewriteHandler.c of the reference (see NOTICE): the queries that
//! the rules of the tables make of one.

use teseladb_rel_core::ids::pg_class::RELKIND_VIEW;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Bitmapset, CmdType, Node, OnConflictAction, Query, QuerySource, RTEKind};

use super::action::{Fired, fire};
use super::manip::{entry, entry_mut, inner_query};
use super::retrieve::retrieve_rules;
use super::rules::{InsteadTriggers, matching};
use super::target_view::rewrite_target_view;
use super::targets::{target_list, value_defaults, value_nulls};
use super::view::not_updatable_error;

/// The queries that run for one that was analysed: with the rules of the tables it writes, the queries of the views it
/// reads and the policies. Its tables are locked already.
pub fn rewrite(s: &mut Session, query: Query) -> SqlResult<Vec<Query>> {
    // The commands that are not queries have no rules.
    if query.command_type == CmdType::CmdUtility {
        return Ok(vec![query]);
    }
    let (identifier, command) = (query.query_id, query.command_type);
    let mut results = rewrite_query(s, query, &mut Vec::new(), 0, 0)?;
    for query in &mut results {
        retrieve_rules(s, query, &mut Vec::new())?;
        query.query_id = identifier;
    }
    // What the client is told is of the query itself or, if a rule took its place, of the last one like it.
    if !results.iter().any(|q| q.query_source == QuerySource::QsrcOriginal) {
        let is_last = |q: &&mut Query| {
            let is_instead = matches!(
                q.query_source,
                QuerySource::QsrcInsteadRule | QuerySource::QsrcQualInsteadRule
            );
            q.command_type == command && is_instead
        };
        if let Some(last) = results.iter_mut().rfind(is_last) {
            last.can_set_tag = true;
        }
    }
    Ok(results)
}

fn unsupported(message: impl Into<String>) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

/// The events whose rules are being expanded: the table and the command.
type Events = Vec<(Oid, CmdType)>;

/// `RewriteQuery`. The entries of the range table up to `rewritten` and the last `ctes_done` queries of `WITH` come from a
/// query already rewritten.
fn rewrite_query(
    s: &mut Session,
    mut query: Query,
    events: &mut Events,
    rewritten: i32,
    ctes_done: usize,
) -> SqlResult<Vec<Query>> {
    s.check_stack()?;
    let wanted = query.cte_list.len().saturating_sub(ctes_done);
    for cte in query.cte_list.iter_mut().take(wanted) {
        let Node::CommonTableExpr(cte) = cte else { continue };
        let inner = inner_query(&mut cte.ctequery)?;
        if inner.command_type != CmdType::CmdSelect {
            *inner = rewrite_cte(s, std::mem::take(inner), events)?;
        }
    }
    let has_ctes = !query.cte_list.is_empty();
    let queries = match query.command_type {
        CmdType::CmdSelect | CmdType::CmdUtility => vec![query],
        _ => rewrite_command(s, query, events, rewritten)?,
    };
    let is_query = |q: &&Query| q.command_type != CmdType::CmdUtility;
    if has_ctes && queries.iter().filter(is_query).count() > 1 {
        return Err(unsupported(
            "WITH cannot be used in a query that is rewritten by rules into multiple queries",
        ));
    }
    Ok(queries)
}

/// A query of `WITH` that changes rows, which has to stay one.
fn rewrite_cte(s: &mut Session, query: Query, events: &mut Events) -> SqlResult<Query> {
    let mut made = rewrite_query(s, query, events, 0, 0)?;
    let refused = |what: &str| {
        let message =
            format!("{what} rules are not supported for data-modifying statements in WITH");
        Err(unsupported(message))
    };
    if made.len() == 1 {
        let query = made.remove(0);
        if query.command_type == CmdType::CmdUtility {
            return refused("DO INSTEAD NOTIFY");
        }
        return Ok(query);
    }
    if made.is_empty() {
        return refused("DO INSTEAD NOTHING");
    }
    for query in &made {
        match query.query_source {
            QuerySource::QsrcQualInsteadRule => return refused("conditional DO INSTEAD"),
            QuerySource::QsrcNonInsteadRule => return refused("DO ALSO"),
            _ => {}
        }
    }
    refused("multi-statement DO INSTEAD")
}

/// Puts the defaults in the columns a command writes. Gives the entry of the rows of an `INSERT` when some of their defaults
/// are left for the table of a view.
fn write_columns(
    s: &mut Session,
    query: &mut Query,
    relation: &Relation,
    rewritten: i32,
) -> SqlResult<Option<i32>> {
    let (command, overriding) = (query.command_type, query.override_);
    let mut unused = Bitmapset::new();
    match command {
        CmdType::CmdInsert => {
            let mut values = None;
            for node in query.jointree.iter().flat_map(|from| &from.fromlist) {
                if let Node::RangeTblRef(reference) = node
                    && reference.rtindex > rewritten
                    && entry(query, reference.rtindex)?.rtekind == RTEKind::RteValues
                    && values.replace(reference.rtindex).is_some()
                {
                    return Err(SqlError::internal("more than one VALUES RTE found"));
                }
            }
            let list = std::mem::take(&mut query.target_list);
            let of = match values {
                Some(rti) => Some((entry(query, rti)?, rti)),
                None => None,
            };
            let list = target_list(s, list, command, overriding, relation, of, &mut unused)?;
            query.target_list = list;
            let mut left = None;
            if let Some(rti) = values {
                let mut of = std::mem::take(entry_mut(query, rti)?);
                if !value_defaults(s, query, &mut of, rti, relation, &unused)? {
                    left = Some(rti);
                }
                *entry_mut(query, rti)? = of;
            }
            if let Some(conflict) = &mut query.on_conflict
                && conflict.action == OnConflictAction::OnconflictUpdate
            {
                let list = std::mem::take(&mut conflict.on_conflict_set);
                let update = CmdType::CmdUpdate;
                conflict.on_conflict_set =
                    target_list(s, list, update, overriding, relation, None, &mut unused)?;
            }
            return Ok(left);
        }
        CmdType::CmdUpdate => {
            let list = std::mem::take(&mut query.target_list);
            query.target_list =
                target_list(s, list, command, overriding, relation, None, &mut unused)?;
        }
        CmdType::CmdMerge => {
            for action in &mut query.merge_action_list {
                let Node::MergeAction(action) = action else { continue };
                let (command, overriding) = (action.command_type, action.override_);
                if matches!(command, CmdType::CmdInsert | CmdType::CmdUpdate) {
                    let list = std::mem::take(&mut action.target_list);
                    action.target_list =
                        target_list(s, list, command, overriding, relation, None, &mut unused)?;
                }
            }
        }
        CmdType::CmdDelete => {}
        other => {
            let message = format!("unrecognized commandType: {}", other as i32);
            return Err(SqlError::internal(message));
        }
    }
    Ok(None)
}

/// Puts nulls for the defaults that are left in the rows of the queries of the rules.
fn finish_values(s: &mut Session, products: &mut [Query], rti: i32) -> SqlResult<()> {
    for product in products {
        // The rows are those of the `SELECT` of an `INSERT … SELECT`.
        let from = product.jointree.as_ref().map(|j| j.fromlist.as_slice());
        let mut place = None;
        if product.command_type == CmdType::CmdInsert
            && let Some([Node::RangeTblRef(reference)]) = from
        {
            let of = entry(product, reference.rtindex)?;
            let inner = of.subquery.as_ref().filter(|_| of.rtekind == RTEKind::RteSubquery);
            place =
                inner.filter(|q| q.command_type == CmdType::CmdSelect).map(|_| reference.rtindex);
        }
        let inner = match place {
            Some(place) => entry_mut(product, place)?.subquery.as_deref_mut(),
            None => Some(product),
        };
        let inner = inner.ok_or_else(|| SqlError::internal("a subquery is missing"))?;
        let values = entry_mut(inner, rti)?;
        if values.rtekind != RTEKind::RteValues {
            return Err(SqlError::internal("failed to find VALUES RTE in product query"));
        }
        value_nulls(s, values)?;
    }
    Ok(())
}

/// The rules of the table a command writes.
fn rewrite_command(
    s: &mut Session,
    mut query: Query,
    events: &mut Events,
    rewritten: i32,
) -> SqlResult<Vec<Query>> {
    let (event, rti) = (query.command_type, query.result_relation);
    let relation = s.relation(entry(&query, rti)?.relid)?;
    let values = write_columns(s, &mut query, &relation, rewritten)?;
    let mut has_update = false;
    let rules = matching(s, event, &relation, rti, &query, &mut has_update)?;
    let length = query.rtable.len() as i32;
    let Fired { mut products, mut instead, returning, rest } = fire(s, &query, rti, event, &rules)?;
    if let Some(rti) = values {
        finish_values(s, &mut products, rti)?;
    }
    let (has_rest, has_returning) = (rest.is_some(), !query.returning_list.is_empty());
    let has_conflict = query.on_conflict.is_some();
    let ctes = query.cte_list.len();
    let mut original = Some(query);
    let mut own = None;
    if !instead && relation.kind == RELKIND_VIEW {
        let triggers = InsteadTriggers::of(s, &relation)?;
        let query = original.take().unwrap_or_default();
        if triggers.cover(event, &query.merge_action_list) {
            original = Some(query);
        } else {
            if has_rest {
                let detail =
                    "Views with conditional DO INSTEAD rules are not automatically updatable.";
                let actions = &query.merge_action_list;
                return Err(not_updatable_error(&relation, triggers, event, actions, detail));
            }
            let changed = rewrite_target_view(s, query, &relation, triggers)?;
            // An `INSERT` goes before what its rules do, and the other commands after.
            let place = if event == CmdType::CmdInsert { 0 } else { products.len() };
            products.insert(place, changed);
            own = Some(place);
            instead = true;
        }
    }
    let mut made = Vec::new();
    let has_products = !products.is_empty();
    if has_products {
        if events.contains(&(relation.oid, event)) {
            let message =
                format!("infinite recursion detected in rules for relation \"{}\"", relation.name);
            return Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, message));
        }
        events.push((relation.oid, event));
        for (n, product) in products.into_iter().enumerate() {
            let rewritten = if own == Some(n) { rewritten } else { length };
            made.append(&mut rewrite_query(s, product, events, rewritten, ctes)?);
        }
        events.pop();
    }
    if own.is_none() {
        if (instead || has_rest) && has_returning && !returning {
            return Err(no_returning(event, &relation));
        }
        if has_conflict && (has_products || has_update) {
            return Err(unsupported(
                "INSERT with ON CONFLICT clause cannot be used with table that has INSERT or UPDATE rules",
            ));
        }
    }
    if !instead && let Some(query) = rest.or(original) {
        let place = if event == CmdType::CmdInsert { 0 } else { made.len() };
        made.insert(place, query);
    }
    Ok(made)
}

fn no_returning(event: CmdType, relation: &Relation) -> SqlError {
    let command = match event {
        CmdType::CmdInsert => "INSERT",
        CmdType::CmdUpdate => "UPDATE",
        CmdType::CmdDelete => "DELETE",
        other => {
            let message = format!("unrecognized commandType: {}", other as i32);
            return SqlError::internal(message);
        }
    };
    let name = &relation.name;
    unsupported(format!("cannot perform {command} RETURNING on relation \"{name}\"")).hint(format!(
        "You need an unconditional ON {command} DO INSTEAD rule with a RETURNING clause."
    ))
}
