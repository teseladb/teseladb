//! The access methods of the extensions (`IndexAmRoutine`, 038): what the handler of one says of it. The store keeps an
//! entry per row for them, reads those of a snapshot and asks the method which rows it gives and in what order.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::rc::Rc;

use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::index_support::{PLACEHOLDER, call};
use crate::row::Row;
use crate::services::ScanKey;
use crate::session::Session;

/// A type whose values have a distance between them (`HnswTypeInfo`, `IvfflatTypeInfo`).
#[derive(Clone, Copy, Debug)]
pub struct DistanceType {
    /// Its name in the messages.
    pub name: &'static str,
    /// The most dimensions a column in an index can have.
    pub most: i32,
    /// The dimensions of a value.
    pub dimensions: fn(&Datum) -> SqlResult<i32>,
    /// A value with length one; `None` when the values have no length.
    pub normalized: Option<fn(&Datum) -> SqlResult<Datum>>,
    /// Fails if a value cannot be in an index.
    pub check: Option<fn(&Datum) -> SqlResult<()>>,
    /// Where the values are looked for with a function of distance, by its name in the library. `None` for one it does not
    /// know, whose distances are worked out by calling it.
    pub rows: fn(&str, Links) -> Option<Box<dyn SearchRows>>,
}

/// How many others a value is linked to when an index links the near ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Links {
    /// The most of each value.
    pub most: usize,
    /// Among how many they are chosen.
    pub candidates: usize,
}

/// An option of an access method.
#[derive(Clone, Copy, Debug)]
pub enum MethodOption {
    /// A number.
    Int(IntOption),
    /// A text, by its name.
    Text(&'static str),
}

/// An option that is a number.
#[derive(Clone, Copy, Debug)]
pub struct IntOption {
    /// Its name in `WITH`.
    pub name: &'static str,
    /// The one it has when it is not written.
    pub default: i32,
    /// The least and the most.
    pub range: (i32, i32),
}

/// A method that gives the rows by how near a column is to a value.
#[derive(Clone, Copy, Debug)]
pub struct DistanceMethod {
    /// Its name.
    pub name: &'static str,
    /// The options of its indexes.
    pub options: &'static [IntOption],
    /// Fails if the options of an index do not go together. They are in the order of `options`.
    pub check: fn(&[i32]) -> SqlResult<()>,
    /// The number of the support function that says the type of the class, with a [`TypeAnswer`].
    pub type_function: usize,
    /// The type of a class without that function.
    pub default_type: DistanceType,
    /// The number of the support function of a class that needs more than one dimension.
    pub turning_function: Option<usize>,
    /// The option that says in how many groups the rows are, of those methods that make groups.
    pub groups: Option<&'static str>,
    /// How many rows a scan gives at most, by the variables of the session.
    pub limit: fn(&Session) -> Option<usize>,
    /// How many rows a scan looks for at first.
    pub candidates: fn(&Session) -> usize,
    /// Whether a scan leaves out a row that it finds late, after others that are farther.
    pub is_strict: fn(&Session) -> bool,
    /// The links of an index, by the values of `options`.
    pub links: fn(&[i32]) -> Links,
    /// The part of the index, from 0 to 1, that a scan looks at before it gives its first row. It gets the values of
    /// `options` and how many rows the index has.
    pub first: fn(&Session, &[i32], f64) -> f64,
    /// The part of its pages, from 0 to 1, that a scan reads one after another and not at random.
    pub in_order: f64,
}

impl DistanceMethod {
    /// The values of its options, from those written for an index.
    pub fn values(&self, written: &[(String, String)]) -> Vec<i32> {
        let value = |name: &str| written.iter().find(|(n, _)| n == name).map(|(_, v)| v.trim());
        let of = |o: &IntOption| value(o.name).and_then(|v| v.parse().ok()).unwrap_or(o.default);
        self.options.iter().map(of).collect()
    }
}

/// A column of an index of a search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchColumn {
    /// Its name.
    pub name: String,
    /// Its type.
    pub type_oid: Oid,
}

/// Makes what an index of a search does, from its columns and the options written for it.
pub type OpenIndex =
    fn(&mut Session, &[SearchColumn], &[(String, String)]) -> SqlResult<Rc<dyn SearchIndex>>;

/// A method that gives the rows whose columns meet a search, the best first.
#[derive(Clone, Copy, Debug)]
pub struct SearchMethod {
    /// Its name.
    pub name: &'static str,
    /// The names of the options of its indexes, which are texts.
    pub options: &'static [&'static str],
    /// The strategies that are a search. A condition of another one only leaves rows out: the method may give rows that
    /// do not meet it, which are looked at again.
    pub searches: &'static [u16],
    /// The function of the extension, by its name in the library, that gives the score of a row of a table. The rows
    /// come from the most to the least.
    pub score: &'static str,
    /// Opens an index. It fails if the index cannot be.
    pub open: OpenIndex,
}

/// The entries of a snapshot, one at a time: the key of a row and what the method kept of it.
pub type Entries<'a> = dyn FnMut(&mut Session) -> SqlResult<Option<(Vec<u8>, Vec<u8>)>> + 'a;

/// A row that a search found.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    /// Its key.
    pub key: Vec<u8>,
    /// What the method kept of it; nothing for a method by distance.
    pub entry: Rc<[u8]>,
    /// Its score: more is better.
    pub score: f32,
}

/// What an index of a search does.
pub trait SearchIndex: Debug {
    /// The method's own value, for its functions.
    fn as_any(&self) -> &dyn Any;
    /// What it keeps of a row, from the values of its columns; `None` when nobody can find it.
    fn entry(&self, s: &mut Session, values: &[Option<Datum>]) -> SqlResult<Option<Vec<u8>>>;
    /// The part of [`SearchIndex::entry`] that is worked out again without asking anybody: two rows with the same one have
    /// the same entry.
    fn name_of(&self, s: &mut Session, values: &[Option<Datum>]) -> SqlResult<Option<Vec<u8>>> {
        self.entry(s, values)
    }
    /// That part of an entry already made.
    fn name_in(&self, entry: &[u8]) -> SqlResult<Vec<u8>> {
        Ok(entry.to_vec())
    }
    /// Whether [`SearchIndex::entry`] asks somebody for what [`SearchIndex::name_of`] does without, as the vector of a text:
    /// then the entry of a row is only made when its name is new.
    fn asks(&self) -> bool {
        false
    }
    /// The conditions with all that a session has to work out, so that [`SearchRows::find`] does not need one.
    fn prepare(&self, s: &mut Session, keys: &[ScanKey]) -> SqlResult<Vec<ScanKey>>;
    /// Where the rows are looked for, without any.
    fn rows(&self) -> Box<dyn SearchRows>;
}

/// The rows of an index of a search, or of one by distance, as they are looked for. One by distance gets the bytes of the
/// values, one condition with the value they have to be near to, and scores that are the distances with their sign changed. The store fills it with the entries of the index and keeps it
/// from one search to the next.
pub trait SearchRows: Debug {
    /// Changes what is kept of a row; `None` takes it out.
    fn put(&mut self, key: &[u8], entry: Option<&[u8]>) -> SqlResult<()>;
    /// What is kept of a row.
    fn entry(&self, key: &[u8]) -> SqlResult<Option<Vec<u8>>>;
    /// The rows that meet all the conditions, the best first; no more than `most`. For a search, fewer of them are the first
    /// ones of more of them. By distance, some of the nearest may be missing unless all of them are asked for.
    fn find(&self, keys: &[ScanKey], most: Option<usize>) -> SqlResult<Vec<Match>>;
    /// Does a part of the work left to look faster, after the changes that stay.
    fn settle(&mut self) -> SqlResult<()> {
        Ok(())
    }
    /// About how many bytes it takes.
    fn bytes(&self) -> u64;
}

/// An access method of an extension.
#[derive(Clone, Copy, Debug)]
pub enum ExtensionMethod {
    /// By distance.
    Distance(DistanceMethod),
    /// By a search.
    Search(SearchMethod),
}

impl ExtensionMethod {
    /// An option of its indexes, by its name.
    pub fn option(&self, name: &str) -> Option<MethodOption> {
        match self {
            ExtensionMethod::Distance(m) => {
                m.options.iter().find(|o| o.name == name).map(|o| MethodOption::Int(*o))
            }
            ExtensionMethod::Search(m) => {
                m.options.iter().find(|o| **o == name).map(|o| MethodOption::Text(o))
            }
        }
    }
}

/// What the handler of an access method of an extension leaves in its call.
#[derive(Clone, Copy, Debug, Default)]
pub struct MethodAnswer(pub Option<ExtensionMethod>);

/// What a support function that says a type leaves in its call.
#[derive(Clone, Copy, Debug, Default)]
pub struct TypeAnswer(pub Option<DistanceType>);

/// The access method that the function of an extension makes (`pg_am.amhandler`).
pub fn extension_method(s: &mut Session, handler: Oid) -> SqlResult<ExtensionMethod> {
    let answer = call(s, handler, Oid::INVALID, &[Some(PLACEHOLDER)], &None, MethodAnswer(None));
    answer?.1.0.ok_or_else(|| {
        let text = format!(
            "index access method handler function {handler} did not return an IndexAmRoutine struct"
        );
        SqlError::internal(text)
    })
}

/// What an index keeps of a row of its table.
pub type NameOf = Rc<dyn Fn(&mut Session, &Row) -> SqlResult<Option<Vec<u8>>>>;

/// A search of the transaction, for the functions that say how well a row meets it.
#[derive(Clone)]
pub struct Search {
    /// The table.
    pub relation: Oid,
    /// The index.
    pub index_oid: Oid,
    /// What the index does.
    pub index: Rc<dyn SearchIndex>,
    /// The part of what it keeps of a row that names it ([`SearchIndex::name_of`]).
    pub name_of: NameOf,
    /// The conditions.
    pub keys: Vec<ScanKey>,
    /// The conditions as [`SearchIndex::prepare`] left them.
    pub prepared: Vec<ScanKey>,
    /// The rows found, by their names: two rows with the same one have the same score.
    pub found: Rc<BTreeMap<Vec<u8>, Found>>,
}

/// What a search found of a row.
#[derive(Clone, Debug)]
pub struct Found {
    /// What the index keeps of it.
    pub entry: Rc<[u8]>,
    /// How well it meets the search.
    pub score: f32,
}

/// The rows found by their names, for [`Search::found`].
///
/// # Errors
///
/// An entry is wrong.
pub fn by_name(
    index: &dyn SearchIndex,
    found: &[Match],
) -> SqlResult<Rc<BTreeMap<Vec<u8>, Found>>> {
    let named = found
        .iter()
        .map(|m| Ok((index.name_in(&m.entry)?, Found { entry: m.entry.clone(), score: m.score })));
    named.collect::<SqlResult<_>>().map(Rc::new)
}

/// The last searches of the transaction, the last one at the end. In a slot of the session.
#[derive(Default)]
pub struct Searches(Vec<Search>);

/// The searches a transaction remembers.
const MOST_SEARCHES: usize = 16;

impl Searches {
    /// Remembers a search in the place of an earlier one with the same conditions.
    pub fn remember(&mut self, search: Search) {
        self.0.retain(|old| old.index_oid != search.index_oid || !same(&old.keys, &search.keys));
        if self.0.len() == MOST_SEARCHES {
            self.0.remove(0);
        }
        self.0.push(search);
    }

    /// Those of a table, the last one first.
    pub fn of(&self, relation: Oid) -> Vec<Search> {
        self.0.iter().rev().filter(|s| s.relation == relation).cloned().collect()
    }

    /// Those of any table, the last one first.
    pub fn all(&self) -> Vec<Search> {
        self.0.iter().rev().cloned().collect()
    }

    /// Forgets all of them: the transaction ended.
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn same(a: &[ScanKey], b: &[ScanKey]) -> bool {
    let one = |k: &ScanKey| (k.column, k.strategy, k.argument.clone());
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| one(a) == one(b))
}
