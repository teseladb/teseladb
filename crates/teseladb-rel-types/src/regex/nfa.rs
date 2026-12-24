//! Translated from the first half of regex/regc_nfa.c of the reference (see NOTICE): the automaton that an expression is
//! built as, and what adds, moves and copies its arcs.
//!
//! The states and the arcs are in lists with the order of the reference, because the order decides which automaton comes out
//! and whether it is too big.

use std::cmp::Ordering;

use teseladb_rel_core::Session;

use super::color::{COLORLESS, Color, ColorMap, RAINBOW};
use super::{Code, Re};

/// The place of a state or of an arc.
pub type Id = u32;

/// No state or arc.
pub const NIL: Id = Id::MAX;

/// What an arc asks for, in the order that arcs are sorted in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// The end of the text (0) or of a line (1).
    End,
    /// A lookaround constraint.
    Lacon,
    /// The start of the text (0) or of a line (1).
    Begin,
    /// The next character has the color.
    Ahead,
    Empty,
    /// A character of the color.
    Plain,
    /// The last character had the color.
    Behind,
    CantMatch,
}

impl Kind {
    fn has_color(self) -> bool {
        matches!(self, Kind::Plain | Kind::Ahead | Kind::Behind)
    }

    /// Whether it asks for something without taking a character.
    pub fn is_constraint(self) -> bool {
        matches!(self, Kind::Begin | Kind::End | Kind::Behind | Kind::Ahead | Kind::Lacon)
    }
}

/// The arcs that leave a state.
pub const OUT: usize = 0;
/// The arcs that arrive at a state.
pub const IN: usize = 1;

/// An arc. `ends`, `next` and `prev` have a place for the list of the state it leaves, `OUT`, and one for the list of the
/// state it arrives at, `IN`.
#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub kind: Kind,
    pub color: Color,
    ends: [Id; 2],
    next: [Id; 2],
    prev: [Id; 2],
    color_next: Id,
    color_prev: Id,
}

impl Edge {
    pub fn from(&self) -> Id {
        self.ends[OUT]
    }

    pub fn to(&self) -> Id {
        self.ends[IN]
    }

    /// The state that has it in the list of a side.
    pub fn end(&self, side: usize) -> Id {
        self.ends[side]
    }
}

/// A state.
#[derive(Clone, Copy, Debug)]
pub struct State {
    /// Its number, that `clean` makes consecutive.
    pub no: u32,
    /// Whether it is the first or the last one.
    pub is_end: bool,
    head: [Id; 2],
    count: [u32; 2],
    pub next: Id,
    prev: Id,
    /// What the walk under way keeps, or `NIL`.
    pub tmp: Id,
}

/// The bytes that a state and an arc of the reference take, and those that an expression can: the limit has to be the same.
const STATE_BYTES: usize = 56;
const ARC_BYTES: usize = 72;
const BATCH_HEADER: usize = 16;
const MAX_BYTES: usize = 500_000 * (STATE_BYTES + 4 * ARC_BYTES);

/// How the memory of the states, or of the arcs, grows.
#[derive(Clone, Copy, Debug)]
struct Batch {
    each: usize,
    size: usize,
    used: usize,
}

impl Batch {
    fn new(each: usize, first: usize) -> Batch {
        // Full, and half of the first one.
        Batch { each, size: first / 2, used: first / 2 }
    }

    fn take(&mut self, space: &mut usize) -> Re<()> {
        const MAX_BATCH: usize = 1024;
        if self.used < self.size {
            self.used += 1;
            return Ok(());
        }
        if *space >= MAX_BYTES {
            return Err(Code::TooBig.into());
        }
        self.size = (self.size * 2).min(MAX_BATCH);
        self.used = 1;
        *space += BATCH_HEADER + self.size * self.each;
        Ok(())
    }
}

/// An automaton.
pub struct Nfa<'a> {
    pub session: &'a Session,
    states: Vec<State>,
    arcs: Vec<Edge>,
    free_states: Vec<Id>,
    free_arcs: Vec<Id>,
    /// The list of the states.
    pub first: Id,
    last: Id,
    /// How many states there have been since `clean`.
    pub count: u32,
    state_batch: Batch,
    arc_batch: Batch,
    space: usize,
    /// The first arc of each color, only in the automaton of the whole expression.
    chains: Option<Vec<Id>>,
    pub pre: Id,
    pub init: Id,
    pub fin: Id,
    pub post: Id,
    /// The colors of the start of the text and of a line.
    pub bos: [Color; 2],
    /// The colors of the end of the text and of a line.
    pub eos: [Color; 2],
    pub has_cant_match: bool,
    /// The fewest and the most characters, if it takes any text with a number of them.
    pub match_all: Option<(i32, i32)>,
    /// Where each state was copied to; empty between copies.
    copies: Vec<Id>,
}

impl<'a> Nfa<'a> {
    /// The automaton of a whole expression, or of a part of the one of `parent`.
    pub fn new(session: &'a Session, parent: Option<&Nfa<'_>>) -> Re<Nfa<'a>> {
        let mut nfa = Nfa {
            session,
            states: vec![],
            arcs: vec![],
            free_states: vec![],
            free_arcs: vec![],
            first: NIL,
            last: NIL,
            count: 0,
            state_batch: Batch::new(STATE_BYTES, 32),
            arc_batch: Batch::new(ARC_BYTES, 64),
            space: parent.map_or(0, |p| p.space),
            chains: parent.is_none().then(Vec::new),
            pre: NIL,
            init: NIL,
            fin: NIL,
            post: NIL,
            bos: [COLORLESS; 2],
            eos: [COLORLESS; 2],
            has_cant_match: false,
            match_all: None,
            copies: vec![],
        };
        nfa.post = nfa.new_state()?;
        nfa.pre = nfa.new_state()?;
        nfa.states[nfa.post as usize].is_end = true;
        nfa.states[nfa.pre as usize].is_end = true;
        nfa.init = nfa.new_state()?;
        nfa.fin = nfa.new_state()?;
        let (pre, init, fin, post) = (nfa.pre, nfa.init, nfa.fin, nfa.post);
        nfa.new_arc(Kind::Plain, RAINBOW, pre, init)?;
        nfa.new_arc(Kind::Begin, 1, pre, init)?;
        nfa.new_arc(Kind::Begin, 0, pre, init)?;
        nfa.new_arc(Kind::Plain, RAINBOW, fin, post)?;
        nfa.new_arc(Kind::End, 1, fin, post)?;
        nfa.new_arc(Kind::End, 0, fin, post)?;
        Ok(nfa)
    }

    /// Fails if the walk is too deep.
    pub fn check_stack(&self) -> Re<()> {
        self.session.check_stack().map_err(|_| Code::TooBig.into())
    }

    /// Lets the core go to others, and fails if the statement was cancelled.
    pub fn check(&self) -> Re<()> {
        Ok(self.session.check()?)
    }

    pub fn state(&self, s: Id) -> &State {
        &self.states[s as usize]
    }

    pub fn state_mut(&mut self, s: Id) -> &mut State {
        &mut self.states[s as usize]
    }

    pub fn arc(&self, a: Id) -> &Edge {
        &self.arcs[a as usize]
    }

    /// How many places of states there are, for the walks that keep something for each.
    pub fn places(&self) -> usize {
        self.states.len()
    }

    /// The first arc of a list of a state.
    pub fn head(&self, side: usize, s: Id) -> Id {
        self.states[s as usize].head[side]
    }

    /// The arc after another in a list.
    pub fn after(&self, side: usize, a: Id) -> Id {
        self.arcs[a as usize].next[side]
    }

    /// How many arcs a list has.
    pub fn len(&self, side: usize, s: Id) -> u32 {
        self.states[s as usize].count[side]
    }

    /// The arcs of a list, that nothing changes meanwhile.
    pub fn list(&self, side: usize, s: Id) -> impl Iterator<Item = &Edge> {
        self.ids(side, self.head(side, s)).map(|a| self.arc(a))
    }

    /// The arcs of a list from one of them.
    pub fn ids(&self, side: usize, from: Id) -> impl Iterator<Item = Id> {
        let some = |a: Id| (a != NIL).then_some(a);
        std::iter::successors(some(from), move |a| some(self.after(side, *a)))
    }

    /// Whether an arc like this leaves a state.
    pub fn has_out(&self, s: Id, kind: Kind, color: Color) -> bool {
        self.list(OUT, s).any(|a| (a.kind, a.color) == (kind, color))
    }

    /// The colors of the characters that leave a state.
    pub fn out_colors(&self, s: Id) -> impl Iterator<Item = Color> {
        self.list(OUT, s).filter(|a| a.kind == Kind::Plain).map(|a| a.color)
    }

    /// A new state, the last one of the list.
    pub fn new_state(&mut self) -> Re<Id> {
        self.check()?;
        let state = State {
            no: self.count,
            is_end: false,
            head: [NIL; 2],
            count: [0; 2],
            next: NIL,
            prev: self.last,
            tmp: NIL,
        };
        let s = if let Some(s) = self.free_states.pop() {
            self.states[s as usize] = state;
            s
        } else {
            self.state_batch.take(&mut self.space)?;
            self.states.push(state);
            (self.states.len() - 1) as Id
        };
        self.count += 1;
        match self.last {
            NIL => self.first = s,
            last => self.states[last as usize].next = s,
        }
        self.last = s;
        Ok(s)
    }

    /// Takes a state away with its arcs.
    pub fn drop_state(&mut self, s: Id) {
        for side in [IN, OUT] {
            while self.head(side, s) != NIL {
                self.free_arc(self.head(side, s));
            }
        }
        self.free_state(s);
    }

    /// Takes a state without arcs away.
    pub fn free_state(&mut self, s: Id) {
        let State { next, prev, .. } = *self.state(s);
        match next {
            NIL => self.last = prev,
            next => self.states[next as usize].prev = prev,
        }
        match prev {
            NIL => self.first = next,
            prev => self.states[prev as usize].next = next,
        }
        self.free_states.push(s);
    }

    /// Adds an arc, if there is not one like it.
    pub fn new_arc(&mut self, kind: Kind, color: Color, from: Id, to: Id) -> Re<()> {
        self.check()?;
        let ends = [from, to];
        let side = if self.len(OUT, from) <= self.len(IN, to) { OUT } else { IN };
        let is_there = self
            .list(side, ends[side])
            .any(|a| a.ends == ends && a.color == color && a.kind == kind);
        if is_there { Ok(()) } else { self.create_arc(kind, color, from, to) }
    }

    /// Adds an arc between the state that has it in the list of a side and the other one.
    pub fn new_arc_at(
        &mut self,
        kind: Kind,
        color: Color,
        side: usize,
        (end, other): (Id, Id),
    ) -> Re<()> {
        if side == OUT {
            self.new_arc(kind, color, end, other)
        } else {
            self.new_arc(kind, color, other, end)
        }
    }

    /// Adds an arc that is not there.
    pub fn create_arc(&mut self, kind: Kind, color: Color, from: Id, to: Id) -> Re<()> {
        let arc = Edge {
            kind,
            color,
            ends: [from, to],
            next: [NIL; 2],
            prev: [NIL; 2],
            color_next: NIL,
            color_prev: NIL,
        };
        let a = if let Some(a) = self.free_arcs.pop() {
            self.arcs[a as usize] = arc;
            a
        } else {
            self.arc_batch.take(&mut self.space)?;
            self.arcs.push(arc);
            (self.arcs.len() - 1) as Id
        };
        self.link(IN, a);
        self.link(OUT, a);
        self.link_color(a);
        Ok(())
    }

    /// Takes an arc away.
    pub fn free_arc(&mut self, a: Id) {
        self.unlink_color(a);
        self.unlink(OUT, a);
        self.unlink(IN, a);
        self.free_arcs.push(a);
    }

    fn link(&mut self, side: usize, a: Id) {
        let state = &mut self.states[self.arcs[a as usize].ends[side] as usize];
        let head = std::mem::replace(&mut state.head[side], a);
        state.count[side] += 1;
        self.arcs[a as usize].next[side] = head;
        self.arcs[a as usize].prev[side] = NIL;
        if head != NIL {
            self.arcs[head as usize].prev[side] = a;
        }
    }

    fn unlink(&mut self, side: usize, a: Id) {
        let arc = self.arcs[a as usize];
        let state = &mut self.states[arc.ends[side] as usize];
        state.count[side] -= 1;
        match arc.prev[side] {
            NIL => state.head[side] = arc.next[side],
            prev => self.arcs[prev as usize].next[side] = arc.next[side],
        }
        if arc.next[side] != NIL {
            self.arcs[arc.next[side] as usize].prev[side] = arc.prev[side];
        }
    }

    fn link_color(&mut self, a: Id) {
        let arc = self.arcs[a as usize];
        let Some(chains) = &mut self.chains else { return };
        let Ok(color) = usize::try_from(arc.color) else { return };
        if !arc.kind.has_color() {
            return;
        }
        if chains.len() <= color {
            chains.resize(color + 1, NIL);
        }
        let head = std::mem::replace(&mut chains[color], a);
        self.arcs[a as usize].color_next = head;
        self.arcs[a as usize].color_prev = NIL;
        if head != NIL {
            self.arcs[head as usize].color_prev = a;
        }
    }

    fn unlink_color(&mut self, a: Id) {
        let arc = self.arcs[a as usize];
        let Some(chains) = &mut self.chains else { return };
        if arc.color < 0 || !arc.kind.has_color() {
            return;
        }
        match arc.color_prev {
            NIL => chains[arc.color as usize] = arc.color_next,
            prev => self.arcs[prev as usize].color_next = arc.color_next,
        }
        if arc.color_next != NIL {
            self.arcs[arc.color_next as usize].color_prev = arc.color_prev;
        }
    }

    fn color_head(&self, color: Color) -> Id {
        let chains = self.chains.as_ref();
        chains.and_then(|c| c.get(color as usize)).copied().unwrap_or(NIL)
    }

    /// Gives the arcs of a color another one.
    pub fn recolor(&mut self, color: Color, new: Color) {
        while self.color_head(color) != NIL {
            let a = self.color_head(color);
            self.unlink_color(a);
            self.arcs[a as usize].color = new;
            self.link_color(a);
        }
    }

    /// Adds an arc of another color beside each one of a color.
    pub fn also_color(&mut self, color: Color, new: Color) -> Re<()> {
        let mut a = self.color_head(color);
        while a != NIL {
            let arc = self.arcs[a as usize];
            self.new_arc(arc.kind, new, arc.from(), arc.to())?;
            a = self.arcs[a as usize].color_next;
        }
        Ok(())
    }

    /// Adds an arc like another one between two states.
    pub fn copy_arc(&mut self, a: Id, from: Id, to: Id) -> Re<()> {
        let Edge { kind, color, .. } = *self.arc(a);
        self.new_arc(kind, color, from, to)
    }

    /// The order of two arcs of lists of a side.
    fn order(&self, side: usize, a: Id, b: Id) -> Ordering {
        let key = |a: Id| {
            let arc = self.arc(a);
            (self.state(arc.ends[1 - side]).no, arc.color, arc.kind)
        };
        key(a).cmp(&key(b))
    }

    fn sort(&mut self, side: usize, s: Id) {
        if self.len(side, s) <= 1 {
            return;
        }
        let mut arcs: Vec<Id> = self.ids(side, self.head(side, s)).collect();
        arcs.sort_unstable_by(|a, b| self.order(side, *a, *b));
        let mut prev = NIL;
        for a in arcs {
            match prev {
                NIL => self.states[s as usize].head[side] = a,
                prev => self.arcs[prev as usize].next[side] = a,
            }
            self.arcs[a as usize].prev[side] = prev;
            self.arcs[a as usize].next[side] = NIL;
            prev = a;
        }
    }

    /// Moves the arcs of a list of a state to another state.
    pub fn move_list(&mut self, side: usize, old: Id, new: Id) -> Re<()> {
        let (from, to) = (self.len(side, old), self.len(side, new));
        if to == 0 || from < 4 || (from <= 32 && to <= 32) {
            while self.head(side, old) != NIL {
                let a = self.head(side, old);
                let Edge { kind, color, mut ends, .. } = *self.arc(a);
                ends[side] = new;
                if to == 0 {
                    self.create_arc(kind, color, ends[OUT], ends[IN])?;
                } else {
                    self.new_arc(kind, color, ends[OUT], ends[IN])?;
                }
                self.free_arc(a);
            }
            return Ok(());
        }
        self.check()?;
        self.sort(side, old);
        self.sort(side, new);
        let (mut a, mut there) = (self.head(side, old), self.head(side, new));
        while a != NIL {
            let after = self.after(side, a);
            let order = if there == NIL { Ordering::Less } else { self.order(side, a, there) };
            match order {
                Ordering::Less => {
                    self.unlink(side, a);
                    self.arcs[a as usize].ends[side] = new;
                    self.link(side, a);
                    a = after;
                }
                Ordering::Equal => {
                    there = self.after(side, there);
                    self.free_arc(a);
                    a = after;
                }
                Ordering::Greater => there = self.after(side, there),
            }
        }
        Ok(())
    }

    /// Moves the arcs that arrive at a state to another one.
    pub fn move_ins(&mut self, old: Id, new: Id) -> Re<()> {
        self.move_list(IN, old, new)
    }

    /// Moves the arcs that leave a state to another one.
    pub fn move_outs(&mut self, old: Id, new: Id) -> Re<()> {
        self.move_list(OUT, old, new)
    }

    /// Copies the arcs of a list of a state to another one that has none there.
    pub fn copy_list(&mut self, side: usize, old: Id, new: Id) -> Re<()> {
        let mut a = self.head(side, old);
        while a != NIL {
            let Edge { kind, color, mut ends, .. } = *self.arc(a);
            ends[side] = new;
            self.create_arc(kind, color, ends[OUT], ends[IN])?;
            a = self.after(side, a);
        }
        Ok(())
    }

    /// Adds to the arcs that arrive at a state those like the ones given that it does not have.
    pub fn merge_ins(&mut self, s: Id, mut arcs: Vec<Id>) -> Re<()> {
        if arcs.is_empty() {
            return Ok(());
        }
        self.check()?;
        self.sort(IN, s);
        arcs.sort_unstable_by(|a, b| self.order(IN, *a, *b));
        arcs.dedup_by(|a, b| self.order(IN, *a, *b) == Ordering::Equal);
        let mut there = self.head(IN, s);
        for a in arcs {
            while there != NIL && self.order(IN, a, there) == Ordering::Greater {
                there = self.after(IN, there);
            }
            if there != NIL && self.order(IN, a, there) == Ordering::Equal {
                there = self.after(IN, there);
                continue;
            }
            let Edge { kind, color, .. } = *self.arc(a);
            self.create_arc(kind, color, self.arc(a).from(), s)?;
        }
        Ok(())
    }

    /// Adds between two states an arc of a kind for each color that leaves another one.
    pub fn clone_outs(&mut self, old: Id, from: Id, to: Id, kind: Kind) -> Re<()> {
        let mut a = self.head(OUT, old);
        while a != NIL {
            self.new_arc(kind, self.arc(a).color, from, to)?;
            a = self.after(OUT, a);
        }
        Ok(())
    }

    /// Takes away what is between two states.
    pub fn delete_between(&mut self, left: Id, right: Id) -> Re<()> {
        self.state_mut(right).tmp = right;
        self.delete_from(left)?;
        self.state_mut(right).tmp = NIL;
        self.state_mut(left).tmp = NIL;
        Ok(())
    }

    fn delete_from(&mut self, s: Id) -> Re<()> {
        self.check_stack()?;
        if self.head(OUT, s) == NIL || self.state(s).tmp != NIL {
            return Ok(());
        }
        self.state_mut(s).tmp = s;
        while self.head(OUT, s) != NIL {
            let a = self.head(OUT, s);
            let to = self.arc(a).to();
            self.delete_from(to)?;
            self.free_arc(a);
            if self.head(IN, to) == NIL && self.state(to).tmp == NIL {
                self.free_state(to);
            }
        }
        self.state_mut(s).tmp = NIL;
        Ok(())
    }

    /// Copies what is between two states of `source`, or of this one, to between two states of this one.
    pub fn copy_between(
        &mut self,
        source: Option<&Nfa<'_>>,
        (start, stop): (Id, Id),
        (from, to): (Id, Id),
    ) -> Re<()> {
        if start == stop {
            return self.new_arc(Kind::Empty, 0, from, to);
        }
        let places = source.map_or(self.states.len(), |s| s.states.len());
        if self.copies.len() < places {
            self.copies.resize(places, NIL);
        }
        let mut touched = vec![stop];
        self.copies[stop as usize] = to;
        self.copy_from(source, start, Some(from), &mut touched)?;
        for s in touched {
            self.copies[s as usize] = NIL;
        }
        Ok(())
    }

    fn copy_from(
        &mut self,
        source: Option<&Nfa<'_>>,
        s: Id,
        copy: Option<Id>,
        touched: &mut Vec<Id>,
    ) -> Re<()> {
        self.check_stack()?;
        if self.copies[s as usize] != NIL {
            return Ok(());
        }
        let copy = match copy {
            Some(copy) => copy,
            None => self.new_state()?,
        };
        self.copies[s as usize] = copy;
        touched.push(s);
        let mut a = source.unwrap_or(self).head(OUT, s);
        while a != NIL {
            let arc = *source.unwrap_or(self).arc(a);
            self.copy_from(source, arc.to(), None, touched)?;
            self.new_arc(arc.kind, arc.color, copy, self.copies[arc.to() as usize])?;
            a = source.unwrap_or(self).after(OUT, a);
        }
        Ok(())
    }

    /// Makes the constraints between two states ask for nothing.
    pub fn remove_constraints(&mut self, start: Id, stop: Id) -> Re<()> {
        if start == stop {
            return Ok(());
        }
        let mut seen = vec![false; self.states.len()];
        seen[stop as usize] = true;
        self.remove_constraints_from(start, &mut seen)
    }

    fn remove_constraints_from(&mut self, s: Id, seen: &mut [bool]) -> Re<()> {
        self.check_stack()?;
        if std::mem::replace(&mut seen[s as usize], true) {
            return Ok(());
        }
        let mut a = self.head(OUT, s);
        while a != NIL {
            let arc = *self.arc(a);
            self.remove_constraints_from(arc.to(), seen)?;
            let after = self.after(OUT, a);
            if arc.kind.is_constraint() {
                self.new_arc(Kind::Empty, 0, s, arc.to())?;
                self.free_arc(a);
            }
            a = after;
        }
        Ok(())
    }

    /// The state whose arcs take all that there is between two, if it is one character.
    pub fn single_color(&self, mut from: Id, mut to: Id) -> Option<Id> {
        let only_empty = |side: usize, s: Id| {
            let arc = self.list(side, s).next().filter(|a| a.kind == Kind::Empty)?;
            (self.len(side, s) == 1).then_some(arc.ends[1 - side])
        };
        from = only_empty(OUT, from).unwrap_or(from);
        to = only_empty(IN, to).unwrap_or(to);
        if from == to || self.head(OUT, from) == NIL {
            return None;
        }
        self.list(OUT, from).all(|a| a.kind == Kind::Plain && a.to() == to).then_some(from)
    }

    /// Gives the ends of the text and of a line their colors.
    pub fn special_colors(&mut self, map: &mut ColorMap) -> Re<()> {
        self.bos = [map.pseudo()?, map.pseudo()?];
        self.eos = [map.pseudo()?, map.pseudo()?];
        Ok(())
    }
}
