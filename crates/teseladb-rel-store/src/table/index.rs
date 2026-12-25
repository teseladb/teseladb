//! An index as the store sees it, and the entries a row has in it.

use std::cell::OnceCell;
use std::rc::Rc;

use teseladb_keys::rel::row::Head;
use teseladb_keys::rel::{TableSpace, put_varint, tag, take_varint};
use teseladb_rel_catalog::lsyscache::get_function;
use teseladb_rel_core::ids::{pg_am, pg_index};
use teseladb_rel_core::index_method::{ExtensionMethod, extension_method};
use teseladb_rel_core::relation::IndexInfo;
use teseladb_rel_core::{CacheId, Datum, Oid, Relation, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{Node, from_text};

use super::{storage_of, version};
use crate::index::class::ClassColumn;
use crate::index::distance::DistanceColumn;
use crate::index::{brin, distance, gin, search, tree};
use crate::key::{Codec, KeyColumn, builtin, corrupted, support_function};
use crate::kv::{KvHandle, ReadAt, See};
use crate::row::{Column, RowFormat};

/// The access methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Method {
    Btree,
    Hash,
    Gin,
    Gist,
    Spgist,
    Brin,
    /// One of an extension that gives the rows by their distance.
    Distance,
    /// One of an extension that searches.
    Search,
}

impl Method {
    /// That of an access method of the catalog. One a client makes (`CREATE ACCESS METHOD`) has the handler of another.
    pub fn of(s: &mut Session, method: Oid) -> SqlResult<Method> {
        Ok(match method {
            pg_am::BTREE_AM_OID => Method::Btree,
            pg_am::HASH_AM_OID => Method::Hash,
            pg_am::GIN_AM_OID => Method::Gin,
            pg_am::GIST_AM_OID => Method::Gist,
            pg_am::SPGIST_AM_OID => Method::Spgist,
            pg_am::BRIN_AM_OID => Method::Brin,
            other => {
                let missing = || {
                    let message = format!("cache lookup failed for access method {other}");
                    SqlError::internal(message)
                };
                let row = s.lookup(CacheId::Amoid, &[other.into()])?.ok_or_else(missing)?;
                let handler = row.oid(pg_am::AMHANDLER)?;
                match get_function(s, handler)?.prosrc.as_str() {
                    "bthandler" => Method::Btree,
                    "hashhandler" => Method::Hash,
                    "ginhandler" => Method::Gin,
                    "gisthandler" => Method::Gist,
                    "spghandler" => Method::Spgist,
                    "brinhandler" => Method::Brin,
                    _ => match extension_method(s, handler)? {
                        ExtensionMethod::Distance(_) => Method::Distance,
                        ExtensionMethod::Search(_) => Method::Search,
                    },
                }
            }
        })
    }
}

/// The expressions and the conditions of an index, ready to be worked out.
#[derive(Debug)]
pub struct Ready {
    expressions: Vec<Node>,
    predicate: Vec<Node>,
}

/// An index with all a read or a write of it needs.
#[derive(Clone, Debug)]
pub struct Index {
    /// Its identifier.
    pub oid: Oid,
    /// Its description.
    pub rel: Rc<Relation>,
    /// What an index has besides.
    pub info: Rc<IndexInfo>,
    /// The part of the keys of the table its entries are in.
    pub part: u32,
    /// Its access method.
    pub method: Method,
    /// The encoding of each column of its key.
    pub keys: Vec<KeyColumn>,
    /// The classes of its columns, for the methods that work by calling them.
    pub classes: Vec<ClassColumn>,
    /// What it has when its method gives the rows by their distance.
    pub distance: Option<Box<DistanceColumn>>,
    /// What it does when its method searches.
    pub search: Option<search::Searching>,
    /// The function of a class of a user that hashes its column.
    pub hash: Option<Oid>,
    /// Its expressions, for the columns with number 0, as they were written.
    pub expressions: Vec<Node>,
    /// The conditions a row has to meet to be in it, all of them, as they were written.
    pub predicate: Vec<Node>,
    /// Both ready to be worked out, once someone has needed them: see [`Index::ready`].
    ready: OnceCell<Rc<Ready>>,
    /// The columns an entry has besides its key, by their place in the index, and their bytes.
    pub payload: Option<(Vec<usize>, RowFormat)>,
    /// Whether an entry is the only one with its values.
    pub unique: bool,
    /// Whether two nulls are the same value for a unique index.
    pub nulls_equal: bool,
    /// Whether new rows go in it.
    pub writes: bool,
    /// Whether it has every row, so that it can be read.
    pub public: bool,
    /// Whether its texts are in the order of other tables than those of this build, so that it has to be made again.
    pub stale: bool,
}

/// An entry of a row in an index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Its key.
    pub key: Vec<u8>,
    /// Its value.
    pub value: Vec<u8>,
    /// Whether nobody else can have the key.
    pub unique: bool,
    /// Whether it is of a B-tree, whose values go in it whole.
    pub ordered: bool,
}

/// In the value of an entry, before the length of the key of its row: whether the row is in the value or at the end of
/// the key.
const ROW_IN_VALUE: u8 = 0;
/// The row is at the end of the key.
pub const ROW_IN_KEY: u8 = 1;

/// Whether a value of the part of an index is an entry of a row, and not something of the index itself.
pub fn is_entry(value: &[u8]) -> bool {
    value.first() == Some(&tag::ENTRY)
}

/// The key of the row of an entry, and what the value has after it.
pub fn entry_row<'a>(key: &'a [u8], value: &'a [u8]) -> SqlResult<(&'a [u8], &'a [u8])> {
    let bad = || corrupted("an entry of an index");
    let [tag::ENTRY, form, rest @ ..] = value else { return Err(bad()) };
    let mut rest = rest;
    let length = take_varint(&mut rest).ok_or_else(bad)? as usize;
    if *form == ROW_IN_KEY {
        let at = key.len().checked_sub(length).ok_or_else(bad)?;
        return Ok((&key[at..], rest));
    }
    rest.split_at_checked(length).ok_or_else(bad)
}

/// The nodes of a list kept as text in a catalog.
pub fn nodes(row: &Row, column: i16) -> SqlResult<Vec<Node>> {
    let Some(text) = row.get(column) else { return Ok(Vec::new()) };
    let node = from_text::<Node>(text.as_str()?)
        .map_err(|e| SqlError::internal(format!("an expression of an index: {e}")))?;
    Ok(match node {
        Node::List(nodes) => nodes,
        node => vec![node],
    })
}

/// Expressions kept in a catalog, ready to be worked out: there they are as they were written, with the arguments of
/// their calls by name and without those left out.
pub fn prepared(s: &mut Session, nodes: Vec<Node>) -> SqlResult<Vec<Node>> {
    let prepare = s.slot::<Pipeline>().prepare;
    nodes.into_iter().map(|node| prepare(s, node)).collect()
}

/// FNV-1a.
fn hash_bytes(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811C_9DC5, |h, b| (h ^ u32::from(*b)).wrapping_mul(0x0100_0193))
}

impl Index {
    /// Whether what a row has in it is worked out by functions.
    pub fn computes(&self) -> bool {
        !self.expressions.is_empty() || !self.predicate.is_empty()
    }

    /// Opens an index of a table; `None` when it is being dropped and nobody looks at it.
    pub fn open(
        s: &mut Session,
        table: &Relation,
        rel: &Rc<Relation>,
        space: TableSpace,
        (kv, at): (&KvHandle, ReadAt),
    ) -> SqlResult<Option<Index>> {
        let info = rel
            .index
            .clone()
            .ok_or_else(|| SqlError::internal(format!("{} is not an index", rel.name)))?;
        let flag = |column: i16| info.row.get(column).map_or(Ok(true), Datum::as_bool);
        if !flag(pg_index::INDISLIVE)? {
            return Ok(None);
        }
        let method = Method::of(s, info.method)?;
        let extension = match method {
            Method::Distance | Method::Search => {
                let row = s.need(CacheId::Amoid, &[info.method.into()])?;
                Some(extension_method(s, row.oid(pg_am::AMHANDLER)?)?)
            }
            _ => None,
        };
        let (mut keys, mut classes, mut hash) = (Vec::new(), Vec::new(), None);
        for i in 0..info.key_columns {
            let type_oid = Self::type_of(table, rel, &info, i);
            let word = |v: &[Oid]| v.get(i).copied().unwrap_or_default();
            let (class, collation) = (word(&info.classes), word(&info.collations));
            match method {
                Method::Btree => {
                    let option = info.options.get(i).copied().unwrap_or(0);
                    keys.push(KeyColumn::resolve(s, type_oid, class, collation, option)?);
                }
                Method::Hash => {
                    keys.push(KeyColumn::by_default(s, type_oid, collation)?);
                    if class >= Oid::FIRST_NORMAL {
                        hash = support_function(s, class, 1)?;
                    }
                }
                _ => {
                    let kind = (type_oid, collation);
                    let column = ClassColumn::open(s, rel, method, (i, class), kind)?;
                    if method == Method::Gin {
                        let compare = column.function(gin::COMPARE);
                        keys.push(gin::order(s, &column, compare)?);
                    }
                    classes.push(column);
                }
            }
        }
        let (distance, search) = match (extension, classes.first()) {
            (Some(ExtensionMethod::Distance(method)), Some(class)) => {
                (Some(Box::new(DistanceColumn::open(s, method, rel, class)?)), None)
            }
            (Some(ExtensionMethod::Search(method)), _) => {
                (None, Some(search::open(s, method, rel)?))
            }
            _ => (None, None),
        };
        let expressions = nodes(&info.row, pg_index::INDEXPRS)?;
        let predicate = nodes(&info.row, pg_index::INDPRED)?;
        let mut kept = Vec::new();
        let mut columns = Vec::new();
        for (i, attnum) in info.columns.iter().enumerate() {
            let in_key = keys.get(i).is_some_and(|k| method == Method::Btree && k.reversible());
            // What cannot be stepped over hides what comes after it in the key.
            let reached = keys.iter().take(i).all(KeyColumn::reversible);
            if *attnum <= 0 || in_key && reached || method != Method::Btree {
                continue;
            }
            let type_oid = Self::type_of(table, rel, &info, i);
            kept.push(i);
            columns.push(Column::of(s.type_info(type_oid)?.layout));
        }
        let mut format = RowFormat::new(columns);
        format.whole = true;
        let exclusion = info.row.get(pg_index::INDISEXCLUSION).map_or(Ok(false), Datum::as_bool)?;
        let nulls_equal =
            info.row.get(pg_index::INDNULLSNOTDISTINCT).map_or(Ok(false), Datum::as_bool)?;
        let part = storage_of(rel)?.0;
        let mut stale = false;
        if let Some(now) = version::needed(s, &keys)? {
            let record = version::record(space, part);
            let written = kv.borrow_mut().get(&record, at.seeing(See::Latest))?;
            stale = written.is_none_or(|w| w.bytes[..] != version::write(now)[..]);
        }
        Ok(Some(Index {
            oid: rel.oid,
            part,
            stale,
            method,
            unique: info.unique
                && !exclusion
                && method == Method::Btree
                && flag(pg_index::INDIMMEDIATE)?
                && keys.iter().all(|k| !matches!(k.codec, Codec::Compared(_))),
            nulls_equal,
            writes: flag(pg_index::INDISREADY)?,
            public: flag(pg_index::INDISVALID)?,
            keys,
            classes,
            distance,
            search,
            hash,
            expressions,
            predicate,
            ready: OnceCell::new(),
            payload: (!kept.is_empty()).then_some((kept, format)),
            rel: rel.clone(),
            info,
        }))
    }

    /// An index of a catalog.
    pub(super) fn system(table: &Relation, rel: &Rc<Relation>, info: &Rc<IndexInfo>) -> Index {
        let keys = (0..info.key_columns)
            .map(|i| builtin::column(Self::type_of(table, rel, info, i)))
            .collect();
        Index {
            oid: rel.oid,
            // A catalog keeps its indexes at their identifiers, whatever its storage is.
            part: rel.oid.0,
            method: Method::Btree,
            unique: info.unique,
            nulls_equal: false,
            writes: true,
            public: true,
            stale: false,
            keys,
            classes: Vec::new(),
            distance: None,
            search: None,
            hash: None,
            expressions: Vec::new(),
            predicate: Vec::new(),
            ready: OnceCell::new(),
            payload: None,
            rel: rel.clone(),
            info: info.clone(),
        }
    }

    /// The type of a column of an index.
    fn type_of(table: &Relation, rel: &Relation, info: &IndexInfo, i: usize) -> Oid {
        let column = info.columns.get(i).and_then(|c| table.desc.attribute(*c));
        // The class can keep another type (`opckeytype`), so the one of the table goes first.
        column.or_else(|| rel.desc.attributes.get(i)).map_or(Oid::INVALID, |a| a.type_oid)
    }

    /// Its expressions and its conditions with what never changes in them worked out, which runs functions of the user.
    /// Who only drops the index or changes its state does not need them, and an error of one does not stop it.
    pub fn ready(&self, s: &mut Session) -> SqlResult<Rc<Ready>> {
        if let Some(ready) = self.ready.get() {
            return Ok(ready.clone());
        }
        let expressions = prepared(s, self.expressions.clone())?;
        let predicate = prepared(s, self.predicate.clone())?;
        let ready = Rc::new(Ready { expressions, predicate });
        Ok(self.ready.get_or_init(|| ready).clone())
    }

    /// Whether a row is in the index.
    pub fn takes(&self, s: &mut Session, row: &Row) -> SqlResult<bool> {
        if self.predicate.is_empty() {
            return Ok(true);
        }
        let evaluate = s.slot::<Pipeline>().evaluate;
        for condition in &self.ready(s)?.predicate {
            if evaluate(s, condition, row)? != Some(Datum::Bool(true)) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The values of the first `count` columns of the index in a row.
    pub fn values(
        &self,
        s: &mut Session,
        row: &Row,
        count: usize,
    ) -> SqlResult<Vec<Option<Datum>>> {
        let ready = if self.expressions.is_empty() { None } else { Some(self.ready(s)?) };
        let mut expressions = ready.iter().flat_map(|ready| &ready.expressions);
        let mut out = Vec::with_capacity(count);
        for column in self.info.columns.iter().take(count) {
            out.push(if *column == 0 {
                let expression = expressions.next().ok_or_else(|| {
                    SqlError::internal(format!("index {} lacks an expression", self.rel.name))
                })?;
                let evaluate = s.slot::<Pipeline>().evaluate;
                evaluate(s, expression, row)?
            } else {
                row.get(*column).cloned()
            });
        }
        Ok(out)
    }

    /// The hash of the values of a hash index; `None` for a null, which has no entry.
    pub fn hash_of(&self, s: &mut Session, value: Option<&Datum>) -> SqlResult<Option<u32>> {
        let Some(value) = value else { return Ok(None) };
        if let Some(function) = self.hash {
            let collation = self.info.collations.first().copied().unwrap_or_default();
            let hash = s.call(function, collation, &[Some(value.clone())])?;
            return hash.map(|h| h.as_i32().map(|h| h as u32)).transpose();
        }
        let column = self.keys.first().ok_or_else(|| corrupted("a hash index"))?;
        let mut bytes = Vec::new();
        column.encode(s, Some(value), &mut bytes)?;
        Ok(Some(hash_bytes(&bytes)))
    }

    /// Whether its order is that of a function of a user, which its keys do not have.
    pub fn sorted_apart(&self) -> bool {
        self.method == Method::Btree && !self.keys.iter().all(KeyColumn::ordered)
    }

    /// Fails when its texts are in another order than that of this build.
    pub fn check_order(&self) -> SqlResult<()> {
        if self.stale { Err(version::changed(&self.rel.name)) } else { Ok(()) }
    }

    /// Whether it is a tree.
    pub fn is_tree(&self) -> bool {
        matches!(self.method, Method::Gist | Method::Spgist)
    }

    /// Whether it is filled from the rows of its table together and not with the entries of each one.
    pub fn is_filled_whole(&self) -> bool {
        self.is_tree() || self.method == Method::Brin
    }

    /// The entries a row has, to compare them or take them away: those of an index that asks for what it keeps have the
    /// name of the row in its place.
    pub fn entries_there(
        &self,
        s: &mut Session,
        space: TableSpace,
        (row_key, number): (&[u8], u64),
        row: &Row,
    ) -> SqlResult<Vec<Entry>> {
        if !search::asks(self) {
            return self.entries(s, space, (row_key, number), row);
        }
        self.check_order()?;
        if self.takes(s, row)? {
            search::named(s, self, space, row_key, row)
        } else {
            Ok(Vec::new())
        }
    }

    /// The entries of a row, whose key is `row_key` and which has a hidden number.
    pub fn entries(
        &self,
        s: &mut Session,
        space: TableSpace,
        (row_key, number): (&[u8], u64),
        row: &Row,
    ) -> SqlResult<Vec<Entry>> {
        self.check_order()?;
        if !self.takes(s, row)? {
            return Ok(Vec::new());
        }
        if self.method == Method::Gin {
            return gin::entries(s, self, space, row_key, row);
        }
        if self.method == Method::Distance {
            return distance::entries(s, self, space, row_key, row);
        }
        if self.method == Method::Search {
            return search::entries(s, self, space, row_key, row);
        }
        if self.method == Method::Brin {
            return Ok(vec![brin::entry(s, self, space, row_key, row)?]);
        }
        if self.is_tree() {
            return Ok(vec![tree::entry(self, space, row_key, number)]);
        }
        let count = match &self.payload {
            Some(_) => self.info.columns.len(),
            None => self.info.key_columns,
        };
        let values = self.values(s, row, count)?;
        let mut key = space.part(self.part);
        if self.method == Method::Hash {
            let Some(hash) = self.hash_of(s, values.first().and_then(Option::as_ref))? else {
                return Ok(Vec::new());
            };
            key.extend_from_slice(&hash.to_be_bytes());
        } else {
            for (column, value) in self.keys.iter().zip(&values) {
                column.encode(s, value.as_ref(), &mut key)?;
            }
        }
        let nulls = values[..self.keys.len()].iter().any(Option::is_none);
        let unique = self.unique && (self.nulls_equal || !nulls);
        let mut value = vec![tag::ENTRY, if unique { ROW_IN_VALUE } else { ROW_IN_KEY }];
        put_varint(row_key.len() as u64, &mut value);
        if unique { &mut value } else { &mut key }.extend_from_slice(row_key);
        if let Some((kept, format)) = &self.payload {
            let kept = Row(kept.iter().map(|i| values[*i].clone()).collect());
            let mut number = |_: &mut Session| Err(corrupted("an entry of an index"));
            value.extend(format.encode(s, Head::default(), &kept, &mut number)?.bytes);
        }
        let ordered = self.method == Method::Btree;
        Ok(vec![Entry { key, value, unique, ordered }])
    }

    /// Whether an entry gives all these columns of the table, so that the row need not be read.
    pub fn covers(&self, columns: &[i16]) -> bool {
        // The keys that are read back, up to one that cannot be, and what is kept apart: nothing in a catalog.
        let read = self.keys.iter().take_while(|k| k.reversible()).count();
        let kept = self.payload.iter().flat_map(|(kept, _)| kept);
        let given = (0..read).chain(kept.copied());
        let given: Vec<i16> = given.filter_map(|i| self.info.columns.get(i).copied()).collect();
        self.method == Method::Btree && columns.iter().all(|c| given.contains(c))
    }

    /// Whether an entry gives its column with this number, from 1, for a condition on it. An expression is worked out from the
    /// row, which has to be read.
    pub fn gives(&self, column: i16) -> bool {
        let at = usize::try_from(column).ok().and_then(|n| n.checked_sub(1));
        let column = at.and_then(|at| self.info.columns.get(at)).filter(|c| **c != 0);
        column.is_some_and(|c| self.covers(&[*c]))
    }
}

/// The columns of the table an entry gives, in the place they have in a row of `width` columns. `key` and `payload` are
/// what [`entry_row`] left, without the prefix of the index.
pub fn payload_row(
    s: &mut Session,
    index: &Index,
    mut key: &[u8],
    payload: &[u8],
    width: usize,
) -> SqlResult<Row> {
    let mut row = Row(vec![None; width]);
    let mut set = |i: usize, value: Option<Datum>| {
        let at = index.info.columns.get(i).map_or(0, |c| usize::try_from(*c).unwrap_or(0));
        if (1..=width).contains(&at) {
            row.0[at - 1] = value;
        }
    };
    for (i, column) in index.keys.iter().enumerate().take_while(|(_, k)| k.reversible()) {
        set(i, column.decode(&mut key)?);
    }
    if let Some((kept, format)) = &index.payload {
        let mut fetch = |_: &mut Session, _| Err(corrupted("an entry of an index"));
        let (_, values) = format.decode(s, payload, &|_| true, &mut fetch)?;
        kept.iter().zip(values.0).for_each(|(i, v)| set(*i, v));
    }
    Ok(row)
}
