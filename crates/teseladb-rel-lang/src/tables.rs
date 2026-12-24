//! Translated from `ATSimplePermissions` of commands/tablecmds.c and `table_openrv` of access/table/table.c of the reference
//! (see NOTICE): the tables the commands of this crate change.

use std::rc::Rc;

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::forms::{Form, PgClass};
use teseladb_rel_catalog::namespace::{Lookup, is_other_temp_namespace, range_var_relid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::syscache::is_system_class;
use teseladb_rel_core::ids::pg_class;
use teseladb_rel_core::relation::Relation;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::RangeVar;

/// The relations that hold rows, and can be a partition or be inherited from.
pub const TABLES: [u8; 3] = [
    pg_class::RELKIND_RELATION,
    pg_class::RELKIND_PARTITIONED_TABLE,
    pg_class::RELKIND_FOREIGN_TABLE,
];

/// The relations that can have triggers.
pub const WITH_TRIGGERS: [u8; 4] = [
    pg_class::RELKIND_RELATION,
    pg_class::RELKIND_VIEW,
    pg_class::RELKIND_FOREIGN_TABLE,
    pg_class::RELKIND_PARTITIONED_TABLE,
];

/// The address of a relation.
pub fn address(relation: Oid) -> ObjectAddress {
    ObjectAddress::new(pg_class::RELATION_RELATION_ID, relation)
}

fn as_table(relation: Rc<Relation>) -> SqlResult<Rc<Relation>> {
    let others = [
        pg_class::RELKIND_INDEX,
        pg_class::RELKIND_PARTITIONED_INDEX,
        pg_class::RELKIND_COMPOSITE_TYPE,
    ];
    if others.contains(&relation.kind) {
        let message = format!("cannot open relation \"{}\"", relation.name);
        let detail = relkind_not_supported(relation.kind);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message).detail(detail));
    }
    Ok(relation)
}

/// Opens the table a name stands for, locked in `mode`.
pub fn open(s: &mut Session, name: &RangeVar, mode: i32) -> SqlResult<Rc<Relation>> {
    let oid = range_var_relid(s, name, Lookup { lock: mode, ..Lookup::default() }, None)?;
    as_table(s.relation(oid)?)
}

/// Opens a table, locked in `mode`.
pub fn open_oid(s: &mut Session, table: Oid, mode: i32) -> SqlResult<Rc<Relation>> {
    s.txn().lock_table(s, table, mode, WaitPolicy::Block)?;
    as_table(s.relation(table)?)
}

/// Whether a table is a temporary one of another session.
pub fn is_other_temp(s: &mut Session, table: &Relation) -> SqlResult<bool> {
    Ok(table.persistence == pg_class::RELPERSISTENCE_TEMP
        && is_other_temp_namespace(s, table.namespace)?)
}

/// Fails if a relation is a catalog and they cannot be changed.
pub fn refuse_catalog(s: &mut Session, relation: &Relation) -> SqlResult<()> {
    let class = PgClass::of(&relation.row)?;
    if is_system_class(&class) && !s.guc.on("allow_system_table_mods", false) {
        let message = format!("permission denied: \"{}\" is a system catalog", relation.name);
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, message));
    }
    Ok(())
}

/// Fails if the user does not own a relation.
pub fn require_owner(s: &mut Session, relation: &Relation) -> SqlResult<()> {
    let user = s.user;
    if owner_check(s, pg_class::RELATION_RELATION_ID, relation.oid, user)? {
        return Ok(());
    }
    Err(denied(AclResult::NotOwner, relation_kind(relation.kind), &relation.name))
}

/// Fails if an action of `ALTER` is not for a relation of this kind or the user cannot do it.
pub fn permit(s: &mut Session, action: &str, relation: &Relation, kinds: &[u8]) -> SqlResult<()> {
    if !kinds.contains(&relation.kind) {
        let name = &relation.name;
        let message = format!("ALTER action {action} cannot be performed on relation \"{name}\"");
        let detail = relkind_not_supported(relation.kind);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, message).detail(detail));
    }
    require_owner(s, relation)?;
    refuse_catalog(s, relation)
}
