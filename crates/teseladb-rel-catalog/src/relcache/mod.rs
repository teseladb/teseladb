//! Translated from utils/cache/relcache.c of the reference (see NOTICE).
//!
//! Makes a `Relation` from its rows in the catalogs.

mod lists;

use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_attribute as att, pg_class, pg_index, pg_type};
use teseladb_rel_core::relation::{ElementLayout, IndexInfo, Relation, TypeInfo};
use teseladb_rel_core::{Attribute, Datum, HashMap, Oid, Row, SqlError, SqlResult, TupleDesc};

use crate::bootstrap::Initial;
use crate::forms::{Form, PgAttribute, PgIndex, PgType};

pub use lists::*;

/// A column. `missing` reads the value its old rows have, which is in an array of the type of the column.
pub fn attribute(
    row: &Row,
    missing: impl FnOnce(Oid, &Datum) -> SqlResult<Option<Datum>>,
) -> SqlResult<Attribute> {
    let a = PgAttribute::of(row)?;
    Ok(Attribute {
        dimensions: a.attndims,
        not_null: a.attnotnull,
        dropped: a.attisdropped,
        has_default: a.atthasdef,
        generated: a.attgenerated,
        identity: a.attidentity,
        missing: match &a.attmissingval {
            Some(value) if a.atthasmissing => missing(a.atttypid, value)?,
            _ => None,
        },
        version: version(a.attoptions.as_deref().unwrap_or_default())?,
        kept: a
            .attisdropped
            .then(|| ElementLayout::of(Oid::INVALID, a.attlen, a.attbyval, a.attalign)),
        ..Attribute::new(&a.attname, a.atttypid, a.atttypmod, a.attcollation)
    })
}

/// The option of a column with the version of its layout (`ATTRIBUTE_VERSION_ATTOPTION`).
const VERSION: &str = "pg_attver=";

/// The version of a column, from its options; 0 without one (`attoptions_get_version`).
fn version(options: &[String]) -> SqlResult<u64> {
    let Some(text) = options.iter().find_map(|o| o.strip_prefix(VERSION)) else { return Ok(0) };
    let is_number = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    text.parse()
        .ok()
        .filter(|_| is_number)
        .ok_or_else(|| SqlError::internal(format!("could not parse attribute version \"{text}\"")))
}

/// The only element of an array of a layout.
pub fn single_element(value: &Datum, layout: ElementLayout) -> SqlResult<Option<Datum>> {
    Ok(Array::from_datum(value, layout)?.values.into_iter().next().flatten())
}

/// What an index has besides.
pub fn index_info(row: Rc<Row>, method: Oid) -> SqlResult<IndexInfo> {
    let i = PgIndex::of(&row)?;
    Ok(IndexInfo {
        columns: i.indkey.0,
        key_columns: usize::try_from(i.indnkeyatts).unwrap_or(0),
        method,
        classes: i.indclass.0,
        collations: i.indcollation.0,
        options: i.indoption.0,
        unique: i.indisunique,
        primary: i.indisprimary,
        row,
    })
}

/// A relation. `own` is its row in `pg_index` if it is an index and `indexes` are the rows of the indexes it has.
pub fn relation(
    class: Rc<Row>,
    attributes: Vec<Attribute>,
    own: Option<Rc<Row>>,
    indexes: &[Rc<Row>],
    version: u64,
    changes: u64,
) -> SqlResult<Relation> {
    let method = class.oid(pg_class::RELAM)?;
    let table = own.as_ref().map_or(Ok(Oid::INVALID), |r| r.oid(pg_index::INDRELID))?;
    let partitioned = class.char(pg_class::RELKIND)? == pg_class::RELKIND_PARTITIONED_TABLE;
    let (mut live, mut primary_key) = (Vec::new(), Vec::new());
    for row in indexes {
        let index = PgIndex::of(row)?;
        // An index that is being dropped is no longer of the table.
        if !index.indislive {
            continue;
        }
        live.push(index.indexrelid);
        // The key of a partitioned table counts while its partitions still lack theirs.
        if index.indisprimary && (index.indisvalid || partitioned) {
            primary_key = index.indkey.0;
            primary_key.truncate(usize::try_from(index.indnkeyatts).unwrap_or(0));
        }
    }
    live.sort_unstable();
    Ok(Relation {
        oid: class.oid(pg_class::OID)?,
        name: class.str(pg_class::RELNAME)?.to_owned(),
        namespace: class.oid(pg_class::RELNAMESPACE)?,
        kind: class.char(pg_class::RELKIND)?,
        persistence: class.char(pg_class::RELPERSISTENCE)?,
        desc: Rc::new(TupleDesc {
            attributes,
            type_oid: class.oid(pg_class::RELTYPE)?,
            type_mod: -1,
        }),
        indexes: live,
        index: own.map(|row| index_info(row, method).map(Rc::new)).transpose()?,
        table,
        primary_key,
        version,
        changes,
        row: class,
    })
}

/// A type.
pub fn type_info(row: Rc<Row>) -> SqlResult<TypeInfo> {
    let t = PgType::of(&row)?;
    Ok(TypeInfo {
        oid: t.oid,
        layout: ElementLayout::of(t.oid, t.typlen, t.typbyval, t.typalign),
        kind: t.typtype,
        element: t.typelem,
        array: t.typarray,
        base: t.typbasetype,
        relation: t.typrelid,
        io: [t.typinput, t.typoutput, t.typreceive, t.typsend],
        collation: t.typcollation,
        row,
    })
}

/// The catalogs and their indexes as the cluster starts with them. They are read with these, so that opening a relation
/// does not need another one open.
pub fn nailed(initial: &Initial) -> SqlResult<HashMap<Oid, Rc<Relation>>> {
    let mut attributes: HashMap<Oid, Vec<(i16, Attribute)>> = HashMap::default();
    for row in initial.rows(att::ATTRIBUTE_RELATION_ID) {
        let number = row.need(att::ATTNUM)?.as_i16()?;
        if number > 0 {
            let of = attributes.entry(row.oid(att::ATTRELID)?).or_default();
            of.push((number, attribute(row, |_, _| Ok(None))?));
        }
    }
    let (mut own, mut of): (HashMap<Oid, Rc<Row>>, HashMap<Oid, Vec<Rc<Row>>>) = Default::default();
    for row in initial.rows(pg_index::INDEX_RELATION_ID) {
        let row = Rc::new(row.clone());
        own.insert(row.oid(pg_index::INDEXRELID)?, row.clone());
        of.entry(row.oid(pg_index::INDRELID)?).or_default().push(row);
    }
    let mut out = HashMap::default();
    for row in initial.rows(pg_class::RELATION_RELATION_ID) {
        let oid = row.oid(pg_class::OID)?;
        let mut columns = attributes.remove(&oid).unwrap_or_default();
        columns.sort_by_key(|(number, _)| *number);
        let columns = columns.into_iter().map(|(_, a)| a).collect();
        let indexes = of.remove(&oid).unwrap_or_default();
        let rel = relation(Rc::new(row.clone()), columns, own.remove(&oid), &indexes, 0, 0)?;
        out.insert(oid, Rc::new(rel));
    }
    Ok(out)
}

/// The function that says whether two values of a type of the columns of the catalogs are equal.
pub(crate) fn equality(type_oid: Oid) -> Oid {
    use teseladb_rel_core::functions as f;
    match type_oid {
        pg_type::BOOLOID => f::F_BOOLEQ,
        pg_type::CHAROID => f::F_CHAREQ,
        pg_type::NAMEOID | pg_type::CSTRINGOID => f::F_NAMEEQ,
        pg_type::INT2OID => f::F_INT2EQ,
        pg_type::INT4OID => f::F_INT4EQ,
        pg_type::INT8OID => f::F_INT8EQ,
        pg_type::TEXTOID => f::F_TEXTEQ,
        pg_type::OIDVECTOROID => f::F_OIDVECTOREQ,
        _ => f::F_OIDEQ,
    }
}

#[cfg(test)]
mod tests;
