//! Translated from access/gin/ginscan.c, ginget.c and ginlogic.c of the reference (see NOTICE): the rows a GIN index
//! finds. The rows of each element come in the order of the table, so that those of several are put together as they are
//! read.

use std::collections::BTreeSet;

use teseladb_keys::rel::PART_LEN;
use teseladb_rel_core::index_support::{
    Extra, GinConsistent, GinPartial, GinQuery, GinSearchMode, PLACEHOLDER, Ternary,
};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use super::{
    COMPARE_PARTIAL, CONSISTENT, Category, EXTRACT_QUERY, TRI_CONSISTENT, compare, element, prefix,
    span,
};
use crate::heap::Reader;
use crate::kv::{KvCursor, ScanOpts, Span};
use crate::scan::found::{Finder, Found};
use crate::table::{Index, entry_row};

/// The keys stepped over before a scan starts again further on.
const NEAR: usize = 16;
/// `MAX_MAYBE_ENTRIES`: the elements in doubt whose every answer is tried.
const MOST_MAYBE: usize = 4;

/// Which rows of an element stay when `gin_fuzzy_search_limit` leaves some out by chance.
struct Chance {
    state: u64,
    kept: f64,
}

impl Chance {
    /// `dropItem`, the other way round.
    fn keeps(&mut self) -> bool {
        // SplitMix64: a bit of the session's own chance for each row would be too much.
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut bits = self.state;
        bits = (bits ^ bits >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        bits = (bits ^ bits >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        (bits ^ bits >> 31) as f64 / u64::MAX as f64 <= self.kept
    }
}

/// The rows of an element, in order.
enum Rows {
    /// Read as they are needed.
    Stream {
        prefix: Vec<u8>,
        cursor: Option<Box<dyn KvCursor>>,
        now: Option<Vec<u8>>,
        ended: bool,
        chance: Option<Chance>,
    },
    /// Those of several elements.
    List(Vec<Vec<u8>>, usize),
}

impl Rows {
    fn stream(prefix: Vec<u8>) -> Rows {
        Rows::Stream { prefix, cursor: None, now: None, ended: false, chance: None }
    }

    /// About how many they are.
    fn count(&self, reader: &Reader) -> SqlResult<u64> {
        Ok(match self {
            Rows::List(rows, _) => rows.len() as u64,
            Rows::Stream { prefix, .. } => {
                reader.kv.borrow_mut().stats(&Span::prefix(prefix.clone()))?.keys
            }
        })
    }

    /// Leaves some of them out.
    fn thin(&mut self, mut by: Chance) {
        match self {
            Rows::List(rows, _) => rows.retain(|_| by.keeps()),
            Rows::Stream { chance, .. } => *chance = Some(by),
        }
    }

    /// The first row at or after another.
    fn seek(&mut self, reader: &Reader, target: &[u8]) -> SqlResult<Option<&[u8]>> {
        match self {
            Rows::List(rows, at) => {
                *at += rows[*at..].partition_point(|r| r.as_slice() < target);
                Ok(rows.get(*at).map(Vec::as_slice))
            }
            Rows::Stream { prefix, cursor, now, ended, chance } => {
                let mut steps = 0;
                while !*ended && now.as_ref().is_none_or(|n| n.as_slice() < target) {
                    if cursor.is_none() || steps == NEAR {
                        let whole = Span::prefix(prefix.clone());
                        let start = [prefix, target].concat();
                        let rest = Span { start, ..whole };
                        let opts = ScanOpts::default();
                        *cursor = Some(reader.kv.borrow_mut().scan(rest, reader.at, opts)?);
                    }
                    steps += 1;
                    let next = match cursor {
                        Some(cursor) => cursor.next()?,
                        None => None,
                    };
                    match next {
                        Some((key, value)) => {
                            let row = entry_row(&key[PART_LEN..], &value.bytes)?.0;
                            let left_out = row >= target
                                && chance.as_mut().is_some_and(|chance| !chance.keeps());
                            *now = (!left_out).then(|| row.to_vec());
                            if left_out {
                                // The next ones are near, and this one is not to be read again.
                                steps = NEAR + 1;
                            }
                        }
                        None => (*now, *ended) = (None, true),
                    }
                }
                Ok(now.as_deref())
            }
        }
    }
}

/// A condition taken apart.
struct Condition {
    /// The place of its column.
    at: usize,
    strategy: i16,
    query: Option<Datum>,
    keys: Vec<Option<Datum>>,
    extra: Vec<Extra>,
    /// The rows of each element, and after them those of the elements the class does not know of.
    rows: Vec<Rows>,
    /// The elements without any of which there is no row.
    required: Vec<usize>,
    /// Whether it only takes rows away from those of other conditions.
    only_excludes: bool,
    /// Whether every row will do.
    everything: bool,
}

/// The rows of a GIN index that meet some conditions.
pub struct GinFinder {
    reader: Reader,
    index: std::rc::Rc<Index>,
    /// `None` when no row can.
    conditions: Option<Vec<Condition>>,
    /// Where to go on from.
    from: Option<Vec<u8>>,
}

fn next_key(mut key: Vec<u8>) -> Vec<u8> {
    key.push(0);
    key
}

impl Condition {
    /// Asks the class whether a row that has some elements is wanted, and whether it has to be looked at again.
    fn ask(&self, s: &mut Session, index: &Index, check: &[Ternary]) -> SqlResult<(bool, bool)> {
        if self.everything {
            return Ok((true, false));
        }
        let class = &index.classes[self.at];
        if !class.has(CONSISTENT) {
            return Ok(match self.tri(s, index, check)? {
                Ternary::Maybe => (true, true),
                answer => (answer == Ternary::True, false),
            });
        }
        // A function that does not set it is taken to need it.
        let data = GinConsistent { recheck: true, ..self.data(check) };
        let (answer, data) = class.ask(s, CONSISTENT, &self.args(8), data)?;
        Ok((answer, data.recheck))
    }

    fn data(&self, check: &[Ternary]) -> GinConsistent {
        GinConsistent {
            check: check[..self.keys.len()].to_vec(),
            keys: self.keys.clone(),
            extra: self.extra.clone(),
            ..GinConsistent::default()
        }
    }

    fn args(&self, count: usize) -> Vec<Option<Datum>> {
        let mut args = vec![Some(PLACEHOLDER); count];
        args[1] = Some(self.strategy.into());
        args[2] = self.query.clone();
        args[3] = Some((self.keys.len() as i32).into());
        args
    }

    /// The same, when it is not known whether the row has some elements.
    fn tri(&self, s: &mut Session, index: &Index, check: &[Ternary]) -> SqlResult<Ternary> {
        if self.everything {
            return Ok(Ternary::True);
        }
        let class = &index.classes[self.at];
        if class.has(TRI_CONSISTENT) {
            let args = self.args(7);
            return Ok(class.call(s, TRI_CONSISTENT, &args, self.data(check))?.1.answer);
        }
        let known = |yes: bool| if yes { Ternary::True } else { Ternary::False };
        let doubts: Vec<usize> =
            (0..self.keys.len()).filter(|i| check[*i] == Ternary::Maybe).collect();
        if doubts.len() > MOST_MAYBE {
            return Ok(Ternary::Maybe);
        }
        let mut check = check.to_vec();
        let (mut answer, mut recheck) = (None, false);
        for round in 0..1_usize << doubts.len() {
            for (bit, at) in doubts.iter().enumerate() {
                check[*at] = known(round >> bit & 1 != 0);
            }
            let (now, again) = self.ask(s, index, &check)?;
            recheck |= again;
            if *answer.get_or_insert(now) != now {
                return Ok(Ternary::Maybe);
            }
        }
        Ok(match answer {
            Some(true) if recheck => Ternary::Maybe,
            answer => known(answer == Some(true)),
        })
    }

    /// `startScanKey`: tells the elements without any of which there is no row, the rare ones first.
    fn plan(&mut self, s: &mut Session, reader: &Reader, index: &Index) -> SqlResult<()> {
        if self.only_excludes {
            return Ok(());
        }
        let mut order: Vec<(u64, usize)> = Vec::with_capacity(self.rows.len());
        for (i, rows) in self.rows.iter().enumerate() {
            order.push((if self.rows.len() == 1 { 0 } else { rows.count(reader)? }, i));
        }
        order.sort_unstable();
        let mut check = vec![Ternary::Maybe; self.rows.len()];
        for (_, at) in &order {
            self.required.push(*at);
            check[*at] = Ternary::False;
            if self.required.len() < order.len() && self.tri(s, index, &check)? == Ternary::False {
                break;
            }
        }
        Ok(())
    }

    /// Whether the row at a key is wanted.
    fn test(
        &mut self,
        s: &mut Session,
        reader: &Reader,
        index: &Index,
        row: &[u8],
    ) -> SqlResult<(bool, bool)> {
        let mut check = Vec::with_capacity(self.rows.len());
        for rows in &mut self.rows {
            let has = rows.seek(reader, row)? == Some(row);
            check.push(if has { Ternary::True } else { Ternary::False });
        }
        self.ask(s, index, &check)
    }

    /// `keyGetItem`: the first row wanted at or after a key.
    fn next(
        &mut self,
        s: &mut Session,
        reader: &Reader,
        index: &Index,
        mut from: Vec<u8>,
    ) -> SqlResult<Option<(Vec<u8>, bool)>> {
        loop {
            s.check()?;
            let mut first: Option<Vec<u8>> = None;
            for at in &self.required {
                if let Some(row) = self.rows[*at].seek(reader, &from)?
                    && first.as_ref().is_none_or(|f| row < f.as_slice())
                {
                    first = Some(row.to_vec());
                }
            }
            let Some(row) = first else { return Ok(None) };
            let (wanted, recheck) = self.test(s, reader, index, &row)?;
            if wanted {
                return Ok(Some((row, recheck)));
            }
            from = next_key(row);
        }
    }
}

/// The rows of the elements in a span that pass a test, which can also say that no more will.
fn collect(
    s: &mut Session,
    reader: &Reader,
    span: Span,
    mut wanted: impl FnMut(&mut Session, &[u8], &[u8]) -> SqlResult<Option<bool>>,
) -> SqlResult<Rows> {
    let mut rows = BTreeSet::new();
    let mut last: Option<(Vec<u8>, bool)> = None;
    let mut cursor = reader.kv.borrow_mut().scan(span, reader.at, ScanOpts::default())?;
    while let Some((key, value)) = cursor.next()? {
        s.check()?;
        let key = &key[PART_LEN..];
        let (row, rest) = entry_row(key, &value.bytes)?;
        let element = &key[2..key.len() - row.len()];
        // The rows of an element come together, so it is tested once.
        let known = last.as_ref().filter(|(l, _)| l == element).map(|(_, w)| *w);
        let take = match known {
            Some(take) => take,
            None => {
                let Some(take) = wanted(s, element, rest)? else { break };
                last = Some((element.to_vec(), take));
                take
            }
        };
        if take {
            rows.insert(row.to_vec());
        }
    }
    Ok(Rows::List(rows.into_iter().collect(), 0))
}

/// The rows with an element of a condition.
fn rows_of(
    s: &mut Session,
    (reader, index): (&Reader, &Index),
    (at, strategy): (usize, i16),
    (key, partial, extra): (Option<&Datum>, bool, &Extra),
) -> SqlResult<Rows> {
    let space = reader.table.space;
    let class = &index.classes[at];
    let partial = partial && class.has(COMPARE_PARTIAL);
    let Some(key) = key else {
        // A null matches no range of elements.
        return Ok(if partial {
            Rows::List(Vec::new(), 0)
        } else {
            Rows::stream(prefix(s, index, space, at, (Category::NullKey, None))?)
        });
    };
    let start = prefix(s, index, space, at, (Category::Normal, Some(key)))?;
    let ordered = index.keys[at].ordered();
    if !partial && ordered {
        return Ok(Rows::stream(start));
    }
    let mut within = span(index, space, at, (Category::Normal, Category::Normal));
    if ordered {
        within.start = start;
    }
    collect(s, reader, within, |s, bytes, rest| {
        let found = element(s, index, at, bytes, rest)?;
        if !ordered {
            // The order is that of a function: every element is looked at.
            let order = compare(s, index, at, &found, key)?;
            if !partial || order.is_lt() {
                return Ok(Some(order.is_eq()));
            }
        }
        let args = [Some(key.clone()), Some(found), Some(strategy.into()), Some(PLACEHOLDER)];
        let data = GinPartial { extra: extra.clone() };
        let order = class.call(s, COMPARE_PARTIAL, &args, data)?.0;
        let order = order.map_or(Ok(0), |o| o.as_i32())?;
        Ok(if order > 0 && ordered { None } else { Some(order == 0) })
    })
}

/// Every row with an element in the column, and those whose value is null when they are asked for too.
fn all_rows(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    at: usize,
    nulls: bool,
) -> SqlResult<Rows> {
    let last = if nulls { Category::NullItem } else { Category::EmptyItem };
    let within = span(index, reader.table.space, at, (Category::Normal, last));
    collect(s, reader, within, |_, _, _| Ok(Some(true)))
}

/// What `startScan` does with `gin_fuzzy_search_limit`: when every element has many more rows than the limit, some of each
/// one are left out, in the hope that about as many as the limit are found.
fn thin(s: &mut Session, reader: &Reader, conditions: &mut [Condition]) -> SqlResult<()> {
    let limit = s.guc.int("gin_fuzzy_search_limit", 0);
    if limit <= 0 {
        return Ok(());
    }
    let elements = conditions.iter().map(|c| c.rows.len()).sum::<usize>() as f64;
    let limit = limit as f64;
    let mut counts = Vec::new();
    for rows in conditions.iter().flat_map(|c| &c.rows) {
        let count = rows.count(reader)? as f64;
        if count <= elements * limit {
            return Ok(());
        }
        counts.push(count);
    }
    for (rows, count) in conditions.iter_mut().flat_map(|c| &mut c.rows).zip(counts) {
        rows.thin(Chance { state: s.env().random(), kept: limit / (count / elements).floor() });
    }
    Ok(())
}

/// `ginNewScanKey`; `None` when no row can meet the conditions.
fn conditions(
    s: &mut Session,
    reader: &Reader,
    index: &Index,
    keys: &[ScanKey],
) -> SqlResult<Option<Vec<Condition>>> {
    let mut out: Vec<(Condition, GinSearchMode)> = Vec::new();
    let mut normal = vec![false; index.classes.len()];
    for key in keys {
        let at = usize::try_from(key.column - 1).ok().filter(|a| *a < index.classes.len());
        let at = at.ok_or_else(|| SqlError::internal("a condition on no column of an index"))?;
        if key.any_of {
            return Err(SqlError::internal("GIN does not support a list of values"));
        }
        let Some(argument) = &key.argument else { return Ok(None) };
        let strategy = key.strategy as i16;
        let mut args = vec![Some(PLACEHOLDER); 7];
        (args[0], args[2]) = (Some(argument.clone()), Some(strategy.into()));
        let class = &index.classes[at];
        let (_, query) = class.call(s, EXTRACT_QUERY, &args, GinQuery::default())?;
        if query.keys.is_empty() && query.search_mode == GinSearchMode::Default {
            return Ok(None);
        }
        let mut rows = Vec::with_capacity(query.keys.len() + 1);
        for (i, element) in query.keys.iter().enumerate() {
            let partial = query.partial.get(i).copied().unwrap_or(false);
            let extra = query.extra.get(i).unwrap_or(&None);
            let element = (element.as_ref(), partial, extra);
            rows.push(rows_of(s, (reader, index), (at, strategy), element)?);
        }
        if query.search_mode == GinSearchMode::IncludeEmpty {
            let space = reader.table.space;
            rows.push(Rows::stream(prefix(s, index, space, at, (Category::EmptyItem, None))?));
        }
        normal[at] |= query.search_mode != GinSearchMode::All;
        let condition = Condition {
            at,
            strategy,
            query: Some(argument.clone()),
            keys: query.keys,
            extra: query.extra,
            rows,
            required: Vec::new(),
            only_excludes: query.search_mode == GinSearchMode::All,
            everything: false,
        };
        out.push((condition, query.search_mode));
    }
    // Something has to give the rows of a column: the first condition that only takes some away reads them all.
    for (condition, mode) in &mut out {
        if *mode == GinSearchMode::All && !normal[condition.at] {
            normal[condition.at] = true;
            condition.only_excludes = false;
            condition.rows.push(all_rows(s, reader, index, condition.at, false)?);
        }
    }
    let mut out: Vec<Condition> = out.into_iter().map(|(c, _)| c).collect();
    if out.is_empty() {
        out.push(Condition {
            at: 0,
            strategy: 0,
            query: None,
            keys: Vec::new(),
            extra: Vec::new(),
            rows: vec![all_rows(s, reader, index, 0, true)?],
            required: Vec::new(),
            only_excludes: false,
            everything: true,
        });
    }
    out.sort_by_key(|c| c.only_excludes);
    thin(s, reader, &mut out)?;
    for condition in &mut out {
        condition.plan(s, reader, index)?;
    }
    Ok(Some(out))
}

impl GinFinder {
    /// Starts a search.
    pub fn new(
        s: &mut Session,
        reader: Reader,
        index: std::rc::Rc<Index>,
        keys: &[ScanKey],
    ) -> SqlResult<GinFinder> {
        let conditions = conditions(s, &reader, &index, keys)?;
        Ok(GinFinder { reader, index, conditions, from: Some(Vec::new()) })
    }
}

impl Finder for GinFinder {
    /// `scanGetItem`.
    fn next(&mut self, s: &mut Session) -> SqlResult<Option<Found>> {
        let (reader, index) = (&self.reader, &self.index);
        let Some(conditions) = &mut self.conditions else { return Ok(None) };
        let Some(mut from) = self.from.take() else { return Ok(None) };
        'again: loop {
            let mut recheck = false;
            let mut row: Option<Vec<u8>> = None;
            for condition in conditions.iter_mut() {
                if condition.only_excludes {
                    let Some(row) = &row else { continue };
                    let (wanted, again) = condition.test(s, reader, index, row)?;
                    if !wanted {
                        from = next_key(row.clone());
                        continue 'again;
                    }
                    recheck |= again;
                    continue;
                }
                let Some((found, again)) = condition.next(s, reader, index, from.clone())? else {
                    return Ok(None);
                };
                if row.as_ref().is_some_and(|r| *r != found) {
                    // The conditions before this one have to look from here on.
                    from = found;
                    continue 'again;
                }
                recheck |= again;
                from.clone_from(&found);
                row = Some(found);
            }
            let Some(row) = row else { return Ok(None) };
            self.from = Some(next_key(row.clone()));
            return Ok(Some(Found { suffix: row, recheck, number: None }));
        }
    }
}
