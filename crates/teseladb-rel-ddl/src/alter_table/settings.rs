//! Translated from commands/tablecmds.c, commands/repack.c and rewrite/rewriteDefine.c of the reference (see NOTICE): what
//! a table is ordered by, the type it is made with, its replica identity, its rules, and where it is kept.

use teseladb_rel_catalog::access_method::index_method;
use teseladb_rel_catalog::acl::{AclResult, denied_type, object_check};
use teseladb_rel_catalog::dependency::{
    DependencyType, change_reference, delete_records_of_class, delete_records_on, record,
};
use teseladb_rel_catalog::forms::{
    Form, PgAm, PgClass, PgIndex, PgInherits, PgPublicationRel, PgRewrite, PgType,
};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::lsyscache::{
    format_type_be, get_index_isclustered, get_rel_relkind, get_relname_relid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::pg_class::{
    RELKIND_COMPOSITE_TYPE, REPLICA_IDENTITY_DEFAULT, REPLICA_IDENTITY_FULL,
    REPLICA_IDENTITY_INDEX, REPLICA_IDENTITY_NOTHING,
};
use teseladb_rel_core::ids::{pg_inherits, pg_publication_rel, pg_rewrite, pg_type};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Relation, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{ACL_USAGE, Node, ReplicaIdentityStmt, TypeName};
use teseladb_rel_parse::analyze::type_name::typename_type;

use super::{not_now, wrong_kind};
use crate::rows::{cached, class, column, forms, save};
use crate::table::{move_to_tablespace, moves_to_tablespace, not_null_of};

/// Whether a publication names a table, to publish it or to leave it out: `RelationHasPublication`.
pub(super) fn has_publication(s: &mut Session, table: Oid) -> SqlResult<bool> {
    let filter = [(pg_publication_rel::PRRELID, table.into())];
    Ok(!forms::<PgPublicationRel>(s, &filter)?.is_empty())
}

/// Whether one publishes it by its name: `GetRelationIncludedPublications`.
pub(super) fn is_published(s: &mut Session, table: Oid) -> SqlResult<bool> {
    let filter = [(pg_publication_rel::PRRELID, table.into())];
    Ok(forms::<PgPublicationRel>(s, &filter)?.iter().any(|p| !p.prexcept))
}

fn index_row(s: &mut Session, index: Oid) -> SqlResult<PgIndex> {
    cached(s, CacheId::Indexrelid, &[index.into()], &format!("index {index}"))
}

/// The index of a table with a name.
fn index_named(s: &mut Session, of: &Relation, name: &str) -> SqlResult<Oid> {
    let found = get_relname_relid(s, name, of.namespace)?;
    if found.is_valid() {
        return Ok(found);
    }
    let text = format!("index \"{name}\" for table \"{}\" does not exist", of.name);
    Err(SqlError::new(states::UNDEFINED_OBJECT, text))
}

/// Opens it, and fails if it is of another table.
fn open_index(
    s: &mut Session,
    of: &Relation,
    index: Oid,
    mode: i32,
) -> SqlResult<(PgClass, PgIndex)> {
    s.txn().lock_table(s, index, mode, WaitPolicy::Block)?;
    let relation = s.relation(index)?;
    let name = &relation.name;
    if relation.index.is_none() {
        return Err(wrong_kind(format!("\"{name}\" is not an index")));
    }
    let row = index_row(s, index)?;
    if row.indrelid != of.oid {
        let text = format!("\"{name}\" is not an index for table \"{}\"", of.name);
        return Err(wrong_kind(text));
    }
    Ok((class(s, index)?, row))
}

/// Notes which index a table is ordered by when it is written again; 0 for none: `mark_index_clustered`.
pub(crate) fn mark_clustered(s: &mut Session, of: &Relation, index: Oid) -> SqlResult<()> {
    if index.is_valid() && get_index_isclustered(s, index)? {
        return Ok(());
    }
    for other in &of.indexes {
        let mut row = index_row(s, *other)?;
        if row.indisclustered {
            row.indisclustered = false;
        } else if *other == index {
            if !row.indisvalid {
                let text = format!("cannot cluster on invalid index {index}");
                return Err(SqlError::internal(text));
            }
            row.indisclustered = true;
        } else {
            continue;
        }
        save(s, &row)?;
    }
    Ok(())
}

/// Fails if a table cannot be ordered by an index: `check_index_is_clusterable`.
pub(crate) fn check_clusterable(
    s: &mut Session,
    of: &Relation,
    index: Oid,
    mode: i32,
) -> SqlResult<()> {
    let (form, row) = open_index(s, of, index, mode)?;
    let name = &form.relname;
    let am: PgAm = cached(s, CacheId::Amoid, &[form.relam.into()], "access method")?;
    let text = if !index_method(s, am.amhandler)?.clusterable {
        format!(
            "cannot cluster on index \"{name}\" because access method does not support clustering"
        )
    } else if row.indpred.is_some() {
        format!("cannot cluster on partial index \"{name}\"")
    } else if !row.indisvalid {
        format!("cannot cluster on invalid index \"{name}\"")
    } else {
        return Ok(());
    };
    Err(SqlError::unsupported(text))
}

/// `CLUSTER ON`.
pub(super) fn cluster_on(
    s: &mut Session,
    of: &Relation,
    name: &str,
    mode: i32,
) -> SqlResult<ObjectAddress> {
    let index = index_named(s, of, name)?;
    check_clusterable(s, of, index, mode)?;
    mark_clustered(s, of, index)?;
    Ok(ObjectAddress::new(PgClass::CATALOG, index))
}

fn check_type(s: &mut Session, form: &PgType) -> SqlResult<()> {
    let name = format_type_be(s, form.oid)?;
    if form.typtype != pg_type::TYPTYPE_COMPOSITE {
        return Err(wrong_kind(format!("type {name} is not a composite type")));
    }
    if get_rel_relkind(s, form.typrelid)? != RELKIND_COMPOSITE_TYPE {
        return Err(wrong_kind(format!("type {name} is the row type of another table")).detail(
            "A typed table must use a stand-alone composite type created with CREATE TYPE.",
        ));
    }
    Ok(())
}

fn leave_type(s: &mut Session, table: Oid, of_type: Oid) -> SqlResult<()> {
    let on = ObjectAddress::new(PgType::CATALOG, of_type);
    delete_records_on(s, PgClass::CATALOG, table, DependencyType::Normal, on).map(|_| ())
}

/// `OF`: the table is one made with a type from then on.
pub(super) fn take_type(
    s: &mut Session,
    of: &Relation,
    name: &TypeName,
) -> SqlResult<ObjectAddress> {
    let (form, _) = typename_type(s, name, None)?;
    check_type(s, &form)?;
    let user = s.user;
    let result = object_check(s, PgType::CATALOG, form.oid, user, ACL_USAGE)?;
    if result != AclResult::Ok {
        return Err(denied_type(s, result, form.oid)?);
    }
    if !forms::<PgInherits>(s, &[(pg_inherits::INHRELID, of.oid.into())])?.is_empty() {
        return Err(wrong_kind("typed tables cannot inherit"));
    }
    let mismatch = |text: String| SqlError::new(states::DATATYPE_MISMATCH, text);
    let wanted = s.relation(form.typrelid)?;
    let mut own = of.desc.attributes.iter().filter(|c| !c.dropped);
    for column in wanted.desc.attributes.iter().filter(|c| !c.dropped) {
        let name = &column.name;
        let Some(mine) = own.next() else {
            return Err(mismatch(format!("table is missing column \"{name}\"")));
        };
        if mine.name != *name {
            let text = format!("table has column \"{}\" where type requires \"{name}\"", mine.name);
            return Err(mismatch(text));
        }
        if (mine.type_oid, mine.type_mod, mine.collation)
            != (column.type_oid, column.type_mod, column.collation)
        {
            let text = format!("table \"{}\" has different type for column \"{name}\"", of.name);
            return Err(mismatch(text));
        }
    }
    if let Some(extra) = own.next() {
        return Err(mismatch(format!("table has extra column \"{}\"", extra.name)));
    }
    let mut row = class(s, of.oid)?;
    if row.reloftype.is_valid() {
        leave_type(s, of.oid, row.reloftype)?;
    }
    let of_type = ObjectAddress::new(PgType::CATALOG, form.oid);
    let table = ObjectAddress::new(PgClass::CATALOG, of.oid);
    record(s, table, of_type, DependencyType::Normal)?;
    row.reloftype = form.oid;
    save(s, &row)?;
    Ok(of_type)
}

/// `NOT OF`.
pub(super) fn drop_type(s: &mut Session, of: &Relation) -> SqlResult<()> {
    let mut row = class(s, of.oid)?;
    if !row.reloftype.is_valid() {
        return Err(wrong_kind(format!("\"{}\" is not a typed table", of.name)));
    }
    leave_type(s, of.oid, row.reloftype)?;
    row.reloftype = Oid::INVALID;
    save(s, &row)
}

/// Fails if the rows of a table are not told apart by an index.
fn check_identity(s: &mut Session, of: &Relation, form: &PgClass, row: &PgIndex) -> SqlResult<()> {
    let name = &form.relname;
    if !row.indisunique {
        let text = format!("cannot use non-unique index \"{name}\" as replica identity");
        return Err(wrong_kind(text));
    }
    let what = if !row.indimmediate {
        "non-immediate"
    } else if row.indexprs.is_some() {
        "expression"
    } else if row.indpred.is_some() {
        "partial"
    } else {
        ""
    };
    if !what.is_empty() {
        let text = format!("cannot use {what} index \"{name}\" as replica identity");
        return Err(SqlError::unsupported(text));
    }
    let because = format!("index \"{name}\" cannot be used as replica identity because column");
    for number in row.indkey.0.iter().take(row.indnkeyatts as usize) {
        if *number <= 0 {
            let text = format!("{because} {number} is a system column");
            return Err(SqlError::new(states::INVALID_COLUMN_REFERENCE, text));
        }
        let key = column(s, of.oid, *number)?;
        let key_name = &key.attname;
        if !key.attnotnull {
            return Err(wrong_kind(format!("{because} \"{key_name}\" is nullable")));
        }
        let rule = not_null_of(s, of.oid, *number)?.ok_or_else(|| {
            SqlError::internal(format!(
                "cache lookup failed for not-null constraint on column \"{key_name}\" of relation \
                 \"{}\"",
                of.name
            ))
        })?;
        if !rule.convalidated {
            return Err(not_now(format!("cannot use index \"{name}\" as replica identity"))
                .detail(format!(
                    "The constraint \"{}\" on column \"{key_name}\" is marked NOT VALID.",
                    rule.conname
                ))
                .hint("You might need to validate it using ALTER TABLE ... VALIDATE CONSTRAINT."));
        }
    }
    Ok(())
}

/// `REPLICA IDENTITY`.
pub(super) fn replica_identity(
    s: &mut Session,
    of: &Relation,
    stmt: &ReplicaIdentityStmt,
) -> SqlResult<()> {
    let mut index = Oid::INVALID;
    match stmt.identity_type {
        REPLICA_IDENTITY_DEFAULT | REPLICA_IDENTITY_FULL | REPLICA_IDENTITY_NOTHING => {}
        REPLICA_IDENTITY_INDEX => {
            index = index_named(s, of, stmt.name.as_deref().unwrap_or_default())?;
            let mode = teseladb_rel_catalog::lock::SHARE;
            let (form, row) = open_index(s, of, index, mode)?;
            check_identity(s, of, &form, &row)?;
        }
        other => return Err(SqlError::internal(format!("unexpected identity type {other}"))),
    }
    let mut row = class(s, of.oid)?;
    if row.relreplident != stmt.identity_type {
        row.relreplident = stmt.identity_type;
        save(s, &row)?;
    }
    for other in &of.indexes {
        let mut row = index_row(s, *other)?;
        if row.indisreplident != (*other == index) {
            row.indisreplident = *other == index;
            save(s, &row)?;
        }
    }
    Ok(())
}

/// `ENABLE RULE` and its like.
pub(super) fn set_rule(s: &mut Session, of: &Relation, name: &str, fires: u8) -> SqlResult<()> {
    let filter = [(pg_rewrite::EV_CLASS, of.oid.into()), (pg_rewrite::RULENAME, name.into())];
    let mut rule = forms::<PgRewrite>(s, &filter)?.pop().ok_or_else(|| {
        let text = format!("rule \"{name}\" for relation \"{}\" does not exist", of.name);
        SqlError::new(states::UNDEFINED_OBJECT, text)
    })?;
    teseladb_rel_lang::tables::require_owner(s, of)?;
    if rule.ev_enabled != fires {
        rule.ev_enabled = fires;
        save(s, &rule)?;
    }
    Ok(())
}

/// The access method the partitions of a table will have: it keeps no rows itself.
pub(super) fn set_method(s: &mut Session, of: &Relation, method: Oid) -> SqlResult<()> {
    let mut row = class(s, of.oid)?;
    let old = std::mem::replace(&mut row.relam, method);
    if old == method {
        return Ok(());
    }
    save(s, &row)?;
    note_method(s, of.oid, old, method)?;
    increment(s)
}

/// Changes which access method a relation needs.
pub(super) fn note_method(s: &mut Session, table: Oid, old: Oid, new: Oid) -> SqlResult<()> {
    let itself = ObjectAddress::new(PgClass::CATALOG, table);
    match (old.is_valid(), new.is_valid()) {
        (false, true) => {
            let method = ObjectAddress::new(PgAm::CATALOG, new);
            record(s, itself, method, DependencyType::Normal)
        }
        (true, false) => {
            let how = DependencyType::Normal;
            delete_records_of_class(s, itself.catalog, table, PgAm::CATALOG, how).map(|_| ())
        }
        (true, true) => change_reference(s, itself, PgAm::CATALOG, old, new).map(|_| ()),
        (false, false) => Ok(()),
    }
}

/// Notes the tablespace of a relation, if it is another.
pub(super) fn set_tablespace(s: &mut Session, table: Oid, to: Oid) -> SqlResult<()> {
    let form = class(s, table)?;
    if moves_to_tablespace(s, &form, to)? {
        move_to_tablespace(s, table, to)?;
        increment(s)?;
    }
    Ok(())
}

/// The type a step names.
pub(super) fn type_of_step(def: Option<&Node>) -> Option<&TypeName> {
    match def {
        Some(Node::TypeName(name)) => Some(name),
        _ => None,
    }
}
