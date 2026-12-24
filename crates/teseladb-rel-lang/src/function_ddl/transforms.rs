//! `CREATE TRANSFORM`: how the values of a type go in and out of a language.

use teseladb_rel_catalog::acl::{
    AclResult, denied, denied_type, object_check, owner_check, require,
};
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, record_on_current_extension, record_unique,
};
use teseladb_rel_catalog::forms::{Form, PgLanguage, PgProc, PgTransform, PgType};
use teseladb_rel_catalog::lsyscache::{format_type_be, get_typtype};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{pg_language, pg_proc, pg_type};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_EXECUTE, ACL_USAGE, CreateTransformStmt, ObjectType, ObjectWithArgs};
use teseladb_rel_parse::analyze::func::lookup_function_with_args;
use teseladb_rel_parse::analyze::type_name::typename_type_id_and_mod;
use teseladb_rel_parse::type_text;

use super::{invalid_object, require_type};

/// Makes a transform, or changes the functions of the one there is.
pub fn create(s: &mut Session, stmt: &CreateTransformStmt) -> SqlResult<ObjectAddress> {
    let missing = || SqlError::internal("a transform has no type");
    let name = stmt.type_name.as_deref().ok_or_else(missing)?;
    let of = typename_type_id_and_mod(s, name, None)?.0;
    let what = match get_typtype(s, of)? {
        pg_type::TYPTYPE_PSEUDO => Some("pseudo-type"),
        pg_type::TYPTYPE_DOMAIN => Some("domain"),
        _ => None,
    };
    if let Some(what) = what {
        let message = format!("data type {} is a {what}", type_text(name));
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let user = s.user;
    if !owner_check(s, PgType::CATALOG, of, user)? {
        return Err(denied_type(s, AclResult::NotOwner, of)?);
    }
    require_type(s, of)?;
    let language_name = stmt.lang.as_deref().unwrap_or_default();
    let Some(language) = s.lookup(CacheId::Langname, &[language_name.into()])? else {
        let message = format!("language \"{language_name}\" does not exist");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, message));
    };
    let language = language.oid(pg_language::OID)?;
    let allowed = object_check(s, PgLanguage::CATALOG, language, user, ACL_USAGE)?;
    require(allowed, ObjectType::ObjectLanguage, language_name)?;
    let from_sql = function(s, stmt.fromsql.as_deref(), |of| {
        (of != pg_type::INTERNALOID)
            .then_some("return data type of FROM SQL function must be internal")
    })?;
    let to_sql = function(s, stmt.tosql.as_deref(), |result| {
        (result != of)
            .then_some("return data type of TO SQL function must be the transform data type")
    })?;

    let catalog = s.catalog();
    let old = s.lookup(CacheId::Trftypelang, &[of.into(), language.into()])?;
    let is_replace = old.is_some();
    let oid = match &old {
        Some(_) if !stmt.replace => {
            let of = format_type_be(s, of)?;
            let message =
                format!("transform for type {of} language \"{language_name}\" already exists");
            return Err(SqlError::new(states::DUPLICATE_OBJECT, message));
        }
        Some(old) => PgTransform::of(old)?.oid,
        None => catalog.new_oid(s, PgTransform::CATALOG)?,
    };
    let form =
        PgTransform { oid, trftype: of, trflang: language, trffromsql: from_sql, trftosql: to_sql };
    if is_replace {
        catalog.update(s, PgTransform::CATALOG, form.row())?;
        delete_records(s, PgTransform::CATALOG, oid, true)?;
    } else {
        catalog.insert(s, PgTransform::CATALOG, form.row())?;
    }
    let itself = ObjectAddress::new(PgTransform::CATALOG, oid);
    let mut needs = vec![
        ObjectAddress::new(PgLanguage::CATALOG, language),
        ObjectAddress::new(PgType::CATALOG, of),
    ];
    let functions = [from_sql, to_sql].into_iter().filter(|of| of.is_valid());
    needs.extend(functions.map(|of| ObjectAddress::new(PgProc::CATALOG, of)));
    record_unique(s, itself, needs, DependencyType::Normal)?;
    record_on_current_extension(s, itself, is_replace)?;
    Ok(itself)
}

/// One of its functions, or 0 when it has not that one. `wrong` says what is wrong in the type of its result.
fn function(
    s: &mut Session,
    named: Option<&ObjectWithArgs>,
    wrong: impl Fn(Oid) -> Option<&'static str>,
) -> SqlResult<Oid> {
    let Some(named) = named else { return Ok(Oid::INVALID) };
    let kind = ObjectType::ObjectFunction;
    let oid = lookup_function_with_args(s, kind, named, false)?;
    let name = name_list_to_string(&named.objname);
    let user = s.user;
    if !owner_check(s, PgProc::CATALOG, oid, user)? {
        return Err(denied(AclResult::NotOwner, kind, &name));
    }
    let allowed = object_check(s, PgProc::CATALOG, oid, user, ACL_EXECUTE)?;
    require(allowed, kind, &name)?;
    let form = PgProc::of(&*s.need(CacheId::Procoid, &[oid.into()])?)?;
    let message = if let Some(message) = wrong(form.prorettype) {
        message
    } else if form.provolatile == pg_proc::PROVOLATILE_VOLATILE {
        "transform function must not be volatile"
    } else if form.prokind != pg_proc::PROKIND_FUNCTION {
        "transform function must be a normal function"
    } else if form.proretset {
        "transform function must not return a set"
    } else if form.pronargs != 1 {
        "transform function must take one argument"
    } else if form.proargtypes.0 != [pg_type::INTERNALOID] {
        "first argument of transform function must be type internal"
    } else {
        return Ok(oid);
    };
    Err(invalid_object(message))
}
