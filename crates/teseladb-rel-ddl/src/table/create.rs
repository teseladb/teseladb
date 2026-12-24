//! Translated from catalog/heap.c of the reference (see NOTICE): the rows a new relation has in the catalogs, and its
//! space.

use teseladb_rel_catalog::acl::{Acl, record_new, user_default};
use teseladb_rel_catalog::bootstrap::{
    DEFAULT_TABLESPACE, GLOBAL_TABLESPACE, HEAP_TABLE_AM, SYSTEM_COLUMNS,
};
use teseladb_rel_catalog::dependency::{
    DependencyType, record, record_on_current_extension, record_owner, record_tablespace,
    record_unique,
};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgNamespace, PgType};
use teseladb_rel_catalog::known::{PG_CATALOG_NAMESPACE, PG_TOAST_NAMESPACE};
use teseladb_rel_catalog::lsyscache::{get_namespace_name, get_oid, get_relname_relid, get_type};
use teseladb_rel_catalog::namespace::is_temp_toast_namespace;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::{increment, lock};
use teseladb_rel_core::ids::pg_class::*;
use teseladb_rel_core::ids::{pg_am, pg_collation, pg_type};
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::{CacheId, Oid, Session, SqlError, SqlResult, functions, states};
use teseladb_rel_nodes::ObjectType;

use super::checks::store_rules;
use super::{ColumnUse, Rule, check_columns};
use crate::rows::{add, new_oid};
use crate::types::{NewType, array_name, create_type, make_way};

/// The first transaction number of a table, which the store does not use.
const FIRST_NORMAL_XID: Oid = Oid(3);
/// The number of the first group of transactions.
const FIRST_MULTI_XACT: Oid = Oid(1);
/// The option of a column with the version of its definition.
pub(crate) const COLUMN_VERSION: &str = "pg_attver";

/// A relation to make.
#[derive(Clone, Debug)]
pub struct NewRelation {
    /// Its name.
    pub name: String,
    /// Its schema.
    pub schema: Oid,
    /// Its tablespace, or 0 for that of the database.
    pub tablespace: Oid,
    /// The identifier it will have, or 0 for a new one.
    pub oid: Oid,
    /// That of the type of its rows.
    pub row_type: Oid,
    /// The type its columns come from.
    pub of_type: Oid,
    /// Its owner.
    pub owner: Oid,
    /// Its access method.
    pub method: Oid,
    /// Its columns, in their order. Their relation and their numbers are set here.
    pub columns: Vec<PgAttribute>,
    /// The defaults and the conditions it takes ready.
    pub rules: Vec<Rule>,
    /// Its kind.
    pub kind: u8,
    /// Its persistence.
    pub persistence: u8,
    /// Whether all databases share it.
    pub shared: bool,
    /// Its options.
    pub options: Option<Vec<String>>,
    /// Whether it starts with the privileges its owner gives to new objects.
    pub default_privileges: bool,
    /// Whether it can be of a schema of the system.
    pub allow_system: bool,
    /// The table it is a copy of while it is written again.
    pub rewrite: Oid,
}

impl NewRelation {
    /// A table of a kind that stays, with the usual privileges.
    pub fn new(name: &str, schema: Oid, owner: Oid, kind: u8) -> NewRelation {
        NewRelation {
            name: name.to_owned(),
            schema,
            tablespace: Oid::INVALID,
            oid: Oid::INVALID,
            row_type: Oid::INVALID,
            of_type: Oid::INVALID,
            owner,
            method: if has_table_method(kind) { HEAP_TABLE_AM } else { Oid::INVALID },
            columns: Vec::new(),
            rules: Vec::new(),
            kind,
            persistence: RELPERSISTENCE_PERMANENT,
            shared: false,
            options: None,
            default_privileges: true,
            allow_system: false,
            rewrite: Oid::INVALID,
        }
    }
}

/// Whether the relations of a kind keep rows or entries.
pub fn has_storage(kind: u8) -> bool {
    has_table_method(kind) || matches!(kind, RELKIND_INDEX | RELKIND_SEQUENCE)
}

/// Whether they are tables an access method of tables keeps.
pub fn has_table_method(kind: u8) -> bool {
    matches!(kind, RELKIND_RELATION | RELKIND_TOASTVALUE | RELKIND_MATVIEW)
}

/// Whether they have a type of their rows.
pub fn has_row_type(kind: u8) -> bool {
    !matches!(
        kind,
        RELKIND_SEQUENCE | RELKIND_TOASTVALUE | RELKIND_INDEX | RELKIND_PARTITIONED_INDEX
    )
}

/// Whether they can be in a tablespace.
fn has_tablespace(kind: u8) -> bool {
    (has_storage(kind) && kind != RELKIND_SEQUENCE)
        || matches!(kind, RELKIND_PARTITIONED_TABLE | RELKIND_PARTITIONED_INDEX)
}

/// Makes a relation and gives its identifier. Its rows in the catalogs can be read when it ends.
pub fn create_relation(s: &mut Session, mut new: NewRelation) -> SqlResult<Oid> {
    let of = ColumnUse { any_array: new.allow_system, ..ColumnUse::default() };
    check_columns(s, &new.columns, new.kind, of)?;
    check_place(s, &new)?;
    if !new.oid.is_valid() {
        new.oid = new_oid::<PgClass>(s)?;
    }
    let oid = new.oid;
    // Nobody can look at it before it is ready.
    s.txn().lock_table(s, oid, lock::ACCESS_EXCLUSIVE, WaitPolicy::Block)?;
    let object = match new.kind {
        RELKIND_RELATION
        | RELKIND_VIEW
        | RELKIND_MATVIEW
        | RELKIND_FOREIGN_TABLE
        | RELKIND_PARTITIONED_TABLE => Some(ObjectType::ObjectTable),
        RELKIND_SEQUENCE => Some(ObjectType::ObjectSequence),
        _ => None,
    };
    let list = match object.filter(|_| new.default_privileges) {
        Some(object) => user_default(s, object, new.owner, new.schema)?,
        None => None,
    };
    let array = if has_row_type(new.kind) {
        if !new.row_type.is_valid() {
            new.row_type = new_oid::<PgType>(s)?;
        }
        Some(new_oid::<PgType>(s)?)
    } else {
        None
    };
    // The row goes before its types, which depend on it.
    let form = class_row(&new, list.as_ref())?;
    add(s, &form)?;
    if let Some(array) = array {
        add_row_types(s, &new, array)?;
    }
    if !has_storage(new.kind) && form.reltablespace.is_valid() {
        record_tablespace(s, PgClass::CATALOG, oid, form.reltablespace)?;
    }
    add_columns(s, &new)?;
    if new.kind != RELKIND_COMPOSITE_TYPE && new.kind != RELKIND_TOASTVALUE {
        record_dependencies(s, &new, list.as_ref())?;
    }
    increment(s)?;
    if has_storage(new.kind) {
        let relation = s.relation(oid)?;
        s.store().create(s, &relation)?;
    }
    store_rules(s, oid, &new.rules)?;
    increment(s)?;
    Ok(oid)
}

fn check_place(s: &mut Session, new: &NewRelation) -> SqlResult<()> {
    let name = &new.name;
    if get_relname_relid(s, name, new.schema)?.is_valid() {
        let text = format!("relation \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_TABLE, text));
    }
    let known = get_oid(s, CacheId::Typenamensp, &[name.as_str().into(), new.schema.into()])?;
    if known.is_valid() && !make_way(s, known, name, new.schema)? {
        let text = format!("type \"{name}\" already exists");
        return Err(SqlError::new(states::DUPLICATE_OBJECT, text).hint(
            "A relation has an associated type of the same name, so you must use a name that doesn't conflict with any existing type.",
        ));
    }
    if new.shared && new.tablespace != GLOBAL_TABLESPACE {
        return Err(SqlError::internal("shared relations must be placed in pg_global tablespace"));
    }
    let toast = new.schema == PG_TOAST_NAMESPACE || is_temp_toast_namespace(s, new.schema);
    let system = new.schema == PG_CATALOG_NAMESPACE && new.kind != RELKIND_INDEX;
    if !new.allow_system && (system || toast) {
        let schema = get_namespace_name(s, new.schema)?.unwrap_or_default();
        let text = format!("permission denied to create \"{schema}.{name}\"");
        return Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text)
            .detail("System catalog modifications are currently disallowed."));
    }
    Ok(())
}

pub(crate) fn class_row(new: &NewRelation, list: Option<&Acl>) -> SqlResult<PgClass> {
    let sequence = new.kind == RELKIND_SEQUENCE;
    let own_space = has_tablespace(new.kind) && new.tablespace != DEFAULT_TABLESPACE;
    let numbered = has_table_method(new.kind);
    Ok(PgClass {
        oid: new.oid,
        relname: new.name.clone(),
        relnamespace: new.schema,
        reltype: new.row_type,
        reloftype: new.of_type,
        relowner: new.owner,
        relam: new.method,
        relfilenode: if has_storage(new.kind) { new.oid } else { Oid::INVALID },
        reltablespace: if own_space { new.tablespace } else { Oid::INVALID },
        relpages: i32::from(sequence),
        reltuples: if sequence { 1.0 } else { -1.0 },
        relisshared: new.shared,
        relpersistence: new.persistence,
        relkind: new.kind,
        relnatts: new.columns.len() as i16,
        relispopulated: new.kind != RELKIND_MATVIEW,
        relreplident: match new.kind {
            RELKIND_RELATION | RELKIND_MATVIEW | RELKIND_PARTITIONED_TABLE => {
                REPLICA_IDENTITY_DEFAULT
            }
            _ => REPLICA_IDENTITY_NOTHING,
        },
        relrewrite: new.rewrite,
        relfrozenxid: if numbered { FIRST_NORMAL_XID } else { Oid::INVALID },
        relminmxid: if numbered { FIRST_MULTI_XACT } else { Oid::INVALID },
        relacl: list.map(Acl::to_datum).transpose()?,
        reloptions: new.options.clone(),
        ..PgClass::default()
    })
}

fn add_row_types(s: &mut Session, new: &NewRelation, array: Oid) -> SqlResult<()> {
    let base = PgType {
        typnamespace: new.schema,
        typowner: new.owner,
        typlen: -1,
        typdelim: b',',
        typalign: pg_type::TYPALIGN_DOUBLE,
        typstorage: pg_type::TYPSTORAGE_EXTENDED,
        typtypmod: -1,
        ..PgType::default()
    };
    let row = PgType {
        oid: new.row_type,
        typname: new.name.clone(),
        typtype: pg_type::TYPTYPE_COMPOSITE,
        typcategory: pg_type::TYPCATEGORY_COMPOSITE,
        typrelid: new.oid,
        typarray: array,
        typinput: functions::F_RECORD_IN,
        typoutput: functions::F_RECORD_OUT,
        typreceive: functions::F_RECORD_RECV,
        typsend: functions::F_RECORD_SEND,
        ..base.clone()
    };
    create_type(s, NewType { form: row, relation_kind: new.kind, implicit_array: false })?;
    let array = PgType {
        oid: array,
        typname: array_name(s, &new.name, new.schema)?,
        typtype: pg_type::TYPTYPE_BASE,
        typcategory: pg_type::TYPCATEGORY_ARRAY,
        typelem: new.row_type,
        typinput: functions::F_ARRAY_IN,
        typoutput: functions::F_ARRAY_OUT,
        typreceive: functions::F_ARRAY_RECV,
        typsend: functions::F_ARRAY_SEND,
        typanalyze: functions::F_ARRAY_TYPANALYZE,
        typsubscript: functions::F_ARRAY_SUBSCRIPT_HANDLER,
        ..base
    };
    create_type(s, NewType { form: array, relation_kind: 0, implicit_array: true })?;
    Ok(())
}

/// What an object that has a column needs: its type and its collation.
pub(crate) fn column_needs(s: &mut Session, column: &PgAttribute) -> SqlResult<()> {
    let own = ObjectAddress::column(column.attrelid, column.attnum);
    let normal = DependencyType::Normal;
    record(s, own, ObjectAddress::new(PgType::CATALOG, column.atttypid), normal)?;
    let collation = column.attcollation;
    if collation.is_valid() && collation != pg_collation::DEFAULT_COLLATION_OID {
        let collation = ObjectAddress::new(pg_collation::COLLATION_RELATION_ID, collation);
        record(s, own, collation, normal)?;
    }
    Ok(())
}

fn add_columns(s: &mut Session, new: &NewRelation) -> SqlResult<()> {
    let catalog = s.catalog();
    let version =
        has_row_type(new.kind).then(|| vec![format!("{COLUMN_VERSION}={}", catalog.version(s))]);
    for (column, number) in new.columns.iter().zip(1i16..) {
        let form = PgAttribute {
            attrelid: new.oid,
            attnum: number,
            attstattarget: None,
            attacl: None,
            attoptions: version.clone(),
            attfdwoptions: None,
            attmissingval: None,
            ..column.clone()
        };
        add(s, &form)?;
        if !form.attisdropped {
            column_needs(s, &form)?;
        }
    }
    if new.kind == RELKIND_VIEW || new.kind == RELKIND_COMPOSITE_TYPE {
        return Ok(());
    }
    for (name, type_oid, number) in SYSTEM_COLUMNS {
        let of = get_type(s, type_oid)?;
        let form = PgAttribute {
            attrelid: new.oid,
            attname: name.to_owned(),
            atttypid: type_oid,
            attlen: of.typlen,
            attnum: number,
            atttypmod: -1,
            attbyval: of.typbyval,
            attalign: of.typalign,
            attstorage: pg_type::TYPSTORAGE_PLAIN,
            attnotnull: true,
            attislocal: true,
            ..PgAttribute::default()
        };
        add(s, &form)?;
    }
    Ok(())
}

fn record_dependencies(s: &mut Session, new: &NewRelation, list: Option<&Acl>) -> SqlResult<()> {
    let own = ObjectAddress::new(PgClass::CATALOG, new.oid);
    record_owner(s, own.catalog, own.object, new.owner)?;
    record_new(s, own, new.owner, list)?;
    record_on_current_extension(s, own, false)?;
    let mut on = vec![ObjectAddress::new(PgNamespace::CATALOG, new.schema)];
    if new.of_type.is_valid() {
        on.push(ObjectAddress::new(PgType::CATALOG, new.of_type));
    }
    if has_table_method(new.kind)
        || (new.kind == RELKIND_PARTITIONED_TABLE && new.method.is_valid())
    {
        on.push(ObjectAddress::new(pg_am::ACCESS_METHOD_RELATION_ID, new.method));
    }
    record_unique(s, own, on, DependencyType::Normal)
}
