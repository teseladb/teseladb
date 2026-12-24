//! How the access methods of 032 call the support functions of a class of operators (GIN, GiST, SP-GiST and BRIN).
//!
//! In the reference these functions take pointers to structs of the method. Here the struct travels in
//! `FnState::context`: the function reads it with [`context`] and leaves its results in it. The arguments keep the places
//! `pg_proc` declares; those of type `internal` hold a placeholder, so that a strict function is called. The names of the
//! fields follow the structs of the reference.

use std::any::Any;
use std::cell::{Ref, RefCell, RefMut};
use std::ops::RangeInclusive;
use std::rc::Rc;

use crate::HashMap;
use crate::catalog_data::ids::{CacheId, pg_amop, pg_operator};
use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::fmgr::{FnCall, FnState};
use crate::services::ScanKey;
use crate::session::Session;
use crate::states;

/// What fills an argument of type `internal`.
pub const PLACEHOLDER: Datum = Datum::Bool(false);

/// What the opclass keeps with an item for its own use, such as a query taken apart.
pub type Extra = Option<Rc<dyn Any>>;

/// A support call: the options of the class of operators and the struct of the call.
pub struct Support<T> {
    /// The options given to the class in the index, in the form its options function makes.
    pub options: Extra,
    /// The struct.
    pub data: RefCell<T>,
}

/// The struct of a call. An error when the function was not called by an access method.
pub fn context<T: 'static>(call: &FnCall<'_>) -> SqlResult<Rc<Support<T>>> {
    let context = call.state.context.clone();
    context.and_then(|c| c.downcast::<Support<T>>().ok()).ok_or_else(|| {
        SqlError::internal(format!("function {} called outside an index", call.info.name))
    })
}

impl<T> Support<T> {
    /// The struct, to read it.
    pub fn get(&self) -> Ref<'_, T> {
        self.data.borrow()
    }

    /// The struct, to write its results.
    pub fn set(&self) -> RefMut<'_, T> {
        self.data.borrow_mut()
    }
}

/// Calls a support function with a struct and gives its result and the struct as the function left it.
pub fn call<T: 'static>(
    s: &mut Session,
    function: Oid,
    collation: Oid,
    args: &[Option<Datum>],
    options: &Extra,
    data: T,
) -> SqlResult<(Option<Datum>, T)> {
    let info = s.function(function)?;
    let support = Rc::new(Support { options: options.clone(), data: RefCell::new(data) });
    let mut state = FnState { context: Some(support.clone()), ..FnState::default() };
    let result = s.invoke(&mut FnCall { args, collation, info: &info, state: &mut state })?;
    drop(state);
    let support = Rc::try_unwrap(support).map_err(|_| {
        SqlError::internal(format!("function {} kept the struct of its call", info.name))
    })?;
    Ok((result, support.data.into_inner()))
}

/// GIN, proc 2 (`extractValue`). Argument 0 is the value; the result of the function is not looked at.
#[derive(Clone, Debug, Default)]
pub struct GinValue {
    /// The keys of the value; `None` is a null key.
    pub keys: Vec<Option<Datum>>,
}

/// How a GIN query with no key, or with some, looks for rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GinSearchMode {
    /// Only rows with one of the keys.
    #[default]
    Default,
    /// Rows without keys too.
    IncludeEmpty,
    /// Every row that is not null.
    All,
}

/// GIN, proc 3 (`extractQuery`). Arguments: the query, a placeholder and the strategy (`int2`).
#[derive(Clone, Default)]
pub struct GinQuery {
    /// The keys to look for.
    pub keys: Vec<Option<Datum>>,
    /// The keys that match a range of keys; empty when none does.
    pub partial: Vec<bool>,
    /// What the other functions get back for each key; empty when nothing.
    pub extra: Vec<Extra>,
    /// The mode.
    pub search_mode: GinSearchMode,
}

/// An answer that can be unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ternary {
    /// No.
    #[default]
    False,
    /// Yes.
    True,
    /// Either.
    Maybe,
}

/// GIN, procs 4 (`consistent`) and 6 (`triConsistent`). Arguments: a placeholder, the strategy (`int2`), the query, the
/// number of keys (`int4`) and placeholders. Proc 4 returns a boolean and sets `recheck`; proc 6 leaves its answer in
/// `answer`.
#[derive(Clone, Default)]
pub struct GinConsistent {
    /// Whether the row has each key.
    pub check: Vec<Ternary>,
    /// The keys of the query.
    pub keys: Vec<Option<Datum>>,
    /// What `extractQuery` left for each key.
    pub extra: Vec<Extra>,
    /// Whether the condition has to be evaluated on the row.
    pub recheck: bool,
    /// The answer of proc 6.
    pub answer: Ternary,
}

/// GIN, proc 5 (`comparePartial`). Arguments: the partial key, the key of the index, the strategy (`int2`) and a
/// placeholder. Returns 0 for a match, less than 0 to go on and more than 0 to stop.
#[derive(Clone, Default)]
pub struct GinPartial {
    /// What `extractQuery` left for the key.
    pub extra: Extra,
}

/// GiST, procs 1 (`consistent`) and 8 (`distance`). Arguments: a placeholder, the query, the strategy (`int2`), the
/// subtype (`oid`) and a placeholder. Proc 1 returns a boolean and proc 8 a `float8`.
#[derive(Clone, Debug)]
pub struct GistConsistent {
    /// The key, as `decompress` gives it.
    pub key: Datum,
    /// Whether the key is of a row and not of a page.
    pub leaf: bool,
    /// Whether the condition or the distance has to be worked out on the row. It starts true.
    pub recheck: bool,
}

/// GiST, proc 2 (`union`). Arguments: placeholders. Returns the key that holds them all.
#[derive(Clone, Debug, Default)]
pub struct GistUnion {
    /// The keys, at least one.
    pub entries: Vec<Datum>,
}

/// GiST, procs 3 (`compress`), 4 (`decompress`) and 9 (`fetch`). Argument: a placeholder. The function changes `key`, or
/// leaves it when it has nothing to do.
#[derive(Clone, Debug)]
pub struct GistEntry {
    /// The key.
    pub key: Datum,
    /// Whether it is of a row.
    pub leaf: bool,
}

/// GiST, proc 5 (`penalty`). Arguments: placeholders.
#[derive(Clone, Debug)]
pub struct GistPenalty {
    /// The key of the page.
    pub original: Datum,
    /// The key to add.
    pub new: Datum,
    /// What it costs to add it there.
    pub penalty: f32,
}

/// GiST, proc 6 (`picksplit`). Arguments: placeholders.
#[derive(Clone, Debug, Default)]
pub struct GistSplit {
    /// The keys to split.
    pub entries: Vec<Datum>,
    /// The places in `entries`, from 0, of those that go to the left page.
    pub left: Vec<usize>,
    /// Of those that go to the right page.
    pub right: Vec<usize>,
    /// The key that holds those of the left.
    pub left_key: Option<Datum>,
    /// The key that holds those of the right.
    pub right_key: Option<Datum>,
}

/// GiST, proc 7 (`same`). Arguments: the two keys and a placeholder.
#[derive(Clone, Debug, Default)]
pub struct GistSame {
    /// Whether they are the same.
    pub same: bool,
}

/// The options function of a class (GIN 7, GiST 10, SP-GiST 6, BRIN 5). Argument: a placeholder.
#[derive(Clone, Default)]
pub struct OpclassOptions {
    /// The options given, each a name and its text.
    pub given: Vec<(String, String)>,
    /// What the function makes of them, which the other functions get as `Support::options`.
    pub made: Extra,
}

impl OpclassOptions {
    /// The value of the only option of a class, which is an integer.
    pub fn only_integer(
        &self,
        option: &str,
        default: i32,
        range: RangeInclusive<i32>,
    ) -> SqlResult<i32> {
        let wrong = |message: String| SqlError::new(states::INVALID_PARAMETER_VALUE, message);
        let mut value = None;
        for (name, text) in &self.given {
            if name != option {
                return Err(wrong(format!("unrecognized parameter \"{name}\"")));
            }
            if value.is_some() {
                return Err(wrong(format!("parameter \"{name}\" specified more than once")));
            }
            let read = option_integer(text).ok_or_else(|| {
                wrong(format!("invalid value for integer option \"{name}\": {text}"))
            })?;
            if !range.contains(&read) {
                let (min, max) = (range.start(), range.end());
                return Err(wrong(format!("value {text} out of bounds for option \"{name}\""))
                    .detail(format!("Valid values are between \"{min}\" and \"{max}\".")));
            }
            value = Some(read);
        }
        Ok(value.unwrap_or(default))
    }
}

/// An integer as the options are written: in decimal, octal after a 0, hexadecimal after `0x`, or with decimals, rounded.
fn option_integer(text: &str) -> Option<i32> {
    let text = text.trim_ascii();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(digits) => (-1, digits),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let is_octal = digits.len() > 1 && digits.starts_with('0');
    let value = if let Some(hex) = digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()?
    } else if is_octal && digits.bytes().all(|b| b.is_ascii_digit()) {
        i64::from_str_radix(digits, 8).ok()?
    } else {
        let value = digits.parse::<f64>().ok()?.round_ties_even();
        (value <= f64::from(i32::MAX) + 1.0).then_some(value as i64)?
    };
    i32::try_from(value * sign).ok()
}

/// SP-GiST, proc 1 (`config`). Arguments: placeholders.
#[derive(Clone, Debug, Default)]
pub struct SpgConfig {
    /// The type of the column.
    pub attribute: Oid,
    /// The type of the prefixes of the inner tuples.
    pub prefix: Oid,
    /// The type of the labels of the nodes, `void` without labels.
    pub label: Oid,
    /// The type of the leaves; 0 is that of the column.
    pub leaf: Oid,
    /// Whether the value can be made again from the index.
    pub can_return_data: bool,
    /// Whether the class shortens values longer than a page.
    pub long_values_ok: bool,
}

/// An inner tuple of SP-GiST, as its functions see it.
#[derive(Clone, Debug, Default)]
pub struct SpgInner {
    /// Whether its nodes are all the same.
    pub all_the_same: bool,
    /// Its prefix.
    pub prefix: Option<Datum>,
    /// The labels of its nodes; `None` for a node without label.
    pub labels: Vec<Option<Datum>>,
}

/// SP-GiST, proc 2 (`choose`). Arguments: placeholders.
#[derive(Clone, Debug)]
pub struct SpgChoose {
    /// The value to add.
    pub datum: Datum,
    /// What of it is left to store in the leaf.
    pub leaf: Datum,
    /// The level.
    pub level: i32,
    /// The tuple.
    pub inner: SpgInner,
    /// The answer.
    pub action: Option<SpgAction>,
}

/// What `choose` decides.
#[derive(Clone, Debug)]
pub enum SpgAction {
    /// Go down a node.
    Match {
        /// The node.
        node: usize,
        /// How much the level grows.
        level_add: i32,
        /// What is left to store.
        rest: Datum,
    },
    /// Add a node.
    Add {
        /// Its label.
        label: Option<Datum>,
        /// Its place.
        node: usize,
    },
    /// Split the tuple in two.
    Split {
        /// The prefix of the upper tuple.
        prefix: Option<Datum>,
        /// The labels of its nodes.
        labels: Vec<Option<Datum>>,
        /// The node that gets the lower tuple.
        child: usize,
        /// The prefix of the lower tuple.
        postfix: Option<Datum>,
    },
}

/// SP-GiST, proc 3 (`picksplit`). Arguments: placeholders.
#[derive(Clone, Debug, Default)]
pub struct SpgPickSplit {
    /// The leaves.
    pub datums: Vec<Datum>,
    /// The level.
    pub level: i32,
    /// The prefix of the new tuple.
    pub prefix: Option<Datum>,
    /// How many nodes it has.
    pub nodes: usize,
    /// Their labels; empty when they have none.
    pub labels: Vec<Option<Datum>>,
    /// The node of each leaf.
    pub map: Vec<usize>,
    /// What each leaf stores.
    pub leaves: Vec<Datum>,
}

/// What a scan of SP-GiST carries down the tree.
#[derive(Clone, Default)]
pub struct SpgPath {
    /// The value as far as it is made again.
    pub reconstructed: Option<Datum>,
    /// What the class carries.
    pub traversal: Extra,
    /// The level.
    pub level: i32,
}

/// SP-GiST, proc 4 (`inner_consistent`). Arguments: placeholders.
#[derive(Clone, Default)]
pub struct SpgInnerConsistent {
    /// The conditions.
    pub keys: Rc<[ScanKey]>,
    /// The operators the scan is ordered by.
    pub order_by: Rc<[ScanKey]>,
    /// Where the scan is.
    pub path: SpgPath,
    /// Whether the value has to be made again.
    pub return_data: bool,
    /// The tuple.
    pub inner: SpgInner,
    /// The nodes to go down.
    pub visit: Vec<SpgVisit>,
}

/// A node a scan of SP-GiST goes down.
#[derive(Clone, Default)]
pub struct SpgVisit {
    /// The node.
    pub node: usize,
    /// How much the level grows.
    pub level_add: i32,
    /// The value as far as it is made again.
    pub reconstructed: Option<Datum>,
    /// What the class carries.
    pub traversal: Extra,
    /// The distances, one for each order.
    pub distances: Vec<f64>,
}

/// SP-GiST, proc 5 (`leaf_consistent`). Arguments: placeholders. Returns a boolean.
#[derive(Clone, Default)]
pub struct SpgLeafConsistent {
    /// The conditions.
    pub keys: Rc<[ScanKey]>,
    /// The operators the scan is ordered by.
    pub order_by: Rc<[ScanKey]>,
    /// Where the scan is.
    pub path: SpgPath,
    /// Whether the value has to be made again.
    pub return_data: bool,
    /// What the leaf stores.
    pub leaf: Option<Datum>,
    /// The value made again.
    pub value: Option<Datum>,
    /// Whether the conditions have to be evaluated on the row.
    pub recheck: bool,
    /// Whether the distances have to be worked out on the row.
    pub recheck_distances: bool,
    /// The distances, one for each order.
    pub distances: Vec<f64>,
}

/// BRIN, proc 1 (`opcInfo`). Argument: the type of the column (`oid`).
#[derive(Clone, Default)]
pub struct BrinOpcInfo {
    /// The types of what a summary holds.
    pub stored: Vec<Oid>,
    /// Whether the method deals with the nulls.
    pub regular_nulls: bool,
}

/// The summary of a column of some rows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BrinValues {
    /// The column of the index, from 1.
    pub attribute: i16,
    /// Whether there is a null.
    pub has_nulls: bool,
    /// Whether there are only nulls.
    pub all_nulls: bool,
    /// What the class holds; empty while there are only nulls.
    pub values: Vec<Option<Datum>>,
}

/// The class of operators of a column of a BRIN index, whose functions look for its operators and its own functions.
#[derive(Clone, Debug, Default)]
pub struct BrinClass {
    /// The family.
    pub family: Oid,
    /// The support functions, by their number.
    pub functions: Rc<[Option<Oid>]>,
    /// `pages_per_range` of the index.
    pub pages_per_range: u32,
    /// The functions of the operators found so far, by the type on the right and the strategy.
    pub operators: Rc<RefCell<HashMap<(Oid, u16), Oid>>>,
}

impl BrinClass {
    /// One of the support functions the class adds to those of the method.
    pub fn function(&self, number: usize) -> Option<Oid> {
        self.functions.get(number).copied().flatten()
    }

    /// The function of the operator of a strategy between the type of the column and another.
    pub fn operator(
        &self,
        s: &mut Session,
        (left, right): (Oid, Oid),
        strategy: u16,
    ) -> SqlResult<Oid> {
        if let Some(known) = self.operators.borrow().get(&(right, strategy)) {
            return Ok(*known);
        }
        let family = self.family;
        let key = [family.into(), left.into(), right.into(), (strategy as i16).into()];
        let row = s.lookup(CacheId::Amopstrategy, &key)?.ok_or_else(|| {
            SqlError::internal(format!(
                "missing operator {strategy}({left},{right}) in opfamily {family}"
            ))
        })?;
        let operator = s.need(CacheId::Operoid, &[row.oid(pg_amop::AMOPOPR)?.into()])?;
        let function = operator.oid(pg_operator::OPRCODE)?;
        self.operators.borrow_mut().insert((right, strategy), function);
        Ok(function)
    }
}

/// BRIN, proc 2 (`addValue`). Arguments: placeholders, the value and whether it is null. Returns whether it changed.
/// Proc 4 (`union`), whose arguments are placeholders, adds `other` to `column`.
#[derive(Clone, Default)]
pub struct BrinAdd {
    /// The type of the column.
    pub type_oid: Oid,
    /// The summary.
    pub column: BrinValues,
    /// The summary to add, in `union`.
    pub other: BrinValues,
    /// The class.
    pub class: BrinClass,
    /// What the class keeps between the values it adds, instead of taking `column` apart each time.
    pub memory: Extra,
    /// Asks the class, which keeps something in `memory`, to leave it in `column`. There is no value to add.
    pub finish: bool,
}

/// BRIN, proc 3 (`consistent`). Arguments: placeholders and the number of keys (`int4`). Returns a boolean: whether a row
/// of the summary can meet every condition.
#[derive(Clone, Default)]
pub struct BrinConsistent {
    /// The type of the column.
    pub type_oid: Oid,
    /// The summary.
    pub column: BrinValues,
    /// The conditions on the column.
    pub keys: Rc<[ScanKey]>,
    /// The class.
    pub class: BrinClass,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_integer_option_is_written_in_several_ways() {
        let read = |text: &str| {
            let given = vec![("siglen".to_owned(), text.to_owned())];
            OpclassOptions { given, made: None }.only_integer("siglen", 7, 1..=100).ok()
        };
        assert_eq!(["12", " 0x10 ", "010", "2.5", "+3"].map(read), [12, 16, 8, 2, 3].map(Some));
        assert_eq!(["", "a", "-1", "101", "08", "1e99"].map(read), [None; 6]);
        assert_eq!(OpclassOptions::default().only_integer("siglen", 7, 1..=100).ok(), Some(7));
    }
}
