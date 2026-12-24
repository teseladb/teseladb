//! The tables and the schemas a command names, and how a publication gains and loses them.

use teseladb_rel_catalog::acl::{AclResult, denied, owner_check, relation_kind};
use teseladb_rel_catalog::dependency::{Deletion, drop_object};
use teseladb_rel_catalog::forms::{
    Form, PgClass, PgNamespace, PgPublicationNamespace, PgPublicationRel,
};
use teseladb_rel_catalog::inherit::all_inheritors;
use teseladb_rel_catalog::lock;
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_oid};
use teseladb_rel_catalog::namespace::{
    Lookup, fetch_search_path, get_namespace_oid, range_var_relid,
};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::object::address::{lock_object, relkind_not_supported};
use teseladb_rel_catalog::publication::{NewRelation, add_relation, add_schema, relation_row};
use teseladb_rel_core::ids::pg_class::{
    RELKIND_COMPOSITE_TYPE, RELKIND_INDEX, RELKIND_PARTITIONED_INDEX, RELKIND_PARTITIONED_TABLE,
};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{Node, PublicationObjSpecType, PublicationTable};

use crate::utility::tell;

/// What the objects of a command are.
#[derive(Clone, Debug, Default)]
pub(super) struct Objects {
    /// Tables to publish.
    pub tables: Vec<PublicationTable>,
    /// Tables to leave out.
    pub except: Vec<PublicationTable>,
    /// Schemas, each once.
    pub schemas: Vec<Oid>,
}

/// Sorts them: `ObjectsInPublicationToOids`.
pub(super) fn read(s: &mut Session, list: &[Node]) -> SqlResult<Objects> {
    use PublicationObjSpecType as K;
    let mut found = Objects::default();
    for node in list {
        let Node::PublicationObjSpec(object) = node else {
            let text = format!("unrecognized node type: {}", node.tag());
            return Err(SqlError::internal(text));
        };
        let table = |except| {
            let table = object.pubtable.as_deref().cloned();
            let table = table.map(|t| PublicationTable { except, ..t });
            table.ok_or_else(|| SqlError::internal("a table of a publication has no name"))
        };
        let schema = match object.pubobjtype {
            K::PublicationobjExceptTable => {
                found.except.push(table(true)?);
                continue;
            }
            K::PublicationobjTable => {
                found.tables.push(table(false)?);
                continue;
            }
            K::PublicationobjTablesInSchema => {
                get_namespace_oid(s, object.name.as_deref().unwrap_or_default(), false)?
            }
            K::PublicationobjTablesInCurSchema => {
                let path = fetch_search_path(s, false)?;
                *path.first().ok_or_else(|| {
                    let text = "no schema has been selected for CURRENT_SCHEMA";
                    SqlError::new(states::UNDEFINED_SCHEMA, text)
                })?
            }
            K::PublicationobjContinuation => {
                let kind = object.pubobjtype as i32;
                let text = format!("invalid publication object type {kind}");
                return Err(SqlError::internal(text));
            }
        };
        if !found.schemas.contains(&schema) {
            found.schemas.push(schema);
        }
    }
    Ok(found)
}

fn repeated(what: &str, table: &str) -> SqlError {
    let text = format!("conflicting or redundant {what} for table \"{table}\"");
    SqlError::new(states::DUPLICATE_OBJECT, text)
}

/// Fails if a table that is there twice has something of its own in one of the two places.
fn check_repeated(new: &PublicationTable, known: &NewRelation, named: &str) -> SqlResult<()> {
    if new.where_clause.is_some() || known.filter.is_some() {
        return Err(repeated("WHERE clauses", named));
    }
    if !new.columns.is_empty() || !known.columns.is_empty() {
        return Err(repeated("column lists", named));
    }
    Ok(())
}

/// Opens some tables, with those made from them, for a publication: `OpenTableList`.
pub(super) fn open_tables(
    s: &mut Session,
    tables: &[PublicationTable],
) -> SqlResult<Vec<NewRelation>> {
    let mut found: Vec<NewRelation> = Vec::new();
    for table in tables {
        s.check()?;
        let var = table
            .relation
            .as_deref()
            .ok_or_else(|| SqlError::internal("a table of a publication has no name"))?;
        let mode = lock::SHARE_UPDATE_EXCLUSIVE;
        let how = Lookup { lock: mode, missing_ok: false, wait: WaitPolicy::Block };
        let oid = range_var_relid(s, var, how, None)?;
        let relation = s.relation(oid)?;
        if matches!(
            relation.kind,
            RELKIND_INDEX | RELKIND_PARTITIONED_INDEX | RELKIND_COMPOSITE_TYPE
        ) {
            let text = format!("cannot open relation \"{}\"", relation.name);
            return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text)
                .detail(relkind_not_supported(relation.kind)));
        }
        if let Some(known) = found.iter().find(|r| r.relation.oid == oid) {
            check_repeated(table, known, &relation.name)?;
            continue;
        }
        let columns = table.columns.iter().filter_map(Node::as_string).map(str::to_owned);
        let new = NewRelation {
            relation: relation.clone(),
            filter: table.where_clause.clone(),
            columns: columns.collect(),
            except: table.except,
        };
        found.push(new.clone());
        // The partitions of a partitioned table go with it.
        if !var.inh || relation.kind == RELKIND_PARTITIONED_TABLE {
            continue;
        }
        let mut named = relation.name.clone();
        for (child, _) in all_inheritors(s, oid, mode)? {
            s.check()?;
            if let Some(known) = found.iter().find(|r| r.relation.oid == child) {
                if child != oid {
                    check_repeated(table, known, &named)?;
                }
                continue;
            }
            let child = s.relation(child)?;
            named = child.name.clone();
            found.push(NewRelation { relation: child, ..new.clone() });
        }
    }
    Ok(found)
}

/// Locks some schemas so that they stay: `LockSchemaList`.
pub(super) fn lock_schemas(s: &mut Session, schemas: &[Oid]) -> SqlResult<()> {
    for &schema in schemas {
        s.check()?;
        lock_object(s, ObjectAddress::new(PgNamespace::CATALOG, schema), lock::ACCESS_SHARE)?;
        if get_namespace_name(s, schema)?.is_none() {
            let text = format!("schema with OID {schema} does not exist");
            return Err(SqlError::new(states::UNDEFINED_SCHEMA, text));
        }
    }
    Ok(())
}

/// Adds tables to a publication. `command` is the `ALTER PUBLICATION` that whoever watches it hears of.
pub(super) fn add_tables(
    s: &mut Session,
    to: Oid,
    relations: &[NewRelation],
    if_not_exists: bool,
    command: Option<&Node>,
) -> SqlResult<()> {
    for new in relations {
        let (oid, kind) = (new.relation.oid, new.relation.kind);
        let user = s.user;
        if !owner_check(s, PgClass::CATALOG, oid, user)? {
            return Err(denied(AclResult::NotOwner, relation_kind(kind), &new.relation.name));
        }
        let made = add_relation(s, to, new, if_not_exists)?;
        if let (Some(made), Some(command)) = (made, command) {
            tell(s, made, command)?;
        }
    }
    Ok(())
}

/// Adds schemas to it.
pub(super) fn add_schemas(
    s: &mut Session,
    to: Oid,
    schemas: &[Oid],
    if_not_exists: bool,
    command: Option<&Node>,
) -> SqlResult<()> {
    for &schema in schemas {
        let made = add_schema(s, to, schema, if_not_exists)?;
        if let (Some(made), Some(command)) = (made, command) {
            tell(s, made, command)?;
        }
    }
    Ok(())
}

const CASCADE: Deletion = Deletion {
    cascade: true,
    internal: false,
    concurrently: false,
    concurrent_lock: false,
    quietly: false,
    skip_original: false,
    skip_extensions: false,
};

/// Takes tables out of it.
pub(super) fn drop_tables(
    s: &mut Session,
    from: Oid,
    relations: &[NewRelation],
    missing_ok: bool,
) -> SqlResult<()> {
    for old in relations {
        if !old.columns.is_empty() {
            let text = "column list must not be specified in ALTER PUBLICATION ... DROP";
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
        let Some(row) = relation_row(s, old.relation.oid, from)? else {
            if missing_ok {
                continue;
            }
            let text = format!("relation \"{}\" is not part of the publication", old.relation.name);
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        };
        if old.filter.is_some() {
            let text = "cannot use a WHERE clause when removing a table from a publication";
            return Err(SqlError::new(states::SYNTAX_ERROR, text));
        }
        drop_object(s, ObjectAddress::new(PgPublicationRel::CATALOG, row.oid), CASCADE)?;
    }
    Ok(())
}

/// Takes schemas out of it.
pub(super) fn drop_schemas(
    s: &mut Session,
    from: Oid,
    schemas: &[Oid],
    missing_ok: bool,
) -> SqlResult<()> {
    for &schema in schemas {
        let keys = [schema.into(), from.into()];
        let row = get_oid(s, CacheId::Publicationnamespacemap, &keys)?;
        if !row.is_valid() {
            if missing_ok {
                continue;
            }
            let name = get_namespace_name(s, schema)?.unwrap_or_default();
            let text = format!("tables from schema \"{name}\" are not part of the publication");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        drop_object(s, ObjectAddress::new(PgPublicationNamespace::CATALOG, row), CASCADE)?;
    }
    Ok(())
}
