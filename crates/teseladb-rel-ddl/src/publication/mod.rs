//! Translated from commands/publicationcmds.c of the reference (see NOTICE): `CREATE PUBLICATION` and `ALTER PUBLICATION`.
//! What is worked out of the catalogs goes with their version, so no cache has to be told of a change.

mod filter;
mod objects;
mod options;
#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::{AclResult, check_can_set_role, denied, is_superuser, owner_check};
use teseladb_rel_catalog::dependency::{Droppers, change_owner, record_owner};
use teseladb_rel_catalog::forms::{Form, PgPublication, PgPublicationNamespace, PgPublicationRel};
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_oid, get_rel_name, get_rel_relkind};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::lock_object;
use teseladb_rel_catalog::publication::{
    Actions, GENERATED_NONE, NewRelation, Parts, excluded_tables, has_schemas, has_tables,
    included_relations, relation_row, schemas, validate_columns,
};
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::ids::pg_class::RELKIND_PARTITIONED_TABLE;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AlterPublicationAction, AlterPublicationStmt, CreatePublicationStmt, Node, ObjectType,
};

use crate::rows::{add, new_oid, save, stored};
use crate::schema::can_create;
use crate::utility::tell;
use options::VIA_ROOT;

/// Says how the objects of the publications go.
pub(crate) fn install(s: &mut Session) {
    fn drop(s: &mut Session, of: ObjectAddress, cache: CacheId, noun: &str) -> SqlResult<()> {
        let what = format!("{noun} {}", of.object);
        let row = s.lookup(cache, &[of.object.into()])?;
        let row =
            row.ok_or_else(|| SqlError::internal(format!("cache lookup failed for {what}")))?;
        s.catalog().delete(s, of.catalog, &row)
    }
    let droppers = &mut s.slot::<Droppers>().by_catalog;
    droppers.insert(PgPublication::CATALOG, |s, of, _| {
        drop(s, of, CacheId::Publicationoid, "publication")
    });
    droppers.insert(PgPublicationRel::CATALOG, |s, of, _| {
        drop(s, of, CacheId::Publicationrel, "publication table")
    });
    droppers.insert(PgPublicationNamespace::CATALOG, |s, of, _| {
        drop(s, of, CacheId::Publicationnamespace, "publication schema")
    });
}

fn invalid(text: String) -> SqlError {
    SqlError::new(states::INVALID_PARAMETER_VALUE, text)
}

fn not_now(text: String) -> SqlError {
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
}

fn no_publication(name: &str) -> SqlError {
    SqlError::new(states::UNDEFINED_OBJECT, format!("publication \"{name}\" does not exist"))
}

/// Fails for who is not a superuser, if it is asked.
fn superuser_for(s: &mut Session, asked: bool, text: &str) -> SqlResult<()> {
    let user = s.user;
    if !asked || is_superuser(s, user)? {
        return Ok(());
    }
    Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text))
}

/// Fails for the lists of columns that a publication cannot have: `CheckPubRelationColumnList`.
fn check_columns(
    s: &mut Session,
    publication: &str,
    relations: &[NewRelation],
    has_schema: bool,
    via_root: bool,
) -> SqlResult<()> {
    for new in relations.iter().filter(|r| !r.columns.is_empty()) {
        let detail = if has_schema {
            "Column lists cannot be specified in publications containing FOR TABLES IN SCHEMA \
             elements."
        } else if !via_root && new.relation.kind == RELKIND_PARTITIONED_TABLE {
            "Column lists cannot be specified for partitioned tables when \
             publish_via_partition_root is false."
        } else {
            continue;
        };
        let schema = get_namespace_name(s, new.relation.namespace)?.unwrap_or_default();
        let text = format!(
            "cannot use column list for relation \"{schema}.{}\" in publication \"{publication}\"",
            new.relation.name
        );
        return Err(invalid(text).detail(detail));
    }
    Ok(())
}

/// `CREATE PUBLICATION`.
pub(crate) fn create(
    s: &mut Session,
    stmt: &CreatePublicationStmt,
    text: &str,
) -> SqlResult<ObjectAddress> {
    let user = s.user;
    can_create(s, user)?;
    superuser_for(
        s,
        stmt.for_all_tables || stmt.for_all_sequences,
        "must be superuser to create a FOR ALL TABLES or ALL SEQUENCES publication",
    )?;
    let name = stmt.pubname.as_deref().unwrap_or_default();
    if get_oid(s, CacheId::Publicationname, &[name.into()])?.is_valid() {
        let text = format!("publication \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text));
    }
    let given = options::read(s, &stmt.options, text)?;
    if stmt.for_all_sequences {
        given.not_for_sequences(s);
    }
    let all = Actions { insert: true, update: true, delete: true, truncate: true };
    let actions = given.actions.unwrap_or(all);
    let via_root = given.via_root.unwrap_or(false);
    let oid = new_oid::<PgPublication>(s)?;
    let row = PgPublication {
        oid,
        pubname: name.to_owned(),
        pubowner: user,
        puballtables: stmt.for_all_tables,
        puballsequences: stmt.for_all_sequences,
        pubinsert: actions.insert,
        pubupdate: actions.update,
        pubdelete: actions.delete,
        pubtruncate: actions.truncate,
        pubviaroot: via_root,
        pubgencols: given.generated.unwrap_or(GENERATED_NONE),
    };
    add(s, &row)?;
    record_owner(s, PgPublication::CATALOG, oid, user)?;
    increment(s)?;
    let named = objects::read(s, &stmt.pubobjects)?;
    if stmt.for_all_tables {
        let except = objects::open_tables(s, &named.except)?;
        objects::add_tables(s, oid, &except, true, None)?;
    } else if !stmt.for_all_sequences {
        superuser_for(
            s,
            !named.schemas.is_empty(),
            "must be superuser to create FOR TABLES IN SCHEMA publication",
        )?;
        let mut tables = objects::open_tables(s, &named.tables)?;
        filter::analyse(s, &mut tables, text, via_root)?;
        check_columns(s, name, &tables, !named.schemas.is_empty(), via_root)?;
        objects::add_tables(s, oid, &tables, true, None)?;
        objects::lock_schemas(s, &named.schemas)?;
        objects::add_schemas(s, oid, &named.schemas, true, None)?;
    }
    if s.guc.get("wal_level") == Some("minimal") {
        let text = "logical decoding must be enabled to publish logical changes";
        s.notice(
            SqlError::message(Severity::Warning, states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
                .hint(
                    "Before creating subscriptions, ensure that \"wal_level\" is set to \
                     \"replica\" or higher.",
                ),
        );
    }
    Ok(ObjectAddress::new(PgPublication::CATALOG, oid))
}

/// Fails if a partitioned table has a filter or a list of columns, which need that its partitions are published as it.
fn check_not_via_root(s: &mut Session, of: &PgPublication, name: &str) -> SqlResult<()> {
    for table in included_relations(s, of.oid, Parts::Root)? {
        // Nothing keeps these tables from going away.
        let Some(row) = relation_row(s, table, of.oid)? else { continue };
        let what = match (&row.prqual, &row.prattrs) {
            (Some(_), _) => "a WHERE clause",
            (None, Some(_)) => "a column list",
            (None, None) => continue,
        };
        if get_rel_relkind(s, table)? != RELKIND_PARTITIONED_TABLE {
            continue;
        }
        let Some(table) = get_rel_name(s, table)? else { continue };
        let text =
            format!("cannot set parameter \"{VIA_ROOT}\" to false for publication \"{name}\"");
        return Err(invalid(text).detail(format!(
            "The publication contains {what} for partitioned table \"{table}\", which is not \
             allowed when \"{VIA_ROOT}\" is false."
        )));
    }
    Ok(())
}

/// `ALTER PUBLICATION … SET (…)`: `AlterPublicationOptions`.
fn set_options(
    s: &mut Session,
    of: PgPublication,
    stmt: &AlterPublicationStmt,
    name: &str,
    command: &Node,
    text: &str,
) -> SqlResult<()> {
    let given = options::read(s, &stmt.options, text)?;
    if of.puballsequences {
        given.not_for_sequences(s);
    }
    if !of.puballtables && given.via_root == Some(false) {
        check_not_via_root(s, &of, name)?;
    }
    let mut row = of;
    if let Some(actions) = given.actions {
        row = PgPublication {
            pubinsert: actions.insert,
            pubupdate: actions.update,
            pubdelete: actions.delete,
            pubtruncate: actions.truncate,
            ..row
        };
    }
    row.pubviaroot = given.via_root.unwrap_or(row.pubviaroot);
    row.pubgencols = given.generated.unwrap_or(row.pubgencols);
    save(s, &row)?;
    increment(s)?;
    tell(s, ObjectAddress::new(PgPublication::CATALOG, row.oid), command)
}

/// Fails for a change that the publication cannot have: `CheckAlterPublication`.
fn check_change(
    s: &mut Session,
    of: &PgPublication,
    stmt: &AlterPublicationStmt,
    named: &objects::Objects,
) -> SqlResult<()> {
    let adds = stmt.action != AlterPublicationAction::ApDropObjects;
    superuser_for(s, adds && !named.schemas.is_empty(), "must be superuser to add or set schemas")?;
    superuser_for(s, stmt.for_all_tables, "must be superuser to set ALL TABLES")?;
    superuser_for(s, stmt.for_all_sequences, "must be superuser to set ALL SEQUENCES")?;
    let name = &of.pubname;
    let all = match (of.puballtables, of.puballsequences) {
        (true, true) => Some("ALL TABLES, ALL SEQUENCES"),
        (true, false) => Some("ALL TABLES"),
        (false, true) => Some("ALL SEQUENCES"),
        (false, false) => None,
    };
    let what = if !named.schemas.is_empty() {
        Some("Schemas")
    } else if !named.tables.is_empty() {
        Some("Tables or sequences")
    } else {
        None
    };
    if let (Some(all), Some(what)) = (all, what) {
        let text = format!("publication \"{name}\" is defined as FOR {all}");
        return Err(not_now(text)
            .detail(format!("{what} cannot be added to or dropped from FOR {all} publications.")));
    }
    if (stmt.for_all_tables || stmt.for_all_sequences)
        && (has_tables(s, of.oid)? || has_schemas(s, of.oid)?)
    {
        let what = if stmt.for_all_tables { "ALL TABLES" } else { "ALL SEQUENCES" };
        let text = format!("publication \"{name}\" does not support {what} operations");
        return Err(not_now(text).detail(
            "This operation requires the publication to be defined as FOR ALL TABLES/SEQUENCES \
             or to be empty.",
        ));
    }
    Ok(())
}

/// The relations of a publication that are not in the new list as they are in the publication.
fn outdated(
    s: &mut Session,
    of: Oid,
    old: &[Oid],
    new: &[NewRelation],
) -> SqlResult<Vec<NewRelation>> {
    let mut out = Vec::new();
    for &oid in old {
        let row = relation_row(s, oid, of)?.unwrap_or_default();
        let filter = row.prqual.as_deref().map(stored).transpose()?;
        let columns = row.prattrs.map(|c| c.0).unwrap_or_default();
        let mut found = false;
        for new in new {
            let listed = validate_columns(s, &new.relation, &new.columns)?;
            if new.relation.oid == oid && new.filter == filter && listed == columns {
                found = true;
                break;
            }
        }
        if !found {
            let mode = lock::SHARE_UPDATE_EXCLUSIVE;
            s.txn().lock_table(s, oid, mode, WaitPolicy::Block)?;
            let relation = s.relation(oid)?;
            out.push(NewRelation { relation, filter: None, columns: Vec::new(), except: false });
        }
    }
    Ok(out)
}

/// The tables of the change: `AlterPublicationTables`.
fn change_tables(
    s: &mut Session,
    of: &PgPublication,
    stmt: &AlterPublicationStmt,
    named: &objects::Objects,
    command: &Node,
    text: &str,
) -> SqlResult<()> {
    use AlterPublicationAction as A;
    let name = stmt.pubname.as_deref().unwrap_or_default();
    let has_schema = !named.schemas.is_empty();
    let tables = [&named.tables[..], &named.except[..]].concat();
    if tables.is_empty() && stmt.action != A::ApSetObjects {
        return Ok(());
    }
    let mut tables = objects::open_tables(s, &tables)?;
    match stmt.action {
        A::ApAddObjects => {
            filter::analyse(s, &mut tables, text, of.pubviaroot)?;
            let has_schema = has_schema || has_schemas(s, of.oid)?;
            check_columns(s, name, &tables, has_schema, of.pubviaroot)?;
            objects::add_tables(s, of.oid, &tables, false, Some(command))
        }
        A::ApDropObjects => objects::drop_tables(s, of.oid, &tables, false),
        A::ApSetObjects => {
            let old = if !stmt.for_all_tables && !stmt.for_all_sequences {
                let old = included_relations(s, of.oid, Parts::Root)?;
                filter::analyse(s, &mut tables, text, of.pubviaroot)?;
                check_columns(s, name, &tables, has_schema, of.pubviaroot)?;
                old
            } else if of.puballtables {
                excluded_tables(s, of.oid, Parts::Root)?
            } else {
                Vec::new()
            };
            let old = outdated(s, of.oid, &old, &tables)?;
            objects::drop_tables(s, of.oid, &old, true)?;
            // Those that stay are known when they are added again.
            objects::add_tables(s, of.oid, &tables, true, Some(command))
        }
    }
}

/// The schemas of the change: `AlterPublicationSchemas`.
fn change_schemas(
    s: &mut Session,
    of: &PgPublication,
    stmt: &AlterPublicationStmt,
    new: &[Oid],
    command: &Node,
) -> SqlResult<()> {
    use AlterPublicationAction as A;
    if new.is_empty() && stmt.action != A::ApSetObjects {
        return Ok(());
    }
    objects::lock_schemas(s, new)?;
    match stmt.action {
        A::ApAddObjects => {
            for table in included_relations(s, of.oid, Parts::Root)? {
                if relation_row(s, table, of.oid)?.is_some_and(|r| r.prattrs.is_some()) {
                    let name = stmt.pubname.as_deref().unwrap_or_default();
                    let text = format!("cannot add schema to publication \"{name}\"");
                    return Err(invalid(text).detail(
                        "Schemas cannot be added if any tables that specify a column list are \
                         already part of the publication.",
                    ));
                }
            }
            objects::add_schemas(s, of.oid, new, false, Some(command))
        }
        A::ApDropObjects => objects::drop_schemas(s, of.oid, new, false),
        A::ApSetObjects => {
            let mut old = schemas(s, of.oid)?;
            old.retain(|schema| !new.contains(schema));
            objects::lock_schemas(s, &old)?;
            objects::drop_schemas(s, of.oid, &old, true)?;
            objects::add_schemas(s, of.oid, new, true, Some(command))
        }
    }
}

/// `ALTER PUBLICATION`. `command` is the statement, for whoever watches it.
pub(crate) fn alter(
    s: &mut Session,
    stmt: &AlterPublicationStmt,
    command: &Node,
    text: &str,
) -> SqlResult<()> {
    let name = stmt.pubname.as_deref().unwrap_or_default();
    let oid = get_oid(s, CacheId::Publicationname, &[name.into()])?;
    if !oid.is_valid() {
        return Err(no_publication(name));
    }
    let user = s.user;
    if !owner_check(s, PgPublication::CATALOG, oid, user)? {
        return Err(denied(AclResult::NotOwner, ObjectType::ObjectPublication, name));
    }
    let with_options = !stmt.options.is_empty();
    let named = if with_options {
        objects::Objects::default()
    } else {
        objects::read(s, &stmt.pubobjects)?
    };
    // Nobody else changes what it names while this is checked and done.
    let mode = if with_options { lock::ACCESS_SHARE } else { lock::ACCESS_EXCLUSIVE };
    lock_object(s, ObjectAddress::new(PgPublication::CATALOG, oid), mode)?;
    let row = s.lookup(CacheId::Publicationoid, &[oid.into()])?;
    let row = row.ok_or_else(|| no_publication(name))?;
    let of = PgPublication::of(&row)?;
    if with_options {
        return set_options(s, of, stmt, name, command, text);
    }
    check_change(s, &of, stmt, &named)?;
    change_tables(s, &of, stmt, &named, command, text)?;
    change_schemas(s, &of, stmt, &named.schemas, command)?;
    let (tables, sequences) = (stmt.for_all_tables, stmt.for_all_sequences);
    if (tables || sequences) && (tables, sequences) != (of.puballtables, of.puballsequences) {
        save(s, &PgPublication { puballtables: tables, puballsequences: sequences, ..of })?;
        increment(s)?;
    }
    Ok(())
}

/// `ALTER PUBLICATION … OWNER TO`.
pub(crate) fn owner(s: &mut Session, name: &str, to: Oid) -> SqlResult<ObjectAddress> {
    let oid = get_oid(s, CacheId::Publicationname, &[name.into()])?;
    if !oid.is_valid() {
        return Err(no_publication(name));
    }
    set_owner(s, oid, to)?;
    Ok(ObjectAddress::new(PgPublication::CATALOG, oid))
}

/// Gives a publication to another role: `AlterPublicationOwner_oid`.
pub fn set_owner(s: &mut Session, oid: Oid, to: Oid) -> SqlResult<()> {
    let of: PgPublication = match s.lookup(CacheId::Publicationoid, &[oid.into()])? {
        Some(row) => PgPublication::of(&row)?,
        None => {
            let text = format!("publication with OID {oid} does not exist");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
    };
    if of.pubowner == to {
        return Ok(());
    }
    let (user, name) = (s.user, of.pubname.clone());
    if !is_superuser(s, user)? {
        if !owner_check(s, PgPublication::CATALOG, oid, user)? {
            return Err(denied(AclResult::NotOwner, ObjectType::ObjectPublication, &name));
        }
        check_can_set_role(s, user, to)?;
        can_create(s, to)?;
        if !is_superuser(s, to)? && (of.puballtables || of.puballsequences || has_schemas(s, oid)?)
        {
            let text = format!("permission denied to change owner of publication \"{name}\"");
            return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text).hint(
                "The owner of a FOR ALL TABLES or ALL SEQUENCES or TABLES IN SCHEMA publication \
                 must be a superuser.",
            ));
        }
    }
    save(s, &PgPublication { pubowner: to, ..of })?;
    change_owner(s, PgPublication::CATALOG, oid, to)
}
