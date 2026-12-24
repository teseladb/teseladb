//! What a function gives back: the class of its result, the columns of its rows and the types a polymorphic one takes in a
//! call. Translated from utils/fmgr/funcapi.c of the reference (see NOTICE).

use std::rc::Rc;

use crate::array::Array;
use crate::catalog_data::ids::{CacheId, pg_proc, pg_range, pg_type as t};
use crate::datum::Oid;
use crate::error::{SqlError, SqlResult};
use crate::functions::{F_ARRAY_SUBSCRIPT_HANDLER, F_FORMAT_TYPE};
use crate::record::{bless, row_type};
use crate::relation::ElementLayout;
use crate::row::{Attribute, Row, TupleDesc};
use crate::session::{Session, oid_vector};
use crate::states;

/// The class of a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultClass {
    /// A value of one column.
    Scalar,
    /// A row whose columns are known.
    Composite,
    /// A domain over such a row.
    CompositeDomain,
    /// A row whose columns only the call says.
    Record,
    /// A pseudo-type that is not a result.
    Other,
}

/// The types of a call, which a polymorphic function needs.
#[derive(Clone, Copy, Debug)]
pub struct CallTypes<'a> {
    /// The type of each argument; 0 when it is not known.
    pub args: &'a [Oid],
    /// The type of the call as an expression.
    pub result: Oid,
    /// The collation its arguments share.
    pub collation: Oid,
}

/// The result of a function.
#[derive(Clone, Debug)]
pub struct ResultType {
    /// Its class.
    pub class: ResultClass,
    /// Its type.
    pub oid: Oid,
    /// Its columns, for the two composite classes.
    pub desc: Option<Rc<TupleDesc>>,
}

/// The arguments a function declares, those it gives back too.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arguments {
    /// Their types.
    pub types: Vec<Oid>,
    /// Their names, empty for an argument without one; `None` when none has a name.
    pub names: Option<Vec<String>>,
    /// Their modes (`PROARGMODE_*`); `None` when all are of input.
    pub modes: Option<Vec<u8>>,
}

/// The name of a type for a message, as `format_type` writes it. The name in the catalog when that function fails.
pub fn type_name(s: &mut Session, oid: Oid) -> String {
    if let Ok(Some(name)) = s.call(F_FORMAT_TYPE, Oid::INVALID, &[Some(oid.into()), None])
        && let Ok(name) = name.as_str()
    {
        return name.to_owned();
    }
    let catalog = s.type_info(oid).ok().and_then(|i| i.row.str(t::TYPNAME).map(String::from).ok());
    catalog.unwrap_or_else(|| "???".to_owned())
}

/// The type a domain is made on, or the type itself.
pub fn base_type(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    let mut oid = oid;
    loop {
        let info = s.type_info(oid)?;
        if info.kind != t::TYPTYPE_DOMAIN {
            return Ok(oid);
        }
        oid = info.base;
    }
}

/// The type of the elements of an array, 0 for any other type.
pub fn element_type(s: &mut Session, oid: Oid) -> SqlResult<Oid> {
    let info = s.type_info(oid)?;
    let handler = info.row.get(t::TYPSUBSCRIPT).map(|h| h.as_oid()).transpose()?;
    Ok(if handler == Some(F_ARRAY_SUBSCRIPT_HANDLER) { info.element } else { Oid::INVALID })
}

/// Whether a type is one of those that stand for the type of an argument.
pub fn is_polymorphic(oid: Oid) -> bool {
    Family::of(oid).is_some()
}

/// The class of a type as a result, and the type under it if it is a domain.
pub fn type_class(s: &mut Session, oid: Oid) -> SqlResult<(ResultClass, Oid)> {
    let info = s.type_info(oid)?;
    Ok(match info.kind {
        t::TYPTYPE_COMPOSITE => (ResultClass::Composite, oid),
        t::TYPTYPE_BASE | t::TYPTYPE_ENUM | t::TYPTYPE_RANGE | t::TYPTYPE_MULTIRANGE => {
            (ResultClass::Scalar, oid)
        }
        t::TYPTYPE_DOMAIN => {
            let base = base_type(s, oid)?;
            let composite = s.type_info(base)?.kind == t::TYPTYPE_COMPOSITE;
            let class = if composite { ResultClass::CompositeDomain } else { ResultClass::Scalar };
            (class, base)
        }
        _ if oid == t::RECORDOID => (ResultClass::Record, oid),
        _ if matches!(oid, t::VOIDOID | t::CSTRINGOID) => (ResultClass::Scalar, oid),
        _ => (ResultClass::Other, oid),
    })
}

/// The result of a function. Without a call, what only the call says is a `Record`; a polymorphic result is an error.
/// `expected` are the columns the statement asks for, for a function that gives a `record`.
pub fn result_type(
    s: &mut Session,
    function: Oid,
    call: Option<CallTypes<'_>>,
    expected: Option<&Rc<TupleDesc>>,
) -> SqlResult<ResultType> {
    let row = proc_row(s, function)?;
    let declared = row.oid(pg_proc::PRORETTYPE)?;
    if let Some(desc) = output_columns(s, &row)? {
        let args = oid_vector(row.need(pg_proc::PROARGTYPES)?.as_bytes()?)?;
        let desc = resolve_columns(s, desc, &args, call)?;
        let class = if desc.is_some() { ResultClass::Composite } else { ResultClass::Record };
        let desc = desc.map(|desc| bless(s, &desc));
        return Ok(ResultType { class, oid: declared, desc });
    }
    let mut oid = declared;
    if is_polymorphic(declared) {
        oid = call.map_or(Oid::INVALID, |c| c.result);
        if !oid.is_valid() {
            let (name, of) = (row.str(pg_proc::PRONAME)?.to_owned(), type_name(s, declared));
            return Err(mismatch(format!(
                "could not determine actual result type for function \"{name}\" declared to return type {of}"
            )));
        }
    }
    let (class, base) = type_class(s, oid)?;
    let desc = match class {
        ResultClass::Composite | ResultClass::CompositeDomain => Some(row_type(s, base, -1)?),
        ResultClass::Record if expected.is_some() => {
            return Ok(ResultType { class: ResultClass::Composite, oid, desc: expected.cloned() });
        }
        _ => None,
    };
    Ok(ResultType { class, oid, desc })
}

fn proc_row(s: &mut Session, function: Oid) -> SqlResult<Rc<Row>> {
    s.lookup(CacheId::Procoid, &[function.into()])?
        .ok_or_else(|| SqlError::internal(format!("cache lookup failed for function {function}")))
}

fn mismatch(message: String) -> SqlError {
    SqlError::new(states::DATATYPE_MISMATCH, message)
}

fn array_of(row: &Row, column: i16, element: Oid) -> SqlResult<Option<Array>> {
    let Some(value) = row.get(column) else { return Ok(None) };
    let layout = ElementLayout::builtin(element)
        .ok_or_else(|| SqlError::internal("the layout of a catalog column is missing"))?;
    let array = Array::from_datum(value, layout)?;
    let good = array.lengths.len() <= 1
        && array.element == element
        && array.values.iter().all(Option::is_some);
    if good {
        return Ok(Some(array));
    }
    let (name, of) = match column {
        pg_proc::PROALLARGTYPES => ("proallargtypes", "Oid"),
        pg_proc::PROARGMODES => ("proargmodes", "char"),
        _ => ("proargnames", "text"),
    };
    let text = format!("{name} is not a 1-D {of} array or it contains nulls");
    Err(SqlError::internal(text))
}

/// The arguments of a function, from its row in `pg_proc`.
pub fn arguments(row: &Row) -> SqlResult<Arguments> {
    let types = match array_of(row, pg_proc::PROALLARGTYPES, t::OIDOID)? {
        Some(all) => all.values.iter().flatten().map(|v| v.as_oid()).collect::<SqlResult<_>>()?,
        None => oid_vector(row.need(pg_proc::PROARGTYPES)?.as_bytes()?)?,
    };
    let (names, modes) = names_and_modes(row)?;
    if names.as_ref().is_some_and(|n| n.len() != types.len()) {
        return Err(SqlError::internal(
            "proargnames must have the same number of elements as the function has arguments",
        ));
    }
    if modes.as_ref().is_some_and(|m| m.len() != types.len()) {
        return Err(SqlError::internal(format!(
            "proargmodes is not a 1-D char array of length {} or it contains nulls",
            types.len()
        )));
    }
    Ok(Arguments { types, names, modes })
}

type NamesAndModes = (Option<Vec<String>>, Option<Vec<u8>>);

fn names_and_modes(row: &Row) -> SqlResult<NamesAndModes> {
    let names = array_of(row, pg_proc::PROARGNAMES, t::TEXTOID)?.map(|names| {
        let each = names.values.iter().flatten().map(|v| Ok(v.as_str()?.to_owned()));
        each.collect::<SqlResult<Vec<_>>>()
    });
    let modes = array_of(row, pg_proc::PROARGMODES, t::CHAROID)?.map(|modes| {
        modes.values.iter().flatten().map(|v| v.as_char()).collect::<SqlResult<Vec<_>>>()
    });
    Ok((names.transpose()?, modes.transpose()?))
}

fn is_input(mode: u8) -> bool {
    !matches!(mode, pg_proc::PROARGMODE_OUT | pg_proc::PROARGMODE_TABLE)
}

fn is_output(mode: u8) -> bool {
    !matches!(mode, pg_proc::PROARGMODE_IN | pg_proc::PROARGMODE_VARIADIC)
}

/// The names of the arguments of input of a function; `None` for one without a name.
pub fn input_names(row: &Row) -> SqlResult<Vec<Option<String>>> {
    let (Some(names), modes) = names_and_modes(row)? else { return Ok(Vec::new()) };
    let mode = |i: usize| modes.as_ref().and_then(|m| m.get(i)).copied();
    let named = names.into_iter().enumerate();
    let input = named.filter(|(i, _)| mode(*i).is_none_or(is_input));
    Ok(input.map(|(_, name)| Some(name).filter(|n| !n.is_empty())).collect())
}

/// The name of the only argument a function gives back, if it has one.
pub fn result_name(s: &mut Session, function: Oid) -> SqlResult<Option<String>> {
    let row = proc_row(s, function)?;
    let (Some(names), Some(modes)) = names_and_modes(&row)? else { return Ok(None) };
    let mut found = names.into_iter().zip(modes).filter(|(_, mode)| is_output(*mode));
    Ok(match (found.next(), found.next()) {
        (Some((name, _)), None) if !name.is_empty() => Some(name),
        _ => None,
    })
}

/// The columns of the arguments a function gives back, as declared; `None` when it gives fewer than two and is not a
/// procedure, or does not say them.
pub fn output_columns(s: &mut Session, row: &Row) -> SqlResult<Option<TupleDesc>> {
    if row.oid(pg_proc::PRORETTYPE)? != t::RECORDOID
        || row.get(pg_proc::PROALLARGTYPES).is_none()
        || row.get(pg_proc::PROARGMODES).is_none()
    {
        return Ok(None);
    }
    let Arguments { types, names, modes: Some(modes) } = arguments(row)? else { return Ok(None) };
    let mut columns = Vec::new();
    for (i, oid) in types.iter().enumerate().filter(|(i, _)| is_output(modes[*i])) {
        let name = names.as_ref().map(|n| n[i].as_str()).filter(|n| !n.is_empty());
        let name = name.map_or_else(|| format!("column{}", columns.len() + 1), str::to_owned);
        columns.push(column(s, &name, *oid)?);
    }
    let is_procedure = row.char(pg_proc::PROKIND)? == pg_proc::PROKIND_PROCEDURE;
    if types.is_empty() || columns.len() < 2 && !is_procedure {
        return Ok(None);
    }
    Ok(Some(record(columns)))
}

fn column(s: &mut Session, name: &str, oid: Oid) -> SqlResult<Attribute> {
    Ok(Attribute::new(name, oid, -1, s.type_info(oid)?.collation))
}

fn record(columns: Vec<Attribute>) -> TupleDesc {
    TupleDesc { type_oid: t::RECORDOID, type_mod: -1, ..TupleDesc::new(columns) }
}

/// The columns of the rows of a type, with other names if some are given; a scalar needs one.
pub fn type_columns(s: &mut Session, oid: Oid, aliases: &[&str]) -> SqlResult<TupleDesc> {
    let wrong_number = || mismatch("number of aliases does not match number of columns".into());
    let (class, base) = type_class(s, oid)?;
    match class {
        ResultClass::Composite => {
            let desc = row_type(s, base, -1)?;
            if aliases.is_empty() {
                return Ok((*desc).clone());
            }
            if aliases.len() != desc.len() {
                return Err(wrong_number());
            }
            let renamed = desc.attributes.iter().zip(aliases);
            Ok(record(renamed.map(|(a, n)| Attribute { name: (*n).into(), ..a.clone() }).collect()))
        }
        ResultClass::Scalar => match aliases {
            [] => Err(mismatch("no column alias was provided".into())),
            [name] => Ok(record(vec![column(s, name, oid)?])),
            _ => Err(wrong_number()),
        },
        ResultClass::Record => Err(mismatch(
            "could not determine row description for function returning record".into(),
        )),
        _ => Err(SqlError::internal("function in FROM has unsupported return type")),
    }
}

/// What a polymorphic type stands for, within its family.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Element,
    Array,
    Range,
    Multirange,
}

struct Family;

impl Family {
    /// The kind of a polymorphic type and its family: 0 for `anyelement` and the like, 1 for `anycompatible`.
    fn of(oid: Oid) -> Option<(usize, Kind)> {
        Some(match oid {
            t::ANYELEMENTOID | t::ANYNONARRAYOID | t::ANYENUMOID => (0, Kind::Element),
            t::ANYARRAYOID => (0, Kind::Array),
            t::ANYRANGEOID => (0, Kind::Range),
            t::ANYMULTIRANGEOID => (0, Kind::Multirange),
            t::ANYCOMPATIBLEOID | t::ANYCOMPATIBLENONARRAYOID => (1, Kind::Element),
            t::ANYCOMPATIBLEARRAYOID => (1, Kind::Array),
            t::ANYCOMPATIBLERANGEOID => (1, Kind::Range),
            t::ANYCOMPATIBLEMULTIRANGEOID => (1, Kind::Multirange),
            _ => return None,
        })
    }
}

/// The types found for the kinds of a family, 0 while there is none.
#[derive(Clone, Copy, Default)]
struct Actuals([Oid; 4]);

impl Actuals {
    fn get(&self, kind: Kind) -> Oid {
        self.0[kind as usize]
    }

    /// Finds a kind from the others.
    fn resolve(&mut self, s: &mut Session, kind: Kind) -> SqlResult<()> {
        if !self.get(kind).is_valid() {
            self.0[kind as usize] = match kind {
                Kind::Element => self.element(s)?,
                Kind::Array => self.array(s)?,
                Kind::Range => self.range(s)?,
                Kind::Multirange => self.multirange(s)?,
            };
        }
        Ok(())
    }

    fn element(&self, s: &mut Session) -> SqlResult<Oid> {
        let (array, range) = (self.get(Kind::Array), self.get(Kind::Range));
        if array.is_valid() {
            let base = base_type(s, array)?;
            let element = element_type(s, base)?;
            return wanted(s, element, base, "anyarray is not an array");
        }
        if range.is_valid() {
            let base = base_type(s, range)?;
            let element = range_column(s, base, pg_range::RNGSUBTYPE)?;
            return wanted(s, element, base, "anyrange is not a range type");
        }
        let range = self.range(s)?;
        let base = base_type(s, range)?;
        let element = range_column(s, base, pg_range::RNGSUBTYPE)?;
        wanted(s, element, base, "anymultirange does not contain a range type")
    }

    fn array(&mut self, s: &mut Session) -> SqlResult<Oid> {
        self.resolve(s, Kind::Element)?;
        let element = self.get(Kind::Element);
        let array = s.type_info(element)?.array;
        if array.is_valid() {
            return Ok(array);
        }
        let text = format!("could not find array type for data type {}", type_name(s, element));
        Err(SqlError::new(states::UNDEFINED_OBJECT, text))
    }

    fn range(&self, s: &mut Session) -> SqlResult<Oid> {
        let multirange = self.get(Kind::Multirange);
        if !multirange.is_valid() {
            return Err(SqlError::internal("could not determine polymorphic type"));
        }
        let base = base_type(s, multirange)?;
        let range = s
            .lookup(CacheId::Rangemultirange, &[base.into()])?
            .map_or(Ok(Oid::INVALID), |r| r.oid(pg_range::RNGTYPID))?;
        wanted(s, range, base, "anymultirange is not a multirange type")
    }

    fn multirange(&self, s: &mut Session) -> SqlResult<Oid> {
        let range = self.get(Kind::Range);
        if !range.is_valid() {
            return Err(SqlError::internal("could not determine polymorphic type"));
        }
        let base = base_type(s, range)?;
        let multirange = range_column(s, base, pg_range::RNGMULTITYPID)?;
        if multirange.is_valid() {
            return Ok(multirange);
        }
        let text = format!("could not find multirange type for data type {}", type_name(s, range));
        Err(SqlError::new(states::UNDEFINED_OBJECT, text))
    }
}

/// A type found from an argument, or the error of what the argument, declared as the first word says, is not.
fn wanted(s: &mut Session, found: Oid, of: Oid, not: &str) -> SqlResult<Oid> {
    if found.is_valid() {
        return Ok(found);
    }
    let of = type_name(s, of);
    Err(mismatch(format!("argument declared {not} but type {of}")))
}

fn range_column(s: &mut Session, range: Oid, column: i16) -> SqlResult<Oid> {
    let row = s.lookup(CacheId::Rangetype, &[range.into()])?;
    row.map_or(Ok(Oid::INVALID), |r| r.oid(column))
}

/// The types the polymorphic ones among `declared` have in a call; `None` when the call does not say one.
fn actuals(declared: &[Oid], args: &[Oid]) -> Option<[Actuals; 2]> {
    let mut found = [Actuals::default(); 2];
    for (i, oid) in declared.iter().enumerate() {
        let Some((family, kind)) = Family::of(*oid) else { continue };
        let slot = &mut found[family].0[kind as usize];
        if !slot.is_valid() {
            *slot = args.get(i).copied().filter(|a| a.is_valid())?;
        }
    }
    Some(found)
}

const KINDS: [Kind; 4] = [Kind::Element, Kind::Array, Kind::Range, Kind::Multirange];

/// Finds what the polymorphic types among `results` need from the arguments.
fn resolve_all(s: &mut Session, found: &mut [Actuals; 2], results: &[Oid]) -> SqlResult<()> {
    let needed: Vec<_> = results.iter().filter_map(|oid| Family::of(*oid)).collect();
    for (family, actuals) in found.iter_mut().enumerate() {
        for kind in KINDS.into_iter().filter(|k| needed.contains(&(family, *k))) {
            actuals.resolve(s, kind)?;
        }
    }
    Ok(())
}

/// Puts the types of a call in the polymorphic columns; `None` when the call does not say them.
fn resolve_columns(
    s: &mut Session,
    mut desc: TupleDesc,
    declared: &[Oid],
    call: Option<CallTypes<'_>>,
) -> SqlResult<Option<TupleDesc>> {
    let results: Vec<Oid> = desc.attributes.iter().map(|a| a.type_oid).collect();
    if !results.iter().any(|oid| is_polymorphic(*oid)) {
        return Ok(Some(desc));
    }
    let Some(call) = call else { return Ok(None) };
    let Some(mut found) = actuals(declared, call.args) else { return Ok(None) };
    resolve_all(s, &mut found, &results)?;
    let mut collations = [Oid::INVALID; 2];
    for (collation, actuals) in collations.iter_mut().zip(&found) {
        let from = [Kind::Element, Kind::Array].map(|k| actuals.get(k));
        if let Some(oid) = from.into_iter().find(|oid| oid.is_valid()) {
            *collation = s.type_info(oid)?.collation;
        }
        if collation.is_valid() && call.collation.is_valid() {
            *collation = call.collation;
        }
    }
    for column in &mut desc.attributes {
        let Some((family, kind)) = Family::of(column.type_oid) else { continue };
        column.type_oid = found[family].get(kind);
        column.collation = match kind {
            Kind::Element | Kind::Array => collations[family],
            _ => s.type_info(column.type_oid)?.collation,
        };
    }
    Ok(Some(desc))
}

/// Puts the types of a call in the place of the polymorphic ones among all the arguments of a function. `false` when the
/// call does not say one of them.
pub fn resolve_argument_types(
    s: &mut Session,
    types: &mut [Oid],
    modes: Option<&[u8]>,
    args: &[Oid],
) -> SqlResult<bool> {
    let input = |i: usize| modes.is_none_or(|m| is_input(m[i]));
    let of_input: Vec<Oid> =
        types.iter().enumerate().filter(|(i, _)| input(*i)).map(|(_, oid)| *oid).collect();
    let Some(mut found) = actuals(&of_input, args) else { return Ok(false) };
    let output: Vec<Oid> =
        types.iter().enumerate().filter(|(i, _)| !input(*i)).map(|(_, oid)| *oid).collect();
    resolve_all(s, &mut found, &output)?;
    for oid in types {
        if let Some((family, kind)) = Family::of(*oid) {
            *oid = found[family].get(kind);
        }
    }
    Ok(true)
}
