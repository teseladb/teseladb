//! Translated from `DefineDomain` and the constraints of a domain of commands/typecmds.c of the reference (see NOTICE).

use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgConstraint, PgType};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{format_type_be, get_typcollation};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_constraint::{CONSTRAINT_CHECK, CONSTRAINT_NOTNULL};
use teseladb_rel_core::ids::pg_type::*;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_lang::partition::check_usage_of_types;
use teseladb_rel_nodes::definitions::{DefinitionExpr, Definitions, ExprScope};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{ACL_USAGE, ConstrType, Constraint, CreateDomainStmt, Node, to_text};
use teseladb_rel_parse::analyze::type_name::{
    lookup_collation, type_name_to_string, typename_type,
};

use super::{NewType, add_array, create_type, free_name, invalid, new_form, place_for};
use crate::rows::new_oid;
use crate::table::{
    ConstraintOwner, NewConstraint, choose_constraint_name, constraint_name_is_used, constraints,
    cook_default, create_constraint,
};

fn syntax(text: &str) -> SqlError {
    SqlError::new(states::SYNTAX_ERROR, text)
}

/// The default of a domain as it is kept: the text a user reads and the tree. A null is as having none.
pub(super) fn default_value(
    s: &mut Session,
    domain: &PgType,
    raw: &Node,
    text: &str,
) -> SqlResult<Option<(String, Node)>> {
    let column = PgAttribute {
        attname: domain.typname.clone(),
        atttypid: domain.typbasetype,
        atttypmod: domain.typtypmod,
        ..PgAttribute::default()
    };
    let expr = cook_default(s, raw, &column, text)?;
    if matches!(&expr, Node::Const(value) if value.constvalue.is_none()) {
        return Ok(None);
    }
    let deparse = s.slot::<Pipeline>().deparse;
    Ok(Some((deparse(s, &expr, Oid::INVALID, false)?, expr)))
}

/// Looks at the constraints of a new domain, and gives its form what the simple ones say.
fn simple_rules(
    s: &mut Session,
    form: &mut PgType,
    rules: &[Constraint],
    text: &str,
) -> SqlResult<()> {
    use ConstrType::*;
    let (mut has_default, mut says_null) = (false, false);
    for rule in rules {
        let conflict = "conflicting NULL/NOT NULL constraints";
        let error = match rule.contype {
            ConstrDefault if has_default => syntax("multiple default expressions"),
            ConstrDefault => {
                has_default = true;
                let raw = rule.raw_expr.as_ref();
                let value = raw.map(|raw| default_value(s, form, raw, text)).transpose()?;
                let (written, kept) = value.flatten().unzip();
                form.typdefault = written;
                form.typdefaultbin = kept.as_ref().map(to_text);
                continue;
            }
            ConstrNotnull if says_null && !form.typnotnull => syntax(conflict),
            ConstrNotnull if says_null => {
                invalid("redundant NOT NULL constraint definition".to_owned())
            }
            ConstrNotnull if rule.is_no_inherit => {
                let text = "not-null constraints for domains cannot be marked NO INHERIT";
                invalid(text.to_owned())
            }
            ConstrNull if says_null && form.typnotnull => syntax(conflict),
            ConstrNotnull | ConstrNull => {
                form.typnotnull = rule.contype == ConstrNotnull;
                says_null = true;
                continue;
            }
            ConstrCheck if rule.is_no_inherit => {
                invalid("check constraints for domains cannot be marked NO INHERIT".to_owned())
            }
            ConstrCheck => continue,
            ConstrUnique => syntax("unique constraints not possible for domains"),
            ConstrPrimary => syntax("primary key constraints not possible for domains"),
            ConstrExclusion => syntax("exclusion constraints not possible for domains"),
            ConstrForeign => syntax("foreign key constraints not possible for domains"),
            ConstrAttrDeferrable
            | ConstrAttrNotDeferrable
            | ConstrAttrDeferred
            | ConstrAttrImmediate => SqlError::unsupported(
                "specifying constraint deferrability not supported for domains",
            ),
            ConstrGenerated | ConstrIdentity => {
                SqlError::unsupported("specifying GENERATED not supported for domains")
            }
            ConstrAttrEnforced | ConstrAttrNotEnforced => {
                let text = "specifying constraint enforceability not supported for domains";
                invalid(text.to_owned())
            }
        };
        return Err(error.at(text, rule.location));
    }
    Ok(())
}

/// `CREATE DOMAIN`: `DefineDomain`.
pub fn create_domain(
    s: &mut Session,
    stmt: &CreateDomainStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let (name, schema) = place_for(s, &stmt.domainname)?;
    free_name(s, &name, schema)?;
    let written = stmt.type_name.as_deref();
    let written = written.ok_or_else(|| SqlError::internal("a domain has no type"))?;
    let (base, typmod) = typename_type(s, written, Some(text))?;
    let can_be = [
        TYPTYPE_BASE,
        TYPTYPE_COMPOSITE,
        TYPTYPE_DOMAIN,
        TYPTYPE_ENUM,
        TYPTYPE_RANGE,
        TYPTYPE_MULTIRANGE,
    ];
    if !can_be.contains(&base.typtype) {
        let of = type_name_to_string(s, written)?;
        let message = format!("\"{of}\" is not a valid base type for a domain");
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message).at(text, written.location));
    }
    let user = s.user;
    match object_check(s, PgType::CATALOG, base.oid, user, ACL_USAGE)? {
        AclResult::Ok => {}
        refused => return Err(denied_type(s, refused, base.oid)?),
    }
    let collation = match &stmt.coll_clause {
        Some(clause) => lookup_collation(s, &clause.collname, None, -1)?,
        None => base.typcollation,
    };
    if collation.is_valid() && !base.typcollation.is_valid() {
        let message =
            format!("collations are not supported by type {}", format_type_be(s, base.oid)?);
        return Err(SqlError::new(states::DATATYPE_MISMATCH, message).at(text, written.location));
    }
    let mut form = PgType {
        typlen: base.typlen,
        typbyval: base.typbyval,
        typtype: TYPTYPE_DOMAIN,
        typcategory: base.typcategory,
        typdelim: base.typdelim,
        typinput: functions::F_DOMAIN_IN,
        typoutput: base.typoutput,
        typreceive: functions::F_DOMAIN_RECV,
        typsend: base.typsend,
        typanalyze: base.typanalyze,
        typalign: base.typalign,
        typstorage: base.typstorage,
        typbasetype: base.oid,
        typtypmod: typmod,
        typndims: written.array_bounds.len() as i32,
        typcollation: collation,
        typdefault: base.typdefault,
        typdefaultbin: base.typdefaultbin,
        ..new_form(s, &name, schema)
    };
    let rules = constraints(&stmt.constraints)?;
    simple_rules(s, &mut form, &rules, text)?;
    if let Some(kept) = &form.typdefaultbin {
        let default = crate::rows::stored(kept)?;
        check_usage_of_types(s, &default, &[])?;
    }
    form.typarray = new_oid::<PgType>(s)?;
    let oid = create_type(s, NewType { form: form.clone(), ..NewType::default() })?;
    form.oid = oid;
    add_array(s, &form)?;
    for rule in &rules {
        match rule.contype {
            ConstrType::ConstrCheck => {
                add_check(s, &form, rule, false)?;
            }
            ConstrType::ConstrNotnull => {
                add_not_null(s, &form, rule)?;
            }
            _ => {}
        }
        increment(s)?;
    }
    Ok(ObjectAddress::new(PgType::CATALOG, oid))
}

/// The constraint of a kind a rule asks for, with the name it gives or a free one.
fn constraint_for(
    s: &mut Session,
    domain: &PgType,
    rule: &Constraint,
    kind: u8,
    label: &str,
) -> SqlResult<NewConstraint> {
    let owner = ConstraintOwner::Domain(domain.oid);
    let name = match &rule.conname {
        Some(name) if constraint_name_is_used(s, owner, name)? => {
            let text =
                format!("constraint \"{name}\" for domain \"{}\" already exists", domain.typname);
            return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
        }
        Some(name) => name.clone(),
        None => choose_constraint_name(s, &domain.typname, None, label, domain.typnamespace, &[])?,
    };
    let mut new = NewConstraint::new(&name, domain.typnamespace, kind, owner);
    new.form.convalidated = !rule.skip_validation;
    Ok(new)
}

/// Adds a `CHECK` to a domain, and gives it with its condition: `domainAddCheckConstraint`. It is made `again` when
/// another command took it away, and then nobody is asked for the types it uses.
pub(super) fn add_check(
    s: &mut Session,
    domain: &PgType,
    rule: &Constraint,
    again: bool,
) -> SqlResult<(ObjectAddress, Node)> {
    let mut new = constraint_for(s, domain, rule, CONSTRAINT_CHECK, "check")?;
    let raw = rule.raw_expr.as_ref().ok_or_else(|| SqlError::internal("a check is empty"))?;
    let base = domain.typbasetype;
    let scope = ExprScope {
        kind: DefinitionExpr::DomainCheck,
        relation: Oid::INVALID,
        value: Some((base, domain.typtypmod, get_typcollation(s, base)?)),
        // The reference gives no position in the errors of this expression.
        text: "",
    };
    let expression = s.slot::<Definitions>().expression;
    let condition = expression(s, raw, &scope)?;
    if !again {
        check_usage_of_types(s, &condition, &[])?;
    }
    new.expr = Some(condition.clone());
    let oid = create_constraint(s, new)?;
    Ok((ObjectAddress::new(PgConstraint::CATALOG, oid), condition))
}

/// Notes that a domain takes no nulls: `domainAddNotNullConstraint`.
pub(super) fn add_not_null(
    s: &mut Session,
    domain: &PgType,
    rule: &Constraint,
) -> SqlResult<ObjectAddress> {
    let new = constraint_for(s, domain, rule, CONSTRAINT_NOTNULL, "not_null")?;
    Ok(ObjectAddress::new(PgConstraint::CATALOG, create_constraint(s, new)?))
}
