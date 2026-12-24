//! Translated from regex/rege_dfa.c of the reference (see NOTICE): the deterministic automaton, whose states are made as a
//! text asks for them and kept in a cache.

use super::color::{Color, RAINBOW, WHITE};
use super::compact::Compact;
use super::exec::Match;
use super::{Code, INFINITE, Re};

/// The place of a set of states in the cache.
type Set = u32;

const NONE: Set = Set::MAX;

const STARTER: u8 = 0o1;
/// The last state is in it: what was before the last character is a match.
const POST: u8 = 0o2;
const LOCKED: u8 = 0o4;
const NO_PROGRESS: u8 = 0o10;

/// An arc of the cache: the set that it leaves and its color.
#[derive(Clone, Copy, Debug)]
struct SetArc {
    from: Set,
    color: Color,
}

const NO_ARC: SetArc = SetArc { from: NONE, color: WHITE };

#[derive(Clone, Copy, Debug)]
struct StateSet {
    hash: u32,
    flags: u8,
    /// The first of the arcs that arrive at it.
    ins: SetArc,
    /// One more than the last place where it was, or 0.
    seen: usize,
}

/// A reference to a group, that a part is instead of an automaton.
#[derive(Clone, Copy, Debug)]
pub struct Back {
    pub group: usize,
    pub min: i32,
    pub max: i32,
}

/// A deterministic automaton.
pub struct Dfa<'a> {
    automaton: &'a Compact,
    colors: usize,
    words: usize,
    /// The most sets that the cache has.
    most: usize,
    sets: Vec<StateSet>,
    /// The states of each set, as bits.
    states: Vec<u32>,
    /// Where each color goes from each set.
    outs: Vec<Set>,
    /// The next arc that arrives at the same set.
    chains: Vec<SetArc>,
    work: Vec<u32>,
    /// The last places of the sets of the last state, and of no progress, that left the cache.
    last_post: usize,
    last_no_progress: usize,
    /// Where to look next for a set that can leave the cache.
    next: usize,
    pub back: Option<Back>,
}

fn has(states: &[u32], s: usize) -> bool {
    states[s / 32] & (1 << (s % 32)) != 0
}

fn put(states: &mut [u32], s: usize) {
    states[s / 32] |= 1 << (s % 32);
}

impl<'a> Dfa<'a> {
    pub fn new(automaton: &'a Compact, back: Option<Back>) -> Re<Dfa<'a>> {
        const MOST: usize = i32::MAX as usize;
        let most = automaton.states() * 2;
        let words = automaton.states().div_ceil(32);
        let colors = automaton.colors as usize;
        if words >= MOST / (most + 1) || colors >= MOST / most {
            return Err(Code::TooBig.into());
        }
        Ok(Dfa {
            automaton,
            colors,
            words,
            most,
            sets: vec![],
            states: vec![],
            outs: vec![],
            chains: vec![],
            work: vec![0; words],
            last_post: 0,
            last_no_progress: 0,
            next: 0,
            back,
        })
    }

    fn arc(&self, set: Set, color: Color) -> usize {
        set as usize * self.colors + color as usize
    }

    fn is_post(&self, set: Set) -> bool {
        self.sets[set as usize].flags & POST != 0
    }

    /// The set of the start.
    fn start(&mut self, at: usize) -> Re<Set> {
        let is_there = self.sets.first().is_some_and(|s| s.flags & STARTER != 0);
        let set = if is_there {
            0
        } else {
            let set = self.vacant(at, at)?;
            let from = set as usize * self.words;
            self.states[from..from + self.words].fill(0);
            put(&mut self.states[from..], self.automaton.pre as usize);
            let hash = self.states[from..from + self.words].iter().fold(0, |h, w| h ^ w);
            let new = &mut self.sets[set as usize];
            new.hash = hash;
            new.flags = STARTER | LOCKED | NO_PROGRESS;
            set
        };
        for set in &mut self.sets {
            set.seen = 0;
        }
        self.sets[set as usize].seen = at + 1;
        self.last_post = 0;
        self.last_no_progress = 0;
        Ok(set)
    }

    /// A place of the cache for a new set.
    fn vacant(&mut self, at: usize, start: usize) -> Re<Set> {
        if self.sets.len() < self.most {
            self.sets.push(StateSet { hash: 0, flags: 0, ins: NO_ARC, seen: 0 });
            self.states.resize(self.sets.len() * self.words, 0);
            self.outs.resize(self.sets.len() * self.colors, NONE);
            self.chains.resize(self.sets.len() * self.colors, NO_ARC);
            return Ok((self.sets.len() - 1) as Set);
        }
        let set = self.pick(at, start)?;
        // Nothing goes to it now.
        let mut arc = std::mem::replace(&mut self.sets[set as usize].ins, NO_ARC);
        while arc.from != NONE {
            let i = self.arc(arc.from, arc.color);
            self.outs[i] = NONE;
            arc = std::mem::replace(&mut self.chains[i], NO_ARC);
        }
        // Nor does it go to others.
        for color in 0..self.colors as Color {
            let i = self.arc(set, color);
            let to = std::mem::replace(&mut self.outs[i], NONE);
            if to == NONE {
                continue;
            }
            let after = std::mem::replace(&mut self.chains[i], NO_ARC);
            let is_it = |arc: SetArc| arc.from == set && arc.color == color;
            let mut arc = self.sets[to as usize].ins;
            if is_it(arc) {
                self.sets[to as usize].ins = after;
                continue;
            }
            while arc.from != NONE {
                let i = self.arc(arc.from, arc.color);
                if is_it(self.chains[i]) {
                    self.chains[i] = after;
                    break;
                }
                arc = self.chains[i];
            }
        }
        let StateSet { flags, seen, .. } = self.sets[set as usize];
        if flags & POST != 0 {
            self.last_post = self.last_post.max(seen);
        }
        if flags & NO_PROGRESS != 0 {
            self.last_no_progress = self.last_no_progress.max(seen);
        }
        Ok(set)
    }

    /// A set that has not been used for a while.
    fn pick(&mut self, at: usize, start: usize) -> Re<Set> {
        let recent = self.most * 2 / 3;
        let ancient = if at - start > recent { at - recent } else { start };
        let len = self.sets.len();
        for i in (self.next..len).chain(0..self.next) {
            let StateSet { flags, seen, .. } = self.sets[i];
            if seen <= ancient && flags & LOCKED == 0 {
                self.next = i + 1;
                return Ok(i as Set);
            }
        }
        Err(Code::Assert.into())
    }

    /// The last place where nothing of the match had been seen.
    fn last_cold(&self) -> usize {
        let cold = self.sets.iter().filter(|s| s.flags & NO_PROGRESS != 0).map(|s| s.seen);
        cold.max().unwrap_or(0).max(self.last_no_progress).saturating_sub(1)
    }

    /// The end of the last match, that a set saw one character later.
    fn last_match(&self) -> Option<usize> {
        let post = self.sets.iter().filter(|s| s.flags & POST != 0).map(|s| s.seen);
        let last = post.max().unwrap_or(0).max(self.last_post);
        last.checked_sub(2)
    }
}

impl<'a> Match<'a> {
    fn color(&self, at: usize) -> Color {
        self.regex.map.color(&self.regex.locale, self.text[at])
    }

    /// The first set for a match from a place, after what is before it.
    fn first_set(&mut self, d: &mut Dfa<'a>, start: usize) -> Re<Option<Set>> {
        let set = d.start(start)?;
        let color = if start == 0 { self.start_color(d.automaton) } else { self.color(start - 1) };
        let set = self.miss(d, set, color, start, start)?;
        if let Some(set) = set {
            d.sets[set as usize].seen = start + 1;
        }
        Ok(set)
    }

    fn start_color(&self, automaton: &Compact) -> Color {
        automaton.bos[usize::from(!self.inside.start)]
    }

    /// The set after the character of a place, if there is one.
    #[inline]
    fn step(&mut self, d: &mut Dfa<'a>, set: Set, at: usize, start: usize) -> Re<Option<Set>> {
        let color = self.color(at);
        let next = match d.outs[d.arc(set, color)] {
            NONE => self.miss(d, set, color, at + 1, start)?,
            next => Some(next),
        };
        if let Some(next) = next {
            d.sets[next as usize].seen = at + 2;
        }
        Ok(next)
    }

    /// The end of the longest match from a place up to another.
    pub fn longest(&mut self, d: &mut Dfa<'a>, start: usize, stop: usize) -> Re<Option<usize>> {
        let end = self.text.len();
        if let Some(back) = d.back.filter(|b| self.groups[b.group].is_some()) {
            return Ok(self.repeated_group(back, start, (start, stop), false));
        }
        if let Some((min, max)) = d.automaton.match_all {
            let n = stop - start;
            return Ok(if n < min as usize {
                None
            } else if max != INFINITE && n > max as usize {
                Some(start + max as usize)
            } else {
                Some(stop)
            });
        }
        let Some(mut set) = self.first_set(d, start)? else { return Ok(None) };
        let real_stop = if stop == end { stop } else { stop + 1 };
        let mut at = start;
        while at < real_stop {
            let Some(next) = self.step(d, set, at, start)? else { break };
            at += 1;
            set = next;
        }
        if at == end && stop == end {
            let color = d.automaton.eos[usize::from(!self.inside.end)];
            if let Some(next) = self.miss(d, set, color, at, start)? {
                if d.is_post(next) {
                    return Ok(Some(at));
                }
                d.sets[next as usize].seen = at + 1;
            }
        }
        Ok(d.last_match())
    }

    /// The end of the shortest match from a place, that is from `min` to `max`, and where it could start at the latest.
    pub fn shortest(
        &mut self,
        d: &mut Dfa<'a>,
        start: usize,
        (min, max): (usize, usize),
    ) -> Re<Option<(usize, usize)>> {
        let end = self.text.len();
        if let Some(back) = d.back.filter(|b| self.groups[b.group].is_some()) {
            let found = self.repeated_group(back, start, (min, max), true);
            return Ok(found.map(|end| (end, start)));
        }
        if let Some((fewest, most)) = d.automaton.match_all {
            let (n, fewest) = (min - start, fewest as usize);
            if (most != INFINITE && n > most as usize) || max - start < fewest {
                return Ok(None);
            }
            return Ok(Some((min.max(start + fewest), start)));
        }
        let real_min = if min == end { min } else { min + 1 };
        let real_max = if max == end { max } else { max + 1 };
        let Some(mut set) = self.first_set(d, start)? else { return Ok(None) };
        let mut at = start;
        while at < real_max {
            let Some(next) = self.step(d, set, at, start)? else { return Ok(None) };
            at += 1;
            set = next;
            if d.is_post(set) && at >= real_min {
                break;
            }
        }
        let cold = d.last_cold();
        if d.is_post(set) && at > min {
            return Ok(Some((at - 1, cold)));
        }
        if at == end && max == end {
            let color = d.automaton.eos[usize::from(!self.inside.end)];
            match self.miss(d, set, color, at, start)? {
                Some(next) => set = next,
                None => return Ok(None),
            }
        }
        Ok(d.is_post(set).then_some((at, cold)))
    }

    /// Whether what is before a place matches from any one before. `last` is where the last call was.
    pub fn matches_until(
        &mut self,
        d: &mut Dfa<'a>,
        place: usize,
        last: &mut Option<(usize, Option<Set>)>,
    ) -> Re<bool> {
        if let Some((min, _)) = d.automaton.match_all {
            return Ok(place >= min as usize);
        }
        let (mut at, set) = match *last {
            Some((at, set)) if at <= place => (at, set),
            _ => (0, self.first_set(d, 0)?),
        };
        // Without a set nothing before the place matched.
        *last = last.filter(|(at, _)| *at <= place);
        let Some(mut set) = set else { return Ok(false) };
        while at < place {
            let Some(next) = self.step(d, set, at, 0)? else {
                *last = Some((at, None));
                return Ok(false);
            };
            at += 1;
            set = next;
        }
        *last = Some((at, Some(set)));
        let next = if at < self.text.len() {
            let color = self.color(at);
            match d.outs[d.arc(set, color)] {
                NONE => self.miss(d, set, color, at + 1, 0)?,
                next => Some(next),
            }
        } else {
            self.miss(d, set, d.automaton.eos[usize::from(!self.inside.end)], at, 0)?
        };
        Ok(next.is_some_and(|next| d.is_post(next)))
    }

    /// The end of the text of a group again as many times as it asks for.
    fn repeated_group(
        &self,
        back: Back,
        start: usize,
        (min, max): (usize, usize),
        is_shortest: bool,
    ) -> Option<usize> {
        let (from, to) = self.groups[back.group]?;
        let len = to - from;
        if len == 0 {
            return (min == start && back.min <= back.max).then_some(start);
        }
        let fewest = min.saturating_sub(start).div_ceil(len).max(back.min as usize);
        let mut most = (max - start) / len;
        if back.max != INFINITE {
            most = most.min(back.max as usize);
        }
        if most < fewest {
            return None;
        }
        if is_shortest && fewest == 0 {
            return Some(start);
        }
        let (mut at, mut n) = (start, 0);
        while n < most && self.is_same((from, to), at) {
            at += len;
            n += 1;
            if is_shortest && n >= fewest {
                break;
            }
        }
        (n >= fewest).then_some(at)
    }

    /// The set after a color, that the cache may not have.
    fn miss(
        &mut self,
        d: &mut Dfa<'a>,
        set: Set,
        color: Color,
        at: usize,
        start: usize,
    ) -> Re<Option<Set>> {
        let arc = d.arc(set, color);
        if d.outs[arc] != NONE {
            return Ok(Some(d.outs[arc]));
        }
        self.session.check()?;
        let automaton = d.automaton;
        let is_pseudo = self.regex.map.is_pseudo(color);
        let mut work = std::mem::take(&mut d.work);
        work.fill(0);
        let (mut is_post, mut no_progress, mut is_some) = (false, true, false);
        let from = set as usize * d.words;
        for s in bits(&d.states[from..from + d.words]) {
            for a in automaton.outs(s) {
                if a.color == color || (a.color == RAINBOW && !is_pseudo) {
                    put(&mut work, a.to as usize);
                    is_some = true;
                    is_post |= a.to == automaton.post;
                    no_progress &= automaton.no_progress[a.to as usize];
                }
            }
        }
        let mut saw_lacons = false;
        let mut goes_on = is_some && automaton.has_lacons;
        while goes_on {
            goes_on = false;
            for s in 0..automaton.states() {
                if !has(&work, s) {
                    continue;
                }
                for a in automaton.outs(s) {
                    if a.color < automaton.colors || has(&work, a.to as usize) {
                        continue;
                    }
                    saw_lacons = true;
                    if !self.lacon((a.color - automaton.colors) as usize - 1, at)? {
                        continue;
                    }
                    put(&mut work, a.to as usize);
                    goes_on = true;
                    is_post |= a.to == automaton.post;
                    no_progress &= automaton.no_progress[a.to as usize];
                }
            }
        }
        if !is_some {
            d.work = work;
            return Ok(None);
        }
        let hash = work.iter().fold(0, |h, w| h ^ w);
        let is_it = |(i, s): (usize, &StateSet)| {
            s.hash == hash && d.states[i * d.words..(i + 1) * d.words] == work
        };
        let next = match d.sets.iter().enumerate().position(is_it) {
            Some(i) => i as Set,
            None => {
                let next = d.vacant(at, start)?;
                let from = next as usize * d.words;
                d.states[from..from + d.words].copy_from_slice(&work);
                let new = &mut d.sets[next as usize];
                new.hash = hash;
                new.flags =
                    if is_post { POST } else { 0 } | if no_progress { NO_PROGRESS } else { 0 };
                next
            }
        };
        d.work = work;
        if !saw_lacons {
            // The answer of a constraint depends on the place, so an arc after one is not kept.
            d.outs[arc] = next;
            let ins = &mut d.sets[next as usize].ins;
            d.chains[arc] = std::mem::replace(ins, SetArc { from: set, color });
        }
        Ok(Some(next))
    }

    /// Whether a lookaround constraint holds at a place.
    fn lacon(&mut self, n: usize, at: usize) -> Re<bool> {
        self.check_stack()?;
        let regex = self.regex;
        let lacon = &regex.lacons[n];
        let mut d = match self.lacons[n].take() {
            Some(d) => d,
            None => Box::new(Dfa::new(&lacon.automaton, None)?),
        };
        let found = if lacon.look.is_ahead {
            self.shortest(&mut d, at, (at, self.text.len()))?.is_some()
        } else {
            let mut last = self.last_behind[n];
            let found = self.matches_until(&mut d, at, &mut last)?;
            self.last_behind[n] = last;
            found
        };
        self.lacons[n] = Some(d);
        Ok(found == lacon.look.is_positive)
    }
}

/// The states of a set.
fn bits(states: &[u32]) -> impl Iterator<Item = usize> {
    states.iter().enumerate().flat_map(|(i, word)| {
        let after = |w: &u32| Some(w & (w - 1)).filter(|w| *w != 0);
        let some = Some(*word).filter(|w| *w != 0);
        std::iter::successors(some, after).map(move |w| i * 32 + w.trailing_zeros() as usize)
    })
}
