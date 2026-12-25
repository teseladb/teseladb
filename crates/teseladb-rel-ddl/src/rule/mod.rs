//! Translated from DefineRule and RenameRewriteRule of rewrite/rewriteDefine.c and from rewrite/rewriteRemove.c of the
//! reference (see NOTICE): the rules. The analysis (028) keeps them.

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::forms::{Form, PgClass, PgRewrite};
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_core::ids::pg_class::{RELKIND_PARTITIONED_TABLE, RELKIND_RELATION, RELKIND_VIEW};
use teseladb_rel_core::ids::pg_rewrite;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::definitions::{Definitions, RuleDefinition};
use teseladb_rel_nodes::{RangeVar, RenameStmt, RuleStmt};

use crate::rows::{class, erase, forms, save};
use crate::table::not_a_system_catalog;
use crate::view::SELECT_RULE;

fn incomplete() -> SqlError {
    SqlError::internal("the command of a rule is incomplete")
}

/// `CREATE RULE`.
pub fn create_rule(s: &mut Session, stmt: &RuleStmt, text: &str) -> SqlResult<ObjectAddress> {
    let of = *s.slot::<Definitions>();
    let (actions, condition) = (of.rule)(s, stmt, text)?;
    let var = stmt.relation.as_deref().ok_or_else(incomplete)?;
    let how = Lookup { lock: lock::ACCESS_EXCLUSIVE, ..Lookup::default() };
    let relation = range_var_relid(s, var, how, None)?;
    let rule = RuleDefinition {
        name: stmt.rulename.as_deref().ok_or_else(incomplete)?,
        relation,
        condition,
        event: stmt.event,
        instead: stmt.instead,
        replace: stmt.replace,
        actions,
    };
    Ok(ObjectAddress::new(PgRewrite::CATALOG, (of.define_rule)(s, &rule)?))
}

/// `ALTER RULE … RENAME TO`.
pub(crate) fn rename_rule(s: &mut Session, stmt: &RenameStmt) -> SqlResult<ObjectAddress> {
    let var = stmt.relation.as_deref().ok_or_else(incomplete)?;
    let old = stmt.subname.as_deref().ok_or_else(incomplete)?;
    let new = stmt.newname.as_deref().ok_or_else(incomplete)?;
    let how = Lookup { lock: lock::ACCESS_EXCLUSIVE, ..Lookup::default() };
    let mut check = |s: &mut Session, var: &RangeVar, oid: Oid, _: Oid| can_rename(s, var, oid);
    let relation = range_var_relid(s, var, how, Some(&mut check))?;
    let name = class(s, relation)?.relname;
    let rules = forms::<PgRewrite>(s, &[(pg_rewrite::EV_CLASS, relation.into())])?;
    let form = rules.iter().find(|r| r.rulename == old).ok_or_else(|| {
        let text = format!("rule \"{old}\" for relation \"{name}\" does not exist");
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    if rules.iter().any(|r| r.rulename == new) {
        let text = format!("rule \"{new}\" for relation \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    let invalid = |text| Err(SqlError::new(states::INVALID_OBJECT_DEFINITION, text));
    if form.ev_type == b'1' {
        return invalid("renaming an ON SELECT rule is not allowed".to_owned());
    }
    if new == SELECT_RULE {
        return invalid(format!("non-view rule for \"{name}\" must not be named \"{new}\""));
    }
    save(s, &PgRewrite { rulename: new.to_owned(), ..form.clone() })?;
    Ok(ObjectAddress::new(PgRewrite::CATALOG, form.oid))
}

/// Fails for a relation whose rules the user cannot rename: `RangeVarCallbackForRenameRule`.
fn can_rename(s: &mut Session, var: &RangeVar, relation: Oid) -> SqlResult<()> {
    if !relation.is_valid() {
        return Ok(());
    }
    let form = class(s, relation)?;
    let name = var.relname.as_deref().unwrap_or_default();
    if !matches!(form.relkind, RELKIND_RELATION | RELKIND_VIEW | RELKIND_PARTITIONED_TABLE) {
        let text = format!("relation \"{name}\" cannot have rules");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
            .detail(relkind_not_supported(form.relkind)));
    }
    not_a_system_catalog(s, &form, name)?;
    let user = s.user;
    if owner_check(s, PgClass::CATALOG, relation, user)? {
        return Ok(());
    }
    Err(denied(AclResult::NotOwner, relation_kind(form.relkind), name))
}

/// Takes a rule out of the catalogs.
pub(crate) fn drop_rule(s: &mut Session, rule: Oid) -> SqlResult<()> {
    let filter = [(pg_rewrite::OID, rule.into())];
    let missing = || SqlError::internal(format!("could not find tuple for rule {rule}"));
    let form = forms::<PgRewrite>(s, &filter)?.pop().ok_or_else(missing)?;
    s.txn().lock_table(s, form.ev_class, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    let of = class(s, form.ev_class)?;
    not_a_system_catalog(s, &of, &of.relname)?;
    erase(s, PgRewrite::CATALOG, &filter).map(|_| ())
}
