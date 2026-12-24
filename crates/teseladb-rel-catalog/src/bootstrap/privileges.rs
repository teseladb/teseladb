//! The privileges a cluster starts with, and `pg_init_privs`, which remembers them.

use teseladb_rel_core::ids::{
    pg_authid, pg_class, pg_largeobject, pg_statistic, pg_statistic_ext_data, pg_subscription,
    pg_user_mapping,
};
use teseladb_rel_core::{Datum, Oid, Row, SqlResult};
use teseladb_rel_nodes::{ACL_SELECT, ACL_USAGE, ObjectType};

use super::{BOOTSTRAP_SUPERUSER, FIRST_UNPINNED, Initial};
use crate::acl::{Acl, AclItem, PUBLIC, acl_default};
use crate::forms::*;
use crate::known;

/// The catalogs nobody but the superusers reads: they have passwords, data of the tables or the way into other servers.
const CLOSED: [Oid; 6] = [
    pg_authid::AUTH_ID_RELATION_ID,
    pg_largeobject::LARGE_OBJECT_RELATION_ID,
    pg_statistic::STATISTIC_RELATION_ID,
    pg_statistic_ext_data::STATISTIC_EXT_DATA_RELATION_ID,
    pg_user_mapping::USER_MAPPING_RELATION_ID,
    pg_subscription::SUBSCRIPTION_RELATION_ID,
];
/// The column of `pg_subscription` that not everyone reads.
const CLOSED_COLUMN: &str = "subconninfo";

/// The privileges of the owner and one for everyone.
pub(crate) fn open(kind: ObjectType, owner: Oid, bits: u64) -> SqlResult<Datum> {
    let mut acl = acl_default(kind, owner)?;
    if bits != 0 {
        acl.0.push(AclItem { grantee: PUBLIC, grantor: owner, bits });
    }
    acl.to_datum()
}

fn set_acl<F: Form>(
    out: &mut Initial,
    acl: impl Fn(&mut F) -> SqlResult<Option<(Oid, i32, Datum)>>,
) -> SqlResult<()> {
    let mut privileges = Vec::new();
    for row in out.rows_mut(F::CATALOG)? {
        let mut form = F::of(row)?;
        if let Some((objoid, objsubid, initprivs)) = acl(&mut form)? {
            *row = form.row();
            let classoid =
                if F::CATALOG == PgAttribute::CATALOG { PgClass::CATALOG } else { F::CATALOG };
            privileges.push(
                PgInitPrivs {
                    objoid,
                    classoid,
                    objsubid,
                    privtype: b'i',
                    initprivs: Some(initprivs),
                }
                .row(),
            );
        }
    }
    out.rows_mut(PgInitPrivs::CATALOG)?.extend(privileges);
    Ok(())
}

/// Sets the privileges of the initial relations and schemas, and remembers all of them.
pub(super) fn set(out: &mut Initial) -> SqlResult<()> {
    debug_assert!(known::PG_PUBLIC_NAMESPACE < FIRST_UNPINNED);
    set_acl::<PgClass>(out, |c| {
        if c.relkind != pg_class::RELKIND_RELATION {
            return Ok(None);
        }
        let bits = if CLOSED.contains(&c.oid) { 0 } else { ACL_SELECT };
        let acl = open(ObjectType::ObjectTable, BOOTSTRAP_SUPERUSER, bits)?;
        c.relacl = Some(acl.clone());
        Ok(Some((c.oid, 0, acl)))
    })?;
    set_acl::<PgAttribute>(out, |a| {
        if a.attrelid != pg_subscription::SUBSCRIPTION_RELATION_ID
            || a.attnum < 1
            || a.attname == CLOSED_COLUMN
        {
            return Ok(None);
        }
        let item = AclItem { grantee: PUBLIC, grantor: BOOTSTRAP_SUPERUSER, bits: ACL_SELECT };
        let acl = Acl(vec![item]).to_datum()?;
        a.attacl = Some(acl.clone());
        Ok(Some((a.attrelid, i32::from(a.attnum), acl)))
    })?;
    set_acl::<PgNamespace>(out, |n| {
        if n.oid == known::PG_TOAST_NAMESPACE {
            return Ok(None);
        }
        let acl = open(ObjectType::ObjectSchema, n.nspowner, ACL_USAGE)?;
        n.nspacl = Some(acl.clone());
        Ok(Some((n.oid, 0, acl)))
    })?;
    set_acl::<PgProc>(out, |p| Ok(p.proacl.clone().map(|acl| (p.oid, 0, acl))))?;
    set_acl::<PgType>(out, |t| Ok(t.typacl.clone().map(|acl| (t.oid, 0, acl))))?;
    set_acl::<PgLanguage>(out, |l| Ok(l.lanacl.clone().map(|acl| (l.oid, 0, acl))))
}

/// The row of `pg_init_privs` of a relation made after the initial ones.
pub fn init_privilege(relation: Oid, acl: Datum) -> Row {
    PgInitPrivs {
        objoid: relation,
        classoid: PgClass::CATALOG,
        objsubid: 0,
        privtype: b'i',
        initprivs: Some(acl),
    }
    .row()
}
