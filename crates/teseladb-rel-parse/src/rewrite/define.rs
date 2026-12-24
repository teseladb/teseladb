//! Translated from DefineQueryRewrite, InsertRule and checkRuleResultList of rewrite/rewriteDefine.c and from
//! rewrite/rewriteSupport.c of the reference (see NOTICE): a rule kept in the catalogs.

use teseladb_rel_catalog::acl::{
    AclResult, denied, denied_type, object_check, owner_check, relation_kind,
};
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, is_pinned, record, record_all, references_of,
};
use teseladb_rel_catalog::forms::{Form, PgClass, PgRewrite, PgType};
use teseladb_rel_catalog::is_system_class;
use teseladb_rel_catalog::lsyscache::{format_type, format_type_be};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_MATVIEW, RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_VIEW,
};
use teseladb_rel_core::{CacheId, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::RuleDefinition;
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{ACL_USAGE, CmdType, Node, Query, to_text};

use super::locks::{ACCESS_EXCLUSIVE, open};
use super::manip::{NEW_VARNO, OLD_VARNO, entry, select_of_insert};
use super::rules::{RULE_FIRES_ON_ORIGIN, rules_of};

/// The rule of a view, which gives its rows.
const VIEW_SELECT_RULE: &str = "_RETURN";

fn unsupported(message: impl Into<String>) -> SqlError {
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

fn invalid(message: impl Into<String>) -> SqlError {
    SqlError::new(states::INVALID_OBJECT_DEFINITION, message)
}

/// Keeps a rule, once its actions and its condition are analysed. Gives its identifier, 0 for one that would do nothing.
pub(crate) fn define_rule(s: &mut Session, rule: &RuleDefinition) -> SqlResult<Oid> {
    let relation = open(s, rule.relation, ACCESS_EXCLUSIVE)?;
    let class = PgClass::of(&relation.row)?;
    check_relation(s, &class)?;
    for action in &rule.actions {
        if action.result_relation == 0 || select_of_insert(action)?.is_some() {
            continue;
        }
        if action.result_relation == OLD_VARNO {
            return Err(unsupported("rule actions on OLD are not implemented")
                .hint("Use views or triggers instead."));
        }
        if action.result_relation == NEW_VARNO {
            return Err(unsupported("rule actions on NEW are not implemented")
                .hint("Use triggers instead."));
        }
    }
    if rule.event == CmdType::CmdSelect {
        check_view_rule(s, rule, &relation)?;
    } else {
        check_other_rule(s, rule, &relation)?;
    }
    if rule.actions.is_empty() && !rule.instead {
        return Ok(Oid::INVALID);
    }
    let oid = insert(s, rule)?;
    if !class.relhasrules {
        let catalog = s.catalog();
        catalog.update(s, PgClass::CATALOG, PgClass { relhasrules: true, ..class }.row())?;
    }
    Ok(oid)
}

fn check_relation(s: &mut Session, class: &PgClass) -> SqlResult<()> {
    let name = &class.relname;
    if !matches!(
        class.relkind,
        RELKIND_RELATION | RELKIND_MATVIEW | RELKIND_VIEW | RELKIND_PARTITIONED_TABLE
    ) {
        let message = format!("relation \"{name}\" cannot have rules");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message)
            .detail(relkind_not_supported(class.relkind)));
    }
    if !s.guc.on("allow_system_table_mods", false) && is_system_class(class) {
        let message = format!("permission denied: \"{name}\" is a system catalog");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    let user = s.user;
    if !owner_check(s, PgClass::CATALOG, class.oid, user)? {
        return Err(denied(AclResult::NotOwner, relation_kind(class.relkind), name));
    }
    Ok(())
}

/// What the rule of a view has to be.
fn check_view_rule(s: &mut Session, rule: &RuleDefinition, relation: &Relation) -> SqlResult<()> {
    let name = &relation.name;
    if !matches!(relation.kind, RELKIND_VIEW | RELKIND_MATVIEW) {
        let message = format!("relation \"{name}\" cannot have ON SELECT rules");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message)
            .detail(relkind_not_supported(relation.kind)));
    }
    let query = match &rule.actions[..] {
        [] => {
            return Err(unsupported("INSTEAD NOTHING rules on SELECT are not implemented")
                .hint("Use views instead."));
        }
        [query] => query,
        _ => {
            return Err(unsupported("multiple actions for rules on SELECT are not implemented"));
        }
    };
    if !rule.instead || query.command_type != CmdType::CmdSelect {
        return Err(unsupported("rules on SELECT must have action INSTEAD SELECT"));
    }
    if query.has_modifying_cte {
        return Err(unsupported(
            "rules on SELECT must not contain data-modifying statements in WITH",
        ));
    }
    if rule.condition.is_some() {
        return Err(unsupported("event qualifications are not implemented for rules on SELECT"));
    }
    check_result(s, &query.target_list, relation, true, relation.kind != RELKIND_MATVIEW)?;
    let is_select = |r: &super::rules::Rule| r.event == CmdType::CmdSelect;
    if !rule.replace && rules_of(s, relation)?.iter().any(is_select) {
        let message = format!("\"{name}\" is already a view");
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, message));
    }
    if rule.name != VIEW_SELECT_RULE {
        let message = format!("view rule for \"{name}\" must be named \"{VIEW_SELECT_RULE}\"");
        return Err(invalid(message));
    }
    Ok(())
}

/// What the rule of a command that writes has to be.
fn check_other_rule(s: &mut Session, rule: &RuleDefinition, relation: &Relation) -> SqlResult<()> {
    let mut has_returning = false;
    for query in rule.actions.iter().filter(|q| !q.returning_list.is_empty()) {
        if has_returning {
            return Err(unsupported("cannot have multiple RETURNING lists in a rule"));
        }
        has_returning = true;
        if rule.condition.is_some() {
            return Err(unsupported("RETURNING lists are not supported in conditional rules"));
        }
        if !rule.instead {
            return Err(unsupported("RETURNING lists are not supported in non-INSTEAD rules"));
        }
        check_result(s, &query.returning_list, relation, false, false)?;
    }
    if rule.name == VIEW_SELECT_RULE {
        let name = &relation.name;
        return Err(invalid(format!(
            "non-view rule for \"{name}\" must not be named \"{VIEW_SELECT_RULE}\""
        )));
    }
    Ok(())
}

/// `checkRuleResultList`: fails if the columns of a query are not those of the table.
fn check_result(
    s: &mut Session,
    list: &[Node],
    relation: &Relation,
    is_select: bool,
    same_names: bool,
) -> SqlResult<()> {
    let (whole, entry, short) = if is_select {
        ("SELECT rule's target list", "SELECT rule's target entry", "SELECT target entry")
    } else {
        ("RETURNING list", "RETURNING list's entry", "RETURNING list entry")
    };
    let mut columns = relation.desc.attributes.iter();
    let given = list.iter().filter_map(|node| match node {
        Node::TargetEntry(column) if !column.resjunk => Some(column),
        _ => None,
    });
    for (column, n) in given.zip(1..) {
        let Some(own) = columns.next() else {
            return Err(invalid(format!("{whole} has too many entries")));
        };
        if own.dropped {
            return Err(unsupported(if is_select {
                "cannot convert relation containing dropped columns to view"
            } else {
                "cannot create a RETURNING list for a relation containing dropped columns"
            }));
        }
        let differs =
            |what: &str| format!("{entry} {n} has different {what} column \"{}\"", own.name);
        let name = column.resname.as_deref().unwrap_or_default();
        if same_names && name != &*own.name {
            return Err(invalid(differs("column name from"))
                .detail(format!("SELECT target entry is named \"{name}\".")));
        }
        let is = describe(s, column.expr.as_ref().unwrap_or(&Node::Null))?;
        if own.type_oid != is.oid {
            let (from, to) = (format_type_be(s, is.oid)?, format_type_be(s, own.type_oid)?);
            return Err(invalid(differs("type from"))
                .detail(format!("{short} has type {from}, but column has type {to}.")));
        }
        if own.type_mod != is.modifier && own.type_mod != -1 && is.modifier != -1 {
            let from = format_type(s, is.oid, Some(is.modifier), false)?;
            let to = format_type(s, own.type_oid, Some(own.type_mod), false)?;
            return Err(invalid(differs("size from"))
                .detail(format!("{short} has type {from}, but column has type {to}.")));
        }
    }
    if columns.next().is_some() {
        return Err(invalid(format!("{whole} has too few entries")));
    }
    Ok(())
}

/// `InsertRule`: writes the row of a rule and what it depends on.
fn insert(s: &mut Session, rule: &RuleDefinition) -> SqlResult<Oid> {
    let actions = Node::List(rule.actions.iter().cloned().map(Node::from).collect());
    let mut form = PgRewrite {
        oid: Oid::INVALID,
        rulename: rule.name.to_owned(),
        ev_class: rule.relation,
        ev_type: b'0' + rule.event as u8,
        ev_enabled: RULE_FIRES_ON_ORIGIN,
        is_instead: rule.instead,
        ev_qual: to_text(rule.condition.as_ref().unwrap_or(&Node::Null)),
        ev_action: to_text(&actions),
    };
    let catalog = s.catalog();
    let old = s.lookup(CacheId::Rulerelname, &[rule.relation.into(), rule.name.into()])?;
    if let Some(old) = old {
        let old = PgRewrite::of(&old)?;
        if !rule.replace {
            let table = s.relation(rule.relation)?;
            let message =
                format!("rule \"{}\" for relation \"{}\" already exists", rule.name, table.name);
            return Err(SqlError::new(states::DUPLICATE_OBJECT, message));
        }
        (form.oid, form.ev_enabled) = (old.oid, old.ev_enabled);
        catalog.update(s, PgRewrite::CATALOG, form.row())?;
        delete_records(s, PgRewrite::CATALOG, form.oid, false)?;
    } else {
        form.oid = catalog.new_oid(s, PgRewrite::CATALOG)?;
        catalog.insert(s, PgRewrite::CATALOG, form.row())?;
    }
    let own = ObjectAddress::new(PgRewrite::CATALOG, form.oid);
    let how = if rule.event == CmdType::CmdSelect {
        DependencyType::Internal
    } else {
        DependencyType::Auto
    };
    record(s, own, ObjectAddress::new(PgClass::CATALOG, rule.relation), how)?;
    depend(s, own, &actions, &[])?;
    if let (Some(condition), Some(first)) = (&rule.condition, rule.actions.first()) {
        depend(s, own, condition, &tables_of(first)?.rtable)?;
    }
    Ok(form.oid)
}

/// The query of an action that has the old and the new row.
fn tables_of(action: &Query) -> SqlResult<&Query> {
    let Some(rti) = select_of_insert(action)? else { return Ok(action) };
    let select = entry(action, rti)?.subquery.as_deref();
    select.ok_or_else(|| SqlError::internal("expected to find SELECT subquery"))
}

/// Notes what a tree of a rule needs, whose types the user has to be able to use.
fn depend(s: &mut Session, own: ObjectAddress, tree: &Node, tables: &[Node]) -> SqlResult<()> {
    let mut found = references_of(s, tree, tables)?;
    found.sort_unstable();
    found.dedup();
    let user = s.user;
    for of in &found {
        if of.catalog == PgType::CATALOG && !is_pinned(of.catalog, of.object) {
            let result = object_check(s, of.catalog, of.object, user, ACL_USAGE)?;
            if result != AclResult::Ok {
                return Err(denied_type(s, result, of.object)?);
            }
        }
    }
    record_all(s, own, &found, DependencyType::Normal)
}
