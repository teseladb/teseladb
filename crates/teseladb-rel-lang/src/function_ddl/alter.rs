//! `ALTER FUNCTION`, `ALTER PROCEDURE` and `ALTER ROUTINE`, but for what every object has: its name, its owner and its
//! schema.

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check};
use teseladb_rel_catalog::dependency::{DependencyType, change_reference, record};
use teseladb_rel_catalog::forms::{Form, PgProc};
use teseladb_rel_catalog::namespace::name_list_to_string;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_proc;
use teseladb_rel_core::{CacheId, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::AlterFunctionStmt;
use teseladb_rel_parse::analyze::func::lookup_function_with_args;

use super::attributes::{self, Common};

/// Changes the attributes of a function. The text is that of the command.
pub fn alter(s: &mut Session, stmt: &AlterFunctionStmt, text: &str) -> SqlResult<ObjectAddress> {
    let missing = || SqlError::internal("ALTER FUNCTION has no function");
    let named = stmt.func.as_deref().ok_or_else(missing)?;
    let oid = lookup_function_with_args(s, stmt.objtype, named, false)?;
    let itself = ObjectAddress::new(PgProc::CATALOG, oid);
    let row = s.need(CacheId::Procoid, &[oid.into()])?;
    let mut form = PgProc::of(&row)?;
    let name = name_list_to_string(&named.objname);
    let user = s.user;
    if !owner_check(s, PgProc::CATALOG, oid, user)? {
        return Err(denied(AclResult::NotOwner, stmt.objtype, &name));
    }
    if form.prokind == pg_proc::PROKIND_AGGREGATE {
        let message = format!("\"{name}\" is an aggregate function");
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message));
    }
    let is_procedure = form.prokind == pg_proc::PROKIND_PROCEDURE;
    let mut given = Common::default();
    for option in attributes::options(&stmt.actions) {
        let option = option?;
        if !given.take(option, is_procedure, text)? {
            return Err(attributes::not_recognized(option));
        }
    }
    if let Some(option) = given.volatility {
        form.provolatile = attributes::volatility(option)?;
    }
    if let Some(option) = given.strict {
        form.proisstrict = attributes::condition(option)?;
    }
    if let Some(option) = given.security {
        form.prosecdef = attributes::condition(option)?;
    }
    if let Some(option) = given.leakproof {
        form.proleakproof = attributes::condition(option)?;
        attributes::check_leakproof(s, form.proleakproof)?;
    }
    if let Some(option) = given.cost {
        form.procost = attributes::estimate(option, "COST")?;
    }
    if let Some(option) = given.rows {
        form.prorows = attributes::estimate(option, "ROWS")?;
        if !form.proretset {
            return Err(attributes::rows_without_set());
        }
    }
    if let Some(option) = given.support {
        let support = attributes::support(s, option)?;
        let functions = PgProc::CATALOG;
        if !form.prosupport.is_valid() {
            let on = ObjectAddress::new(functions, support);
            record(s, itself, on, DependencyType::Normal)?;
        } else if change_reference(s, itself, functions, form.prosupport, support)? != 1 {
            let of = &form.proname;
            let message = format!("could not change support dependency for function {of}");
            return Err(SqlError::internal(message));
        }
        form.prosupport = support;
    }
    if let Some(option) = given.parallel {
        form.proparallel = attributes::parallel(option)?;
    }
    let config = row.get(pg_proc::PROCONFIG).cloned();
    let config = attributes::settings(s, config, &given.set)?;
    s.catalog().update(s, PgProc::CATALOG, form.row().with(pg_proc::PROCONFIG, config))?;
    Ok(itself)
}
