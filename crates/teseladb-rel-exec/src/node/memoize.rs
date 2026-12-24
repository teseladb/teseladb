//! The rows of a child for each value of its parameters, kept while they fit. Translated from executor/nodeMemoize.c of
//! the reference (see NOTICE).

use std::rc::Rc;

use teseladb_rel_core::services::Direction;
use teseladb_rel_core::{HashMap, Oid, Row, Session, SqlError, SqlResult};
use teseladb_rel_nodes::instrument::{Detail, Facts, MemoizeReport};
use teseladb_rel_nodes::{Bitmapset, Memoize};

use super::{ExecNode, PlanNode, build};
use crate::expr::{Context, Env, Program};
use crate::lookup::{Site, hash_functions, operator_function};
use crate::rows::{encode, hash_mem, row_bytes};
use crate::state::{EState, Slot, SlotData};
use crate::typing::need;

/// The bytes an entry and a row of it take in the reference besides their values.
const ENTRY_BYTES: usize = 48;
const ROW_BYTES: usize = 16;

/// No entry.
const NONE: usize = usize::MAX;

/// The rows for some values of the parameters.
struct Entry {
    hash: u32,
    key: Row,
    rows: Vec<Slot>,
    /// Whether they are all the rows there are.
    complete: bool,
    /// The entries used before and after it.
    before: usize,
    after: usize,
}

/// The entries, from the one used longest ago to the last one.
struct Cache {
    entries: Vec<Option<Entry>>,
    free: Vec<usize>,
    by_hash: HashMap<u32, Vec<usize>>,
    oldest: usize,
    newest: usize,
    used: usize,
    stats: MemoizeReport,
}

impl Cache {
    fn new() -> Cache {
        Cache {
            entries: Vec::new(),
            free: Vec::new(),
            by_hash: HashMap::default(),
            oldest: NONE,
            newest: NONE,
            used: 0,
            stats: MemoizeReport::default(),
        }
    }

    fn get(&mut self, at: usize) -> SqlResult<&mut Entry> {
        self.entries
            .get_mut(at)
            .and_then(Option::as_mut)
            .ok_or_else(|| SqlError::internal("could not find memoization table entry"))
    }

    /// Takes an entry out of the order of use.
    fn unlink(&mut self, at: usize) -> SqlResult<()> {
        let entry = self.get(at)?;
        let (before, after) = (entry.before, entry.after);
        match before {
            NONE => self.oldest = after,
            _ => self.get(before)?.after = after,
        }
        match after {
            NONE => self.newest = before,
            _ => self.get(after)?.before = before,
        }
        Ok(())
    }

    /// Makes an entry that is in no place of the order the last one used.
    fn link_newest(&mut self, at: usize) -> SqlResult<()> {
        let before = std::mem::replace(&mut self.newest, at);
        let entry = self.get(at)?;
        (entry.before, entry.after) = (before, NONE);
        match before {
            NONE => self.oldest = at,
            _ => self.get(before)?.after = at,
        }
        Ok(())
    }

    fn add(&mut self, hash: u32, key: Row) -> SqlResult<usize> {
        self.used += ENTRY_BYTES + row_bytes(&key);
        let (rows, complete) = (Vec::new(), false);
        let entry = Some(Entry { hash, key, rows, complete, before: NONE, after: NONE });
        let at = self.free.pop().unwrap_or(self.entries.len());
        match self.entries.get_mut(at) {
            Some(place) => *place = entry,
            None => self.entries.push(entry),
        }
        self.by_hash.entry(hash).or_default().push(at);
        self.link_newest(at)?;
        Ok(at)
    }

    /// Forgets the rows of an entry.
    fn empty(&mut self, at: usize) -> SqlResult<()> {
        let entry = self.get(at)?;
        entry.complete = false;
        let rows = std::mem::take(&mut entry.rows);
        self.used -= rows.iter().map(|r| ROW_BYTES + row_bytes(&r.row)).sum::<usize>();
        Ok(())
    }

    fn remove(&mut self, at: usize) -> SqlResult<()> {
        self.unlink(at)?;
        self.empty(at)?;
        if let Some(entry) = self.entries[at].take() {
            self.used -= ENTRY_BYTES + row_bytes(&entry.key);
            if let Some(places) = self.by_hash.get_mut(&entry.hash) {
                places.retain(|p| *p != at);
            }
        }
        self.free.push(at);
        Ok(())
    }

    /// Removes the entries used longest ago until the rest fits; `false` when the entry `wanted` had to go too.
    fn reduce(&mut self, limit: usize, wanted: usize) -> SqlResult<bool> {
        self.stats.peak = self.stats.peak.max(self.used as u64);
        let mut kept = true;
        while self.used > limit && self.oldest != NONE {
            let at = self.oldest;
            kept &= at != wanted;
            self.remove(at)?;
            self.stats.evictions += 1;
        }
        Ok(kept)
    }

    /// Takes out every entry.
    fn purge(&mut self) {
        let evictions = self.stats.evictions + self.entries.iter().flatten().count() as u64;
        let peak = self.stats.peak.max(self.used as u64);
        *self = Cache { stats: MemoizeReport { evictions, peak, ..self.stats }, ..Cache::new() };
    }

    /// Adds a row to an entry; `false` when it does not fit and the entry is no more.
    fn store(&mut self, limit: usize, at: usize, row: Slot) -> SqlResult<bool> {
        self.used += ROW_BYTES + row_bytes(&row.row);
        self.get(at)?.rows.push(row);
        if self.used > limit { self.reduce(limit, at) } else { Ok(true) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Lookup,
    /// Gives the rows of an entry, from this one on.
    Fetch(usize, usize),
    Filling(usize),
    /// Gives the rows of the child without keeping them.
    Bypass,
    End,
}

pub(super) struct MemoizeNode {
    child: PlanNode,
    params: Vec<Program>,
    /// The functions of the values; without them they are compared by their bytes.
    functions: Option<Vec<(Site, Site)>>,
    single: bool,
    key_params: Bitmapset,
    cache: Cache,
    state: State,
    /// The parameters that changed since the child last started, when it has to start again.
    restart: Option<Bitmapset>,
}

impl MemoizeNode {
    pub fn new(s: &mut Session, es: &Rc<EState>, n: &Memoize) -> SqlResult<MemoizeNode> {
        let child = build(s, es, need(n.plan.lefttree.as_ref())?)?;
        let env = Env::new(es);
        let mut params = Vec::with_capacity(n.param_exprs.len());
        let mut functions = Vec::with_capacity(n.param_exprs.len());
        for (i, expr) in n.param_exprs.iter().enumerate() {
            let operator = n.hash_operators.get(i).copied().unwrap_or(Oid::INVALID);
            let collation = n.collations.get(i).copied().unwrap_or_default();
            let hash = hash_functions(s, operator)?.0;
            let equal = operator_function(s, operator)?;
            params.push(Program::new(s, &env, expr)?);
            functions.push((Site::new(s, hash, collation)?, Site::new(s, equal, collation)?));
        }
        Ok(MemoizeNode {
            child,
            params,
            functions: (!n.binary_mode).then_some(functions),
            single: n.singlerow,
            key_params: n.keyparamids.clone(),
            cache: Cache::new(),
            state: State::Lookup,
            restart: None,
        })
    }

    fn child_row(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        if let Some(changed) = self.restart.take() {
            self.child.rescan(s, es, &changed)?;
        }
        self.child.next(s, es, Direction::Forward)
    }

    /// The entry of the values the parameters have, and whether it was there already; without one when it did not fit.
    fn lookup(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<(Option<usize>, bool)> {
        let cx = Context::new(es);
        let mut key = Vec::with_capacity(self.params.len());
        for param in &mut self.params {
            key.push(param.eval(s, &cx)?);
        }
        let key = Row(key);
        let mut hash = 0u32;
        match &mut self.functions {
            Some(functions) => {
                for (value, (function, _)) in key.0.iter().zip(functions) {
                    hash = hash.rotate_left(1);
                    if value.is_some() {
                        let one = function.call(s, std::slice::from_ref(value))?;
                        hash ^= one.map_or(Ok(0), |h| h.as_i32())? as u32;
                    }
                }
            }
            None => {
                for byte in bytes_of(&key) {
                    hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
                }
            }
        }
        for i in 0..self.cache.by_hash.get(&hash).map_or(0, Vec::len) {
            let at = self.cache.by_hash[&hash][i];
            let other = &self.cache.get(at)?.key;
            let same = match &mut self.functions {
                Some(functions) => same_key(s, other, &key, functions)?,
                None => bytes_of(other) == bytes_of(&key),
            };
            if same {
                self.cache.unlink(at)?;
                self.cache.link_newest(at)?;
                return Ok((Some(at), true));
            }
        }
        let at = self.cache.add(hash, key)?;
        let limit = hash_mem(s);
        let fits = self.cache.used <= limit || self.cache.reduce(limit, at)?;
        Ok((fits.then_some(at), false))
    }

    fn first(&mut self, s: &mut Session, es: &Rc<EState>) -> SqlResult<Option<Slot>> {
        let (entry, found) = self.lookup(s, es)?;
        if let Some(at) = entry.filter(|_| found) {
            if self.cache.get(at)?.complete {
                self.cache.stats.hits += 1;
                self.state = State::Fetch(at, 0);
                return self.fetch(at, 0);
            }
            // The rows of one that was left halfway are read again.
            self.cache.empty(at)?;
        }
        self.cache.stats.misses += 1;
        let row = self.child_row(s, es)?;
        let Some(row) = row else {
            if let Some(at) = entry {
                self.cache.get(at)?.complete = true;
            }
            self.state = State::End;
            return Ok(None);
        };
        self.state = match entry {
            Some(at) if self.cache.store(hash_mem(s), at, row.clone())? => {
                self.cache.get(at)?.complete = self.single;
                State::Filling(at)
            }
            _ => {
                self.cache.stats.overflows += 1;
                State::Bypass
            }
        };
        Ok(Some(row))
    }

    fn fetch(&mut self, at: usize, row: usize) -> SqlResult<Option<Slot>> {
        let found = self.cache.get(at)?.rows.get(row).cloned();
        self.state = if found.is_some() { State::Fetch(at, row + 1) } else { State::End };
        Ok(found)
    }

    fn fill(&mut self, s: &mut Session, es: &Rc<EState>, at: usize) -> SqlResult<Option<Slot>> {
        let row = self.child_row(s, es)?;
        let entry = self.cache.get(at)?;
        let Some(row) = row else {
            entry.complete = true;
            self.state = State::End;
            return Ok(None);
        };
        if entry.complete {
            return Err(SqlError::internal("cache entry already complete"));
        }
        if !self.cache.store(hash_mem(s), at, row.clone())? {
            self.cache.stats.overflows += 1;
            self.state = State::Bypass;
        }
        Ok(Some(row))
    }
}

fn bytes_of(key: &Row) -> Vec<u8> {
    let mut out = Vec::new();
    encode(&SlotData { row: key.clone(), system: None }, &mut out);
    out
}

fn same_key(s: &mut Session, a: &Row, b: &Row, functions: &mut [(Site, Site)]) -> SqlResult<bool> {
    for ((a, b), (_, equal)) in a.0.iter().zip(&b.0).zip(functions) {
        let same = match (a, b) {
            (None, None) => true,
            (Some(_), Some(_)) => equal.test(s, &[a.clone(), b.clone()])?,
            _ => false,
        };
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

impl ExecNode for MemoizeNode {
    fn next(&mut self, s: &mut Session, es: &Rc<EState>, _: Direction) -> SqlResult<Option<Slot>> {
        s.check()?;
        match self.state {
            State::Lookup => self.first(s, es),
            State::Fetch(at, row) => self.fetch(at, row),
            State::Filling(at) => self.fill(s, es, at),
            State::Bypass => {
                let row = self.child_row(s, es)?;
                if row.is_none() {
                    self.state = State::End;
                }
                Ok(row)
            }
            State::End => Ok(None),
        }
    }

    fn rescan(&mut self, _: &mut Session, _: &Rc<EState>, changed: &Bitmapset) -> SqlResult<()> {
        self.state = State::Lookup;
        // The child starts again only when its rows are not here.
        self.restart = Some(self.restart.take().unwrap_or_default().union(changed));
        if self.child.reads(&changed.difference(&self.key_params)) {
            self.cache.purge();
        }
        Ok(())
    }

    fn facts(&self) -> Facts {
        let peak = self.cache.stats.peak.max(self.cache.used as u64);
        let detail = Detail::Memoize(MemoizeReport { peak, ..self.cache.stats });
        Facts { detail, ..Facts::default() }
    }

    fn below(&self, see: &mut dyn FnMut(&PlanNode, Detail)) {
        see(&self.child, Detail::None);
    }
}
