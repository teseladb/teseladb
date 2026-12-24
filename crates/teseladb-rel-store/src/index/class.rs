//! The classes of operators of an index whose method works by calling their support functions: GIN, GiST, SP-GiST and
//! BRIN.

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{pg_amproc, pg_attribute, pg_opclass, pg_type};
use teseladb_rel_core::index_support::{self, Extra, OpclassOptions, PLACEHOLDER};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Session, SqlError, SqlResult};

use crate::row::{Column, RowFormat};
use crate::table::Method;

/// `DEFAULT_COLLATION_OID`: the one a support function gets when the column has none.
const DEFAULT_COLLATION: Oid = Oid(100);
/// The most support functions a class has.
const FUNCTIONS: usize = 16;

/// A column of an index with its class.
#[derive(Clone, Debug)]
pub struct ClassColumn {
    /// Its place in the index, from 1.
    pub number: usize,
    /// The type of the class.
    pub input: Oid,
    /// The type of the values of the table.
    pub value_type: Oid,
    /// The type the index stores.
    pub stored: Oid,
    /// The layout of what the index stores.
    pub layout: ElementLayout,
    /// The collation of the support functions.
    pub collation: Oid,
    /// The options of the class.
    pub options: Extra,
    /// The family of the class.
    pub family: Oid,
    index: std::rc::Rc<str>,
    functions: [Option<Oid>; FUNCTIONS],
}

/// The support function with the options of the class, by method.
fn options_function(method: Method) -> usize {
    match method {
        Method::Gin => 7,
        Method::Gist => 10,
        Method::Spgist => 7,
        Method::Brin => 5,
        Method::Btree | Method::Hash | Method::Distance | Method::Search => 0,
    }
}

/// The options written for a column of an index, each a name and its text.
fn given(s: &mut Session, index: Oid, number: usize) -> SqlResult<Vec<(String, String)>> {
    let key = [index.into(), (number as i16).into()];
    let row = s.lookup(CacheId::Attnum, &key)?;
    written(row.as_ref().and_then(|r| r.get(pg_attribute::ATTOPTIONS)))
}

/// The options of an array as the catalogs keep them, each `name=text`.
pub fn written(options: Option<&Datum>) -> SqlResult<Vec<(String, String)>> {
    let Some(options) = options else { return Ok(Vec::new()) };
    let layout = ElementLayout::builtin(pg_type::TEXTOID)
        .ok_or_else(|| SqlError::internal("text has no layout"))?;
    let mut out = Vec::new();
    for option in Array::from_datum(options, layout)?.values.iter().flatten() {
        let (name, value) = option.as_str()?.split_once('=').unwrap_or((option.as_str()?, ""));
        out.push((name.to_owned(), value.to_owned()));
    }
    Ok(out)
}

impl ClassColumn {
    /// The column at a place of an index, from 0. `value_type` is the type of its values.
    pub fn open(
        s: &mut Session,
        rel: &Relation,
        method: Method,
        (at, class): (usize, Oid),
        (value_type, collation): (Oid, Oid),
    ) -> SqlResult<ClassColumn> {
        let row = s.need(CacheId::Claoid, &[class.into()])?;
        let input = row.oid(pg_opclass::OPCINTYPE)?;
        let family = row.oid(pg_opclass::OPCFAMILY)?;
        let mut functions = [None; FUNCTIONS];
        for (number, function) in functions.iter_mut().enumerate().skip(1) {
            let key = [family.into(), input.into(), input.into(), (number as i16).into()];
            let found = s.lookup(CacheId::Amprocnum, &key)?;
            *function = found.map(|r| r.oid(pg_amproc::AMPROC)).transpose()?;
        }
        // The column of the index has the type its class keeps (`opckeytype`).
        let stored = rel.desc.attributes.get(at).map_or(value_type, |a| a.type_oid);
        let mut column = ClassColumn {
            number: at + 1,
            input,
            value_type,
            stored,
            layout: s.type_info(stored)?.layout,
            collation: if collation.is_valid() { collation } else { DEFAULT_COLLATION },
            options: None,
            family,
            index: rel.name.as_str().into(),
            functions,
        };
        let number = options_function(method);
        if column.has(number) {
            let options = OpclassOptions { given: given(s, rel.oid, at + 1)?, made: None };
            column.options = column.call(s, number, &[Some(PLACEHOLDER)], options)?.1.made;
        }
        Ok(column)
    }

    /// Every support function of the class, by its number.
    pub fn functions(&self) -> &[Option<Oid>] {
        &self.functions
    }

    /// A support function of the class.
    pub fn function(&self, number: usize) -> Option<Oid> {
        self.functions.get(number).copied().flatten()
    }

    /// Whether the class has a support function.
    pub fn has(&self, number: usize) -> bool {
        self.function(number).is_some()
    }

    /// Calls a support function: its result and the struct of the call as it left it.
    pub fn call<T: 'static>(
        &self,
        s: &mut Session,
        number: usize,
        args: &[Option<Datum>],
        data: T,
    ) -> SqlResult<(Option<Datum>, T)> {
        let function = self.need(number)?;
        index_support::call(s, function, self.collation, args, &self.options, data)
    }

    /// The same, with the collation of an operator.
    pub fn call_in<T: 'static>(
        &self,
        s: &mut Session,
        number: usize,
        collation: Oid,
        args: &[Option<Datum>],
        data: T,
    ) -> SqlResult<(Option<Datum>, T)> {
        let function = self.need(number)?;
        index_support::call(s, function, collation, args, &self.options, data)
    }

    fn need(&self, number: usize) -> SqlResult<Oid> {
        self.function(number).ok_or_else(|| {
            SqlError::internal(format!(
                "missing support function {number} for attribute {} of index \"{}\"",
                self.number, self.index
            ))
        })
    }

    /// The same, for a function that returns a boolean.
    pub fn ask<T: 'static>(
        &self,
        s: &mut Session,
        number: usize,
        args: &[Option<Datum>],
        data: T,
    ) -> SqlResult<(bool, T)> {
        let (result, data) = self.call(s, number, args, data)?;
        Ok((result.map_or(Ok(false), |r| r.as_bool())?, data))
    }
}

/// The bytes of the values an index stores for some columns.
pub fn format(columns: &[ClassColumn]) -> RowFormat {
    let mut format = RowFormat::new(columns.iter().map(|c| Column::of(c.layout)).collect());
    format.whole = true;
    format
}
