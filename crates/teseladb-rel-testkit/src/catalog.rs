//! The catalogs of the session in memory: rows in the order they came, read without an index.

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_attribute as att, pg_class, pg_index, pg_type};
use teseladb_rel_core::relation::{ElementLayout, IndexInfo, Relation, TypeInfo};
use teseladb_rel_core::session::oid_vector;
use teseladb_rel_core::{
    Attribute, CacheId, Catalog, Datum, HashMap, Oid, Row, Session, SqlError, SqlResult, TupleDesc,
};

use crate::Memory;

#[derive(Default)]
struct Cache {
    version: u64,
    /// The rows of a cache by the text of their keys.
    rows: HashMap<CacheId, HashMap<String, Rc<Row>>>,
}

pub(crate) struct MemoryCatalog {
    memory: Rc<Memory>,
    cache: RefCell<Cache>,
}

fn key_text<'a>(keys: impl Iterator<Item = Option<&'a Datum>>) -> String {
    keys.map(|k| format!("{k:?},")).collect()
}

/// The version of a column, which is one of its options.
fn version_of(column: &Row) -> SqlResult<u64> {
    let Some(options) = column.get(att::ATTOPTIONS) else { return Ok(0) };
    let text = ElementLayout::of(pg_type::TEXTOID, -1, false, b'i');
    let options = Array::from_datum(options, text)?.values;
    let version = |o: &Datum| o.as_str().ok()?.strip_prefix("pg_attver=")?.parse().ok();
    Ok(options.iter().flatten().find_map(version).unwrap_or_default())
}

impl MemoryCatalog {
    pub fn new(memory: Rc<Memory>) -> Self {
        MemoryCatalog { memory, cache: RefCell::default() }
    }

    fn find(&self, catalog: Oid, filter: &[(i16, Datum)]) -> Vec<Rc<Row>> {
        let matches = |row: &Row| filter.iter().all(|(at, value)| row.get(*at) == Some(value));
        self.memory.rows(catalog).into_iter().filter(|r| matches(r)).map(Rc::new).collect()
    }

    fn int2_vector(row: &Row, at: i16) -> SqlResult<Vec<i16>> {
        let layout = ElementLayout::builtin(pg_type::INT2OID)
            .ok_or_else(|| SqlError::internal("no layout"))?;
        Array::from_datum(row.need(at)?, layout)?
            .values
            .iter()
            .flatten()
            .map(Datum::as_i16)
            .collect()
    }

    fn index_info(row: Rc<Row>, method: Oid) -> SqlResult<IndexInfo> {
        Ok(IndexInfo {
            columns: Self::int2_vector(&row, pg_index::INDKEY)?,
            key_columns: row.need(pg_index::INDNKEYATTS)?.as_i16()? as usize,
            method,
            classes: oid_vector(row.need(pg_index::INDCLASS)?.as_bytes()?)?,
            collations: oid_vector(row.need(pg_index::INDCOLLATION)?.as_bytes()?)?,
            options: Self::int2_vector(&row, pg_index::INDOPTION)?,
            unique: row.bool(pg_index::INDISUNIQUE)?,
            primary: row.bool(pg_index::INDISPRIMARY)?,
            row,
        })
    }
}

/// The columns of the primary key of a catalog, its first unique index.
fn catalog_key(memory: &Memory, catalog: Oid) -> SqlResult<Vec<i16>> {
    let indexes = memory.rows(pg_index::INDEX_RELATION_ID);
    let mut unique = indexes.iter().filter(|r| {
        r.oid(pg_index::INDRELID) == Ok(catalog) && r.bool(pg_index::INDISUNIQUE) == Ok(true)
    });
    let first = unique
        .next()
        .ok_or_else(|| SqlError::internal(format!("{catalog} is not a catalog with a key")))?;
    MemoryCatalog::int2_vector(first, pg_index::INDKEY)
}

fn same_key(key: &[i16], a: &Row, b: &Row) -> bool {
    key.iter().all(|c| a.get(*c) == b.get(*c))
}

impl Catalog for MemoryCatalog {
    fn lookup(
        &self,
        _: &mut Session,
        cache: CacheId,
        keys: &[Datum],
    ) -> SqlResult<Option<Rc<Row>>> {
        let version = self.memory.data.borrow().version;
        let mut state = self.cache.borrow_mut();
        if state.version != version {
            *state = Cache { version, rows: HashMap::default() };
        }
        let rows = state.rows.entry(cache).or_insert_with(|| {
            let (catalog, _, columns) = cache.info();
            let key = |row: &Row| key_text(columns.iter().map(|c| row.get(*c)));
            self.memory.rows(catalog).into_iter().map(|r| (key(&r), Rc::new(r))).collect()
        });
        Ok(rows.get(&key_text(keys.iter().map(Some))).cloned())
    }

    fn list(&self, _: &mut Session, cache: CacheId, keys: &[Datum]) -> SqlResult<Vec<Rc<Row>>> {
        let (catalog, _, columns) = cache.info();
        let filter: Vec<_> = columns.iter().copied().zip(keys.iter().cloned()).collect();
        let mut rows = self.find(catalog, &filter);
        rows.sort_by(|a, b| {
            let order = |c: &i16| crate::store::compare_opt(a.get(*c), b.get(*c));
            columns.iter().map(order).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
        });
        Ok(rows)
    }

    fn scan(
        &self,
        _: &mut Session,
        catalog: Oid,
        filter: &[(i16, Datum)],
    ) -> SqlResult<Vec<Rc<Row>>> {
        Ok(self.find(catalog, filter))
    }

    fn insert(&self, _: &mut Session, catalog: Oid, row: Row) -> SqlResult<()> {
        self.memory.push(catalog, row);
        Ok(())
    }

    fn update(&self, _: &mut Session, catalog: Oid, row: Row) -> SqlResult<()> {
        let key = catalog_key(&self.memory, catalog)?;
        match self.memory.change(catalog, |old| same_key(&key, old, &row).then(|| row.clone())) {
            0 => Err(SqlError::internal(format!("there is no such row in the catalog {catalog}"))),
            _ => Ok(()),
        }
    }

    fn delete(&self, _: &mut Session, catalog: Oid, row: &Row) -> SqlResult<()> {
        let key = catalog_key(&self.memory, catalog)?;
        let mut data = self.memory.data.borrow_mut();
        data.version += 1;
        if let Some(rows) = data.tables.get_mut(&catalog) {
            Rc::make_mut(rows).retain(|_, old| !same_key(&key, old, row));
        }
        Ok(())
    }

    fn relation(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<Relation>>> {
        let Some(row) = self.lookup(s, CacheId::Reloid, &[oid.into()])? else { return Ok(None) };
        let mut attributes = Vec::new();
        for a in self.list(s, CacheId::Attnum, &[oid.into()])? {
            if a.need(att::ATTNUM)?.as_i16()? < 1 {
                continue;
            }
            attributes.push(Attribute {
                dimensions: a.need(att::ATTNDIMS)?.as_i16()?,
                not_null: a.bool(att::ATTNOTNULL)?,
                dropped: a.bool(att::ATTISDROPPED)?,
                has_default: a.bool(att::ATTHASDEF)?,
                generated: a.char(att::ATTGENERATED)?,
                identity: a.char(att::ATTIDENTITY)?,
                version: version_of(&a)?,
                ..Attribute::new(
                    a.str(att::ATTNAME)?,
                    a.oid(att::ATTTYPID)?,
                    a.need(att::ATTTYPMOD)?.as_i32()?,
                    a.oid(att::ATTCOLLATION)?,
                )
            });
        }
        let index = match self.lookup(s, CacheId::Indexrelid, &[oid.into()])? {
            Some(index) => Some(Rc::new(Self::index_info(index, row.oid(pg_class::RELAM)?)?)),
            None => None,
        };
        let (mut indexes, mut primary_key) = (Vec::new(), Vec::new());
        for index in self.find(pg_index::INDEX_RELATION_ID, &[(pg_index::INDRELID, oid.into())]) {
            indexes.push(index.oid(pg_index::INDEXRELID)?);
            if index.bool(pg_index::INDISPRIMARY)? {
                primary_key = Self::int2_vector(&index, pg_index::INDKEY)?;
            }
        }
        Ok(Some(Rc::new(Relation {
            oid,
            name: row.str(pg_class::RELNAME)?.to_owned(),
            namespace: row.oid(pg_class::RELNAMESPACE)?,
            kind: row.char(pg_class::RELKIND)?,
            persistence: row.char(pg_class::RELPERSISTENCE)?,
            desc: Rc::new(TupleDesc {
                attributes,
                type_oid: row.oid(pg_class::RELTYPE)?,
                type_mod: -1,
            }),
            indexes,
            table: index.as_ref().map_or(Ok(Oid::INVALID), |i| i.row.oid(pg_index::INDRELID))?,
            index,
            primary_key,
            version: self.memory.data.borrow().version,
            changes: self.memory.writes.borrow().get(&oid).copied().unwrap_or_default(),
            row,
        })))
    }

    fn type_info(&self, s: &mut Session, oid: Oid) -> SqlResult<Option<Rc<TypeInfo>>> {
        let Some(row) = self.lookup(s, CacheId::Typeoid, &[oid.into()])? else { return Ok(None) };
        let length = row.need(pg_type::TYPLEN)?.as_i16()?;
        let base = row.oid(pg_type::TYPBASETYPE)?;
        // The values of a domain are those of the type under it.
        let layout = if row.char(pg_type::TYPTYPE)? == pg_type::TYPTYPE_DOMAIN {
            s.type_info(base)?.layout
        } else {
            ElementLayout::of(
                oid,
                length,
                row.bool(pg_type::TYPBYVAL)?,
                row.char(pg_type::TYPALIGN)?,
            )
        };
        Ok(Some(Rc::new(TypeInfo {
            oid,
            layout,
            kind: row.char(pg_type::TYPTYPE)?,
            element: row.oid(pg_type::TYPELEM)?,
            array: row.oid(pg_type::TYPARRAY)?,
            base,
            relation: row.oid(pg_type::TYPRELID)?,
            io: [
                row.oid(pg_type::TYPINPUT)?,
                row.oid(pg_type::TYPOUTPUT)?,
                row.oid(pg_type::TYPRECEIVE)?,
                row.oid(pg_type::TYPSEND)?,
            ],
            collation: row.oid(pg_type::TYPCOLLATION)?,
            row,
        })))
    }

    fn new_oid(&self, _: &mut Session, _: Oid) -> SqlResult<Oid> {
        Ok(self.memory.new_oid())
    }

    fn version(&self, _: &mut Session) -> u64 {
        self.memory.data.borrow().version
    }
}
