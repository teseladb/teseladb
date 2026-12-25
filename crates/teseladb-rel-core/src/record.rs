//! The values of the composite types, and the descriptions of the `record` types of a session.
//!
//! A row as a value is `columns(u32) · type(u32) · modifier(i32) · version(u64) · bitmap of values present · values`. The
//! values start at a multiple of 8 and each one is written as an element of an array is. A `record` without a name has the
//! number of its description in the session as its modifier. One of a named type has the version of the last column it was
//! made with, and whoever takes it apart looks whether its layout is still that one.
//!
//! Translated from `heap_datum_check` of access/common/heaptuple.c of the reference (see NOTICE), and from its design in
//! catalog/README.attver.md.

use std::rc::Rc;

use crate::HashMap;
use crate::bytes::{ByteReader, pad};
use crate::datum::{Datum, Oid};
use crate::error::{Severity, SqlError, SqlResult};
use crate::ids::pg_type;
use crate::relation::ElementLayout;
use crate::result_type::type_name;
use crate::row::{Attribute, Row, TupleDesc};
use crate::session::Session;
use crate::states;

/// A row taken apart.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Its type: a composite one or `record`.
    pub type_oid: Oid,
    /// The number of its description when it is a `record`, -1 without one.
    pub type_mod: i32,
    /// The version of the layout of its columns; 0 for a `record`.
    pub version: u64,
    /// Its values.
    pub row: Row,
}

impl Record {
    /// A row with these columns.
    pub fn new(desc: &TupleDesc, row: Row) -> Record {
        let is_named = desc.type_oid.is_valid() && desc.type_oid != pg_type::RECORDOID;
        Record {
            type_oid: if is_named { desc.type_oid } else { pg_type::RECORDOID },
            type_mod: desc.type_mod,
            version: if is_named { desc.version(row.0.len()) } else { 0 },
            row,
        }
    }

    /// The row as a value. `layouts` has the layout of each column.
    pub fn to_datum(&self, layouts: &[ElementLayout]) -> SqlResult<Datum> {
        let values = &self.row.0;
        if values.len() != layouts.len() {
            return Err(SqlError::internal("a row has another number of columns than its type"));
        }
        let mut out = Vec::with_capacity(24 + values.len() * 8);
        out.extend_from_slice(&(values.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.type_oid.0.to_le_bytes());
        out.extend_from_slice(&self.type_mod.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        let bitmap = out.len();
        out.resize(bitmap + values.len().div_ceil(8), 0);
        for (i, _) in values.iter().enumerate().filter(|(_, v)| v.is_some()) {
            out[bitmap + i / 8] |= 1 << (i % 8);
        }
        pad(&mut out, 8);
        for (value, layout) in values.iter().zip(layouts) {
            if let Some(value) = value {
                layout.write(value, &mut out)?;
            }
        }
        Ok(Datum::from(out))
    }

    /// The number of columns, the type and the modifier of a row, which say how to take it apart.
    pub fn header(value: &Datum) -> SqlResult<(usize, Oid, i32)> {
        let mut r = ByteReader::new(value.as_bytes()?);
        Ok((r.u32()? as usize, Oid(r.u32()?), r.i32()?))
    }

    /// The version of the layout a row was made with.
    pub fn version(value: &Datum) -> SqlResult<u64> {
        let mut r = ByteReader::new(value.as_bytes()?);
        r.take(12)?;
        r.u64()
    }

    /// Takes a row apart. A type can have more columns than a row written before they came: those are null.
    pub fn from_datum(value: &Datum, layouts: &[ElementLayout]) -> SqlResult<Record> {
        let mut r = ByteReader::new(value.as_bytes()?);
        let (columns, type_oid, type_mod) = (r.u32()? as usize, Oid(r.u32()?), r.i32()?);
        let version = r.u64()?;
        if columns > layouts.len() {
            return Err(SqlError::new(
                states::DATA_CORRUPTED,
                "a row has more columns than its type",
            ));
        }
        let bitmap = r.take(columns.div_ceil(8))?;
        r.align(8);
        let mut values = Vec::with_capacity(layouts.len());
        for (i, layout) in layouts[..columns].iter().enumerate() {
            let present = bitmap[i / 8] & (1 << (i % 8)) != 0;
            values.push(if present { Some(layout.read(&mut r)?) } else { None });
        }
        values.resize(layouts.len(), None);
        Ok(Record { type_oid, type_mod, version, row: Row(values) })
    }
}

/// How many numbers a session that works for another one has for its own `record` types.
const BLOCK: i32 = 1 << 16;

/// The descriptions of the `record` types of the session, in the order it knew of them, and the place of each number. The
/// sessions of a parallel plan give numbers of different blocks, so that a value is read the same in all of them.
#[derive(Default)]
struct RecordTypes {
    known: Vec<Rc<TupleDesc>>,
    places: HashMap<i32, usize>,
    next: i32,
    blocks: i32,
}

impl RecordTypes {
    fn add(&mut self, desc: Rc<TupleDesc>) {
        self.places.insert(desc.type_mod, self.known.len());
        self.known.push(desc);
    }

    fn get(&self, number: i32) -> Option<&Rc<TupleDesc>> {
        self.places.get(&number).and_then(|place| self.known.get(*place))
    }
}

/// The first number of the `record` types of a session that is going to work for this one.
pub fn reserve_numbers(s: &mut Session) -> i32 {
    let types = s.slot::<RecordTypes>();
    types.blocks = types.blocks % (i32::MAX / BLOCK - 1) + 1;
    types.blocks * BLOCK
}

/// Leaves the session with the `record` types of the one it is going to work for, and gives those it makes the numbers from
/// `first`.
pub fn begin(s: &mut Session, first: i32, known: Vec<TupleDesc>) {
    *s.slot::<RecordTypes>() = RecordTypes { next: first, ..RecordTypes::default() };
    known.into_iter().for_each(|desc| learn(s, desc));
}

/// The `record` types the session knows of, without the first ones.
pub fn known_after(s: &mut Session, first: usize) -> Vec<Rc<TupleDesc>> {
    s.slot::<RecordTypes>().known.get(first..).unwrap_or_default().to_vec()
}

/// Takes the description of a `record` type that another session gave its number.
pub fn learn(s: &mut Session, desc: TupleDesc) {
    let types = s.slot::<RecordTypes>();
    if types.get(desc.type_mod).is_none_or(|known| !same_columns(known, &desc)) {
        types.add(Rc::new(desc));
    }
}

/// The layouts of the columns of a description. A dropped column has the one its values had, or that of an integer when
/// nobody knows it, as it is always null.
pub fn layouts(s: &mut Session, desc: &TupleDesc) -> SqlResult<Vec<ElementLayout>> {
    desc.attributes
        .iter()
        .map(|a| match a.kept {
            Some(layout) if a.dropped => Ok(layout),
            _ if a.dropped => Ok(s.type_info(pg_type::INT4OID)?.layout),
            _ => Ok(s.type_info(a.type_oid)?.layout),
        })
        .collect()
}

fn same_columns(a: &TupleDesc, b: &TupleDesc) -> bool {
    let key = |a: &Attribute| (a.type_oid, a.type_mod, a.collation, a.dropped);
    a.len() == b.len()
        && a.attributes.iter().zip(&b.attributes).all(|(a, b)| a.name == b.name && key(a) == key(b))
}

/// Gives a description without a named type its number in the session, so that a `record` can be read later.
pub fn bless(s: &mut Session, desc: &TupleDesc) -> Rc<TupleDesc> {
    if desc.type_oid.is_valid() && desc.type_oid != pg_type::RECORDOID {
        return Rc::new(desc.clone());
    }
    let types = s.slot::<RecordTypes>();
    if let Some(known) = types.known.iter().find(|t| same_columns(t, desc)) {
        return known.clone();
    }
    let desc =
        Rc::new(TupleDesc { type_oid: pg_type::RECORDOID, type_mod: types.next, ..desc.clone() });
    types.next += 1;
    types.add(desc.clone());
    desc
}

/// The columns of a composite type, of a domain over one or of a `record` of the session.
pub fn row_type(s: &mut Session, type_oid: Oid, type_mod: i32) -> SqlResult<Rc<TupleDesc>> {
    if type_oid == pg_type::RECORDOID {
        return s.slot::<RecordTypes>().get(type_mod).cloned().ok_or_else(|| {
            SqlError::new(states::WRONG_OBJECT_TYPE, "record type has not been registered")
        });
    }
    let info = s.type_info(type_oid)?;
    if info.kind == pg_type::TYPTYPE_DOMAIN {
        return row_type(s, info.base, type_mod);
    }
    if !info.relation.is_valid() {
        let name = info.row.str(pg_type::TYPNAME)?;
        return Err(SqlError::new(
            states::WRONG_OBJECT_TYPE,
            format!("type {name} is not composite"),
        ));
    }
    let desc = s.relation(info.relation)?.desc.clone();
    if desc.type_oid == type_oid {
        return Ok(desc);
    }
    Ok(Rc::new(TupleDesc { type_oid, type_mod: -1, ..(*desc).clone() }))
}

/// A row as a value of the type its description names.
pub fn form(s: &mut Session, desc: &TupleDesc, row: Row) -> SqlResult<Datum> {
    let layouts = layouts(s, desc)?;
    Record::new(desc, row).to_datum(&layouts)
}

/// Fails when a row of a type, made with some columns at a version, cannot be taken apart with a description of the type
/// (`heap_datum_check`). `composite_type_mismatch` can make it a warning, or nothing.
pub fn check_version(
    s: &mut Session,
    desc: &TupleDesc,
    columns: usize,
    version: u64,
) -> SqlResult<()> {
    // A description with fewer columns than the row is older than it.
    let now = desc.version(columns.min(desc.len()));
    if columns == 0 || (now == version && columns <= desc.len()) {
        return Ok(());
    }
    let setting = s.guc.get("composite_type_mismatch").unwrap_or("error");
    let warns = setting.eq_ignore_ascii_case("warn");
    if setting.eq_ignore_ascii_case("disabled") {
        return Ok(());
    }
    let state = states::DATUM_VERSION_MISMATCH;
    let (name, oid) = (type_name(s, desc.type_oid), desc.type_oid.0);
    let half = |v: u64| format!("{:X}/{:X}", v >> 32, v & 0xffff_ffff);
    let text = format!(
        "tuple descriptor for type {name} (OID {oid}), version {} is incompatible with tuple type {name} (OID {oid}), \
         version {}",
        half(now),
        half(version)
    );
    s.env().notice(SqlError { severity: Severity::Log, ..SqlError::new(state, text) });
    let text = if version < now {
        "row type of datum tuple was altered after the datum's creation"
    } else {
        "using outdated tuple descriptor when deforming row type"
    };
    let error = SqlError::new(state, text).hint("See server log for additional details.");
    if !warns {
        return Err(error);
    }
    s.env().notice(SqlError { severity: Severity::Warning, ..error });
    Ok(())
}

/// The values of a row that is a value, for a description of its type that may not be the one of now.
pub fn deform_as(s: &mut Session, value: &Datum, desc: &TupleDesc) -> SqlResult<Row> {
    let (columns, type_oid, _) = Record::header(value)?;
    if type_oid != pg_type::RECORDOID {
        check_version(s, desc, columns, Record::version(value)?)?;
    }
    let layouts = layouts(s, desc)?;
    let mut row = Record::from_datum(value, &layouts)?.row;
    for (value, _) in row.0.iter_mut().zip(&desc.attributes).filter(|(_, a)| a.dropped) {
        *value = None;
    }
    Ok(row)
}

/// The columns and the values of a row that is a value.
pub fn deform(s: &mut Session, value: &Datum) -> SqlResult<(Rc<TupleDesc>, Row)> {
    let (_, type_oid, type_mod) = Record::header(value)?;
    let desc = row_type(s, type_oid, type_mod)?;
    let row = deform_as(s, value, &desc)?;
    Ok((desc, row))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(oid: Oid) -> ElementLayout {
        ElementLayout::builtin(oid).unwrap()
    }

    #[test]
    fn a_row_comes_back_and_the_columns_added_later_are_null() {
        let layouts =
            [layout(pg_type::BOOLOID), layout(pg_type::TEXTOID), layout(pg_type::INT8OID)];
        let row = Row(vec![Some(true.into()), None, Some(7i64.into())]);
        let record = Record { type_oid: Oid(9), type_mod: 3, version: 7 << 40, row };
        let value = record.to_datum(&layouts).unwrap();
        assert_eq!(Record::header(&value).unwrap(), (3, Oid(9), 3));
        assert_eq!(Record::from_datum(&value, &layouts).unwrap(), record);
        let more = [&layouts[..], &[layout(pg_type::INT4OID)]].concat();
        assert_eq!(Record::from_datum(&value, &more).unwrap().row, record.row.with(4, None));
        assert!(Record::from_datum(&value, &layouts[..2]).is_err());
        assert!(record.to_datum(&layouts[..2]).is_err());
        assert!(Record::from_datum(&Datum::bytes([1, 0]), &layouts).is_err());
    }
}
