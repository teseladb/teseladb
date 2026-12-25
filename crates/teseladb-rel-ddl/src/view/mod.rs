//! Translated from commands/view.c of the reference (see NOTICE): `CREATE VIEW`.

#[cfg(test)]
mod tests;

use teseladb_rel_catalog::dependency::{record_on_current_extension, references_of};
use teseladb_rel_catalog::describe::description;
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass};
use teseladb_rel_catalog::lsyscache::{
    format_type_extended, get_collation_name, type_is_collatable,
};
use teseladb_rel_catalog::namespace::{check_creation_namespace, is_any_temp_namespace};
use teseladb_rel_catalog::object::{ObjectAddress, object_namespace};
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_attribute::ATTRELID;
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::table_use::check_not_in_use;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_lang::event_trigger::{alter_table_change, alter_table_relation};
use teseladb_rel_nodes::definitions::{Definitions, RuleDefinition};
use teseladb_rel_nodes::pipeline::{ParamTypes, Pipeline};
use teseladb_rel_nodes::typing::{describe, need, target};
use teseladb_rel_nodes::{
    CmdType, ColumnDef, CreateStmt, DefElem, Node, Query, RangeVar, RawStmt, TypeName,
    ViewCheckOption, ViewStmt,
};

use crate::rows::{class, forms, save};
use crate::table::{append_column, build_column, define_relation};
use crate::{define, reloptions};

/// The name of the rule that gives a view its rows.
pub(crate) const SELECT_RULE: &str = "_RETURN";
/// The option that says how the new rows of a view are checked.
const CHECK_OPTION: &str = "check_option";

/// `CREATE VIEW`. `at` is where the statement is in the text and how long it is.
pub fn create_view(s: &mut Session, stmt: &ViewStmt, text: &str, at: (i32, i32)) -> SqlResult<Oid> {
    let raw = RawStmt { stmt: stmt.query.clone(), stmt_location: at.0, stmt_len: at.1 };
    let analyze = s.slot::<Pipeline>().analyze;
    let mut query = analyze(s, &raw, text, &mut ParamTypes::default())?;
    if matches!(query.utility_stmt, Some(Node::CreateTableAsStmt(_))) {
        return Err(SqlError::unsupported("views must not contain SELECT INTO"));
    }
    if query.command_type != CmdType::CmdSelect {
        return Err(SqlError::internal("unexpected parse analysis result"));
    }
    if query.has_modifying_cte {
        let text = "views must not contain data-modifying statements in WITH";
        return Err(SqlError::unsupported(text));
    }
    let mut options = stmt.options.clone();
    let how = match stmt.with_check_option {
        ViewCheckOption::NoCheckOption => None,
        ViewCheckOption::LocalCheckOption => Some("local"),
        ViewCheckOption::CascadedCheckOption => Some("cascaded"),
    };
    options.extend(how.map(|how| {
        Node::from(DefElem {
            defname: Some(CHECK_OPTION.to_owned()),
            arg: Some(Node::string(how)),
            location: -1,
            ..DefElem::default()
        })
    }));
    if define::options(&options)?.iter().any(|o| define::name(o) == CHECK_OPTION) {
        can_be_checked(s, &query)?;
    }
    rename_columns(&mut query, &stmt.aliases)?;
    let mut name: RangeVar =
        stmt.view.as_deref().cloned().ok_or_else(|| SqlError::internal("no relation"))?;
    if name.relpersistence == RELPERSISTENCE_UNLOGGED {
        let text = "views cannot be unlogged because they do not have storage";
        return Err(SqlError::new(states::SYNTAX_ERROR, text));
    }
    if name.relpersistence == RELPERSISTENCE_PERMANENT
        && let Some(object) = temporary_object(s, &query)?
    {
        name.relpersistence = RELPERSISTENCE_TEMP;
        let shown = name.relname.as_deref().unwrap_or_default();
        let text = format!("view \"{shown}\" will be a temporary view");
        let object = description(s, object, false)?.unwrap_or_default();
        let detail = format!("It depends on temporary {object}.");
        s.notice(SqlError::notice(text).detail(detail));
    }
    define_view(s, name, query, stmt.replace, options, text)
}

/// Fails if the rows written through a view cannot be checked.
pub(crate) fn can_be_checked(s: &mut Session, query: &Query) -> SqlResult<()> {
    let why = s.slot::<Definitions>().not_updatable;
    let Some(why) = why(s, query, true)? else { return Ok(()) };
    let text = "WITH CHECK OPTION is supported only on automatically updatable views";
    Err(SqlError::unsupported(text).hint(why))
}

/// Gives the columns the names of a list, which can be shorter.
fn rename_columns(query: &mut Query, names: &[Node]) -> SqlResult<()> {
    let mut names = names.iter();
    for entry in &mut query.target_list {
        let Node::TargetEntry(entry) = entry else {
            return Err(SqlError::internal(format!("a target list holds a {}", entry.tag())));
        };
        if entry.resjunk {
            continue;
        }
        let Some(name) = names.next() else { return Ok(()) };
        entry.resname = name.as_string().map(str::to_owned);
    }
    if names.next().is_some() {
        let text = "CREATE VIEW specifies more column names than columns";
        return Err(SqlError::new(states::SYNTAX_ERROR, text));
    }
    Ok(())
}

/// The first temporary object a query needs.
pub(crate) fn temporary_object(s: &mut Session, query: &Query) -> SqlResult<Option<ObjectAddress>> {
    for object in references_of(s, &Node::from(query.clone()), &[])? {
        let schema = object_namespace(s, object.catalog, object.object)?;
        if schema.is_valid() && is_any_temp_namespace(s, schema)? {
            return Ok(Some(object));
        }
    }
    Ok(None)
}

/// The columns of the result of a query, as a command would write them.
fn columns(s: &mut Session, query: &Query) -> SqlResult<Vec<ColumnDef>> {
    let mut out = Vec::with_capacity(query.target_list.len());
    for entry in &query.target_list {
        let entry = target(entry)?;
        if entry.resjunk {
            continue;
        }
        let of = describe(s, need(entry.expr.as_ref())?)?;
        if type_is_collatable(s, of.oid)? && !of.collation.is_valid() {
            let text = format!(
                "could not determine which collation to use for view column \"{}\"",
                entry.resname.as_deref().unwrap_or_default()
            );
            return Err(SqlError::new(states::INDETERMINATE_COLLATION, text)
                .hint("Use the COLLATE clause to set the collation explicitly."));
        }
        let name = TypeName {
            type_oid: of.oid,
            typemod: of.modifier,
            location: -1,
            ..TypeName::default()
        };
        out.push(ColumnDef {
            colname: entry.resname.clone(),
            type_name: Some(Box::new(name)),
            coll_oid: of.collation,
            is_local: true,
            location: -1,
            ..ColumnDef::default()
        });
    }
    Ok(out)
}

/// `DefineVirtualRelation`: makes the view, or changes the one there is.
fn define_view(
    s: &mut Session,
    mut name: RangeVar,
    query: Query,
    replace: bool,
    options: Vec<Node>,
    text: &str,
) -> SqlResult<Oid> {
    let columns = columns(s, &query)?;
    let mode = if replace { lock::ACCESS_EXCLUSIVE } else { 0 };
    let (_, existing) = check_creation_namespace(s, &mut name, mode)?;
    if !replace || !existing.is_valid() {
        let stmt = CreateStmt {
            relation: Some(Box::new(name)),
            table_elts: columns.into_iter().map(Node::from).collect(),
            options,
            ..CreateStmt::default()
        };
        let view = define_relation(s, &stmt, RELKIND_VIEW, Oid::INVALID, text)?;
        increment(s)?;
        store_query(s, view, query, replace)?;
        return Ok(view);
    }
    alter_table_relation(s, existing);
    let form = class(s, existing)?;
    if form.relkind != RELKIND_VIEW {
        let text = format!("\"{}\" is not a view", form.relname);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    check_not_in_use(s, existing, &form.relname, "CREATE OR REPLACE VIEW")?;
    let mut new = Vec::with_capacity(columns.len());
    for column in &columns {
        new.push(build_column(s, column)?);
    }
    let mut old = forms::<PgAttribute>(s, &[(ATTRELID, existing.into())])?;
    old.retain(|c| c.attnum > 0);
    old.sort_by_key(|c| c.attnum);
    check_columns(s, &new, &old)?;
    for column in new.drain(old.len()..) {
        append_column(s, existing, column)?;
    }
    store_query(s, existing, query, replace)?;
    increment(s)?;
    let options = reloptions::changed(s, Vec::new(), &options, None, &[], false, false)?;
    reloptions::check_view(s, &options)?;
    let form = class(s, existing)?;
    save(s, &PgClass { reloptions: (!options.is_empty()).then_some(options), ..form })?;
    // The options are always written again, as a step of ALTER TABLE.
    alter_table_change(s);
    let own = ObjectAddress::new(PgClass::CATALOG, existing);
    record_on_current_extension(s, own, true)?;
    increment(s)?;
    Ok(existing)
}

/// The type of a column with its modifier.
fn type_text(s: &mut Session, of: &PgAttribute) -> SqlResult<String> {
    let text = format_type_extended(s, of.atttypid, Some(of.atttypmod), false)?;
    Ok(text.unwrap_or_default())
}

/// Fails if a view would lose a column or change one: only new ones can come after them.
fn check_columns(s: &mut Session, new: &[PgAttribute], old: &[PgAttribute]) -> SqlResult<()> {
    let wrong = |text: String| SqlError::new(states::INVALID_TABLE_DEFINITION, text);
    if new.len() < old.len() {
        return Err(wrong("cannot drop columns from view".to_owned()));
    }
    for (new, old) in new.iter().zip(old) {
        let name = &old.attname;
        if new.attisdropped != old.attisdropped {
            return Err(wrong("cannot drop columns from view".to_owned()));
        }
        if new.attname != *name {
            let text =
                format!("cannot change name of view column \"{name}\" to \"{}\"", new.attname);
            return Err(wrong(text).hint(
                "Use ALTER VIEW ... RENAME COLUMN ... to change name of view column instead.",
            ));
        }
        if (new.atttypid, new.atttypmod) != (old.atttypid, old.atttypmod) {
            let from = type_text(s, old)?;
            let to = type_text(s, new)?;
            let text =
                format!("cannot change data type of view column \"{name}\" from {from} to {to}");
            return Err(wrong(text));
        }
        if new.attcollation != old.attcollation {
            let from = get_collation_name(s, old.attcollation)?.unwrap_or_default();
            let to = get_collation_name(s, new.attcollation)?.unwrap_or_default();
            let text = format!(
                "cannot change collation of view column \"{name}\" from \"{from}\" to \"{to}\""
            );
            return Err(wrong(text));
        }
    }
    Ok(())
}

/// `StoreViewQuery`: keeps the query of a view as its rule.
pub(crate) fn store_query(
    s: &mut Session,
    view: Oid,
    query: Query,
    replace: bool,
) -> SqlResult<()> {
    let define = s.slot::<Definitions>().define_rule;
    let rule = RuleDefinition {
        name: SELECT_RULE,
        relation: view,
        condition: None,
        event: CmdType::CmdSelect,
        instead: true,
        replace,
        actions: vec![query],
    };
    define(s, &rule).map(|_| ())
}
