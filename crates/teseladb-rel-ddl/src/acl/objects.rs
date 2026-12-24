//! Translated from the searches of the objects of a `GRANT` of catalog/aclchk.c and from catalog/pg_parameter_acl.c of the
//! reference (see NOTICE).

use teseladb_rel_catalog::forms::{PgClass, PgParameterAcl, PgProc};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lock::ACCESS_SHARE;
use teseladb_rel_catalog::namespace::{Lookup, lookup_explicit_namespace, range_var_relid};
use teseladb_rel_catalog::object::address::{Search, object_address};
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::{pg_parameter_acl, pg_proc};
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult};
use teseladb_rel_nodes::hooks::SettingName;
use teseladb_rel_nodes::{GrantStmt, GrantTargetType, Node, ObjectType, TypeName};

use crate::rows::{add, forms, new_oid};

/// The objects a command names.
pub(super) fn targets(s: &mut Session, stmt: &GrantStmt) -> SqlResult<Vec<Oid>> {
    match stmt.targtype {
        GrantTargetType::AclTargetObject => named(s, stmt),
        GrantTargetType::AclTargetAllInSchema => in_schemas(s, stmt),
        other => {
            let text = format!("unrecognized GrantStmt.targtype: {}", other as i32);
            Err(SqlError::internal(text))
        }
    }
}

/// `objectNamesToOids`.
fn named(s: &mut Session, stmt: &GrantStmt) -> SqlResult<Vec<Oid>> {
    let how = Search { lock: ACCESS_SHARE, missing_ok: false };
    let mut out = Vec::with_capacity(stmt.objects.len());
    for name in &stmt.objects {
        out.push(match (stmt.objtype, name) {
            (ObjectType::ObjectTable | ObjectType::ObjectSequence, Node::RangeVar(var)) => {
                let lookup = Lookup { lock: ACCESS_SHARE, ..Lookup::default() };
                range_var_relid(s, var, lookup, None)?
            }
            (kind @ (ObjectType::ObjectDomain | ObjectType::ObjectType), Node::List(names)) => {
                let name = TypeName {
                    names: names.clone(),
                    typemod: -1,
                    location: -1,
                    ..TypeName::default()
                };
                object_address(s, kind, &name.into(), how)?.address.object
            }
            (ObjectType::ObjectParameterAcl, Node::String(name)) => {
                match parameter(s, name, stmt.is_grant)? {
                    Some(oid) => oid,
                    None => continue,
                }
            }
            (kind, name) => object_address(s, kind, name, how)?.address.object,
        });
    }
    Ok(out)
}

/// The name of a variable as its privileges are kept: `convert_GUC_name_for_parameter_acl`.
fn kept_name(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    match name.as_str() {
        "sort_mem" => "work_mem".to_owned(),
        "vacuum_mem" => "maintenance_work_mem".to_owned(),
        "ssl_ecdh_curve" => "ssl_groups".to_owned(),
        _ => name,
    }
}

/// The row of a variable, which is made to give the first privilege.
fn parameter(s: &mut Session, name: &str, make: bool) -> SqlResult<Option<Oid>> {
    let kept = kept_name(name);
    if let Some(row) = s.lookup(CacheId::Parameteraclname, &[kept.as_str().into()])? {
        return row.oid(pg_parameter_acl::OID).map(Some);
    }
    if !make {
        return Ok(None);
    }
    let check = s.slot::<SettingName>().0;
    check(s, name)?;
    let oid = new_oid::<PgParameterAcl>(s)?;
    add(s, &PgParameterAcl { oid, parname: kept, paracl: None })?;
    increment(s)?;
    Ok(Some(oid))
}

/// `objectsInSchemaToOids`.
fn in_schemas(s: &mut Session, stmt: &GrantStmt) -> SqlResult<Vec<Oid>> {
    const TABLES: [u8; 5] = [
        RELKIND_RELATION,
        RELKIND_VIEW,
        RELKIND_MATVIEW,
        RELKIND_FOREIGN_TABLE,
        RELKIND_PARTITIONED_TABLE,
    ];
    let mut out = Vec::new();
    for name in &stmt.objects {
        let schema = lookup_explicit_namespace(s, name.as_string().unwrap_or_default(), false)?;
        let kinds: &[u8] = match stmt.objtype {
            ObjectType::ObjectTable => &TABLES,
            ObjectType::ObjectSequence => &[RELKIND_SEQUENCE],
            kind @ (ObjectType::ObjectFunction
            | ObjectType::ObjectProcedure
            | ObjectType::ObjectRoutine) => {
                for form in forms::<PgProc>(s, &[(pg_proc::PRONAMESPACE, schema.into())])? {
                    let procedure = form.prokind == pg_proc::PROKIND_PROCEDURE;
                    // The aggregates and the window functions are functions too.
                    let wanted = match kind {
                        ObjectType::ObjectFunction => !procedure,
                        ObjectType::ObjectProcedure => procedure,
                        _ => true,
                    };
                    out.extend(wanted.then_some(form.oid));
                }
                continue;
            }
            other => {
                let text = format!("unrecognized GrantStmt.objtype: {}", other as i32);
                return Err(SqlError::internal(text));
            }
        };
        let found = forms::<PgClass>(s, &[(RELNAMESPACE, schema.into())])?;
        for kind in kinds {
            out.extend(found.iter().filter(|c| c.relkind == *kind).map(|c| c.oid));
        }
    }
    Ok(out)
}
