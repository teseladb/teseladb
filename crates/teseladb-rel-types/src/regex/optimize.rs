//! Translated from regex/regc_nfa.c of the reference (see NOTICE): what makes an automaton one that can run, without empty
//! arcs or constraints on what is around a character.

use super::Re;
use super::color::{ColorMap, RAINBOW};
use super::nfa::{Edge, IN, Id, Kind, NIL, Nfa, OUT};

/// What comes out of a constraint beside another arc.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Beside {
    /// Nothing is both.
    Never,
    /// The arc asks for it already.
    Always,
    /// They cross.
    Both,
    /// The arc has to have the color of the constraint.
    Narrower,
}

fn beside(map: &ColorMap, con: &Edge, a: &Edge) -> Beside {
    use Kind::{Ahead, Begin, Behind, End, Plain};
    match (con.kind, a.kind) {
        (Ahead, Plain | Ahead) | (Behind, Plain | Behind) => {
            if con.color == a.color || con.color == RAINBOW && !map.is_pseudo(a.color) {
                Beside::Always
            } else if con.color != RAINBOW && a.color == RAINBOW && !map.is_pseudo(con.color) {
                Beside::Narrower
            } else {
                Beside::Never
            }
        }
        (Begin, Begin) | (End, End) if con.color == a.color => Beside::Always,
        (Begin, Plain | Begin | Behind)
        | (End, Plain | End | Ahead)
        | (Behind, Begin)
        | (Ahead, End) => Beside::Never,
        _ => Beside::Both,
    }
}

impl Nfa<'_> {
    /// Makes the automaton one that can run, and tells whether it can take something.
    pub fn optimize(&mut self, map: &ColorMap) -> Re<bool> {
        if self.has_cant_match {
            self.each_arc(|kind| kind == Kind::CantMatch);
            self.has_cant_match = false;
        }
        self.clean()?;
        self.fix_empties()?;
        self.fix_constraint_loops()?;
        self.absorb_all(map, OUT)?;
        self.absorb_all(map, IN)?;
        self.clean()?;
        if self.head(OUT, self.pre) == NIL {
            return Ok(false);
        }
        self.check_match_all(map)?;
        Ok(true)
    }

    /// Takes away the arcs of some kinds.
    fn each_arc(&mut self, goes: impl Fn(Kind) -> bool) {
        let mut s = self.first;
        while s != NIL {
            let mut a = self.head(OUT, s);
            while a != NIL {
                let after = self.after(OUT, a);
                if goes(self.arc(a).kind) {
                    self.free_arc(a);
                }
                a = after;
            }
            s = self.state(s).next;
        }
    }

    /// Takes a state away if nothing goes through it.
    fn drop_if_dead(&mut self, s: Id) {
        let is_dead = self.head(IN, s) == NIL || self.head(OUT, s) == NIL;
        if is_dead && !self.state(s).is_end {
            self.drop_state(s);
        }
    }

    fn drop_dead(&mut self) {
        let mut s = self.first;
        while s != NIL {
            let next = self.state(s).next;
            self.drop_if_dead(s);
            s = next;
        }
    }

    /// Takes away the states that are not between the first and the last one, and numbers the others.
    pub fn clean(&mut self) -> Re<()> {
        const REACHED: u8 = 1;
        const REACHES: u8 = 2;
        let mut marks = vec![0u8; self.places()];
        self.mark(OUT, self.pre, &mut marks, (0, REACHED))?;
        self.mark(IN, self.post, &mut marks, (REACHED, REACHES))?;
        let mut s = self.first;
        while s != NIL {
            let next = self.state(s).next;
            if marks[s as usize] != REACHES && !self.state(s).is_end {
                self.drop_state(s);
            }
            s = next;
        }
        self.count = 0;
        s = self.first;
        while s != NIL {
            self.state_mut(s).no = self.count;
            self.count += 1;
            s = self.state(s).next;
        }
        Ok(())
    }

    /// Changes the mark of the states that there are from one of them.
    fn mark(&self, side: usize, s: Id, marks: &mut [u8], (old, new): (u8, u8)) -> Re<()> {
        self.check_stack()?;
        if marks[s as usize] != old {
            return Ok(());
        }
        marks[s as usize] = new;
        for a in self.list(side, s) {
            self.mark(side, a.end(1 - side), marks, (old, new))?;
        }
        Ok(())
    }

    /// Moves the constraints on what was before to the start, if `side` is `OUT`, or those on what comes to the end, until
    /// the characters there answer them.
    fn absorb_all(&mut self, map: &ColorMap, side: usize) -> Re<()> {
        let (kinds, last, colors) = if side == OUT {
            ([Kind::Begin, Kind::Behind], self.pre, self.bos)
        } else {
            ([Kind::End, Kind::Ahead], self.post, self.eos)
        };
        let mut goes_on = true;
        while goes_on {
            goes_on = false;
            let mut s = self.first;
            while s != NIL {
                let next = self.state(s).next;
                let mut between = vec![];
                let mut a = self.head(side, s);
                while a != NIL {
                    let after = self.after(side, a);
                    if kinds.contains(&self.arc(a).kind) {
                        goes_on |= self.absorb(map, side, a, &mut between)?;
                    }
                    a = after;
                }
                self.drop_if_dead(s);
                s = next;
            }
        }
        let mut a = self.head(side, last);
        while a != NIL {
            let after = self.after(side, a);
            let arc = *self.arc(a);
            if arc.kind == kinds[0] {
                self.new_arc(Kind::Plain, colors[arc.color as usize], arc.from(), arc.to())?;
                self.free_arc(a);
            }
            a = after;
        }
        Ok(())
    }

    /// Moves a constraint past the state it is at. `between` has the states added for others of the same state.
    fn absorb(&mut self, map: &ColorMap, side: usize, con: Id, between: &mut Vec<Id>) -> Re<bool> {
        let other = 1 - side;
        let (mut con, mut near) = (con, self.arc(con).end(side));
        let far = self.arc(con).end(other);
        if self.state(near).is_end {
            return Ok(false);
        }
        if self.head(other, near) == NIL {
            self.free_arc(con);
            return Ok(true);
        }
        if self.len(side, near) > 1 {
            // The constraint gets a state of its own.
            let s = self.new_state()?;
            self.copy_list(other, near, s)?;
            let Edge { kind, color, .. } = *self.arc(con);
            self.new_arc_at(kind, color, side, (s, far))?;
            self.free_arc(con);
            near = s;
            con = self.head(side, near);
        }
        let asks = *self.arc(con);
        let mut a = self.head(other, near);
        while a != NIL {
            let after = self.after(other, a);
            let arc = *self.arc(a);
            let start = arc.end(side);
            let beside = beside(map, &asks, &arc);
            match beside {
                Beside::Never | Beside::Always => {}
                Beside::Narrower => {
                    self.new_arc_at(arc.kind, asks.color, side, (start, far))?;
                }
                Beside::Both => {
                    let is_it = |s: &&Id| {
                        self.arc(self.head(other, **s)).end(side) == start
                            && self.arc(self.head(side, **s)).end(other) == far
                    };
                    let found = between.iter().find(is_it).copied();
                    let s = match found {
                        Some(s) => s,
                        None => {
                            let s = self.new_state()?;
                            between.push(s);
                            s
                        }
                    };
                    self.new_arc_at(asks.kind, asks.color, side, (start, s))?;
                    self.new_arc_at(arc.kind, arc.color, side, (s, far))?;
                }
            }
            if beside != Beside::Always {
                self.free_arc(a);
            }
            a = after;
        }
        self.move_list(other, near, far)?;
        self.free_arc(con);
        Ok(true)
    }

    /// Takes the empty arcs away.
    fn fix_empties(&mut self) -> Re<()> {
        // First the states with only one arc, that is empty, on a side.
        for side in [OUT, IN] {
            let mut s = self.first;
            while s != NIL {
                let next = self.state(s).next;
                let a = self.head(side, s);
                let is_only = !self.state(s).is_end && self.len(side, s) == 1;
                if is_only && self.arc(a).kind == Kind::Empty {
                    let to = self.arc(a).end(1 - side);
                    if to != s {
                        self.move_list(1 - side, s, to)?;
                    }
                    self.drop_state(s);
                }
                s = next;
            }
        }
        // Then each state gets the arcs that arrive at those with empty arcs to it. The arcs that it had are after the new
        // ones, from its place in `had`.
        let mut had = vec![NIL; self.places()];
        let mut s = self.first;
        while s != NIL {
            had[s as usize] = self.head(IN, s);
            s = self.state(s).next;
        }
        s = self.first;
        while s != NIL {
            let is_needed =
                self.state(s).is_end || self.list(OUT, s).any(|a| a.kind != Kind::Empty);
            if is_needed {
                let mut found = vec![];
                self.empty_to(s, &had, &mut found)?;
                let mut arcs = vec![];
                for s2 in &found {
                    self.state_mut(*s2).tmp = NIL;
                    if *s2 != s {
                        let ids = self.ids(IN, had[*s2 as usize]);
                        arcs.extend(ids.filter(|a| self.arc(*a).kind != Kind::Empty));
                    }
                }
                let before = self.len(IN, s);
                self.merge_ins(s, arcs)?;
                let new = self.len(IN, s) - before;
                had[s as usize] = self.ids(IN, self.head(IN, s)).nth(new as usize).unwrap_or(NIL);
            }
            s = self.state(s).next;
        }
        self.each_arc(|kind| kind == Kind::Empty);
        self.drop_dead();
        Ok(())
    }

    /// The states with empty arcs to one, and itself.
    fn empty_to(&mut self, s: Id, had: &[Id], found: &mut Vec<Id>) -> Re<()> {
        self.check_stack()?;
        self.state_mut(s).tmp = s;
        found.push(s);
        let mut a = had[s as usize];
        while a != NIL {
            let arc = *self.arc(a);
            if arc.kind == Kind::Empty && self.state(arc.from()).tmp == NIL {
                self.empty_to(arc.from(), had, found)?;
            }
            a = self.after(IN, a);
        }
        Ok(())
    }

    fn has_constraint_out(&self, s: Id) -> bool {
        self.list(OUT, s).any(|a| a.kind.is_constraint())
    }

    /// Takes away the loops of only constraints.
    fn fix_constraint_loops(&mut self) -> Re<()> {
        let mut has_constraints = false;
        let mut s = self.first;
        while s != NIL {
            let next = self.state(s).next;
            let mut a = self.head(OUT, s);
            while a != NIL {
                let after = self.after(OUT, a);
                if self.arc(a).kind.is_constraint() {
                    if self.arc(a).to() == s {
                        self.free_arc(a);
                    } else {
                        has_constraints = true;
                    }
                }
                a = after;
            }
            if self.head(OUT, s) == NIL && !self.state(s).is_end {
                self.drop_state(s);
            }
            s = next;
        }
        if !has_constraints {
            return Ok(());
        }
        s = self.first;
        while s != NIL {
            s = if self.break_loop_from(s)? { self.first } else { self.state(s).next };
        }
        s = self.first;
        while s != NIL {
            let next = self.state(s).next;
            self.state_mut(s).tmp = NIL;
            self.drop_if_dead(s);
            s = next;
        }
        Ok(())
    }

    /// Looks for a loop of constraints from a state and breaks it. The `tmp` of a state is the next one of the path, or
    /// itself if there is no loop from it.
    fn break_loop_from(&mut self, s: Id) -> Re<bool> {
        self.check_stack()?;
        let tmp = self.state(s).tmp;
        if tmp == s {
            return Ok(false);
        }
        if tmp != NIL {
            self.break_loop(s)?;
            return Ok(true);
        }
        let mut a = self.head(OUT, s);
        while a != NIL {
            let arc = *self.arc(a);
            if arc.kind.is_constraint() {
                self.state_mut(s).tmp = arc.to();
                if self.break_loop_from(arc.to())? {
                    return Ok(true);
                }
            }
            a = self.after(OUT, a);
        }
        self.state_mut(s).tmp = s;
        Ok(false)
    }

    /// Breaks the loop that goes from a state through the `tmp` of each one.
    fn break_loop(&mut self, initial: Id) -> Re<()> {
        // The best place is one with only one constraint to the next state.
        let mut only = None;
        let mut s = initial;
        loop {
            let next = self.state(s).tmp;
            if only.is_none() {
                let mut to_next =
                    self.list(OUT, s).filter(|a| a.to() == next && a.kind.is_constraint());
                only = to_next.next().copied().filter(|_| to_next.next().is_none());
            }
            s = next;
            if s == initial {
                break;
            }
        }
        let (head, tail) = match &only {
            Some(arc) => (arc.from(), arc.to()),
            None => (initial, self.state(initial).tmp),
        };
        s = self.first;
        while s != NIL {
            self.state_mut(s).tmp = NIL;
            s = self.state(s).next;
        }
        let mut clone = self.new_state()?;
        let mut done = vec![false; self.count as usize];
        done[self.state(head).no as usize] = true;
        self.clone_after(tail, clone, only.as_ref(), done)?;
        if self.head(OUT, clone) == NIL {
            self.free_state(clone);
            clone = NIL;
        }
        let mut a = self.head(OUT, head);
        while a != NIL {
            let after = self.after(OUT, a);
            let arc = *self.arc(a);
            if arc.to() == tail && arc.kind.is_constraint() {
                if clone != NIL {
                    self.copy_arc(a, head, clone)?;
                }
                self.free_arc(a);
            }
            a = after;
        }
        Ok(())
    }

    /// Makes `clone` a copy of `source` and of what is after it, without what `done` has. `only` is the constraint that is
    /// known to be asked for before.
    fn clone_after(
        &mut self,
        source: Id,
        clone: Id,
        only: Option<&Edge>,
        mut done: Vec<bool>,
    ) -> Re<()> {
        self.clone_state(source, clone, only, &mut done)?;
        let mut a = self.head(OUT, clone);
        while a != NIL {
            let to = self.arc(a).to();
            let of = std::mem::replace(&mut self.state_mut(to).tmp, NIL);
            if of != NIL {
                self.clone_after(of, to, only, done.clone())?;
            }
            a = self.after(OUT, a);
        }
        Ok(())
    }

    /// Gives `clone` the arcs of `source`. The states that have to be copied after it get what they are a copy of in `tmp`.
    fn clone_state(
        &mut self,
        source: Id,
        clone: Id,
        only: Option<&Edge>,
        done: &mut [bool],
    ) -> Re<()> {
        self.check_stack()?;
        done[self.state(source).no as usize] = true;
        let mut a = self.head(OUT, source);
        while a != NIL {
            let arc = *self.arc(a);
            let (id, to) = (a, arc.to());
            a = self.after(OUT, a);
            if !(arc.kind.is_constraint() && self.has_constraint_out(to)) {
                self.copy_arc(id, clone, to)?;
                continue;
            }
            if done[self.state(to).no as usize] {
                continue;
            }
            let copy = self.list(OUT, clone).map(Edge::to).find(|s| self.state(*s).tmp == to);
            if self.is_asked_before(&arc, clone, only) {
                // What it leads to can be a part of this copy.
                if let Some(copy) = copy {
                    self.drop_state(copy);
                }
                self.clone_state(to, clone, only, done)?;
            } else if let Some(copy) = copy {
                self.copy_arc(id, clone, copy)?;
            } else {
                let copy = self.new_state()?;
                self.state_mut(copy).tmp = to;
                self.copy_arc(id, clone, copy)?;
            }
        }
        Ok(())
    }

    /// Whether a constraint is the same as one that was asked for on the way to a copy.
    fn is_asked_before(&self, arc: &Edge, clone: Id, only: Option<&Edge>) -> bool {
        let is_same = |a: &Edge| (a.kind, a.color) == (arc.kind, arc.color);
        if only.is_some_and(is_same) {
            return true;
        }
        let mut s = clone;
        while self.head(IN, s) != NIL {
            let first = self.arc(self.head(IN, s));
            if self.len(IN, s) == 1 && is_same(first) {
                return true;
            }
            s = first.from();
        }
        false
    }
}
