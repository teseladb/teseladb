//! What depends on what among the objects (031 FR-006): the rows of `pg_depend` and `pg_shdepend`, and the end of an object
//! with what depends on it.

mod delete;
mod expression;
mod extension;
mod large_object;
mod queries;
mod record;
mod shared;

use std::cmp::{Ordering, Reverse};

use teseladb_rel_core::ids::*;
use teseladb_rel_core::{Datum, Oid, Session, SqlResult};

use crate::bootstrap::FIRST_UNPINNED;
use crate::forms::{Form, PgDepend};
use crate::known::PG_PUBLIC_NAMESPACE;
use crate::object::ObjectAddress;

pub use delete::{
    Deletion, Dropped, Droppers, delete_comments, delete_initial_privileges, delete_labels,
    delete_shared_comments, drop_by_id, drop_object, drop_objects, lock_to_drop, unlock_to_drop,
};
pub use expression::{
    check_types_of_expression, record_on_expression, record_on_single_relation, references_of,
};
pub use extension::{
    CurrentExtension, auto_extensions_of, check_membership, extension_of, extension_type,
    record_on_current_extension,
};
pub use large_object::LARGE_OBJECTS;
pub use queries::{
    identity_sequence, index_constraint, index_references, owned_sequences, sequence_owner,
};
pub use record::{
    change_reference, delete_records, delete_records_of_class, delete_records_on, move_depender,
    move_references, record, record_all, record_unique,
};
pub use shared::{
    change_owner, change_tablespace, copy_template, delete_shared_records, drop_database_records,
    lock_and_check, record_owner, record_shared, record_tablespace, shared_dependents,
    shared_rows_on, update_acl, update_initial_acl,
};

/// How an object depends on another: the letter of `pg_depend`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DependencyType {
    /// The other needs `CASCADE` to go.
    Normal = b'n',
    /// It goes with the other.
    Auto = b'a',
    /// It is a part of the other: neither goes alone.
    Internal = b'i',
    /// A piece of a partitioned object, by its partitioned one.
    PartitionPrimary = b'P',
    /// The same, by its table.
    PartitionSecondary = b'S',
    /// It is a member of an extension.
    Extension = b'e',
    /// It goes with the extension without being a member.
    AutoExtension = b'x',
}

impl DependencyType {
    /// The letter in `pg_depend`.
    pub fn letter(self) -> u8 {
        self as u8
    }
}

/// How an object depends on one of the whole cluster: the letter of `pg_shdepend`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SharedType {
    /// The role owns it.
    Owner = b'o',
    /// The role is in its list of privileges.
    Acl = b'a',
    /// The role is in its first list of privileges.
    InitialAcl = b'i',
    /// The policy is for the role.
    Policy = b'r',
    /// It is in the tablespace.
    Tablespace = b't',
}

impl SharedType {
    /// The letter in `pg_shdepend`.
    pub fn letter(self) -> u8 {
        self as u8
    }

    /// That of a letter.
    pub fn of(letter: u8) -> Option<SharedType> {
        use SharedType::*;
        [Owner, Acl, InitialAcl, Policy, Tablespace].into_iter().find(|how| how.letter() == letter)
    }
}

/// Whether an object is of the system: it stays for good, so nobody notes that something depends on it.
pub fn is_pinned(catalog: Oid, object: Oid) -> bool {
    object < FIRST_UNPINNED
        && catalog != pg_largeobject::LARGE_OBJECT_RELATION_ID
        && !(catalog == pg_namespace::NAMESPACE_RELATION_ID && object == PG_PUBLIC_NAMESPACE)
        && catalog != pg_database::DATABASE_RELATION_ID
}

/// Whether a catalog is one for the whole cluster.
pub fn is_shared(catalog: Oid) -> bool {
    matches!(
        catalog,
        pg_authid::AUTH_ID_RELATION_ID
            | pg_auth_members::AUTH_MEM_RELATION_ID
            | pg_database::DATABASE_RELATION_ID
            | pg_db_role_setting::DB_ROLE_SETTING_RELATION_ID
            | pg_parameter_acl::PARAMETER_ACL_RELATION_ID
            | pg_replication_origin::REPLICATION_ORIGIN_RELATION_ID
            | pg_shdepend::SHARED_DEPEND_RELATION_ID
            | pg_shdescription::SHARED_DESCRIPTION_RELATION_ID
            | pg_shseclabel::SHARED_SEC_LABEL_RELATION_ID
            | pg_subscription::SUBSCRIPTION_RELATION_ID
            | pg_tablespace::TABLE_SPACE_RELATION_ID
    )
}

/// The order in which objects go: the newest first.
pub fn compare(a: &ObjectAddress, b: &ObjectAddress) -> Ordering {
    let key = |o: &ObjectAddress| (Reverse(o.object), o.catalog, o.sub as u32);
    key(a).cmp(&key(b))
}

/// Leaves each object once. A whole object gives its place to a part of it.
pub fn unique(mut list: Vec<ObjectAddress>) -> Vec<ObjectAddress> {
    list.sort_by(compare);
    let mut out: Vec<ObjectAddress> = Vec::with_capacity(list.len());
    for object in list {
        match out.last_mut() {
            Some(prior) if (prior.catalog, prior.object) == (object.catalog, object.object) => {
                if prior.sub == 0 {
                    prior.sub = object.sub;
                } else if prior.sub != object.sub {
                    out.push(object);
                }
            }
            _ => out.push(object),
        }
    }
    out
}

fn rows(s: &mut Session, filter: &[(i16, Datum)]) -> SqlResult<Vec<PgDepend>> {
    let catalog = s.catalog();
    catalog.scan(s, PgDepend::CATALOG, filter)?.iter().map(|r| PgDepend::of(r)).collect()
}

/// What an object depends on; for a whole object, what its parts depend on too.
pub fn rows_of(s: &mut Session, object: ObjectAddress) -> SqlResult<Vec<PgDepend>> {
    let mut filter =
        vec![(pg_depend::CLASSID, object.catalog.into()), (pg_depend::OBJID, object.object.into())];
    if object.sub != 0 {
        filter.push((pg_depend::OBJSUBID, object.sub.into()));
    }
    rows(s, &filter)
}

/// What depends on an object; for a whole object, what depends on its parts too.
pub fn rows_on(s: &mut Session, object: ObjectAddress) -> SqlResult<Vec<PgDepend>> {
    let mut filter = vec![
        (pg_depend::REFCLASSID, object.catalog.into()),
        (pg_depend::REFOBJID, object.object.into()),
    ];
    if object.sub != 0 {
        filter.push((pg_depend::REFOBJSUBID, object.sub.into()));
    }
    rows(s, &filter)
}

/// The object that depends.
fn depender(row: &PgDepend) -> ObjectAddress {
    ObjectAddress { catalog: row.classid, object: row.objid, sub: row.objsubid }
}

/// The object it depends on.
fn referenced(row: &PgDepend) -> ObjectAddress {
    ObjectAddress { catalog: row.refclassid, object: row.refobjid, sub: row.refobjsubid }
}

/// Takes some rows away. The catalog has no key, and two equal ones go at once.
pub fn remove<F: Form + PartialEq>(s: &mut Session, rows: &[F]) -> SqlResult<()> {
    let catalog = s.catalog();
    for (i, row) in rows.iter().enumerate() {
        if !rows[..i].contains(row) {
            catalog.delete(s, F::CATALOG, &row.row())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
