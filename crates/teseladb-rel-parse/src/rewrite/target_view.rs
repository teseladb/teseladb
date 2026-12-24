//! Translated from rewriteTargetView of rewrite/rewriteHandler.c of the reference (see NOTICE): a command over a view,
//! changed for the same one over the table the view reads.

use teseladb_rel_core::ids::pg_class::RELKIND_COMPOSITE_TYPE;
use teseladb_rel_core::ids::pg_class::RELOWNER;
use teseladb_rel_core::{Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    Alias, Bitmapset, CmdType, Node, OnConflictAction, Query, RTEPermissionInfo, RangeTblEntry,
    WCOKind, WithCheckOption,
};

use super::locks::{ROW_EXCLUSIVE, acquire_sublink_locks_of_query, open};
use super::manip::{
    add_qual, change_vars, change_vars_of_query, columns_mut, entry, entry_mut, has_sublink,
    permission,
};
use super::replace::{Missing, Replacement, replace_vars, replace_vars_of_query};
use super::rules::{
    InsteadTriggers, check_option, check_restricted, has_security_invoker, is_security_view,
    merge_actions, view_query,
};
use super::view::{
    base_columns, base_index, base_number, member, not_updatable_error, query_problem,
    updatable_columns,
};
use crate::analyze::relation::add_relation;
use crate::analyze::state::ParseState;
use crate::analyze::statement::excluded_columns;

/// Whether a command gives values to columns.
fn writes(command: CmdType) -> bool {
    matches!(command, CmdType::CmdInsert | CmdType::CmdUpdate)
}

/// The columns of the view a command writes.
fn written_columns(query: &mut Query) -> SqlResult<Bitmapset> {
    let info = permission(query, query.result_relation)?;
    let mut found = info.inserted_cols.union(&info.updated_cols);
    let actions = merge_actions(&query.merge_action_list).filter(|a| writes(a.command_type));
    let lists = [Some(&query.target_list), query.on_conflict.as_ref().map(|c| &c.on_conflict_set)];
    let lists = lists.into_iter().flatten().chain(actions.map(|a| &a.target_list));
    for node in lists.flatten() {
        if let Node::TargetEntry(column) = node
            && !column.resjunk
        {
            found.insert(member(i32::from(column.resno)));
        }
    }
    Ok(found)
}

/// Fails if a command over a view cannot be made one over its table.
fn check(
    query: &mut Query,
    of_view: &Query,
    view: &Relation,
    triggers: InsteadTriggers,
    has_values: bool,
) -> SqlResult<()> {
    let command = query.command_type;
    if let Some(why) = query_problem(of_view, has_values) {
        let actions = &query.merge_action_list;
        return Err(not_updatable_error(view, triggers, command, actions, why));
    }
    if has_values && let Err((name, why)) = updatable_columns(of_view, &written_columns(query)?) {
        let verb = match command {
            CmdType::CmdInsert => "insert into",
            CmdType::CmdUpdate => "update",
            _ => "merge into",
        };
        let message = format!("cannot {verb} column \"{name}\" of view \"{}\"", view.name);
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message).detail(why));
    }
    if merge_actions(&query.merge_action_list).any(|a| triggers.has(a.command_type)) {
        let message = format!("cannot merge into view \"{}\"", view.name);
        return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
            .detail("MERGE is not supported for views with INSTEAD OF triggers for some actions but not all.")
            .hint("To enable merging into the view, either provide a full set of INSTEAD OF triggers or drop the existing INSTEAD OF triggers."));
    }
    Ok(())
}

/// Gives the columns of a list the numbers they have in the table.
fn renumber(list: &mut [Node], of_view: &[Node]) -> SqlResult<()> {
    for column in columns_mut(list).filter(|c| !c.resjunk) {
        column.resno = base_number(of_view, i32::from(column.resno))?;
    }
    Ok(())
}

/// The command over the table of a view, which has no rule nor trigger for all it does.
pub(super) fn rewrite_target_view(
    s: &mut Session,
    mut query: Query,
    view: &Relation,
    triggers: InsteadTriggers,
) -> SqlResult<Query> {
    let mut of_view = view_query(s, view)?;
    let command = query.command_type;
    let view_rti = query.result_relation;
    let has_values = writes(command)
        || merge_actions(&query.merge_action_list).any(|action| writes(action.command_type));
    check_restricted(s, view)?;
    check(&mut query, &of_view, view, triggers, has_values)?;
    let base_rti = base_index(&of_view).unwrap_or_default();
    let base = open(s, entry(&of_view, base_rti)?.relid, ROW_EXCLUSIVE)?;
    if of_view.has_sub_links {
        acquire_sublink_locks_of_query(s, &mut of_view)?;
    }

    // The table goes in the query, with the privileges the view has over it.
    let read = std::mem::take(&mut permission(&mut of_view, base_rti)?.selected_cols);
    let mut new = std::mem::take(entry_mut(&mut of_view, base_rti)?);
    new.relkind = base.kind;
    new.rellockmode = ROW_EXCLUSIVE;
    if command == CmdType::CmdInsert {
        new.inh = false;
    }
    let rti = query.rtable.len() as i32 + 1;
    let mut list = std::mem::take(&mut of_view.target_list);
    change_vars(&mut list, base_rti, rti);
    let owner = if has_security_invoker(view)? { Oid::INVALID } else { view.row.oid(RELOWNER)? };
    let asked = permission(&mut query, view_rti)?;
    let info = RTEPermissionInfo {
        relid: new.relid,
        inh: new.inh,
        required_perms: asked.required_perms,
        check_as_user: owner,
        selected_cols: read,
        inserted_cols: base_columns(&asked.inserted_cols, &list)?,
        updated_cols: base_columns(&asked.updated_cols, &list)?,
    };
    query.rteperminfos.push(info.into());
    new.perminfoindex = query.rteperminfos.len() as u32;
    let of_entry = entry_mut(&mut query, view_rti)?;
    new.security_quals = std::mem::take(&mut of_entry.security_quals);
    let view_entry = of_entry.clone();
    query.rtable.push(new.into());

    let how = Replacement {
        varno: view_rti,
        entry: &view_entry,
        list: &list,
        result: rti,
        missing: Missing::Error,
    };
    replace_vars_of_query(s, &mut query, &how)?;
    change_vars_of_query(&mut query, view_rti, rti);
    if command != CmdType::CmdDelete {
        renumber(&mut query.target_list, &list)?;
        for action in &mut query.merge_action_list {
            if let Node::MergeAction(action) = action
                && writes(action.command_type)
            {
                renumber(&mut action.target_list, &list)?;
            }
        }
    }
    replace_excluded(s, &mut query, &base, &view_entry, &list, rti)?;

    let mut qual = of_view.jointree.as_mut().and_then(|from| from.quals.take());
    if let Some(qual) = &mut qual {
        change_vars(qual, base_rti, rti);
        if command != CmdType::CmdInsert && is_security_view(view)? {
            // Nothing of the command runs on a row the view does not have.
            entry_mut(&mut query, rti)?.security_quals.insert(0, qual.clone());
            query.has_sub_links = query.has_sub_links || has_sublink(qual);
        } else if command != CmdType::CmdInsert {
            add_qual(&mut query, Some(qual))?;
        }
    }
    if has_values {
        add_check_options(&mut query, view, qual)?;
    }
    Ok(query)
}

/// Whether a command looks at the row there is when the new one cannot be inserted.
fn reads_conflict(query: &Query) -> bool {
    query.on_conflict.as_ref().is_some_and(|conflict| {
        matches!(
            conflict.action,
            OnConflictAction::OnconflictUpdate | OnConflictAction::OnconflictSelect
        )
    })
}

/// Makes `excluded` be of the table.
fn replace_excluded(
    s: &mut Session,
    query: &mut Query,
    base: &Relation,
    view_entry: &RangeTblEntry,
    list: &[Node],
    rti: i32,
) -> SqlResult<()> {
    if !reads_conflict(query) {
        return Ok(());
    }
    let Some(mut conflict) = query.on_conflict.take() else { return Ok(()) };
    renumber(&mut conflict.on_conflict_set, list)?;
    let mut p = ParseState::default();
    let alias = Alias { aliasname: Some("excluded".to_owned()), colnames: Vec::new() };
    add_relation(&mut p, base, ROW_EXCLUSIVE, Some(alias), false, false)?;
    let mut excluded =
        p.top.rtable.pop().ok_or_else(|| SqlError::internal("the table was not added"))?;
    excluded.relkind = RELKIND_COMPOSITE_TYPE;
    excluded.perminfoindex = 0;
    query.rtable.push(excluded.into());
    let old = conflict.excl_rel_index;
    let new = query.rtable.len() as i32;
    conflict.excl_rel_index = new;
    let columns = excluded_columns(s, base, new)?;
    conflict.excl_rel_tlist = columns.into_iter().map(Node::from).collect();
    let mut list = list.to_vec();
    change_vars(&mut list, rti, new);
    let how = Replacement {
        varno: old,
        entry: view_entry,
        list: &list,
        result: rti,
        missing: Missing::Error,
    };
    replace_vars(s, &mut conflict, &how, &mut query.has_sub_links)?;
    query.on_conflict = Some(conflict);
    Ok(())
}

/// What the rows written have to meet: the condition of the view, when it asks for it.
fn add_check_options(query: &mut Query, view: &Relation, qual: Option<Node>) -> SqlResult<()> {
    let (mut has_check, mut cascaded) = check_option(view)?;
    let has_conflict = reads_conflict(query);
    if let Some(Node::WithCheckOption(parent)) = query.with_check_options.first()
        && parent.cascaded
    {
        // That of a view over this one is of this one too.
        (has_check, cascaded) = (true, true);
    }
    if !(has_check || has_conflict) || (!cascaded && qual.is_none()) {
        return Ok(());
    }
    if let Some(qual) = &qual
        && !query.has_sub_links
        && query.command_type == CmdType::CmdInsert
    {
        query.has_sub_links = has_sublink(qual);
    }
    let relname = Some(view.name.clone());
    if has_conflict && qual.is_some() {
        let kind = WCOKind::WcoViewConflictCheck;
        let check = WithCheckOption {
            kind,
            relname: relname.clone(),
            qual: qual.clone(),
            ..WithCheckOption::default()
        };
        query.with_check_options.insert(0, check.into());
    }
    if has_check {
        let kind = WCOKind::WcoViewCheck;
        let check = WithCheckOption { kind, relname, qual, cascaded, polname: None };
        query.with_check_options.insert(0, check.into());
    }
    Ok(())
}
