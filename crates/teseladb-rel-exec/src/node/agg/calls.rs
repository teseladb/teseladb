//! The aggregates of a node: the functions that add a row to their states and those that end them. Translated from
//! executor/nodeAgg.c and from the part of executor/execExpr.c that builds the transitions of the reference (see NOTICE).

use std::any::Any;
use std::rc::Rc;

use teseladb_rel_core::ids::{pg_aggregate as a, pg_type};
use teseladb_rel_core::services::Direction;
use teseladb_rel_core::window::{OrderedSet, RowSort, SortColumn};
use teseladb_rel_core::{CacheId, Datum, Oid, Row, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::{
    AGGSPLITOP_COMBINE, AGGSPLITOP_DESERIALIZE, AGGSPLITOP_SERIALIZE, AGGSPLITOP_SKIPFINAL,
    AggSplit, Aggref, Node, TargetEntry,
};

use super::value::{Seen, Value, initial, own_state, owner};
use crate::expr::{Context, Env, Program, oid_list, passes};
use crate::hash::SameGroup;
use crate::lookup::{Site, check_execute_as};
use crate::sets::is_binary_coercible;
use crate::sort::{SortKeys, Sorter};
use crate::state::Slot;
use crate::typing::{describe, expr_type, need, target, type_name};

/// The state of an aggregate, which others with the same transition can share.
struct Trans {
    function: Site,
    serialize: Option<Site>,
    deserialize: Option<Site>,
    filter: Option<Program>,
    /// What each row gives: the arguments, and what they are sorted by when they are.
    values: Vec<Program>,
    /// The state and the arguments of the call.
    args: Vec<Option<Datum>>,
    initial: Option<Datum>,
    /// One for each set of columns, when the rows are sorted here.
    sorts: Vec<Sorter>,
    distinct: Option<SameGroup>,
    /// The last values that were added, when the rows come sorted and equal ones count once.
    last: Option<Row>,
}

/// The result of an aggregate.
struct Final {
    function: Option<Site>,
    count: usize,
    direct: Vec<Program>,
    trans: usize,
}

/// The aggregates of a node.
pub(crate) struct Calls {
    trans: Vec<Trans>,
    finals: Vec<Final>,
    skip_final: bool,
}

/// The states a row is added to.
pub(crate) trait States {
    /// Calls `add` with the state number `trans` of each group of the row.
    fn each(
        &mut self,
        trans: usize,
        add: &mut dyn FnMut(&mut Value) -> SqlResult<()>,
    ) -> SqlResult<()>;
}

/// The option of an aggregation done in parts.
fn has(split: AggSplit, option: i32) -> bool {
    split as i32 & option != 0
}

/// The columns of a clause of order.
fn sort_columns(s: &mut Session, clauses: &[Node], args: &[Node]) -> SqlResult<Vec<SortColumn>> {
    let entries = args.iter().map(target).collect::<SqlResult<Vec<&TargetEntry>>>()?;
    let mut columns = Vec::with_capacity(clauses.len());
    for clause in clauses {
        let Node::SortGroupClause(clause) = clause else {
            return Err(SqlError::internal("an aggregate is sorted by what is not a clause"));
        };
        let entry =
            entries.iter().find(|e| e.ressortgroupref == clause.tle_sort_group_ref).ok_or_else(
                || SqlError::internal("ORDER/GROUP BY expression not found in targetlist"),
            )?;
        let typed = describe(s, need(entry.expr.as_ref())?)?;
        columns.push(SortColumn {
            column: entry.resno,
            type_oid: typed.oid,
            operator: clause.sortop,
            equality: clause.eqop,
            collation: typed.collation,
            nulls_first: clause.nulls_first,
        });
    }
    Ok(columns)
}

fn keys(s: &mut Session, columns: &[SortColumn]) -> SqlResult<SortKeys> {
    let numbers: Vec<_> = columns.iter().map(|c| c.column).collect();
    let operators: Vec<_> = columns.iter().map(|c| c.operator).collect();
    let collations: Vec<_> = columns.iter().map(|c| c.collation).collect();
    let nulls_first: Vec<_> = columns.iter().map(|c| c.nulls_first).collect();
    SortKeys::new(s, &numbers, &operators, &collations, &nulls_first)
}

struct SetSort(Sorter);

impl RowSort for SetSort {
    fn push(&mut self, s: &mut Session, row: Row) -> SqlResult<()> {
        self.0.push(s, Slot::new(row))
    }

    fn finish(&mut self, s: &mut Session) -> SqlResult<()> {
        self.0.finish(s)
    }

    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Row>> {
        Ok(self.0.next(s, Direction::Forward)?.map(|slot| slot.row.clone()))
    }

    fn rewind(&mut self, s: &mut Session) -> SqlResult<()> {
        self.0.rewind(s)
    }
}

fn sort_rows(s: &mut Session, columns: &[SortColumn]) -> SqlResult<Box<dyn RowSort>> {
    Ok(Box::new(SetSort(Sorter::new(keys(s, columns)?))))
}

/// What the catalog says of an aggregate, with what its functions see.
struct Declared {
    row: Rc<Row>,
    types: Vec<Oid>,
    seen: Seen,
    context: Option<Rc<dyn Any>>,
}

impl Declared {
    fn new(s: &mut Session, n: &Aggref, shared: bool) -> SqlResult<Declared> {
        let row = s.lookup(CacheId::Aggfnoid, &[n.aggfnoid.into()])?.ok_or_else(|| {
            SqlError::internal(format!("cache lookup failed for aggregate {}", n.aggfnoid))
        })?;
        let user = s.user;
        check_execute_as(s, user, n.aggfnoid, "aggregate")?;
        let types = oid_list(&n.aggargtypes)?;
        let seen = Seen {
            input_types: types.clone(),
            direct_args: n.aggdirectargs.len(),
            window: false,
            collation: n.inputcollid,
            owner: owner(s, n.aggfnoid)?,
        };
        let context = if n.aggkind == a::AGGKIND_NORMAL {
            None
        } else {
            let mut types = Vec::with_capacity(n.args.len());
            for arg in &n.args {
                types.push(expr_type(s, need(target(arg)?.expr.as_ref())?)?);
            }
            let order = sort_columns(s, &n.aggorder, &n.args)?;
            let set = OrderedSet { kind: n.aggkind, shared, types, order, sort: sort_rows };
            Some(Rc::new(set) as Rc<dyn Any>)
        };
        Ok(Declared { row, types, seen, context })
    }

    fn site(
        &self,
        s: &mut Session,
        function: Oid,
        types: Vec<Oid>,
        result: Oid,
        variadic: bool,
    ) -> SqlResult<Site> {
        let mut site = self.seen.site(s, function, types, result, variadic)?;
        site.state.context.clone_from(&self.context);
        Ok(site)
    }
}

impl Trans {
    fn new(
        s: &mut Session,
        env: &Env<'_>,
        n: &Aggref,
        of: &Declared,
        split: AggSplit,
        sets: usize,
    ) -> SqlResult<Trans> {
        let state = n.aggtranstype;
        let own = state == pg_type::INTERNALOID;
        let direct = n.aggdirectargs.len();
        let mut serialize = None;
        let mut deserialize = None;
        if own && has(split, AGGSPLITOP_SERIALIZE) {
            let function = of.row.oid(a::AGGSERIALFN)?;
            if !function.is_valid() {
                return Err(SqlError::internal(
                    "serialfunc not provided for serialization aggregation",
                ));
            }
            serialize = Some(of.site(s, function, vec![state], pg_type::BYTEAOID, false)?);
        }
        if own && has(split, AGGSPLITOP_DESERIALIZE) {
            let function = of.row.oid(a::AGGDESERIALFN)?;
            if !function.is_valid() {
                return Err(SqlError::internal(
                    "deserialfunc not provided for deserialization aggregation",
                ));
            }
            let types = vec![pg_type::BYTEAOID, state];
            deserialize = Some(of.site(s, function, types, state, false)?);
        }
        let combine = has(split, AGGSPLITOP_COMBINE);
        let (function, count) = if combine {
            let function = of.row.oid(a::AGGCOMBINEFN)?;
            if !function.is_valid() {
                return Err(SqlError::internal("combinefn not set for aggregate function"));
            }
            (of.site(s, function, vec![state; 2], state, false)?, 1)
        } else {
            let of_set = n.aggkind != a::AGGKIND_NORMAL;
            let count = if of_set { n.args.len() } else { of.types.len() };
            let types = std::iter::once(state).chain(of.types.iter().skip(direct).copied());
            let function = of.row.oid(a::AGGTRANSFN)?;
            (of.site(s, function, types.collect(), state, n.aggvariadic)?, count)
        };
        let initial = initial(s, of.row.get(a::AGGINITVAL), state)?;
        if function.info.strict {
            if combine && own {
                let name = type_name(s, state);
                return Err(SqlError::new(
                    states::INVALID_FUNCTION_DEFINITION,
                    format!(
                        "combine function with transition type {name} must not be declared STRICT"
                    ),
                ));
            }
            let fits = match of.types.get(direct) {
                _ if combine || initial.is_some() => true,
                Some(first) => is_binary_coercible(s, *first, state)?,
                None => false,
            };
            if !fits {
                return Err(SqlError::new(
                    states::INVALID_FUNCTION_DEFINITION,
                    format!(
                        "aggregate {} needs to have compatible input type and transition type",
                        n.aggfnoid
                    ),
                ));
            }
        }
        // The rows of an ordered set are sorted by its functions.
        let clauses = match n.aggkind {
            a::AGGKIND_NORMAL if !n.aggdistinct.is_empty() => &n.aggdistinct[..],
            a::AGGKIND_NORMAL if !n.aggpresorted => &n.aggorder[..],
            _ => &[],
        };
        let columns = sort_columns(s, clauses, &n.args)?;
        let mut sorts = Vec::new();
        if !columns.is_empty() && !n.aggpresorted {
            for _ in 0..sets {
                sorts.push(Sorter::new(keys(s, &columns)?));
            }
        }
        let distinct = if n.aggdistinct.is_empty() || columns.is_empty() {
            None
        } else {
            let numbers: Vec<_> = columns.iter().map(|c| c.column).collect();
            let operators: Vec<_> = columns.iter().map(|c| c.equality).collect();
            let single = columns.len() == 1;
            let collation = |c: &SortColumn| if single { n.inputcollid } else { c.collation };
            let collations: Vec<_> = columns.iter().map(collation).collect();
            Some(SameGroup::new(s, &numbers, &operators, &collations)?)
        };
        // What the rows would be sorted by is not needed when they come sorted.
        let read = if columns.is_empty() { count.min(n.args.len()) } else { n.args.len() };
        let mut values = Vec::with_capacity(read);
        for arg in &n.args[..read] {
            values.push(Program::new(s, env, need(target(arg)?.expr.as_ref())?)?);
        }
        let filter = if combine { None } else { n.aggfilter.as_ref() };
        Ok(Trans {
            function,
            serialize,
            deserialize,
            filter: Program::option(s, env, filter)?,
            values,
            args: vec![None; count + 1],
            initial,
            sorts,
            distinct,
            last: None,
        })
    }

    /// Reads what a row gives; `false` when it adds nothing.
    fn read(&mut self, s: &mut Session, cx: &Context<'_>) -> SqlResult<bool> {
        if !passes(&mut self.filter, s, cx)? {
            return Ok(false);
        }
        if let Some(site) = &mut self.deserialize {
            let value = self.values[0].eval(s, cx)?;
            // The second argument is there for the types only.
            let result = site.call(s, &[value, Some(Datum::Bool(true))])?;
            let state = own_state(site)?.take();
            self.args[1] = if state.is_some() { Some(Datum::Bool(true)) } else { result };
            self.function.state.extra = state;
            return Ok(true);
        }
        let whole = !self.sorts.is_empty() || self.distinct.is_some();
        if !whole {
            for (value, arg) in self.values.iter_mut().zip(&mut self.args[1..]) {
                *arg = value.eval(s, cx)?;
            }
        }
        let count = self.args.len() - 1;
        if whole {
            let mut row = Vec::with_capacity(self.values.len());
            for value in &mut self.values {
                row.push(value.eval(s, cx)?);
            }
            if self.function.info.strict && row[..count].iter().any(Option::is_none) {
                return Ok(false);
            }
            return self.see(s, Row(row));
        }
        Ok(!self.function.info.strict || self.args[1..].iter().all(Option::is_some))
    }

    /// Keeps the values of a row in the place of the arguments, or leaves them in `last` for the sort.
    fn see(&mut self, s: &mut Session, row: Row) -> SqlResult<bool> {
        if self.sorts.is_empty() {
            if let (Some(distinct), Some(last)) = (&mut self.distinct, &self.last)
                && distinct.test(s, last, &row)?
            {
                return Ok(false);
            }
            self.take(&row);
        }
        self.last = Some(row);
        Ok(true)
    }

    fn take(&mut self, row: &Row) {
        for (arg, value) in self.args[1..].iter_mut().zip(&row.0) {
            arg.clone_from(value);
        }
    }

    /// Adds the rows of a group that were sorted.
    fn drain(&mut self, s: &mut Session, set: usize, state: &mut Value) -> SqlResult<()> {
        if self.sorts.is_empty() {
            self.last = None;
            return Ok(());
        }
        self.sorts[set].finish(s)?;
        let mut last: Option<Slot> = None;
        while let Some(slot) = self.sorts[set].next(s, Direction::Forward)? {
            s.check()?;
            if let (Some(distinct), Some(last)) = (&mut self.distinct, &last)
                && distinct.test(s, &last.row, &slot.row)?
            {
                continue;
            }
            self.take(&slot.row);
            state.advance(s, &mut self.function, &mut self.args)?;
            if self.distinct.is_some() {
                last = Some(slot);
            }
        }
        self.sorts[set].restart(None);
        Ok(())
    }
}

impl Final {
    fn new(
        s: &mut Session,
        env: &Env<'_>,
        n: &Aggref,
        of: &Declared,
        skip: bool,
    ) -> SqlResult<Final> {
        let extra = of.row.bool(a::AGGFINALEXTRA)?;
        let count = 1 + if extra { of.types.len() } else { n.aggdirectargs.len() };
        let mut direct = Vec::with_capacity(n.aggdirectargs.len());
        for arg in &n.aggdirectargs {
            direct.push(Program::new(s, env, arg)?);
        }
        let function = of.row.oid(a::AGGFINALFN)?;
        let function = if skip || !function.is_valid() {
            None
        } else {
            let types = std::iter::once(n.aggtranstype).chain(of.types.iter().copied());
            Some(of.site(s, function, types.take(count).collect(), n.aggtype, false)?)
        };
        Ok(Final { function, count, direct, trans: n.aggtransno as usize })
    }

    fn end(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        state: &mut Value,
    ) -> SqlResult<Option<Datum>> {
        let mut args = Vec::with_capacity(self.count);
        args.push(None);
        for direct in &mut self.direct {
            args.push(direct.eval(s, cx)?);
        }
        let Some(function) = &mut self.function else { return Ok(state.value.clone()) };
        // The arguments the function only wants for their types are null.
        args.resize(self.count, None);
        state.pass(s, function, &mut args)
    }
}

impl Calls {
    /// The aggregates the expressions of the node have, which `env` holds, for as many as `sets` groups at a time.
    pub fn new(s: &mut Session, env: &Env<'_>, split: AggSplit, sets: usize) -> SqlResult<Calls> {
        let refs = env.aggs.borrow().clone();
        let skip_final = has(split, AGGSPLITOP_SKIPFINAL);
        let count = |of: fn(&Aggref) -> i32| {
            refs.iter().map(|n| of(n) + 1).max().unwrap_or(0).max(0) as usize
        };
        let mut finals: Vec<Option<Final>> = Vec::new();
        finals.resize_with(count(|n| n.aggno), || None);
        let mut trans: Vec<Option<Trans>> = Vec::new();
        trans.resize_with(count(|n| n.aggtransno), || None);
        for n in &refs {
            if finals[n.aggno as usize].is_some() {
                continue;
            }
            let shared =
                refs.iter().any(|other| other.aggtransno == n.aggtransno && other.aggno != n.aggno);
            let of = Declared::new(s, n, shared)?;
            finals[n.aggno as usize] = Some(Final::new(s, env, n, &of, skip_final)?);
            let place = &mut trans[n.aggtransno as usize];
            if place.is_none() {
                *place = Some(Trans::new(s, env, n, &of, split, sets)?);
            }
        }
        if env.aggs.borrow().len() != refs.len() {
            return Err(SqlError::new(
                states::GROUPING_ERROR,
                "aggregate function calls cannot be nested",
            ));
        }
        let missing = || SqlError::internal("an aggregate of a node has no number");
        Ok(Calls {
            trans: trans.into_iter().collect::<Option<_>>().ok_or_else(missing)?,
            finals: finals.into_iter().collect::<Option<_>>().ok_or_else(missing)?,
            skip_final,
        })
    }

    /// How many states a group has.
    pub fn len(&self) -> usize {
        self.trans.len()
    }

    /// The states of a group that has no rows yet.
    pub fn start(&self) -> impl Iterator<Item = Value> {
        self.trans.iter().map(|t| Value::new(t.initial.clone()))
    }

    /// Forgets the rows of a group that wait to be sorted.
    pub fn restart(&mut self, set: usize) {
        for trans in &mut self.trans {
            trans.last = None;
            if let Some(sort) = trans.sorts.get_mut(set) {
                sort.restart(None);
            }
        }
    }

    /// Adds a row to the groups in order, of which there are `sorted`, and to those of the tables.
    pub fn advance(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        groups: &mut [Vec<Value>],
        tables: &mut dyn States,
    ) -> SqlResult<()> {
        for (number, trans) in self.trans.iter_mut().enumerate() {
            if !trans.read(s, cx)? {
                continue;
            }
            if !trans.sorts.is_empty() {
                let Some(row) = trans.last.take().map(Slot::new) else { continue };
                for sort in &mut trans.sorts[..groups.len()] {
                    sort.push(s, row.clone())?;
                }
                continue;
            }
            let (function, args) = (&mut trans.function, &mut trans.args);
            for group in &mut *groups {
                group[number].advance(s, function, args)?;
            }
            tables.each(number, &mut |state| state.advance(s, function, args))?;
        }
        Ok(())
    }

    /// The results of a group. The rows that were sorted for it are those of `set`.
    pub fn end(
        &mut self,
        s: &mut Session,
        cx: &Context<'_>,
        set: usize,
        states: &mut [Value],
        results: &mut Vec<Option<Datum>>,
    ) -> SqlResult<()> {
        for (trans, state) in self.trans.iter_mut().zip(&mut *states) {
            trans.drain(s, set, state)?;
        }
        results.clear();
        for last in &mut self.finals {
            let state = &mut states[last.trans];
            let result = if !self.skip_final {
                last.end(s, cx, state)?
            } else if let Some(function) = &mut self.trans[last.trans].serialize {
                state.pass(s, function, &mut [None])?
            } else {
                state.value.clone()
            };
            results.push(result);
        }
        Ok(())
    }
}
