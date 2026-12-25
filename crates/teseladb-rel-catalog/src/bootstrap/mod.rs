//! Translated from bootstrap/bootstrap.c, catalog/toasting.c and the program that starts a cluster of the reference (see
//! NOTICE).
//!
//! The rows of the catalogs of a new cluster. The seed brings those of the types, the functions and the operators; here
//! are made those that describe the catalogs themselves, their indexes, constraints and first privileges. The schemas of
//! views are statements, which `crate::system_views` gives once a session can run them.

mod defaults;
mod descriptions;
mod privileges;

use teseladb_names::rel as names;
use teseladb_rel_core::catalog_data::load::{CONSTRAINTS, CatalogDef, IndexDef, Names, Seed, seed};
use teseladb_rel_core::ids::{
    pg_am, pg_attribute, pg_class, pg_collation, pg_constraint, pg_proc, pg_statistic, pg_type,
};
use teseladb_rel_core::{HashMap, Oid, Row, SqlError, SqlResult, functions};
use teseladb_rel_nodes::ACL_CONNECT;

use crate::acl::{ALL_DATABASE, Acl, AclItem, PUBLIC};
use crate::forms::*;
use crate::known;

pub use privileges::init_privilege;
pub(crate) use privileges::open as open_acl;

/// `pg_default` and `pg_global`, the spaces of tables.
pub const DEFAULT_TABLESPACE: Oid = Oid(1663);
/// The space of the tables every database shares.
pub const GLOBAL_TABLESPACE: Oid = Oid(1664);
/// The role a cluster is made with.
pub const BOOTSTRAP_SUPERUSER: Oid = Oid(10);
/// The access method of the tables.
pub const HEAP_TABLE_AM: Oid = Oid(2);
/// The first identifier of what is made while the catalogs are. The seed uses the same ones in other catalogs: they are of
/// one object only inside a catalog.
const FIRST_MADE: Oid = Oid(10000);
/// The first identifier that is not of the initial catalogs; nothing depends on the objects before it in `pg_depend`.
pub const FIRST_UNPINNED: Oid = Oid(12000);
/// The first transaction number of a cluster, as `relfrozenxid` shows it.
const FIRST_NORMAL_XID: Oid = Oid(3);
/// The number of the first group of transactions, as `relminmxid` shows it.
const FIRST_MULTI_XACT: Oid = Oid(1);

/// The system columns: name, type, number.
pub const SYSTEM_COLUMNS: [(&str, Oid, i16); 6] = [
    ("ctid", pg_type::TIDOID, -1),
    ("xmin", pg_type::XIDOID, -2),
    ("cmin", pg_type::CIDOID, -3),
    ("xmax", pg_type::XIDOID, -4),
    ("cmax", pg_type::CIDOID, -5),
    ("tableoid", pg_type::OIDOID, -6),
];

/// The rows of every catalog, in the order the catalogs are made.
#[derive(Clone, Debug, Default)]
pub struct Initial {
    /// Each catalog with its rows.
    pub tables: Vec<(Oid, Vec<Row>)>,
}

impl Initial {
    /// The rows of a catalog.
    pub fn rows(&self, catalog: Oid) -> &[Row] {
        self.tables.iter().find(|(oid, _)| *oid == catalog).map_or(&[], |(_, rows)| rows)
    }

    fn rows_mut(&mut self, catalog: Oid) -> SqlResult<&mut Vec<Row>> {
        self.tables
            .iter_mut()
            .find(|(oid, _)| *oid == catalog)
            .map(|(_, rows)| rows)
            .ok_or_else(|| SqlError::internal(format!("the seed has no catalog {catalog}")))
    }

    fn add(&mut self, form: &impl AnyForm) -> SqlResult<()> {
        let (catalog, row) = form.pair();
        self.rows_mut(catalog)?.push(row);
        Ok(())
    }

    fn forms<F: Form>(&self) -> SqlResult<Vec<F>> {
        self.rows(F::CATALOG).iter().map(F::of).collect()
    }
}

trait AnyForm {
    fn pair(&self) -> (Oid, Row);
}

impl<F: Form> AnyForm for F {
    fn pair(&self) -> (Oid, Row) {
        (F::CATALOG, self.row())
    }
}

/// Reads the seed with the names of this product.
pub fn load_seed() -> SqlResult<Seed> {
    let product = [names::PRODUCT, names::PRODUCT_LOWER, names::PRODUCT_SHORT];
    seed(Names { superuser: names::PRODUCT_LOWER, product })
}

#[cfg(test)]
pub(crate) fn seed_rows(catalog: Oid) -> Vec<Row> {
    let seed = load_seed().unwrap();
    seed.catalogs.into_iter().find(|c| c.oid == catalog).map(|c| c.rows).unwrap_or_default()
}

struct Builder {
    out: Initial,
    types: HashMap<Oid, PgType>,
    /// The classes of operators of the B-tree by name, with the type they keep when it is another one.
    classes: HashMap<String, (Oid, Oid)>,
    next: Oid,
}

/// The rows of the catalogs of a new cluster.
pub fn initial() -> SqlResult<Initial> {
    let seed = load_seed()?;
    let mut out = Initial::default();
    for def in &seed.catalogs {
        out.tables.push((def.oid, def.rows.clone()));
    }
    let types: HashMap<Oid, PgType> =
        out.forms::<PgType>()?.into_iter().map(|t| (t.oid, t)).collect();
    let classes = out
        .forms::<PgOpclass>()?
        .into_iter()
        .filter(|c| c.opcmethod == pg_am::BTREE_AM_OID)
        .map(|c| (c.opcname, (c.oid, c.opckeytype)))
        .collect();
    let next = FIRST_MADE;
    let mut b = Builder { out, types, classes, next };
    let statistic = seed.catalogs.iter().find(|c| c.oid == pg_statistic::STATISTIC_RELATION_ID);
    let statistic = statistic.ok_or_else(|| SqlError::internal("the seed has no statistics"))?;
    let known: Vec<Oid> = b.out.forms::<PgClass>()?.iter().map(|c| c.oid).collect();
    for def in &seed.catalogs {
        b.catalog(def, known.contains(&def.oid), statistic)?;
    }
    for index in &seed.indexes {
        let table = seed.catalogs.iter().find(|c| c.name == index.table);
        b.index(index, table.ok_or_else(|| SqlError::internal("an index of no catalog"))?)?;
    }
    for (table, index, catalog) in &seed.toast {
        let def = seed.catalogs.iter().find(|c| c.name == *catalog);
        b.toast(*table, *index, def.ok_or_else(|| SqlError::internal("a toast of no catalog"))?)?;
    }
    b.unmap()?;
    b.constraints()?;
    // The seed has the first one, without its locale.
    *b.out.rows_mut(PgDatabase::CATALOG)? = databases()?.iter().map(Form::row).collect();
    privileges::set(&mut b.out)?;
    defaults::set(&mut b.out, &b.types)?;
    descriptions::set(&mut b.out)?;
    Ok(b.out)
}

/// Whether the file of a catalog, and those of its indexes and of its large values, are not in `pg_class`: they are needed
/// to read it.
fn is_mapped(catalog: Oid, shared: bool) -> bool {
    shared
        || matches!(
            catalog,
            pg_class::RELATION_RELATION_ID
                | pg_attribute::ATTRIBUTE_RELATION_ID
                | pg_type::TYPE_RELATION_ID
                | pg_proc::PROCEDURE_RELATION_ID
        )
}

/// What a relation of the system has in `pg_class`; the rest is that of any new relation.
fn class(oid: Oid, name: &str, namespace: Oid, kind: u8, columns: usize, shared: bool) -> PgClass {
    let index = kind == pg_class::RELKIND_INDEX;
    PgClass {
        oid,
        relname: name.to_owned(),
        relnamespace: namespace,
        relowner: BOOTSTRAP_SUPERUSER,
        relam: if index { pg_am::BTREE_AM_OID } else { HEAP_TABLE_AM },
        relfilenode: if is_mapped(oid, shared) { Oid::INVALID } else { oid },
        reltablespace: if shared { GLOBAL_TABLESPACE } else { Oid::INVALID },
        reltuples: -1.0,
        relisshared: shared,
        relpersistence: pg_class::RELPERSISTENCE_PERMANENT,
        relkind: kind,
        relnatts: columns as i16,
        relispopulated: true,
        relreplident: pg_class::REPLICA_IDENTITY_NOTHING,
        relfrozenxid: if index { Oid::INVALID } else { FIRST_NORMAL_XID },
        relminmxid: if index { Oid::INVALID } else { FIRST_MULTI_XACT },
        ..PgClass::default()
    }
}

/// The rows of the system columns of a relation.
pub fn system_attributes(relation: Oid) -> impl Iterator<Item = PgAttribute> {
    SYSTEM_COLUMNS.iter().map(move |(name, type_oid, number)| {
        let tid = *type_oid == pg_type::TIDOID;
        PgAttribute {
            attrelid: relation,
            attname: (*name).to_owned(),
            atttypid: *type_oid,
            attlen: if tid { 6 } else { 4 },
            attnum: *number,
            atttypmod: -1,
            attbyval: !tid,
            attalign: if tid { b's' } else { b'i' },
            attstorage: b'p',
            attnotnull: true,
            attislocal: true,
            ..PgAttribute::default()
        }
    })
}

impl Builder {
    fn new_oid(&mut self) -> SqlResult<Oid> {
        let oid = self.next;
        self.next = Oid(oid.0 + 1);
        if oid >= FIRST_UNPINNED {
            return Err(SqlError::internal("no identifier is left for the initial catalogs"));
        }
        Ok(oid)
    }

    /// A column as the start of a cluster defines it: with the collation `C` and one dimension if its type has elements.
    fn attribute(
        &self,
        relation: Oid,
        number: i16,
        name: &str,
        type_oid: Oid,
    ) -> SqlResult<PgAttribute> {
        let info = self
            .types
            .get(&type_oid)
            .ok_or_else(|| SqlError::internal(format!("the seed has no type {type_oid}")))?;
        Ok(PgAttribute {
            attrelid: relation,
            attname: name.to_owned(),
            atttypid: type_oid,
            attlen: info.typlen,
            attnum: number,
            atttypmod: -1,
            attndims: i16::from(info.typelem.is_valid() && info.typlen < 0),
            attbyval: info.typbyval,
            attalign: info.typalign,
            attstorage: info.typstorage,
            attislocal: true,
            attcollation: if info.typcollation.is_valid() {
                pg_collation::C_COLLATION_OID
            } else {
                Oid::INVALID
            },
            ..PgAttribute::default()
        })
    }

    fn catalog(&mut self, def: &CatalogDef, known: bool, statistic: &CatalogDef) -> SqlResult<()> {
        let mut attributes = Vec::with_capacity(def.columns.len());
        let mut fixed = true;
        for (i, (name, type_oid, not_null)) in def.columns.iter().enumerate() {
            // The one column whose type is made with a catalog: the rows of statistics of the expressions.
            let type_oid = if type_oid.is_valid() { *type_oid } else { self.row_array(statistic)? };
            let mut a = self.attribute(def.oid, i as i16 + 1, name, type_oid)?;
            a.attnotnull = not_null.unwrap_or(fixed && a.attlen > 0);
            fixed = fixed && a.attlen > 0 && a.attnotnull;
            attributes.push(a);
        }
        if known {
            return self.has_index(def.oid);
        }
        let row_type = self.row_type(def)?;
        for a in &attributes {
            self.out.add(a)?;
        }
        for a in system_attributes(def.oid) {
            self.out.add(&a)?;
        }
        let kind = pg_class::RELKIND_RELATION;
        let mut row = class(def.oid, def.name, SYSTEM, kind, attributes.len(), def.shared);
        (row.reltype, row.relhasindex) = (row_type, true);
        self.out.add(&row)
    }

    fn has_index(&mut self, table: Oid) -> SqlResult<()> {
        self.change_class(table, |c| c.relhasindex = true)
    }

    fn change_class(&mut self, oid: Oid, change: impl Fn(&mut PgClass)) -> SqlResult<()> {
        for row in self.out.rows_mut(PgClass::CATALOG)? {
            if row.oid(pg_class::OID)? == oid {
                let mut form = PgClass::of(row)?;
                change(&mut form);
                *row = form.row();
            }
        }
        Ok(())
    }

    /// The type of the arrays of rows of a catalog, made if it is not there.
    fn row_array(&mut self, def: &CatalogDef) -> SqlResult<Oid> {
        let row_type = self.row_type(def)?;
        Ok(self.types.get(&row_type).map(|t| t.typarray).unwrap_or_default())
    }

    /// The type of the rows of a catalog, made with that of its arrays if it is not there. The arrays come first.
    fn row_type(&mut self, def: &CatalogDef) -> SqlResult<Oid> {
        if let Some(t) = self.types.values().find(|t| t.typrelid == def.oid) {
            return Ok(t.oid);
        }
        let array = self.new_oid()?;
        let oid = if def.row_type.is_valid() { def.row_type } else { self.new_oid()? };
        for t in row_types(def.name, SYSTEM, def.oid, BOOTSTRAP_SUPERUSER, oid, array) {
            self.out.add(&t)?;
            self.types.insert(t.oid, t);
        }
        Ok(oid)
    }

    fn index(&mut self, def: &IndexDef, table: &CatalogDef) -> SqlResult<()> {
        let mut columns = Vec::new();
        for (name, class) in &def.columns {
            let at = table.columns.iter().position(|(n, ..)| n == name);
            let at = at.ok_or_else(|| SqlError::internal(format!("no column {name}")))?;
            let class = self.classes.get(*class).copied();
            let class = class.ok_or_else(|| SqlError::internal("no class of operators"))?;
            columns.push((at as i16 + 1, *name, table.columns[at].1, class));
        }
        self.add_index(
            def.oid,
            def.name,
            SYSTEM,
            (table.oid, table.shared),
            &columns,
            def.unique,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn add_index(
        &mut self,
        oid: Oid,
        name: &str,
        namespace: Oid,
        (table, shared): (Oid, bool),
        columns: &[(i16, &str, Oid, (Oid, Oid))],
        unique: bool,
        primary: bool,
    ) -> SqlResult<()> {
        let kind = pg_class::RELKIND_INDEX;
        self.out.add(&class(oid, name, namespace, kind, columns.len(), shared))?;
        let mut collations = Vec::new();
        for (i, (_, name, type_oid, (_, kept))) in columns.iter().enumerate() {
            let mut a = self.attribute(oid, i as i16 + 1, name, *type_oid)?;
            collations.push(a.attcollation);
            // A class can keep its values as those of another type: the names are kept without what fills them.
            if kept.is_valid() {
                let kept = PgAttribute {
                    attcollation: a.attcollation,
                    attndims: a.attndims,
                    ..self.attribute(oid, a.attnum, name, *kept)?
                };
                a = kept;
            }
            self.out.add(&a)?;
        }
        self.out.add(&PgIndex {
            indexrelid: oid,
            indrelid: table,
            indnatts: columns.len() as i16,
            indnkeyatts: columns.len() as i16,
            indisunique: unique,
            indisprimary: primary,
            indimmediate: true,
            indisvalid: true,
            indisready: true,
            indislive: true,
            indkey: Vector(columns.iter().map(|c| c.0).collect()),
            indcollation: Vector(collations),
            indclass: Vector(columns.iter().map(|c| c.3.0).collect()),
            indoption: Vector(vec![0; columns.len()]),
            ..PgIndex::default()
        })
    }

    fn toast(&mut self, oid: Oid, index: Oid, def: &CatalogDef) -> SqlResult<()> {
        let kind = pg_class::RELKIND_TOASTVALUE;
        let name = format!("pg_toast_{}", def.oid);
        let mut row = class(oid, &name, TOAST, kind, TOAST_COLUMNS.len(), def.shared);
        row.relhasindex = true;
        self.out.add(&row)?;
        for (i, (name, type_oid)) in TOAST_COLUMNS.iter().enumerate() {
            let mut a = self.attribute(oid, i as i16 + 1, name, *type_oid)?;
            a.attstorage = b'p';
            self.out.add(&a)?;
        }
        for a in system_attributes(oid) {
            self.out.add(&a)?;
        }
        let class = |b: &Self, name: &str| b.classes.get(name).copied().unwrap_or_default();
        let columns = [
            (1, TOAST_COLUMNS[0].0, TOAST_COLUMNS[0].1, class(self, "oid_ops")),
            (2, TOAST_COLUMNS[1].0, TOAST_COLUMNS[1].1, class(self, "int4_ops")),
        ];
        let table = (oid, def.shared);
        self.add_index(index, &format!("{name}_index"), TOAST, table, &columns, true, true)?;
        self.change_class(def.oid, |c| c.reltoastrelid = oid)
    }

    /// Takes the file out of the indexes and the tables for large values of the catalogs without one.
    fn unmap(&mut self) -> SqlResult<()> {
        let mut without: Vec<Oid> = Vec::new();
        for c in self.out.forms::<PgClass>()? {
            if is_mapped(c.oid, c.relisshared) {
                without.extend([c.oid, c.reltoastrelid]);
            }
        }
        for i in self.out.forms::<PgIndex>()? {
            if without.contains(&i.indrelid) {
                without.push(i.indexrelid);
            }
        }
        for row in self.out.rows_mut(PgClass::CATALOG)? {
            if without.contains(&row.oid(pg_class::OID)?) {
                *row = PgClass { relfilenode: Oid::INVALID, ..PgClass::of(row)? }.row();
            }
        }
        Ok(())
    }

    /// That the columns of a primary key are not null.
    fn not_null(&mut self, table: &PgClass, key: &[i16]) -> SqlResult<()> {
        for number in key {
            let attributes = self.out.rows(PgAttribute::CATALOG);
            let own = |r: &&Row| {
                r.oid(pg_attribute::ATTRELID) == Ok(table.oid)
                    && r.get(pg_attribute::ATTNUM) == Some(&(*number).into())
            };
            let column = attributes.iter().find(own).map(|r| r.str(pg_attribute::ATTNAME));
            let column = column.ok_or_else(|| SqlError::internal("a key of no column"))??;
            let conname = format!("{}_{column}_not_null", table.relname);
            let oid = self.new_oid()?;
            self.out.add(&PgConstraint {
                oid,
                conname,
                connamespace: SYSTEM,
                contype: pg_constraint::CONSTRAINT_NOTNULL,
                conenforced: true,
                convalidated: true,
                conrelid: table.oid,
                confupdtype: b' ',
                confdeltype: b' ',
                confmatchtype: b' ',
                conislocal: true,
                conkey: Some(vec![*number]),
                ..PgConstraint::default()
            })?;
        }
        Ok(())
    }

    /// The constraints over the unique indexes: `ALTER TABLE t ADD PRIMARY KEY USING INDEX i;`.
    fn constraints(&mut self) -> SqlResult<()> {
        let classes = self.out.forms::<PgClass>()?;
        let bad =
            |line: &str| SqlError::internal(format!("the seed has a wrong constraint: {line}"));
        let mut primary = Vec::new();
        for line in CONSTRAINTS.lines().filter(|l| !l.is_empty()) {
            let words: Vec<&str> = line.trim_end_matches(';').split(' ').collect();
            let ([_, _, table, _, kind, .., index], find) =
                (words.as_slice(), |name: &str| classes.iter().find(|c| c.relname == name))
            else {
                return Err(bad(line));
            };
            let (Some(table), Some(index)) = (find(table), find(index)) else {
                return Err(bad(line));
            };
            let is_primary = *kind == "PRIMARY";
            if is_primary {
                primary.push(index.oid);
            }
            let rows = self.out.rows(PgIndex::CATALOG);
            let of = rows.iter().find(|r| r.oid(1) == Ok(index.oid)).ok_or_else(|| bad(line))?;
            let key = PgIndex::of(of)?.indkey.0;
            if is_primary {
                self.not_null(table, &key)?;
            }
            let oid = self.new_oid()?;
            self.out.add(&PgConstraint {
                oid,
                conname: index.relname.clone(),
                connamespace: SYSTEM,
                contype: if is_primary {
                    pg_constraint::CONSTRAINT_PRIMARY
                } else {
                    pg_constraint::CONSTRAINT_UNIQUE
                },
                conenforced: true,
                convalidated: true,
                conrelid: table.oid,
                conindid: index.oid,
                confupdtype: b' ',
                confdeltype: b' ',
                confmatchtype: b' ',
                conislocal: true,
                connoinherit: true,
                conkey: Some(key),
                ..PgConstraint::default()
            })?;
        }
        for row in self.out.rows_mut(PgIndex::CATALOG)? {
            if primary.contains(&row.oid(1)?) {
                *row = PgIndex { indisprimary: true, ..PgIndex::of(row)? }.row();
            }
        }
        Ok(())
    }
}

/// The database the others are copied from, the one of them that never changes, and the one a client enters when it does
/// not say which.
pub const TEMPLATE1_DB: Oid = Oid(1);
/// See `TEMPLATE1_DB`.
pub const TEMPLATE0_DB: Oid = Oid(4);
/// See `TEMPLATE1_DB`.
pub const DEFAULT_DB: Oid = Oid(5);
/// `datconnlimit` of a database without a limit of connections.
pub const CONNLIMIT_UNLIMITED: i32 = -1;
/// `datconnlimit` of a database whose removal did not end.
pub const CONNLIMIT_INVALID: i32 = -2;
/// The number of UTF-8, the only encoding of the databases.
pub const ENCODING_UTF8: i32 = 6;
/// The locale of the databases of a new cluster, and the version of its order.
const LOCALE: &str = "C.UTF-8";
const LOCALE_VERSION: &str = "1";

/// The databases of a new cluster.
fn databases() -> SqlResult<[PgDatabase; 3]> {
    let owner = BOOTSTRAP_SUPERUSER;
    let item = |grantee, bits| AclItem { grantee, grantor: owner, bits };
    // Everyone can enter those the others are copied from, and make nothing in them.
    let closed = Acl(vec![item(PUBLIC, ACL_CONNECT), item(owner, ALL_DATABASE)]).to_datum()?;
    let database = PgDatabase {
        datdba: owner,
        encoding: ENCODING_UTF8,
        datlocprovider: pg_collation::COLLPROVIDER_BUILTIN,
        datallowconn: true,
        datconnlimit: CONNLIMIT_UNLIMITED,
        datfrozenxid: FIRST_NORMAL_XID,
        datminmxid: FIRST_MULTI_XACT,
        dattablespace: DEFAULT_TABLESPACE,
        datcollate: LOCALE.to_owned(),
        datctype: LOCALE.to_owned(),
        datlocale: Some(LOCALE.to_owned()),
        datcollversion: Some(LOCALE_VERSION.to_owned()),
        ..PgDatabase::default()
    };
    let template = PgDatabase { datistemplate: true, datacl: Some(closed), ..database.clone() };
    Ok([
        PgDatabase { oid: TEMPLATE1_DB, datname: "template1".to_owned(), ..template.clone() },
        PgDatabase {
            oid: TEMPLATE0_DB,
            datname: "template0".to_owned(),
            datallowconn: false,
            datcollversion: None,
            ..template
        },
        PgDatabase { oid: DEFAULT_DB, datname: names::PRODUCT_LOWER.to_owned(), ..database },
    ])
}

const SYSTEM: Oid = known::PG_CATALOG_NAMESPACE;
const TOAST: Oid = known::PG_TOAST_NAMESPACE;
/// The columns of a table for large values.
pub const TOAST_COLUMNS: [(&str, Oid); 3] = [
    ("chunk_id", pg_type::OIDOID),
    ("chunk_seq", pg_type::INT4OID),
    ("chunk_data", pg_type::BYTEAOID),
];

/// The type of the rows of a relation and the type of its arrays. The name of the second is that of the first with `_`.
fn row_types(
    name: &str,
    namespace: Oid,
    relation: Oid,
    owner: Oid,
    oid: Oid,
    array: Oid,
) -> [PgType; 2] {
    let row = PgType {
        oid,
        typname: name.to_owned(),
        typrelid: relation,
        typarray: array,
        typowner: owner,
        typnamespace: namespace,
        ..composite_type()
    };
    let array = PgType {
        oid: array,
        typname: format!("_{name}"),
        typelem: oid,
        typowner: owner,
        typnamespace: namespace,
        ..array_type()
    };
    [row, array]
}

/// What every composite type has.
pub fn composite_type() -> PgType {
    PgType {
        typlen: -1,
        typtype: pg_type::TYPTYPE_COMPOSITE,
        typcategory: pg_type::TYPCATEGORY_COMPOSITE,
        typisdefined: true,
        typdelim: b',',
        typinput: functions::F_RECORD_IN,
        typoutput: functions::F_RECORD_OUT,
        typreceive: functions::F_RECORD_RECV,
        typsend: functions::F_RECORD_SEND,
        typalign: b'd',
        typstorage: b'x',
        typtypmod: -1,
        ..PgType::default()
    }
}

/// What every type of arrays has.
pub fn array_type() -> PgType {
    PgType {
        typtype: pg_type::TYPTYPE_BASE,
        typcategory: pg_type::TYPCATEGORY_ARRAY,
        typsubscript: functions::F_ARRAY_SUBSCRIPT_HANDLER,
        typinput: functions::F_ARRAY_IN,
        typoutput: functions::F_ARRAY_OUT,
        typreceive: functions::F_ARRAY_RECV,
        typsend: functions::F_ARRAY_SEND,
        typanalyze: functions::F_ARRAY_TYPANALYZE,
        ..composite_type()
    }
}

#[cfg(test)]
mod tests;
