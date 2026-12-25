//! The access methods of the extensions that give the rows by how near a column is to a value (038 FR-005). An entry has the
//! value of a row, with the key of the row, so that a scan reads those of its snapshot and works out their distances.
//!
//! The checks and their messages are those of hnswbuild.c, hnswutils.c, hnswinsert.c, ivfbuild.c and ivfutils.c of the
//! extension `vector` (see NOTICE of `teseladb-rel-ext`).

use std::cell::RefCell;
use std::rc::Rc;

use teseladb_keys::rel::TableSpace;
use teseladb_keys::rel::row::Head;
use teseladb_rel_core::ids::{pg_class, pg_proc, pg_type};
use teseladb_rel_core::index_method::{
    DistanceMethod, DistanceType, IntOption, Match, SearchColumn, TypeAnswer,
};
use teseladb_rel_core::services::{Direction, RowScan, ScanKey, ScanSpec, StoredRow};
use teseladb_rel_core::{
    CacheId, Datum, HashSet, Oid, Relation, Row, Session, SqlError, SqlResult, states,
};

use super::class::{ClassColumn, format, written};
use super::derived::{Made, Rows, looking};
use super::geometry::order;
use super::ranked::{Ranked, RankedRows, kept_rows, row_entry};
use crate::heap::Reader;
use crate::key::corrupted;
use crate::kv::{ScanOpts, See, Span};
use crate::table::{Entry, Index};

/// The support function with the distance between two values.
const DISTANCE: usize = 1;
/// The one with the length of a value, of the classes that only look at directions.
const NORM: usize = 2;

/// The dimensions up to which a type of smaller numbers can be in an index, and those up to which one of bits can.
const HALF_DIMENSIONS: i32 = 4_000;
const BIT_DIMENSIONS: i32 = 64_000;

/// What an index of one of these methods has.
#[derive(Clone, Debug)]
pub struct DistanceColumn {
    /// Its method.
    pub method: DistanceMethod,
    /// The type of its column.
    pub kind: DistanceType,
    /// The dimensions of its column.
    pub dimensions: i32,
    /// Its options, in the order of those of the method.
    pub options: Vec<i32>,
    /// The name in its library of the function with its distances.
    pub function: Rc<str>,
    /// What the rows in memory of the index are made with.
    pub made: Rc<Made>,
}

impl DistanceColumn {
    /// What the index `rel` has.
    pub fn open(
        s: &mut Session,
        method: DistanceMethod,
        rel: &Relation,
        class: &ClassColumn,
    ) -> SqlResult<DistanceColumn> {
        let kind = if class.has(method.type_function) {
            let (_, answer) = class.call(s, method.type_function, &[None], TypeAnswer(None))?;
            answer.0.ok_or_else(|| {
                SqlError::internal(format!("a class of {} does not say its type", rel.name))
            })?
        } else {
            method.default_type
        };
        let options = method.values(&written(rel.row.get(pg_class::RELOPTIONS))?);
        let dimensions = rel.desc.attributes.first().map_or(-1, |a| a.type_mod);
        let distance = class.function(DISTANCE).unwrap_or(Oid::INVALID);
        let row = s.lookup(CacheId::Procoid, &[distance.into()])?;
        let function = row.as_ref().and_then(|r| r.get(pg_proc::PROSRC));
        let function: Rc<str> = function.map_or(Ok(""), Datum::as_str)?.into();
        // Another column or another class keep other values, and other options other links.
        let column = SearchColumn { name: function.to_string(), type_oid: class.stored };
        let of = |(o, v): (&IntOption, &i32)| (o.name.to_owned(), v.to_string());
        let all = method.options.iter().zip(&options).map(of);
        let all = all.chain([("dimensions".to_owned(), dimensions.to_string())]).collect();
        let made = Rc::new(Made { columns: vec![column], options: all });
        Ok(DistanceColumn { method, kind, dimensions, options, function, made })
    }

    /// Fails if an index cannot be made.
    fn check(&self, class: &ClassColumn) -> SqlResult<()> {
        let name = self.method.name;
        let invalid = |text: &str| SqlError::new(states::INVALID_PARAMETER_VALUE, text);
        if class.value_type == pg_type::VARBITOID {
            return Err(SqlError::unsupported(format!("type not supported for {name} index")));
        }
        if self.dimensions < 1 {
            return Err(invalid("column does not have dimensions"));
        }
        if self.dimensions > self.kind.most {
            let error = SqlError::new(
                states::PROGRAM_LIMIT_EXCEEDED,
                format!(
                    "{} column cannot have more than {} dimensions for {name} index",
                    self.kind.name, self.kind.most
                ),
            );
            return Err(if self.dimensions <= HALF_DIMENSIONS {
                error.hint("Use halfvec or binary quantization.")
            } else if self.dimensions <= BIT_DIMENSIONS {
                error.hint("Use binary quantization if possible.")
            } else {
                error
            });
        }
        (self.method.check)(&self.options)?;
        if self.dimensions == 1 && self.method.turning_function.is_some_and(|n| class.has(n)) {
            return Err(invalid("dimensions must be greater than one for this opclass"));
        }
        Ok(())
    }

    /// Fails if a value does not have the dimensions of the column.
    fn check_dimensions(&self, value: &Datum) -> SqlResult<()> {
        let given = (self.kind.dimensions)(value)?;
        if given == self.dimensions {
            return Ok(());
        }
        let text = format!("expected {} dimensions, not {given}", self.dimensions);
        Err(SqlError::new(states::DATA_EXCEPTION, text))
    }

    /// The value as its distances are worked out.
    fn turned(&self, class: &ClassColumn, value: Datum) -> SqlResult<Datum> {
        match self.kind.normalized {
            Some(normalized) if class.has(NORM) => normalized(&value),
            _ => Ok(value),
        }
    }

    /// The value the index keeps for one of the column; `None` when it has no direction.
    fn kept(&self, s: &mut Session, class: &ClassColumn, value: Datum) -> SqlResult<Option<Datum>> {
        if let Some(check) = self.kind.check {
            check(&value)?;
        }
        if class.has(NORM) {
            let norm = class.call(s, NORM, &[Some(value.clone())], ())?.0;
            if !matches!(norm, Some(Datum::Float8(norm)) if norm > 0.0) {
                return Ok(None);
            }
        }
        let value = self.turned(class, value)?;
        self.check_dimensions(&value)?;
        Ok(Some(value))
    }
}

/// The class and the column of an index of these methods.
fn parts(index: &Index) -> SqlResult<(&ClassColumn, &DistanceColumn)> {
    index
        .classes
        .first()
        .zip(index.distance.as_deref())
        .ok_or_else(|| SqlError::internal(format!("index \"{}\" has no distances", index.rel.name)))
}

/// Fails if an index cannot be made as it was asked for.
pub fn check(index: &Index) -> SqlResult<()> {
    let (class, column) = parts(index)?;
    column.check(class)
}

/// In how many groups an index has its rows, if its method makes them.
fn groups(index: &Index) -> SqlResult<Option<i32>> {
    let (_, column) = parts(index)?;
    let named = |name| column.method.options.iter().position(|o| Some(o.name) == name);
    Ok(named(column.method.groups).and_then(|at| column.options.get(at).copied()))
}

fn little_data(s: &mut Session, index: &Index) -> SqlResult<()> {
    let text = format!("{} index created with little data", parts(index)?.1.method.name);
    s.notice(
        SqlError::notice(text)
            .detail("This will cause low recall.")
            .hint("Drop the index until the table has more data."),
    );
    Ok(())
}

/// Says that an index whose method makes groups has fewer rows than groups.
pub fn note_little_data(s: &mut Session, reader: &Reader, index: &Index) -> SqlResult<()> {
    let Some(groups) = groups(index)? else { return Ok(()) };
    let span = Span::prefix(reader.table.space.part(index.part));
    let opts = ScanOpts { limit: groups as u64, ..ScanOpts::default() };
    let mut cursor = reader.kv.borrow_mut().scan(span, reader.at.seeing(See::Latest), opts)?;
    let mut rows = 0;
    while rows < groups && cursor.next()?.is_some() {
        rows += 1;
    }
    if rows < groups { little_data(s, index) } else { Ok(()) }
}

/// The same of an index that has just been left without rows.
pub fn note_no_data(s: &mut Session, index: &Index) -> SqlResult<()> {
    if groups(index)?.is_some_and(|groups| groups > 0) { little_data(s, index) } else { Ok(()) }
}

/// The entry of a row, if it has one.
pub fn entries(
    s: &mut Session,
    index: &Index,
    space: TableSpace,
    row_key: &[u8],
    row: &Row,
) -> SqlResult<Vec<Entry>> {
    let (class, column) = parts(index)?;
    let Some(value) = index.values(s, row, 1)?.pop().flatten() else { return Ok(Vec::new()) };
    let Some(value) = column.kept(s, class, value)? else { return Ok(Vec::new()) };
    let mut number = |_: &mut Session| Err(corrupted("an entry of an index"));
    let format = format(&index.classes);
    let kept = format.encode(s, Head::default(), &Row(vec![Some(value)]), &mut number)?.bytes;
    Ok(vec![row_entry(index, space, row_key, &kept)])
}

/// A scan of the rows from the nearest to a value.
pub struct NearestRows {
    rows: RankedRows,
    order_by: ScanKey,
    /// The rows given so far, once there may be more.
    given: RefCell<Given>,
}

/// The rows a scan gave.
#[derive(Default)]
struct Given {
    keys: HashSet<Vec<u8>>,
    /// The score of the farthest.
    last: Option<f32>,
}

impl NearestRows {
    /// Starts a scan.
    pub fn new(reader: Reader, index: Rc<Index>, spec: ScanSpec) -> SqlResult<NearestRows> {
        let mut order_by = spec.order_by;
        let (Some(order_by), true) = (order_by.pop(), order_by.is_empty()) else {
            let method = index.distance.as_ref().map_or("", |d| d.method.name);
            return Err(SqlError::internal(format!("cannot scan {method} index without order")));
        };
        no_conditions(&index, &spec.keys)?;
        let rows = RankedRows::new(reader, index);
        Ok(NearestRows { rows, order_by, given: RefCell::default() })
    }
}

/// The index answers no conditions.
fn no_conditions(index: &Index, keys: &[ScanKey]) -> SqlResult<()> {
    if keys.is_empty() {
        return Ok(());
    }
    Err(SqlError::internal(format!("index {} answers no condition", index.rel.name)))
}

/// The value of an entry.
fn value_of(s: &mut Session, index: &Index, kept: &[u8]) -> SqlResult<Datum> {
    let bad = || corrupted("an entry of an index");
    let format = format(&index.classes);
    let (_, values) = format.decode(s, kept, &|_| true, &mut |_, _| Err(bad()))?;
    values.0.into_iter().next().flatten().ok_or_else(bad)
}

/// The keys of the rows of the snapshot, the nearest first. A scan asks first for as many as its method says, and among them may
/// miss some of the nearest. Then it asks for the others, all of them in their order.
fn find(
    s: &mut Session,
    (reader, index): (&Reader, &Index),
    order_by: &ScanKey,
    given: &RefCell<Given>,
) -> SqlResult<Ranked> {
    let (class, column) = parts(index)?;
    let wanted = match order_by.argument.clone() {
        Some(value) => {
            let value = column.turned(class, value)?;
            column.check_dimensions(&value)?;
            Some(value)
        }
        None => None,
    };
    let method = &column.method;
    let limit = (method.limit)(s);
    let empty = || (column.kind.rows)(&column.function, (method.links)(&column.options));
    if empty().is_none() {
        let mut keys = compared(s, reader, index, wanted)?;
        keys.truncate(limit.unwrap_or(usize::MAX));
        return Ok(Ranked { keys, is_all: true });
    }
    let what = Rows {
        made: &column.made,
        empty: &|| empty().ok_or_else(|| SqlError::internal("a distance without its rows")),
        read: &|s, kept| value_of(s, index, kept)?.as_bytes().map(<[u8]>::to_vec),
    };
    let key = [ScanKey { argument: wanted, ..order_by.clone() }];
    let mut given = given.borrow_mut();
    let first = given.last.is_none().then(|| limit.unwrap_or_else(|| (method.candidates)(s)));
    let found = looking(s, reader, index, what, |rows| rows.find(&key, first))?;
    let is_all = limit.is_some() || first.is_none_or(|most| found.len() < most);
    let last = given.last.filter(|_| (method.is_strict)(s));
    let is_late = |m: &Match| last.is_some_and(|last| m.score > last);
    let more = found.into_iter().filter(|m| !given.keys.contains(&m.key) && !is_late(m));
    let more: Vec<Match> = more.collect();
    if !is_all {
        given.last = more.last().map(|m| m.score);
        given.keys = more.iter().map(|m| m.key.clone()).collect();
    }
    Ok(Ranked { keys: more.into_iter().map(|m| m.key).collect(), is_all })
}

/// The same for a class with a distance its type does not know: they are worked out by calling it, for each entry.
fn compared(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    wanted: Option<Datum>,
) -> SqlResult<Vec<Vec<u8>>> {
    let (class, _) = parts(index)?;
    let mut found: Vec<(f64, Vec<u8>)> = Vec::new();
    let mut entries = kept_rows(reader, index)?;
    while let Some((row, kept)) = entries(s)? {
        // Everything is as near to nothing.
        let distance = match &wanted {
            None => 0.0,
            Some(wanted) => {
                let value = value_of(s, index, &kept)?;
                let args = [Some(value), Some(wanted.clone())];
                match class.call(s, DISTANCE, &args, ())?.0 {
                    Some(Datum::Float8(distance)) => distance,
                    _ => f64::NAN,
                }
            }
        };
        found.push((distance, row));
    }
    found.sort_unstable_by(|a, b| order(a.0, b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(found.into_iter().map(|(_, row)| row).collect())
}

impl RowScan for NearestRows {
    fn next(&mut self, s: &mut Session, direction: Direction) -> SqlResult<Option<StoredRow>> {
        let (order_by, given) = (&self.order_by, &self.given);
        self.rows.next(s, (direction, &[]), |s, reader, index, _| {
            find(s, (reader, index), order_by, given)
        })
    }

    fn rescan(&mut self, _: &mut Session, keys: Option<Vec<ScanKey>>) -> SqlResult<()> {
        no_conditions(&self.rows.index, &keys.unwrap_or_default())?;
        self.given.take();
        self.rows.restart();
        Ok(())
    }
}

#[cfg(test)]
mod tests;
