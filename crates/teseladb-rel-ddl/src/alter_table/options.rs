//! Translated from `ATExecSetRelOptions` and `ATExecGenericOptions` of commands/tablecmds.c, and from
//! `transformGenericOptions` of commands/foreigncmds.c, of the reference (see NOTICE).

use teseladb_rel_catalog::forms::{
    Form, PgAm, PgClass, PgForeignDataWrapper, PgForeignServer, PgForeignTable, PgRewrite,
};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{
    pg_class::*, pg_foreign_data_wrapper, pg_foreign_server, pg_foreign_table, pg_rewrite, pg_type,
};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{CacheId, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{AlterTableCmd, AlterTableType, DefElem, DefElemAction, Node};

use super::unsupported_kind;
use crate::define;
use crate::reloptions::{self, TOAST_NAMESPACE};
use crate::rows::{cached, class, forms, save, stored};
use crate::view::can_be_checked;

/// The options a step holds.
pub(super) fn list(def: Option<&Node>) -> SqlResult<&[Node]> {
    match def {
        None => Ok(&[]),
        Some(Node::List(list)) => Ok(list),
        Some(other) => Err(SqlError::internal(format!("unrecognized node type: {}", other.tag()))),
    }
}

/// The query of a view.
fn check_view_rows(s: &mut Session, view: Oid) -> SqlResult<()> {
    let filter = [(pg_rewrite::EV_CLASS, view.into())];
    let rules = forms::<PgRewrite>(s, &filter)?;
    let rule = rules.iter().find(|r| r.rulename == "_RETURN");
    let rule =
        rule.ok_or_else(|| SqlError::internal("invalid _RETURN rule action specification"))?;
    let actions = stored(&rule.ev_action)?;
    let query = match &actions {
        Node::List(list) => list.first(),
        other => Some(other),
    };
    let Some(Node::Query(query)) = query else {
        return Err(SqlError::internal("invalid _RETURN rule action specification"));
    };
    can_be_checked(s, query)
}

/// `SET ( … )`, `RESET ( … )` and what `CREATE OR REPLACE VIEW` does.
pub(super) fn change(s: &mut Session, of: &Relation, step: &AlterTableCmd) -> SqlResult<()> {
    let given = list(step.def.as_ref())?;
    let replace = step.subtype == AlterTableType::AtReplaceRelOptions;
    if given.is_empty() && !replace {
        return Ok(());
    }
    let reset = step.subtype == AlterTableType::AtResetRelOptions;
    let mut form = class(s, of.oid)?;
    let old = if replace { None } else { form.reloptions.take() }.unwrap_or_default();
    let new = reloptions::changed(s, old, given, None, &[TOAST_NAMESPACE], false, reset)?;
    match of.kind {
        RELKIND_RELATION | RELKIND_MATVIEW => reloptions::check_table(s, of.kind, &new)?,
        RELKIND_PARTITIONED_TABLE => reloptions::check_partitioned(&new)?,
        RELKIND_VIEW => {
            reloptions::check_view(s, &new)?;
            if reloptions::value(&new, "check_option").is_some() {
                check_view_rows(s, of.oid)?;
            }
        }
        RELKIND_INDEX | RELKIND_PARTITIONED_INDEX => {
            let what = format!("access method {}", form.relam);
            let am: PgAm = cached(s, CacheId::Amoid, &[form.relam.into()], &what)?;
            reloptions::check_index(s, am.amhandler, &new)?;
        }
        kind => {
            let text = format!("cannot set options for relation \"{}\"", of.name);
            return Err(unsupported_kind(text, kind));
        }
    }
    form.reloptions = (!new.is_empty()).then_some(new);
    save::<PgClass>(s, &form)?;
    if of.kind == RELKIND_RELATION || of.kind == RELKIND_MATVIEW {
        // The long values are in the rows of the table, so there is nothing to keep; the options have to be good.
        let names = [TOAST_NAMESPACE];
        let toast =
            reloptions::changed(s, Vec::new(), given, Some(TOAST_NAMESPACE), &names, false, reset)?;
        reloptions::check_table(s, RELKIND_TOASTVALUE, &toast)?;
    }
    Ok(())
}

/// The row of a foreign table, and the function that checks the options of its wrapper: 0 for none.
pub(super) fn wrapper_validator(
    s: &mut Session,
    of: &Relation,
) -> SqlResult<(PgForeignTable, Oid)> {
    let table = forms::<PgForeignTable>(s, &[(pg_foreign_table::FTRELID, of.oid.into())])?.pop();
    let table = table.ok_or_else(|| {
        let text = format!("foreign table \"{}\" does not exist", of.name);
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    let id = table.ftserver;
    let server = forms::<PgForeignServer>(s, &[(pg_foreign_server::OID, id.into())])?.pop();
    let server = server.ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for foreign server {id}"))
    })?;
    let id = server.srvfdw;
    let filter = [(pg_foreign_data_wrapper::OID, id.into())];
    let wrapper = forms::<PgForeignDataWrapper>(s, &filter)?.pop().ok_or_else(|| {
        SqlError::internal(format!("cache lookup failed for foreign-data wrapper {id}"))
    })?;
    Ok((table, wrapper.fdwvalidator))
}

/// The options of a foreign object with the changes of a list, each of which says what it does with its option. The
/// wrapper has its say about the result.
pub(crate) fn generic(
    s: &mut Session,
    catalog: Oid,
    old: Option<Vec<String>>,
    given: &[Node],
    validator: Oid,
) -> SqlResult<Option<Vec<String>>> {
    let mut out = reloptions::written(&old.unwrap_or_default());
    for option in define::options(given)? {
        let name = define::name(option);
        let at = out.iter().position(|o| define::name(o) == name);
        match (option.defaction, at) {
            (DefElemAction::DefelemDrop, Some(at)) => {
                out.remove(at);
            }
            (DefElemAction::DefelemSet, Some(at)) => out[at] = option.clone(),
            (DefElemAction::DefelemDrop | DefElemAction::DefelemSet, None) => {
                let text = format!("option \"{name}\" not found");
                return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
            }
            (_, Some(_)) => {
                let text = format!("option \"{name}\" provided more than once");
                return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
            }
            (_, None) => out.push(option.clone()),
        }
    }
    let texts = texts(s, &out)?;
    if validator.is_valid() {
        let layout = ElementLayout::builtin(pg_type::TEXTOID)
            .ok_or_else(|| SqlError::internal("a text has no layout"))?;
        let values = texts.iter().map(|t| Some(t.as_str().into())).collect();
        let list = Array::vector(pg_type::TEXTOID, values).to_datum(layout)?;
        s.call(validator, Oid::INVALID, &[Some(list), Some(catalog.into())])?;
    }
    Ok((!texts.is_empty()).then_some(texts))
}

fn texts(s: &mut Session, options: &[DefElem]) -> SqlResult<Vec<String>> {
    let mut out = Vec::with_capacity(options.len());
    for option in options {
        let name = define::name(option);
        let value = define::string(s, option)?;
        if name.contains('=') {
            let text = format!("invalid option name \"{name}\": must not contain \"=\"");
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
        }
        out.push(format!("{name}={value}"));
    }
    Ok(out)
}

/// `OPTIONS ( … )` of a foreign table.
pub(super) fn change_foreign(
    s: &mut Session,
    of: &Relation,
    step: &AlterTableCmd,
) -> SqlResult<()> {
    let given = list(step.def.as_ref())?;
    if given.is_empty() {
        return Ok(());
    }
    let (mut form, validator) = wrapper_validator(s, of)?;
    let old = form.ftoptions.take();
    form.ftoptions = generic(s, PgForeignTable::CATALOG, old, given, validator)?;
    save(s, &form)
}
