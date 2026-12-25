//! Translated from statistics/stat_utils.c of the reference (see NOTICE): what the functions that put statistics back share.

mod attribute;
mod expressions;
mod extended;
mod fetched;
mod relation;
#[cfg(test)]
mod tests;

use teseladb_rel_catalog::acl::{AclResult, class_check, owner_check, relation_kind, require};
use teseladb_rel_catalog::lsyscache::{
    STATISTIC_NUM_SLOTS, format_type_be, get_base_type, get_element_type, get_multirange_range,
};
use teseladb_rel_catalog::namespace::{Lookup, range_var_relid};
use teseladb_rel_catalog::object::address::relkind_not_supported;
use teseladb_rel_catalog::typcache::{self, TypeCache};
use teseladb_rel_core::array::Array;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_type::{
    TEXTOID, TSVECTOROID, TYPTYPE_MULTIRANGE, TYPTYPE_RANGE, UNKNOWNOID,
};
use teseladb_rel_core::ids::{pg_class, pg_database, pg_index, pg_statistic as st};
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::services::WaitPolicy;
use teseladb_rel_core::table_use::TablesInUse;
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnTable, Oid, Row, Session, Severity, SqlError, SqlResult, SqlState,
    states,
};
use teseladb_rel_data::array::{layout_of, take_apart};
use teseladb_rel_data::support::{Fail, Func, Read, soft};
use teseladb_rel_nodes::typing::describe;
use teseladb_rel_nodes::{ACL_MAINTAIN, RangeVar};

use crate::table::nodes;

/// `ShareUpdateExclusiveLock`.
const LOCK: i32 = 4;
/// An argument that is not told apart from the others.
const VERSION: &str = "version";

type Result = SqlResult<Option<Datum>>;

pub use fetched::import as import_fetched;

/// Registers the functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("pg_restore_relation_stats", relation::restore),
        ("pg_clear_relation_stats", relation::clear),
        ("pg_restore_attribute_stats", attribute::restore),
        ("pg_clear_attribute_stats", attribute::clear),
        ("pg_restore_extended_stats", extended::restore),
        ("pg_clear_extended_stats", extended::clear),
    ]);
}

/// Tells the client of something that is not put back.
fn warn(s: &mut Session, code: SqlState, text: impl Into<String>) {
    s.notice(SqlError::message(Severity::Warning, code, text));
}

fn warn_value(s: &mut Session, text: impl Into<String>) {
    warn(s, states::INVALID_PARAMETER_VALUE, text);
}

/// Tells the client of an error of the data as a warning.
fn as_warning(s: &mut Session, error: SqlError) {
    s.notice(SqlError { severity: Severity::Warning, ..error });
}

/// The value read, or `None` after a warning.
fn read_or_warn<T>(
    s: &mut Session,
    read: Read<T>,
    change: impl FnOnce(SqlError) -> SqlError,
) -> SqlResult<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(Fail::Soft(error)) => {
            as_warning(s, change(error));
            Ok(None)
        }
        Err(Fail::Hard(error)) => Err(error),
    }
}

/// An argument of these functions: its name and its type.
type Argument = (&'static str, Oid);

/// The arguments of a call, each in its place.
struct Arguments {
    known: &'static [Argument],
    values: Vec<Option<Datum>>,
}

impl Arguments {
    /// Those of a function that has them in this order.
    fn placed(known: &'static [Argument], c: &FnCall<'_>) -> Arguments {
        Arguments { known, values: (0..known.len()).map(|n| c.arg_opt(n).cloned()).collect() }
    }

    /// `stats_fill_fcinfo_from_arg_pairs`: those of a function that is given names and values, and whether all were good.
    fn pairs(
        s: &mut Session,
        known: &'static [Argument],
        c: &FnCall<'_>,
    ) -> SqlResult<(Arguments, bool)> {
        let given = variadic(s, c)?;
        let Some(given) = given.filter(|given| given.len().is_multiple_of(2)) else {
            return Err(SqlError::new(
                states::INVALID_PARAMETER_VALUE,
                "variadic arguments must be name/value pairs",
            )
            .hint("Provide an even number of variadic arguments that can be divided into pairs."));
        };
        let mut out = Arguments { known, values: vec![None; known.len()] };
        let mut good = true;
        for (i, [name, value]) in given.as_chunks().0.iter().enumerate() {
            let place = i * 2 + 1;
            let Some(text) = &name.1 else {
                let text = format!("name at variadic position {place} is null");
                return Err(SqlError::new(states::NULL_VALUE_NOT_ALLOWED, text));
            };
            if name.0 != TEXTOID {
                let (of, expected) = (format_type_be(s, name.0)?, format_type_be(s, TEXTOID)?);
                let text = format!(
                    "name at variadic position {place} has type {of}, expected type {expected}"
                );
                return Err(SqlError::new(states::DATATYPE_MISMATCH, text));
            }
            let (Some(of_value), name) = (&value.1, text.as_str()?) else { continue };
            if name.eq_ignore_ascii_case(VERSION) {
                continue;
            }
            let Some(n) = known.iter().position(|k| k.0.eq_ignore_ascii_case(name)) else {
                warn(s, states::WARNING, format!("unrecognized argument name: \"{name}\""));
                good = false;
                continue;
            };
            if value.0 != known[n].1 {
                let (of, expected) = (format_type_be(s, value.0)?, format_type_be(s, known[n].1)?);
                let text = format!("argument \"{name}\" has type {of}, expected type {expected}");
                warn(s, states::WARNING, text);
                good = false;
                continue;
            }
            out.values[n] = Some(of_value.clone());
        }
        Ok((out, good))
    }

    fn get(&self, n: usize) -> Option<&Datum> {
        self.values[n].as_ref()
    }

    /// `stats_check_required_arg`
    fn need(&self, n: usize) -> SqlResult<&Datum> {
        self.get(n).ok_or_else(|| {
            let text = format!("argument \"{}\" must not be null", self.known[n].0);
            SqlError::new(states::INVALID_PARAMETER_VALUE, text)
        })
    }

    fn text(&self, n: usize) -> SqlResult<&str> {
        self.need(n)?.as_str()
    }

    /// `stats_check_arg_array`: whether an argument is a list without nulls, or was not given.
    fn is_list(&self, s: &mut Session, n: usize) -> SqlResult<bool> {
        let Some(value) = self.get(n) else { return Ok(true) };
        let (array, _) = take_apart(s, value)?;
        let name = self.known[n].0;
        if array.lengths.len() != 1 {
            let text = format!("argument \"{name}\" must be a non-empty one-dimensional array");
            warn_value(s, text);
            return Ok(false);
        }
        if array.values.iter().any(Option::is_none) {
            warn_value(s, format!("argument \"{name}\" array must not contain null values"));
            return Ok(false);
        }
        Ok(true)
    }

    /// `stats_check_arg_pair`: whether two arguments were both given, or neither.
    fn are_together(&self, s: &mut Session, a: usize, b: usize) -> bool {
        let (missing, given) = match (self.get(a), self.get(b)) {
            (None, Some(_)) => (a, b),
            (Some(_), None) => (b, a),
            _ => return true,
        };
        let text = format!(
            "argument \"{}\" must be specified when argument \"{}\" is specified",
            self.known[missing].0, self.known[given].0
        );
        warn_value(s, text);
        false
    }
}

/// `extract_variadic_args`: the arguments with their types; nothing when the array of them is null.
fn variadic(s: &mut Session, c: &FnCall<'_>) -> SqlResult<Option<Vec<(Oid, Option<Datum>)>>> {
    if c.info.variadic {
        let Some(array) = c.arg_opt(0) else { return Ok(None) };
        let (array, _) = take_apart(s, array)?;
        return Ok(Some(array.values.into_iter().map(|v| (array.element, v)).collect()));
    }
    let mut out = Vec::with_capacity(c.args.len());
    for (n, value) in c.args.iter().enumerate() {
        let of = c.info.arg_types.get(n).copied().unwrap_or_default();
        if !of.is_valid() {
            let text = format!("could not determine data type for argument {}", n + 1);
            return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, text));
        }
        // A literal without a type is a text.
        out.push((if of == UNKNOWNOID { TEXTOID } else { of }, value.clone()));
    }
    Ok(Some(out))
}

/// `RangeVarCallbackForStats` with the search it is for: the relation of a name, locked, whose statistics the user can
/// change. The table of an index is locked too, before it.
fn target(s: &mut Session, schema: &str, name: &str) -> SqlResult<Oid> {
    let var = RangeVar {
        schemaname: Some(schema.to_owned()),
        relname: Some(name.to_owned()),
        inh: true,
        relpersistence: pg_class::RELPERSISTENCE_PERMANENT,
        ..RangeVar::default()
    };
    let mut locked = Oid::INVALID;
    let mut check = |s: &mut Session, _: &RangeVar, relation: Oid, before: Oid| {
        if relation != before && locked.is_valid() {
            s.txn().unlock_table(s, locked, LOCK);
            locked = Oid::INVALID;
        }
        if !relation.is_valid() {
            return Ok(());
        }
        let rel = s.relation(relation)?;
        let index =
            matches!(rel.kind, pg_class::RELKIND_INDEX | pg_class::RELKIND_PARTITIONED_INDEX);
        let table = if index { rel.table } else { relation };
        if relation == before && !index && locked.is_valid() {
            let text = format!("index \"{name}\" was concurrently dropped");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        if relation == before && index && table != locked {
            let text = format!("index \"{name}\" was concurrently created");
            return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
        }
        may_change(s, table)?;
        if relation != before && index {
            s.txn().lock_table(s, table, LOCK, WaitPolicy::Block)?;
            locked = table;
        }
        Ok(())
    };
    let how = Lookup { lock: LOCK, missing_ok: false, wait: WaitPolicy::Block };
    range_var_relid(s, &var, how, Some(&mut check))
}

/// Whether the statistics of a table can be changed, and by the user.
fn may_change(s: &mut Session, table: Oid) -> SqlResult<()> {
    let rel = s.relation(table)?;
    match rel.kind {
        pg_class::RELKIND_RELATION
        | pg_class::RELKIND_MATVIEW
        | pg_class::RELKIND_FOREIGN_TABLE
        | pg_class::RELKIND_PARTITIONED_TABLE => {}
        kind => {
            let text = format!("cannot modify statistics for relation \"{}\"", rel.name);
            let error = SqlError::new(states::WRONG_OBJECT_TYPE, text);
            return Err(error.detail(relkind_not_supported(kind)));
        }
    }
    if rel.row.need(pg_class::RELISSHARED)?.as_bool()? {
        return Err(SqlError::unsupported("cannot modify statistics for shared relation"));
    }
    let (user, database) = (s.user, s.database);
    if owner_check(s, pg_database::DATABASE_RELATION_ID, database, user)? {
        return Ok(());
    }
    let result: AclResult = class_check(s, table, user, ACL_MAINTAIN)?;
    require(result, relation_kind(rel.kind), &rel.name)
}

/// What is needed of a type to put statistics of its values back.
struct Typed {
    /// The type as it was declared, and its modifier.
    oid: Oid,
    modifier: i32,
    collation: Oid,
    /// The type without domains, and what it can do.
    base: Oid,
    cache: std::rc::Rc<TypeCache>,
}

impl Typed {
    fn new(s: &mut Session, oid: Oid, modifier: i32, collation: Oid) -> SqlResult<Typed> {
        let base = get_base_type(s, oid)?;
        let cache = typcache::lookup(s, base)?;
        // As `compute_tsvector_stats`.
        let collation = if base == TSVECTOROID { DEFAULT_COLLATION_OID } else { collation };
        Ok(Typed { oid, modifier, collation, base, cache })
    }

    /// `statatt_get_type`: that of a column, or of the expression of an index.
    fn of_column(s: &mut Session, relation: Oid, number: i16) -> SqlResult<Typed> {
        let rel = s.relation(relation)?;
        let there = rel.desc.attribute(number).filter(|a| !a.dropped);
        let Some(a) = there else {
            let text = format!("column {number} of relation \"{}\" does not exist", rel.name);
            return Err(SqlError::new(states::UNDEFINED_COLUMN, text));
        };
        let (oid, modifier, collation) = (a.type_oid, a.type_mod, a.collation);
        let Some(info) = &rel.index else { return Typed::new(s, oid, modifier, collation) };
        let expressions = nodes(&info.row, pg_index::INDEXPRS)?;
        let place = number as usize - 1;
        if expressions.is_empty() || info.columns.get(place) != Some(&0) {
            return Typed::new(s, oid, modifier, collation);
        }
        let nth = info.columns[..place].iter().filter(|column| **column == 0).count();
        let expression = expressions
            .get(nth)
            .ok_or_else(|| SqlError::internal("too few entries in indexprs list"))?;
        // The column of the index can have the type its class keeps.
        let typed = describe(s, expression)?;
        let collation = if collation.is_valid() { collation } else { typed.collation };
        Typed::new(s, typed.oid, typed.modifier, collation)
    }

    /// `statatt_get_elem_type`: the type of the elements and their operator of equality.
    fn element(&self, s: &mut Session) -> SqlResult<Option<(Oid, Oid)>> {
        let element =
            if self.base == TSVECTOROID { TEXTOID } else { get_element_type(s, self.base)? };
        if !element.is_valid() {
            return Ok(None);
        }
        let equality = typcache::lookup(s, element)?.eq_opr;
        Ok(equality.is_valid().then_some((element, equality)))
    }

    /// `statatt_get_range_type`
    fn range(&self, s: &mut Session) -> SqlResult<Option<Oid>> {
        Ok(match self.cache.form.typtype {
            TYPTYPE_MULTIRANGE => Some(get_multirange_range(s, self.base)?),
            TYPTYPE_RANGE => Some(self.base),
            _ => None,
        })
    }
}

/// Does something with a table open. What reads the values can run functions of a user, and an `ALTER TABLE` of one of them
/// would change the table in the middle, which the lock of the session does not prevent.
fn holding<T>(
    s: &mut Session,
    table: Oid,
    run: impl FnOnce(&mut Session) -> SqlResult<T>,
) -> SqlResult<T> {
    s.slot::<TablesInUse>().open(table);
    let done = run(s);
    s.slot::<TablesInUse>().close(table);
    done
}

/// An array and how many it has, or what is wrong with it.
type List = (Datum, std::result::Result<usize, Wrong>);

/// Reads a list without nulls, which can be empty if `or_empty`, from its text.
fn read_list(
    s: &mut Session,
    text: &str,
    (element, modifier): (Oid, i32),
    or_empty: bool,
) -> Read<List> {
    // Reading it can leave the type dropped.
    let layout = layout_of(s, element)?;
    let args = [Some(Datum::text(text)), Some(element.into()), Some(modifier.into())];
    match Func::new(s, f::F_ARRAY_IN)?.read(s, &args)? {
        Some(array) => {
            let length = list_length(&array, layout, or_empty)?;
            Ok((array, length))
        }
        None => soft(SqlError::internal("array_in gave a null")),
    }
}

/// What is wrong with an array of statistics.
enum Wrong {
    Dimensions,
    Null,
}

/// Whether an array is a list without nulls, which can be empty if `or_empty`, and how many it has.
fn list_length(
    array: &Datum,
    layout: ElementLayout,
    or_empty: bool,
) -> SqlResult<std::result::Result<usize, Wrong>> {
    let array = Array::from_datum(array, layout)?;
    let dimensions = array.lengths.len();
    Ok(if dimensions != 1 && !(or_empty && dimensions == 0) {
        Err(Wrong::Dimensions)
    } else if array.values.iter().any(Option::is_none) {
        Err(Wrong::Null)
    } else {
        Ok(array.values.len())
    })
}

/// A kind of statistics to put back.
#[derive(Default)]
struct Part {
    kind: i32,
    operator: Oid,
    collation: Oid,
    numbers: Option<Datum>,
    values: Option<Datum>,
}

/// `statatt_set_slot`: puts a kind of statistics in the row where it was, or in the first place without any.
fn put(row: Row, part: Part) -> SqlResult<Row> {
    let kind = part.kind as i16;
    let mut empty = None;
    let mut place = None;
    for i in 0..STATISTIC_NUM_SLOTS {
        let there = row.need(st::STAKIND1 + i)?.as_i16()?;
        if there == 0 {
            empty = empty.or(Some(i));
        }
        if there == kind {
            place = Some(i);
            break;
        }
    }
    let i = place.or(empty).ok_or_else(|| {
        let most = STATISTIC_NUM_SLOTS + 1;
        let text = format!("maximum number of statistics slots exceeded: {most}");
        SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, text)
    })?;
    let mut row = row
        .with(st::STAKIND1 + i, Some(kind.into()))
        .with(st::STAOP1 + i, Some(part.operator.into()))
        .with(st::STACOLL1 + i, Some(part.collation.into()));
    if part.numbers.is_some() {
        row = row.with(st::STANUMBERS1 + i, part.numbers);
    }
    if part.values.is_some() {
        row = row.with(st::STAVALUES1 + i, part.values);
    }
    Ok(row)
}

/// Lets the rest of the statement see what was changed.
fn seen(s: &mut Session) -> SqlResult<()> {
    let txn = s.txn();
    txn.command_counter_increment(s)
}

/// The row of the statistics of a column.
fn statistics(
    s: &mut Session,
    relation: Oid,
    number: i16,
    inherited: bool,
) -> SqlResult<Option<std::rc::Rc<Row>>> {
    s.lookup(CacheId::Statrelattinh, &[relation.into(), number.into(), inherited.into()])
}
