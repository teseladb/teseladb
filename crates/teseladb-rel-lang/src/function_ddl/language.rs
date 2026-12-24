//! `CREATE LANGUAGE`: commands/proclang.c.

use teseladb_rel_catalog::acl::is_superuser;
use teseladb_rel_catalog::dependency::{
    DependencyType, delete_records, record_on_current_extension, record_owner, record_unique,
};
use teseladb_rel_catalog::forms::{Form, PgLanguage, PgProc};
use teseladb_rel_catalog::lsyscache::get_func_rettype;
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{CreatePLangStmt, Node};
use teseladb_rel_parse::analyze::func::lookup_function;

/// Makes a language, or changes the functions of the one there is.
pub fn create(s: &mut Session, stmt: &CreatePLangStmt) -> SqlResult<ObjectAddress> {
    let owner = s.user;
    if !is_superuser(s, owner)? {
        let message = "must be superuser to create custom procedural language";
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    let handler = lookup_function(s, &stmt.plhandler, Some(&[]), false)?;
    if get_func_rettype(s, handler)? != pg_type::LANGUAGE_HANDLEROID {
        let name = name_list_to_string(&stmt.plhandler);
        let message = format!("function {name} must return type language_handler");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let inline = optional(s, &stmt.plinline, pg_type::INTERNALOID)?;
    let validator = optional(s, &stmt.plvalidator, pg_type::OIDOID)?;
    let name = stmt.plname.clone().unwrap_or_default();
    let catalog = s.catalog();
    let old = s.lookup(CacheId::Langname, &[name.as_str().into()])?;
    let old = old.map(|r| PgLanguage::of(&r)).transpose()?;
    if old.is_some() && !stmt.replace {
        let message = format!("language \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, message));
    }
    let is_update = old.is_some();
    // The one there is keeps its identifier, its owner and its privileges.
    let (oid, lanowner, lanacl) = match old {
        Some(old) => (old.oid, old.lanowner, old.lanacl),
        None => (catalog.new_oid(s, PgLanguage::CATALOG)?, owner, None),
    };
    let form = PgLanguage {
        oid,
        lanname: name,
        lanowner,
        lanispl: true,
        lanpltrusted: stmt.pltrusted,
        lanplcallfoid: handler,
        laninline: inline,
        lanvalidator: validator,
        lanacl,
    };
    if is_update {
        catalog.update(s, PgLanguage::CATALOG, form.row())?;
        delete_records(s, PgLanguage::CATALOG, oid, true)?;
    } else {
        catalog.insert(s, PgLanguage::CATALOG, form.row())?;
        record_owner(s, PgLanguage::CATALOG, oid, owner)?;
    }
    let itself = ObjectAddress::new(PgLanguage::CATALOG, oid);
    record_on_current_extension(s, itself, is_update)?;
    let functions = [handler, inline, validator].into_iter().filter(|of| of.is_valid());
    let needs = functions.map(|of| ObjectAddress::new(PgProc::CATALOG, of)).collect();
    record_unique(s, itself, needs, DependencyType::Normal)?;
    Ok(itself)
}

/// A function with one argument, or 0 when the command does not name it.
fn optional(s: &mut Session, name: &[Node], argument: Oid) -> SqlResult<Oid> {
    if name.is_empty() {
        return Ok(Oid::INVALID);
    }
    lookup_function(s, name, Some(&[argument]), false)
}
