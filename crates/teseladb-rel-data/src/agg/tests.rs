//! Runs the aggregates as the executor does: over all the rows, in two halves that travel as bytes, and over a frame that moves.

use std::any::Any;
use std::cmp::Ordering;
use std::rc::Rc;

use teseladb_rel_core::fmgr::AggState;
use teseladb_rel_core::ids::pg_aggregate as a;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::window::{OrderedSet, RowSort, SortColumn};
use teseladb_rel_core::{
    CacheId, Datum, FnCall, FnInfo, FnState, Oid, Row, Session, SqlResult, functions as f,
};

use super::ordered_set::function_of;
use crate::testing::{Test, Value, describe};

/// Rows sorted in memory.
struct Sort {
    order: Vec<(SortColumn, Oid)>,
    rows: Vec<Row>,
    at: usize,
}

impl Sort {
    fn compare(&self, s: &mut Session, a: &Row, b: &Row) -> SqlResult<Ordering> {
        for (column, less) in &self.order {
            let (x, y) = (a.get(column.column), b.get(column.column));
            let nulls = x.is_none().cmp(&y.is_none());
            let order = match (x, y) {
                (Some(x), Some(y)) => {
                    let mut is_less = |x: &Datum, y: &Datum| {
                        s.call(*less, column.collation, &[Some(x.clone()), Some(y.clone())])
                    };
                    if is_less(x, y)? == Some(true.into()) {
                        Ordering::Less
                    } else if is_less(y, x)? == Some(true.into()) {
                        Ordering::Greater
                    } else {
                        Ordering::Equal
                    }
                }
                _ if column.nulls_first => nulls.reverse(),
                _ => nulls,
            };
            if order.is_ne() {
                return Ok(order);
            }
        }
        Ok(Ordering::Equal)
    }
}

impl RowSort for Sort {
    fn push(&mut self, s: &mut Session, row: Row) -> SqlResult<()> {
        let mut at = self.rows.len();
        while at > 0 && self.compare(s, &self.rows[at - 1], &row)?.is_gt() {
            at -= 1;
        }
        self.rows.insert(at, row);
        Ok(())
    }

    fn finish(&mut self, _: &mut Session) -> SqlResult<()> {
        Ok(())
    }

    fn next(&mut self, _: &mut Session) -> SqlResult<Option<Row>> {
        self.at += 1;
        Ok(self.rows.get(self.at - 1).cloned())
    }

    fn rewind(&mut self, _: &mut Session) -> SqlResult<()> {
        self.at = 0;
        Ok(())
    }
}

fn sort(s: &mut Session, columns: &[SortColumn]) -> SqlResult<Box<dyn RowSort>> {
    let mut order = Vec::new();
    for column in columns {
        order.push((*column, function_of(s, column.operator)?));
    }
    Ok(Box::new(Sort { order, rows: Vec::new(), at: 0 }))
}

/// The state of a group. One of type `internal` is only in `own`.
#[derive(Default)]
struct State {
    value: Value,
    own: Option<Box<dyn Any>>,
    /// The rows it has.
    rows: usize,
}

impl State {
    /// How a function is given it.
    fn as_argument(&self) -> Value {
        if self.own.is_some() { Some(true.into()) } else { self.value.clone() }
    }
}

/// The functions of an aggregate, for all the rows or for a frame that moves.
struct Functions {
    transition: Oid,
    inverse: Oid,
    last: Oid,
    last_has_all: bool,
    state_type: Oid,
    initial: Value,
}

struct Aggregate<'a> {
    test: &'a mut Test,
    row: Rc<Row>,
    types: Vec<Oid>,
    direct: Vec<Value>,
    result_type: Oid,
    set: Option<Rc<OrderedSet>>,
}

impl Aggregate<'_> {
    fn functions(&mut self, state_type: Oid, moving: bool) -> Functions {
        let row = self.row.clone();
        let of = |plain: i16, moves: i16| row.oid(if moving { moves } else { plain }).unwrap();
        let (initial, extra) = if moving {
            (a::AGGMINITVAL, a::AGGMFINALEXTRA)
        } else {
            (a::AGGINITVAL, a::AGGFINALEXTRA)
        };
        let state_type = if moving { of(0, a::AGGMTRANSTYPE) } else { state_type };
        let initial = row.get(initial).map(|text| text.as_str().unwrap().to_owned());
        Functions {
            transition: of(a::AGGTRANSFN, a::AGGMTRANSFN),
            inverse: if moving { of(0, a::AGGMINVTRANSFN) } else { Oid::INVALID },
            last: of(a::AGGFINALFN, a::AGGMFINALFN),
            last_has_all: row.bool(extra).unwrap(),
            state_type,
            initial: initial.and_then(|text| self.test.val(state_type, &text)),
        }
    }

    /// Calls a function of the aggregate, which finds its own state and maybe the one of another group.
    fn call(
        &mut self,
        function: Oid,
        types: &[Oid],
        result_type: Oid,
        args: &[Value],
        (own, other): (&mut Option<Box<dyn Any>>, Option<Box<dyn Any>>),
    ) -> SqlResult<Value> {
        let s = self.test.s();
        let info = s.function(function)?;
        if info.strict && args.iter().any(Option::is_none) {
            return Ok(None);
        }
        let info = FnInfo { arg_types: types.to_vec(), result_type, ..(*info).clone() };
        let agg = AggState {
            internal: own.take(),
            input_types: self.types.clone(),
            direct_args: self.direct.len(),
            window: false,
        };
        let context = self.set.clone().map(|set| set as Rc<dyn Any>);
        let state = &mut FnState { extra: other, agg: Some(agg), context, ..FnState::default() };
        let call = &mut FnCall { args, collation: Oid(100), info: &info, state };
        let result = s.invoke(call);
        *own = call.state.agg.take().and_then(|agg| agg.internal);
        result
    }

    fn start(&self, of: &Functions) -> State {
        State { value: of.initial.clone(), ..State::default() }
    }

    fn types_of_rows(&self, of: &Functions) -> Vec<Oid> {
        let rows = self.types[self.direct.len()..].iter();
        std::iter::once(of.state_type).chain(rows.copied()).collect()
    }

    fn is_strict(&mut self, function: Oid) -> bool {
        self.test.s().function(function).unwrap().strict
    }

    fn add(&mut self, of: &Functions, state: &mut State, row: &[Value]) -> SqlResult<()> {
        if self.is_strict(of.transition) {
            if row.iter().any(Option::is_none) {
                return Ok(());
            }
            if state.value.is_none() && state.own.is_none() && of.initial.is_none() {
                state.value.clone_from(&row[0]);
                state.rows += 1;
                return Ok(());
            }
        }
        state.rows += 1;
        let types = self.types_of_rows(of);
        let args = [&[state.as_argument()], row].concat();
        let own = (&mut state.own, None);
        state.value = self.call(of.transition, &types, of.state_type, &args, own)?;
        Ok(())
    }

    /// Takes a row out; `false` if the state has to be made again.
    fn remove(&mut self, of: &Functions, state: &mut State, row: &[Value]) -> SqlResult<bool> {
        if self.is_strict(of.transition) && row.iter().any(Option::is_none) {
            return Ok(true);
        }
        state.rows -= 1;
        if state.rows == 0 {
            *state = self.start(of);
            return Ok(true);
        }
        let types = self.types_of_rows(of);
        let args = [&[state.as_argument()], row].concat();
        let own = (&mut state.own, None);
        state.value = self.call(of.inverse, &types, of.state_type, &args, own)?;
        Ok(state.value.is_some() || state.own.is_some())
    }

    fn end(&mut self, of: &Functions, state: &mut State) -> SqlResult<String> {
        let mut value = state.value.clone();
        if of.last.is_valid() {
            let mut args = [&[state.as_argument()], &self.direct[..]].concat();
            if of.last_has_all {
                args.resize(self.types.len() + 1, None);
            }
            let types = std::iter::once(of.state_type).chain(self.types.clone());
            let types: Vec<Oid> = types.take(args.len()).collect();
            value = self.call(of.last, &types, self.result_type, &args, (&mut state.own, None))?;
        }
        Ok(value.map_or("\\N".into(), |v| self.test.show(self.result_type, &Some(v))))
    }

    fn whole(&mut self, of: &Functions, rows: &[Vec<Value>]) -> SqlResult<String> {
        let mut state = self.start(of);
        for row in rows {
            self.add(of, &mut state, row)?;
        }
        self.end(of, &mut state)
    }

    fn in_halves(&mut self, of: &Functions, rows: &[Vec<Value>]) -> SqlResult<String> {
        let combine = self.row.oid(a::AGGCOMBINEFN)?;
        let (serialize, read) = (self.row.oid(a::AGGSERIALFN)?, self.row.oid(a::AGGDESERIALFN)?);
        let (mut first, mut second) = (self.start(of), self.start(of));
        let (left, right) = rows.split_at(rows.len() / 2);
        for row in left {
            self.add(of, &mut first, row)?;
        }
        for row in right {
            self.add(of, &mut second, row)?;
        }
        let state_type = of.state_type;
        if serialize.is_valid() {
            let args = [second.as_argument()];
            let own = (&mut second.own, None);
            let bytes = self.call(serialize, &[state_type], t::BYTEAOID, &args, own)?;
            second = State::default();
            let args = [bytes, Some(true.into())];
            let types = [t::BYTEAOID, state_type];
            self.call(read, &types, state_type, &args, (&mut second.own, None))?;
        }
        if self.is_strict(combine) && (first.value.is_none() || second.value.is_none()) {
            first.value = first.value.or(second.value);
        } else {
            let args = [first.as_argument(), second.as_argument()];
            let own = (&mut first.own, second.own);
            first.value = self.call(combine, &[state_type; 2], state_type, &args, own)?;
        }
        self.end(of, &mut first)
    }

    /// The results of the frames of each row and the two before it.
    fn moving(&mut self, of: &Functions, rows: &[Vec<Value>]) -> SqlResult<String> {
        let mut state = self.start(of);
        let mut results = Vec::new();
        for n in 0..rows.len() {
            let from = n.saturating_sub(2);
            if n > 2 && !self.remove(of, &mut state, &rows[n - 3])? {
                state = self.start(of);
                for row in &rows[from..n] {
                    self.add(of, &mut state, row)?;
                }
            }
            self.add(of, &mut state, &rows[n])?;
            results.push(self.end(of, &mut state)?);
        }
        Ok(results.join(";;"))
    }
}

/// Whether two results are the same, but for the last digits of numbers whose sums were made in another order.
fn is_near(a: &str, b: &str) -> bool {
    let numbers = (a.parse::<f64>(), b.parse::<f64>());
    a == b || matches!(numbers, (Ok(x), Ok(y)) if (x - y).abs() <= 1e-9 * x.abs().max(y.abs()))
}

fn read(test: &mut Test, types: &[Oid], cells: &str) -> Vec<Value> {
    let cells = types.iter().zip(cells.split('|'));
    cells.map(|(of, x)| if x == "\\N" { None } else { test.val(*of, x) }).collect()
}

fn oid(text: &str) -> Oid {
    Oid(text.parse().unwrap())
}

fn sort_column((n, text): (usize, &str), types: &[Oid]) -> SortColumn {
    let [operator, equality, nulls] = text.split(':').collect::<Vec<_>>()[..] else { panic!() };
    SortColumn {
        column: n as i16 + 1,
        type_oid: types[n],
        operator: oid(operator),
        equality: oid(equality),
        collation: Oid(100),
        nulls_first: nulls == "f",
    }
}

fn check(test: &mut Test, line: &str, wrong: &mut Vec<String>) {
    let [aggregate, state, result, types, count, order, direct, rows, body, wanted, frames] =
        line.split('\t').collect::<Vec<_>>()[..]
    else {
        panic!("{line}")
    };
    let row = test.s().lookup(CacheId::Aggfnoid, &[oid(aggregate).into()]).unwrap().unwrap();
    let types: Vec<Oid> = types.split_whitespace().map(oid).collect();
    let (direct_types, row_types) = types.split_at(count.parse().unwrap());
    let direct = read(test, direct_types, direct);
    let mut read_rows = Vec::new();
    if rows != "0" {
        read_rows.extend(body.split(";;").map(|cells| read(test, row_types, cells)));
    }
    let kind = row.char(a::AGGKIND).unwrap();
    let set = (kind != a::AGGKIND_NORMAL).then(|| {
        let order = order.split(' ').enumerate().map(|c| sort_column(c, row_types)).collect();
        Rc::new(OrderedSet { kind, shared: false, types: row_types.to_vec(), order, sort })
    });
    let combines = row.oid(a::AGGCOMBINEFN).unwrap().is_valid();
    let result_type = oid(result);
    let mut aggregate = Aggregate { test, row, types, direct, result_type, set };
    let functions = aggregate.functions(oid(state), false);
    let text = |given: SqlResult<String>| given.unwrap_or_else(|e| format!("!{}", describe(e)));
    let given = text(aggregate.whole(&functions, &read_rows));
    // The reference of the answers is on arm64, where `sum += a * b` has one rounding and not two as on x86_64 and here. The
    // rows cannot be chosen so that it does not show in the squares and in the products.
    let squares = aggregate.types.iter().all(|of| *of == t::FLOAT8OID);
    if given != wanted && !(squares && is_near(&given, wanted)) {
        wrong.push(format!("{line}\n    gives {given}"));
    }
    if combines {
        let given = text(aggregate.in_halves(&functions, &read_rows));
        if !is_near(&given, wanted) {
            wrong.push(format!("{line}\n    in halves gives {given}"));
        }
    }
    if !frames.is_empty() {
        let functions = aggregate.functions(oid(state), true);
        let given = text(aggregate.moving(&functions, &read_rows));
        if given != frames {
            wrong.push(format!("{line}\n    moving gives {given}"));
        }
    }
}

/// The answers are of the reference, over rows made at random (`tests/aggregates.py`).
#[test]
fn the_aggregates_give_what_the_reference_gives() {
    let test = &mut Test::new();
    test.s().guc.set("timezone", "UTC");
    let mut wrong = Vec::new();
    for line in include_str!("cases/answers.tsv").lines() {
        check(test, line, &mut wrong);
    }
    let some = &wrong[..wrong.len().min(40)];
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), some.join("\n"));
}

/// The rows a plan gives to a set that others share are read more than once.
#[test]
fn a_set_is_read_again() {
    let test = &mut Test::new();
    let row = test.s().lookup(CacheId::Aggfnoid, &[f::F_MODE.into()]).unwrap().unwrap();
    let column = sort_column((0, "97:96:l"), &[t::INT4OID]);
    let kind = a::AGGKIND_ORDERED_SET;
    let set = OrderedSet { kind, shared: true, types: vec![t::INT4OID], order: vec![column], sort };
    let (types, set) = (vec![t::INT4OID], Some(Rc::new(set)));
    let result_type = t::INT4OID;
    let mut aggregate = Aggregate { test, row, types, direct: vec![], result_type, set };
    let of = aggregate.functions(t::INTERNALOID, false);
    let mut state = aggregate.start(&of);
    for n in [3, 5, 5, 1, 1] {
        aggregate.add(&of, &mut state, &[Some(n.into())]).unwrap();
    }
    assert_eq!(aggregate.end(&of, &mut state).unwrap(), "1");
    assert_eq!(aggregate.end(&of, &mut state).unwrap(), "1");
}
