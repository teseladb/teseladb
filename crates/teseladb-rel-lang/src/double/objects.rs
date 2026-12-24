//! The tables and the indexes of the shell of the tests: the rows of the catalogs that the definition of tables (031)
//! writes, for what the shell takes.

use teseladb_rel_catalog::bootstrap::{HEAP_TABLE_AM, system_attributes};
use teseladb_rel_catalog::dependency::{
    Deletion, DependencyType, drop_by_id, record, record_on_expression,
};
use teseladb_rel_catalog::forms::*;
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::inherit::{partition_parent, set_default_partition};
use teseladb_rel_catalog::known::PG_PUBLIC_NAMESPACE;
use teseladb_rel_catalog::lsyscache::get_type;
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_catalog::relcache::constraints;
use teseladb_rel_catalog::typcache::default_opclass;
use teseladb_rel_core::ids::pg_am::BTREE_AM_OID;
use teseladb_rel_core::ids::{pg_class, pg_constraint as con, pg_type};
use teseladb_rel_core::{CacheId, Datum, Oid, Session, SqlResult};
use teseladb_rel_nodes::{Bitmapset, Node, RTEKind, RangeTblEntry, to_text};
use teseladb_rel_plan::util::var::{FIRST_LOW_INVALID_ATTRIBUTE, pull_varattnos};

use crate::partition::{remove_key, set_constraint_parent, set_index_parent};
use crate::tables::address;

/// A column of a new table.
#[derive(Clone, Debug, Default)]
pub struct Column {
    pub name: String,
    pub of: Oid,
    pub typmod: i32,
    pub collation: Oid,
    /// The name of its constraint, if it cannot be null.
    pub not_null: Option<String>,
    pub generated: u8,
    pub local: bool,
    pub inherited: i16,
}

const RELATIONS: Oid = pg_class::RELATION_RELATION_ID;

fn new_oid(s: &mut Session, catalog: Oid) -> Oid {
    s.catalog().new_oid(s, catalog).expect("an identifier")
}

fn attribute(s: &mut Session, table: Oid, number: i16, c: &Column) -> PgAttribute {
    let form = get_type(s, c.of).expect("the type");
    PgAttribute {
        attrelid: table,
        attname: c.name.clone(),
        atttypid: c.of,
        attlen: form.typlen,
        attnum: number,
        atttypmod: c.typmod,
        attbyval: form.typbyval,
        attalign: form.typalign,
        attstorage: form.typstorage,
        attnotnull: c.not_null.is_some(),
        attgenerated: c.generated,
        attislocal: c.local,
        attinhcount: c.inherited,
        attcollation: c.collation,
        ..PgAttribute::default()
    }
}

/// Writes a relation with its columns, and the type of its rows if it is a table.
pub fn relation(s: &mut Session, name: &str, kind: u8, columns: &[Column]) -> SqlResult<Oid> {
    relation_in(s, PG_PUBLIC_NAMESPACE, name, kind, columns)
}

/// The same in a schema.
pub fn relation_in(
    s: &mut Session,
    schema: Oid,
    name: &str,
    kind: u8,
    columns: &[Column],
) -> SqlResult<Oid> {
    let catalog = s.catalog();
    let oid = new_oid(s, PgClass::CATALOG);
    let is_index = matches!(kind, pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX);
    let row_type = if is_index { Oid::INVALID } else { new_oid(s, PgType::CATALOG) };
    if !is_index {
        let of = s.need(CacheId::Typeoid, &[pg_class::RELATION_RELATION_ROWTYPE_ID.into()])?;
        let of = PgType {
            oid: row_type,
            typname: name.to_owned(),
            typnamespace: schema,
            typowner: s.user,
            typrelid: oid,
            typarray: Oid::INVALID,
            ..PgType::of(&of)?
        };
        catalog.insert(s, PgType::CATALOG, of.row())?;
    }
    let class = PgClass {
        oid,
        relname: name.to_owned(),
        relnamespace: schema,
        reltype: row_type,
        relowner: s.user,
        relam: if is_index { BTREE_AM_OID } else { HEAP_TABLE_AM },
        relfilenode: oid,
        relpersistence: if schema == PG_PUBLIC_NAMESPACE { b'p' } else { b't' },
        relkind: kind,
        relnatts: columns.len() as i16,
        relispopulated: true,
        relreplident: b'd',
        ..PgClass::default()
    };
    catalog.insert(s, PgClass::CATALOG, class.row())?;
    for (number, column) in (1..).zip(columns) {
        let row = attribute(s, oid, number, column);
        catalog.insert(s, PgAttribute::CATALOG, row.row())?;
    }
    if !is_index {
        let of_type = ObjectAddress::new(pg_type::TYPE_RELATION_ID, row_type);
        record(s, of_type, address(oid), DependencyType::Internal)?;
        for row in system_attributes(oid) {
            catalog.insert(s, PgAttribute::CATALOG, row.row())?;
        }
    }
    increment(s)?;
    for (number, column) in (1..).zip(columns) {
        if let Some(name) = &column.not_null {
            let (local, count) = (column.local, column.inherited);
            let made = PgConstraint {
                conname: name.clone(),
                contype: con::CONSTRAINT_NOTNULL,
                conkey: Some(vec![number]),
                conislocal: local,
                coninhcount: count,
                ..PgConstraint::default()
            };
            constraint(s, oid, made)?;
        }
    }
    Ok(oid)
}

/// Writes a constraint of a table.
pub fn constraint(s: &mut Session, table: Oid, given: PgConstraint) -> SqlResult<Oid> {
    let oid = new_oid(s, PgConstraint::CATALOG);
    let foreign = given.contype == con::CONSTRAINT_FOREIGN;
    let action = |given: u8| if foreign { given } else { b' ' };
    let row = PgConstraint {
        oid,
        connamespace: PG_PUBLIC_NAMESPACE,
        conenforced: true,
        convalidated: true,
        conrelid: table,
        confupdtype: action(given.confupdtype),
        confdeltype: action(given.confdeltype),
        confmatchtype: action(given.confmatchtype),
        ..given
    };
    s.catalog().insert(s, PgConstraint::CATALOG, row.row())?;
    let itself = ObjectAddress::new(PgConstraint::CATALOG, oid);
    for number in row.conkey.iter().flat_map(|k| k.iter()) {
        record(s, itself, ObjectAddress::column(table, *number), DependencyType::Auto)?;
    }
    if row.contype == con::CONSTRAINT_CHECK {
        let checks = constraints(s, table)?;
        let count = checks.iter().filter(|c| c.contype == con::CONSTRAINT_CHECK).count() as i16;
        let class = s.need(CacheId::Reloid, &[table.into()])?;
        let class = class.with(pg_class::RELCHECKS, Some(count.into()));
        s.catalog().update(s, RELATIONS, class)?;
    }
    increment(s)?;
    Ok(oid)
}

/// Writes a condition every row of a table meets.
pub fn check(
    s: &mut Session,
    table: Oid,
    name: &str,
    expr: &Node,
    how: (bool, i16, bool),
) -> SqlResult<()> {
    let mut used = Bitmapset::default();
    pull_varattnos(expr, 1, &mut used)?;
    let column = |n| (n as i32 + FIRST_LOW_INVALID_ATTRIBUTE) as i16;
    let given = PgConstraint {
        conkey: Some(used.iter().map(column).collect()),
        conname: name.to_owned(),
        contype: con::CONSTRAINT_CHECK,
        conbin: Some(to_text(expr)),
        conislocal: how.0,
        coninhcount: how.1,
        connoinherit: how.2,
        ..PgConstraint::default()
    };
    let oid = constraint(s, table, given)?;
    let entry =
        RangeTblEntry { rtekind: RTEKind::RteRelation, relid: table, ..RangeTblEntry::default() };
    let itself = ObjectAddress::new(PgConstraint::CATALOG, oid);
    record_on_expression(s, itself, expr, &[entry.into()], DependencyType::Normal)
}

/// What an index is made with.
#[derive(Clone, Debug, Default)]
pub struct Index {
    pub name: Option<String>,
    pub columns: Vec<i16>,
    pub unique: bool,
    pub primary: bool,
    /// Whether it is of a constraint.
    pub constraint: bool,
    pub valid: bool,
    /// Whether it is of a partition because it is of its table.
    pub cloned: bool,
    /// The condition of its rows.
    pub predicate: Option<String>,
}

/// Makes a B-tree over some columns of a table, and its constraint. Gives the index and the constraint.
pub fn index(s: &mut Session, table: Oid, given: &Index) -> SqlResult<(Oid, Oid)> {
    let of = s.relation(table)?;
    let columns: Vec<Column> = given
        .columns
        .iter()
        .map(|n| {
            let a = of.desc.attribute(*n).expect("a column");
            Column {
                name: a.name.to_string(),
                of: a.type_oid,
                typmod: a.type_mod,
                collation: a.collation,
                local: true,
                ..Column::default()
            }
        })
        .collect();
    let names: Vec<&str> = columns.iter().map(|c| &*c.name).collect();
    let name = given.name.clone().unwrap_or_else(|| match (given.primary, given.constraint) {
        (true, _) => format!("{}_pkey", of.name),
        (_, true) => format!("{}_{}_key", of.name, names.join("_")),
        _ => format!("{}_{}_idx", of.name, names.join("_")),
    });
    let partitioned = of.kind == pg_class::RELKIND_PARTITIONED_TABLE;
    let kind =
        if partitioned { pg_class::RELKIND_PARTITIONED_INDEX } else { pg_class::RELKIND_INDEX };
    let oid = relation(s, &name, kind, &columns)?;
    let class = |c: &Column| default_opclass(s, c.of, BTREE_AM_OID);
    let classes = columns.iter().map(class).collect::<SqlResult<Vec<Oid>>>()?;
    let row = PgIndex {
        indexrelid: oid,
        indrelid: table,
        indnatts: columns.len() as i16,
        indnkeyatts: columns.len() as i16,
        indisunique: given.unique,
        indisprimary: given.primary,
        indimmediate: true,
        indisvalid: given.valid,
        indisready: true,
        indislive: true,
        indkey: Vector(given.columns.clone()),
        indcollation: Vector(columns.iter().map(|c| c.collation).collect()),
        indclass: Vector(classes),
        indoption: Vector(vec![0; columns.len()]),
        indpred: given.predicate.clone(),
        ..PgIndex::default()
    };
    s.catalog().insert(s, PgIndex::CATALOG, row.row())?;
    let class = s.need(CacheId::Reloid, &[table.into()])?;
    s.catalog().update(s, RELATIONS, class.with(pg_class::RELHASINDEX, Some(true.into())))?;
    increment(s)?;
    if !given.constraint {
        for number in &given.columns {
            record(s, address(oid), ObjectAddress::column(table, *number), DependencyType::Auto)?;
        }
        return Ok((oid, Oid::INVALID));
    }
    let made = PgConstraint {
        conname: name,
        contype: if given.primary { con::CONSTRAINT_PRIMARY } else { con::CONSTRAINT_UNIQUE },
        conindid: oid,
        conkey: Some(given.columns.clone()),
        conislocal: true,
        connoinherit: !given.cloned,
        ..PgConstraint::default()
    };
    let constraint = constraint(s, table, made)?;
    let of_constraint = ObjectAddress::new(PgConstraint::CATALOG, constraint);
    record(s, address(oid), of_constraint, DependencyType::Internal)?;
    Ok((oid, constraint))
}

/// `Links::clone_index`
pub fn clone_index(s: &mut Session, whole: Oid, table: Oid, constraint: Oid) -> SqlResult<()> {
    let from = s.relation(whole)?;
    let row = PgIndex::of(&from.index.as_ref().expect("an index").row)?;
    let (parent, own) = (s.relation(from.table)?, s.relation(table)?);
    let place = |n: &i16| {
        let name = &parent.desc.attribute(*n).expect("a column").name;
        own.desc.attributes.iter().position(|a| a.name == *name).expect("a column") as i16 + 1
    };
    let given = Index {
        name: None,
        columns: row.indkey.0.iter().map(place).collect(),
        unique: row.indisunique,
        primary: row.indisprimary,
        constraint: constraint.is_valid(),
        valid: true,
        cloned: true,
        predicate: None,
    };
    let (made, own) = index(s, table, &given)?;
    set_index_parent(s, made, Some(whole))?;
    if constraint.is_valid() {
        set_constraint_parent(s, own, Some((constraint, table)))?;
    }
    if s.relation(table)?.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        let desc = teseladb_rel_nodes::partition::partition_desc(s, table, true)?;
        for partition in &desc.oids {
            crate::partition::ensure_indexes(s, table, *partition)?;
        }
    }
    Ok(())
}

/// What drops a relation and what is only of it.
pub fn drop_relation(s: &mut Session, of: ObjectAddress, _: Deletion) -> SqlResult<()> {
    assert_eq!(of.sub, 0, "the shell drops whole relations");
    let table = s.relation(of.object)?;
    let catalog = s.catalog();
    if table.row.bool(pg_class::RELISPARTITION)? {
        let parent = partition_parent(s, table.oid, true)?;
        let row = s.lookup(CacheId::Partrelid, &[parent.into()])?;
        let default = row.map(|r| PgPartitionedTable::of(&r)).transpose()?.map(|p| p.partdefid);
        if default == Some(table.oid) {
            set_default_partition(s, parent, Oid::INVALID)?;
        }
    }
    if table.kind == pg_class::RELKIND_PARTITIONED_TABLE {
        remove_key(s, table.oid)?;
    }
    let of_relation: [(Oid, i16); 3] = [
        (PgAttribute::CATALOG, teseladb_rel_core::ids::pg_attribute::ATTRELID),
        (PgInherits::CATALOG, teseladb_rel_core::ids::pg_inherits::INHRELID),
        (PgIndex::CATALOG, teseladb_rel_core::ids::pg_index::INDEXRELID),
    ];
    for (from, column) in of_relation {
        for row in catalog.scan(s, from, &[(column, Datum::Oid(table.oid))])? {
            catalog.delete(s, from, &row)?;
        }
    }
    drop_by_id(s, of)
}

/// A type of which there is only its name.
pub fn shell_type(s: &mut Session, name: &str, schema: Oid, owner: Oid) -> SqlResult<Oid> {
    let of = PgType {
        oid: new_oid(s, PgType::CATALOG),
        typname: name.to_owned(),
        typnamespace: schema,
        typowner: owner,
        typlen: 4,
        typbyval: true,
        typtype: pg_type::TYPTYPE_PSEUDO,
        typcategory: pg_type::TYPCATEGORY_PSEUDOTYPE,
        typdelim: b',',
        typalign: pg_type::TYPALIGN_INT,
        typstorage: pg_type::TYPSTORAGE_PLAIN,
        typtypmod: -1,
        ..PgType::default()
    };
    s.catalog().insert(s, PgType::CATALOG, of.row())?;
    Ok(of.oid)
}
