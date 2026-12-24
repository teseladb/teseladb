//! Whether a text, or what an index keeps of it, has what a query looks for. Translated from the second half of
//! utils/adt/tsvector_op.c of the reference (see NOTICE).

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlResult};

use super::{Item, Op, Operand, Query};
use crate::fts::vector::{Lexeme, Vector};

/// Whether something is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ternary {
    /// It is not.
    No,
    /// It is.
    Yes,
    /// It cannot be told without the places.
    Maybe,
}

impl Ternary {
    fn of(yes: bool) -> Ternary {
        if yes { Ternary::Yes } else { Ternary::No }
    }
}

/// Where an expression is found.
#[derive(Clone, Debug, Default)]
pub struct Places {
    /// The places, in order and once each. Of something wider than a lexeme, those where it ends.
    pub at: Vec<u16>,
    /// Whether they are the places where it is not.
    pub negate: bool,
    /// How many lexemes it takes besides one.
    pub width: i32,
}

/// Says whether a word is in what is searched.
pub trait Check {
    /// Whether the item `n` of the query is there. If `places` is given it leaves there where, or gives `Maybe` if it does not
    /// know.
    fn check(
        &mut self,
        s: &mut Session,
        n: usize,
        word: &Operand<&[u8]>,
        places: Option<&mut Places>,
    ) -> SqlResult<Ternary>;
}

/// How a query is evaluated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// Any negation is true.
    pub skip_not: bool,
    /// A phrase whose places are not known may be there.
    pub phrase_without_places: bool,
}

const LEFT_ONLY: u8 = 1;
const RIGHT_ONLY: u8 = 2;
const BOTH: u8 = 4;
const PLACE: u16 = 0x3fff;

/// The places of the left side, of the right one or of both, each side moved by its offset. Says whether there is any.
fn merge(
    left: &Places,
    right: &Places,
    wanted: u8,
    (left_by, right_by): (i32, i32),
    out: &mut Places,
) -> Ternary {
    let read = |places: &Places, n: usize, by: i32| {
        places.at.get(n).map_or(i32::MAX, |p| i32::from(p & PLACE) + by)
    };
    let (mut l, mut r) = (0, 0);
    while l < left.at.len() || r < right.at.len() {
        if l >= left.at.len() && wanted & RIGHT_ONLY == 0
            || r >= right.at.len() && wanted & LEFT_ONLY == 0
        {
            break;
        }
        let (a, b) = (read(left, l, left_by), read(right, r, right_by));
        let emit = match a.cmp(&b) {
            std::cmp::Ordering::Less => LEFT_ONLY,
            std::cmp::Ordering::Equal => BOTH,
            std::cmp::Ordering::Greater => RIGHT_ONLY,
        };
        l += usize::from(emit != RIGHT_ONLY);
        r += usize::from(emit != LEFT_ONLY);
        if wanted & emit != 0 && a.min(b) > 0 {
            out.at.push(a.min(b) as u16);
        }
    }
    Ternary::of(!out.at.is_empty())
}

impl Query<'_> {
    fn arguments(&self, n: usize) -> (usize, usize) {
        match self.item(n) {
            Item::Operator { left, .. } => (left, n + 1),
            Item::Operand(_) => (n, n),
        }
    }

    /// Evaluates a phrase or what is in one, with its places.
    fn phrase(
        &self,
        s: &mut Session,
        n: usize,
        flags: Flags,
        check: &mut dyn Check,
        out: &mut Places,
    ) -> SqlResult<Ternary> {
        s.check_stack()?;
        s.check()?;
        let (op, distance) = match self.item(n) {
            Item::Operand(word) => return check.check(s, n, &word, Some(out)),
            Item::Operator { op, distance, .. } => (op, i32::from(distance)),
        };
        if op == Op::Not {
            if flags.skip_not {
                out.negate = true;
                return Ok(Ternary::Yes);
            }
            let found = self.phrase(s, n + 1, flags, check, out)?;
            if found == Ternary::Maybe {
                return Ok(found);
            }
            let everywhere = found == Ternary::Yes && out.at.is_empty();
            out.negate = !everywhere && !out.negate;
            return Ok(Ternary::of(!everywhere));
        }
        let (left_at, right_at) = self.arguments(n);
        let (mut left, mut right) = (Places::default(), Places::default());
        let left_found = self.phrase(s, left_at, flags, check, &mut left)?;
        if left_found == Ternary::No && op != Op::Or {
            return Ok(Ternary::No);
        }
        let right_found = self.phrase(s, right_at, flags, check, &mut right)?;
        let none = [left_found, right_found].map(|f| f == Ternary::No);
        if none == [true, true] || none[1] && op != Op::Or {
            return Ok(Ternary::No);
        }
        if left_found == Ternary::Maybe || right_found == Ternary::Maybe {
            return Ok(Ternary::Maybe);
        }
        // The width of what is not found means nothing.
        let width = |places: &Places, none| if none { 0 } else { places.width };
        let (left_width, right_width) = (width(&left, none[0]), width(&right, none[1]));
        let offsets = if op == Op::Phrase {
            out.width = distance + left_width + right_width;
            (distance + right_width, 0)
        } else {
            // The narrower side is put at the end of the wider one.
            out.width = left_width.max(right_width);
            (out.width - left_width, out.width - right_width)
        };
        let all = BOTH | LEFT_ONLY | RIGHT_ONLY;
        let (wanted, negate) = match (op == Op::Or, left.negate, right.negate) {
            (false, true, true) => (all, true),
            (false, true, false) => (RIGHT_ONLY, false),
            (false, false, true) => (LEFT_ONLY, false),
            (false, false, false) => (BOTH, false),
            (true, true, true) => (BOTH, true),
            (true, true, false) => (LEFT_ONLY, true),
            (true, false, true) => (RIGHT_ONLY, true),
            (true, false, false) => (all, false),
        };
        let found = merge(&left, &right, wanted, offsets, out);
        out.negate = negate;
        Ok(if negate { Ternary::Yes } else { found })
    }

    fn ternary(
        &self,
        s: &mut Session,
        n: usize,
        flags: Flags,
        check: &mut dyn Check,
    ) -> SqlResult<Ternary> {
        s.check_stack()?;
        s.check()?;
        let op = match self.item(n) {
            Item::Operand(word) => return check.check(s, n, &word, None),
            Item::Operator { op, .. } => op,
        };
        let (left, right) = self.arguments(n);
        // What decides the operator on its own.
        let decides = if op == Op::Or { Ternary::Yes } else { Ternary::No };
        Ok(match op {
            Op::Not if flags.skip_not => Ternary::Yes,
            Op::Not => match self.ternary(s, right, flags, check)? {
                Ternary::No => Ternary::Yes,
                Ternary::Yes => Ternary::No,
                Ternary::Maybe => Ternary::Maybe,
            },
            Op::Phrase => match self.phrase(s, n, flags, check, &mut Places::default())? {
                Ternary::Maybe if !flags.phrase_without_places => Ternary::No,
                found => found,
            },
            Op::And | Op::Or => {
                let first = self.ternary(s, left, flags, check)?;
                if first == decides {
                    return Ok(first);
                }
                match self.ternary(s, right, flags, check)? {
                    found if found == decides || found == Ternary::Maybe => found,
                    _ => first,
                }
            }
        })
    }

    /// Evaluates a query that has items.
    pub fn execute(
        &self,
        s: &mut Session,
        flags: Flags,
        check: &mut dyn Check,
    ) -> SqlResult<Ternary> {
        self.ternary(s, 0, flags, check)
    }

    /// Where a query that has items matches: for each word or phrase that has to be there, its places. Of an `|` it gives the
    /// places of any side, with the greatest width of them. There are none if it does not match or if the places are not
    /// known.
    pub fn locations(&self, s: &mut Session, check: &mut dyn Check) -> SqlResult<Vec<Places>> {
        Ok(self.located(s, 0, check)?.unwrap_or_default())
    }

    fn located(
        &self,
        s: &mut Session,
        n: usize,
        check: &mut dyn Check,
    ) -> SqlResult<Option<Vec<Places>>> {
        s.check_stack()?;
        s.check()?;
        let mut places = Places::default();
        let op = match self.item(n) {
            Item::Operand(word) => {
                let found = check.check(s, n, &word, Some(&mut places))? == Ternary::Yes;
                return Ok(found.then(|| vec![places]));
            }
            Item::Operator { op, .. } => op,
        };
        let (left, right) = self.arguments(n);
        match op {
            Op::Not => Ok(self.located(s, right, check)?.is_none().then(Vec::new)),
            Op::Phrase => {
                let found = self.phrase(s, n, Flags::default(), check, &mut places)?;
                let shown = if places.negate { vec![] } else { vec![places] };
                Ok((found == Ternary::Yes).then_some(shown))
            }
            Op::And => {
                let Some(mut all) = self.located(s, left, check)? else { return Ok(None) };
                let Some(more) = self.located(s, right, check)? else { return Ok(None) };
                all.extend(more);
                Ok(Some(all))
            }
            Op::Or => {
                let left = self.located(s, left, check)?;
                let right = self.located(s, right, check)?;
                if left.is_none() && right.is_none() {
                    return Ok(None);
                }
                Ok(Some(either(left.unwrap_or_default(), right.unwrap_or_default())))
            }
        }
    }

    /// Whether a text has to have a word of the query to match it.
    pub fn requires_match(&self, s: &mut Session, n: usize) -> SqlResult<bool> {
        s.check_stack()?;
        let Item::Operator { op, .. } = self.item(n) else { return Ok(true) };
        let (left, right) = self.arguments(n);
        Ok(match op {
            Op::Not => false,
            Op::And | Op::Phrase => {
                self.requires_match(s, left)? || self.requires_match(s, right)?
            }
            Op::Or => self.requires_match(s, left)? && self.requires_match(s, right)?,
        })
    }
}

/// (A & B) | (C & D) is (A | C) & (A | D) & (B | C) & (B | D).
fn either(left: Vec<Places>, right: Vec<Places>) -> Vec<Places> {
    if left.is_empty() {
        return right;
    }
    if right.is_empty() {
        return left;
    }
    let mut all = Vec::with_capacity(left.len() * right.len());
    for l in &left {
        for r in &right {
            let mut both = Places { width: l.width.max(r.width), ..Places::default() };
            merge(l, r, BOTH | LEFT_ONLY | RIGHT_ONLY, (0, 0), &mut both);
            all.push(both);
        }
    }
    all
}

impl Vector<'_> {
    fn lexeme_matches(lexeme: &Lexeme<'_>, weights: u8, places: Option<&mut Places>) -> Ternary {
        if !lexeme.has_places() {
            // One without places has any weight.
            return if places.is_some() { Ternary::Maybe } else { Ternary::Yes };
        }
        let mut wanted = lexeme.places().filter(|p| weights == 0 || p.bit() & weights != 0);
        let Some(places) = places else {
            return Ternary::of(weights == 0 || wanted.next().is_some());
        };
        places.at.extend(wanted.map(|p| p.at()));
        Ternary::of(weights == 0 || !places.at.is_empty())
    }
}

impl Check for Vector<'_> {
    fn check(
        &mut self,
        _: &mut Session,
        _: usize,
        word: &Operand<&[u8]>,
        mut places: Option<&mut Places>,
    ) -> SqlResult<Ternary> {
        let mut result = Ternary::No;
        let mut all = Vec::new();
        for n in self.matches(word.word, word.prefix) {
            let found = Self::lexeme_matches(&self.get(n), word.weights, places.as_deref_mut());
            if !word.prefix || found == Ternary::Maybe {
                if let Some(places) = places.as_deref_mut().filter(|_| found == Ternary::Maybe) {
                    places.at.clear();
                }
                return Ok(found);
            }
            if found == Ternary::Yes {
                result = found;
                match places.as_deref_mut() {
                    Some(places) => all.append(&mut places.at),
                    None => break,
                }
            }
        }
        if let Some(places) = places {
            all.sort_unstable();
            all.dedup();
            places.at = all;
        }
        Ok(result)
    }
}

/// `tsvector @@ tsquery`.
pub fn matches(s: &mut Session, vector: &Datum, query: &Datum) -> SqlResult<bool> {
    let (mut vector, query) = (Vector::new(vector)?, Query::new(query)?);
    if query.is_empty() {
        return Ok(false);
    }
    Ok(query.execute(s, Flags::default(), &mut vector)? != Ternary::No)
}

fn match_vq(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(matches(s, call.arg(0)?, call.arg(1)?)?.into()))
}

fn match_qv(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    Ok(Some(matches(s, call.arg(1)?, call.arg(0)?)?.into()))
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[("ts_match_vq", match_vq), ("ts_match_qv", match_qv)]);
}
