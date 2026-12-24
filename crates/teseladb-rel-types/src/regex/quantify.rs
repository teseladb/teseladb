//! Translated from `parseqatom` and `repeat` of regex/regcomp.c of the reference (see NOTICE): the parts with a quantifier.

use super::lex::Token;
use super::nfa::Id;
use super::parse::Parser;
use super::tree::{BACK, GROUP, LONGER, MIXED, Op, SHORTER, combine, is_messy, preference, up};
use super::{INFINITE, Re};

impl Parser<'_> {
    /// Reads a part with its quantifier between two states, and gives what `top`, the part of the tree of the branch up to
    /// now, turns into.
    pub fn quantified_atom(
        &mut self,
        stopper: Token,
        in_lacon: bool,
        (lp, rp): (Id, Id),
        mut top: Id,
    ) -> Re<Id> {
        if self.constraint((lp, rp))? {
            return Ok(top);
        }
        let is_back = self.sees(Token::BackReference);
        let (atom, is_special) = self.atom(in_lacon, (lp, rp))?;
        let (m, n, prefers) = self.quantifier()?;
        let atom_flags = atom.map_or(0, |a| self.at(a).flags);
        if m == 0 && n == 0 {
            // It matches nothing, but the states of a group are needed for the references to it.
            match atom {
                Some(atom) if atom_flags & GROUP != 0 => {
                    let (begin, end) = (self.at(atom).begin, self.at(atom).end);
                    self.nfa.delete_between(lp, begin)?;
                    self.nfa.delete_between(end, rp)?;
                }
                _ => self.nfa.delete_between(lp, rp)?,
            }
            self.empty_arc(lp, rp)?;
            return Ok(top);
        }
        let f = self.at(top).flags | prefers | atom_flags;
        if !is_special && !is_messy(up(f)) {
            // The automaton is enough.
            if (m, n) != (1, 1) {
                self.repeat(lp, rp, m, n)?;
            }
            self.at(top).flags = f;
            return Ok(top);
        }
        let atom = match atom {
            Some(atom) => atom,
            None => self.node(Op::Automaton, 0, lp, rp)?,
        };
        let (begin, end) = (self.at(atom).begin, self.at(atom).end);
        if begin == lp || end == rp {
            let s = self.nfa.new_state()?;
            let s2 = self.nfa.new_state()?;
            self.nfa.move_outs(lp, s)?;
            self.nfa.move_ins(rp, s2)?;
            self.at(atom).begin = s;
            self.at(atom).end = s2;
        } else {
            self.nfa.delete_between(lp, begin)?;
            self.nfa.delete_between(end, rp)?;
        }
        let s = self.nfa.new_state()?;
        self.empty_arc(lp, s)?;
        // `top` is what there was up to now, and `t` this part and what follows.
        let flags = self.combined(prefers, atom);
        let t = self.node(Op::Concatenation, flags, lp, rp)?;
        let (top_flags, top_begin) = (self.at(top).flags, self.at(top).begin);
        let before = self.node(Op::Automaton, top_flags, top_begin, lp)?;
        self.at(top).child = before;
        self.at(top).op = Op::Concatenation;
        self.at(before).sibling = t;
        let (child, s2) = self.repeated(atom, is_back, s, (m, n, prefers))?;
        self.at(t).child = child;
        if !self.sees_end(stopper) {
            let rest = self.branch(stopper, in_lacon, s2, rp)?;
            self.at(child).sibling = rest;
            let rest_flags = self.at(rest).flags;
            let flags = combine(self.at(t).flags, rest_flags);
            self.at(t).flags |= flags;
            let flags = combine(self.at(top).flags, self.at(t).flags);
            self.at(top).flags |= flags;
            let both = self.at(child).flags | rest_flags;
            if self.at(before).begin == self.at(before).end {
                // There was nothing before.
                self.at(top).child = child;
            } else if self.at(child).op == Op::Automaton
                && self.at(rest).op == Op::Automaton
                && !is_messy(up(both))
            {
                let flags = combine(self.at(child).flags, rest_flags);
                self.at(t).op = Op::Automaton;
                self.at(t).flags = flags;
                self.at(t).child = super::nfa::NIL;
            }
        } else {
            self.empty_arc(s2, rp)?;
            self.at(before).sibling = child;
            let flags = combine(self.at(top).flags, self.at(child).flags);
            self.at(top).flags |= flags;
            if self.at(before).begin == self.at(before).end {
                top = child;
            }
        }
        Ok(top)
    }

    /// Puts the quantifier of a part from the state `s`: gives the part of the tree with it, and the state after it.
    fn repeated(
        &mut self,
        atom: Id,
        is_back: bool,
        s: Id,
        (m, n, prefers): (i32, i32, u8),
    ) -> Re<(Id, Id)> {
        let (begin, end) = (self.at(atom).begin, self.at(atom).end);
        let flags = self.at(atom).flags;
        let f = combine(prefers, flags);
        if is_back {
            // It takes what the group could, without what the group asks for around.
            self.nfa.delete_between(begin, end)?;
            let group = self.groups[self.nodes[atom as usize].back - 1].unwrap_or(atom);
            let ends = (self.at(group).begin, self.at(group).end);
            self.nfa.copy_between(None, ends, (begin, end))?;
            self.nfa.remove_constraints(begin, end)?;
            self.empty_arc(s, begin)?;
            self.repeat(begin, end, m, n)?;
            let node = self.at(atom);
            node.min = m;
            node.max = n;
            node.flags |= f;
            return Ok((atom, end));
        }
        let own = flags & (LONGER | SHORTER | MIXED);
        if (m, n) == (1, 1) && (prefers == 0 || own == 0 || prefers == own) {
            self.empty_arc(s, begin)?;
            return Ok((atom, end));
        }
        if flags & (GROUP | BACK) == 0 {
            self.empty_arc(s, begin)?;
            self.repeat(begin, end, m, n)?;
            return Ok((self.node(Op::Automaton, f, begin, end)?, end));
        }
        if m > 0 && flags & BACK == 0 {
            // The groups are only of the last time.
            self.nfa.copy_between(None, (begin, end), (s, begin))?;
            self.repeat(s, begin, m - 1, if n == INFINITE { n } else { n - 1 })?;
            let t = self.node(Op::Concatenation, f, s, end)?;
            let before = self.node(Op::Automaton, preference(f), s, begin)?;
            self.at(t).child = before;
            self.at(before).sibling = atom;
            return Ok((t, end));
        }
        let s2 = self.nfa.new_state()?;
        self.nfa.move_outs(end, s2)?;
        self.nfa.copy_between(None, (begin, end), (s, s2))?;
        self.repeat(s, s2, m, n)?;
        let t = self.node(Op::Repetition, f, s, s2)?;
        let node = self.at(t);
        node.min = m;
        node.max = n;
        node.child = atom;
        Ok((t, s2))
    }

    /// Makes what is between two states match from `m` to `n` times.
    fn repeat(&mut self, lp: Id, rp: Id, m: i32, n: i32) -> Re<()> {
        match (m, n) {
            (0, 0) => {
                self.nfa.delete_between(lp, rp)?;
                self.empty_arc(lp, rp)
            }
            (0, 1) => self.empty_arc(lp, rp),
            (0, INFINITE) => {
                let s = self.nfa.new_state()?;
                self.nfa.move_outs(lp, s)?;
                self.nfa.move_ins(rp, s)?;
                self.empty_arc(lp, s)?;
                self.empty_arc(s, rp)
            }
            (0, _) => {
                self.repeat(lp, rp, 1, n)?;
                self.empty_arc(lp, rp)
            }
            (1, 1) => Ok(()),
            (1, INFINITE) => {
                let s = self.nfa.new_state()?;
                let s2 = self.nfa.new_state()?;
                self.nfa.move_outs(lp, s)?;
                self.nfa.move_ins(rp, s2)?;
                self.empty_arc(lp, s)?;
                self.empty_arc(s2, rp)?;
                self.empty_arc(s2, s)
            }
            _ => {
                let s = self.nfa.new_state()?;
                self.nfa.move_outs(lp, s)?;
                self.nfa.copy_between(None, (s, rp), (lp, s))?;
                let less = if n == INFINITE { n } else { n - 1 };
                self.repeat(lp, s, (m - 1).max(1), less)?;
                if m == 1 { self.empty_arc(lp, s) } else { Ok(()) }
            }
        }
    }
}
