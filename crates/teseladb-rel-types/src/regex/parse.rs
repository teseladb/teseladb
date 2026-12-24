//! Translated from regex/regcomp.c of the reference (see NOTICE): the reading of an expression, that builds its automaton and
//! the tree of its parts.

use std::rc::Rc;

use teseladb_rel_core::Session;

use super::class::{self, CharClass, CharSet};
use super::color::{self, Color, ColorMap, Painter, RAINBOW};
use super::compact::Compact;
use super::lex::{Lexer, Look, Token};
use super::nfa::{Id, Kind, NIL, Nfa, OUT};
use super::tree::{self, BACK, GROUP, LONGER, Node, Op, REFERRED, combine, is_messy, up};
use super::{Code, Re, Regex, flags};
use crate::collation::Locale;

/// A lookaround constraint.
#[derive(Debug)]
pub struct Lacon {
    pub look: Look,
    pub automaton: Compact,
}

/// What builds an expression.
pub struct Parser<'a> {
    session: &'a Session,
    pub locale: Rc<Locale>,
    pub lexer: Lexer<'a>,
    pub nfa: Nfa<'a>,
    pub map: ColorMap,
    pub nodes: Vec<Node>,
    /// The part of each group, from the first one.
    pub groups: Vec<Option<Id>>,
    /// The color of a new line, if it is not as the others.
    newline: Option<Color>,
    /// A state with arcs for the characters of a word.
    word: Option<Id>,
    /// The states of the lookaround constraints.
    lacons: Vec<(Look, Id, Id)>,
}

impl<'a> Parser<'a> {
    pub fn new(
        session: &'a Session,
        expression: &'a [u32],
        flags: u32,
        locale: Rc<Locale>,
    ) -> Re<Parser<'a>> {
        let mut nfa = Nfa::new(session, None)?;
        let mut map = ColorMap::new();
        let lexer = Lexer::new(expression, flags, &locale)?;
        let mut newline = None;
        if lexer.has(flags::NEWLINE) {
            newline = Some(map.sub_color(u32::from('\n'))?);
            color::settle(&mut nfa, &mut map)?;
        }
        Ok(Parser {
            session,
            locale,
            lexer,
            nfa,
            map,
            nodes: vec![],
            groups: vec![],
            newline,
            word: None,
            lacons: vec![],
        })
    }

    pub fn compile(mut self) -> Re<Regex> {
        let (init, fin) = (self.nfa.init, self.nfa.fin);
        let root = self.parse(Token::Eos, false, init, fin)?;
        self.nfa.special_colors(&mut self.map)?;
        if self.lexer.has(flags::NO_GROUPS) {
            tree::remove_groups(&mut self.nodes, root);
        }
        let can_match = self.build_tree(root)?;
        let mut lacons = vec![];
        for (look, begin, end) in std::mem::take(&mut self.lacons) {
            let (automaton, _) = self.build((begin, end), !look.is_ahead)?;
            lacons.push(Lacon { look, automaton });
        }
        self.nfa.optimize(&self.map)?;
        self.nfa.make_search()?;
        Ok(Regex {
            has_back_reference: self.lexer.has_back_reference,
            is_impossible: !can_match,
            flags: self.lexer.flags,
            groups: self.lexer.groups,
            nodes: self.nodes,
            root,
            lacons,
            search: self.nfa.compact(&self.map)?,
            map: self.map,
            locale: self.locale,
        })
    }

    /// Builds the automaton of a part and of those below; tells whether the part can match.
    fn build_tree(&mut self, t: Id) -> Re<bool> {
        let below: Vec<Id> = tree::children(&self.nodes, t).collect();
        for child in below {
            self.build_tree(child)?;
        }
        let ends = (self.nodes[t as usize].begin, self.nodes[t as usize].end);
        let (automaton, can_match) = self.build(ends, false)?;
        self.nodes[t as usize].set_automaton(automaton);
        Ok(can_match)
    }

    /// The automaton of what is between two states.
    fn build(&self, ends: (Id, Id), is_search: bool) -> Re<(Compact, bool)> {
        let mut nfa = Nfa::new(self.session, Some(&self.nfa))?;
        let to = (nfa.init, nfa.fin);
        nfa.copy_between(Some(&self.nfa), ends, to)?;
        nfa.has_cant_match = self.nfa.has_cant_match;
        nfa.bos = self.nfa.bos;
        nfa.eos = self.nfa.eos;
        let can_match = nfa.optimize(&self.map)?;
        if is_search {
            nfa.make_search()?;
        }
        Ok((nfa.compact(&self.map)?, can_match))
    }

    pub fn next(&mut self) -> Re<()> {
        self.lexer.next(&self.locale)
    }

    pub fn sees(&self, token: Token) -> bool {
        self.lexer.token == token
    }

    pub fn eat(&mut self, token: Token) -> Re<bool> {
        let sees = self.sees(token);
        if sees {
            self.next()?;
        }
        Ok(sees)
    }

    pub fn node(&mut self, op: Op, flags: u8, begin: Id, end: Id) -> Re<Id> {
        self.nfa.check_stack()?;
        self.nodes.push(Node::new(op, flags, begin, end));
        Ok((self.nodes.len() - 1) as Id)
    }

    pub fn at(&mut self, t: Id) -> &mut Node {
        &mut self.nodes[t as usize]
    }

    pub fn empty_arc(&mut self, from: Id, to: Id) -> Re<()> {
        self.nfa.new_arc(Kind::Empty, 0, from, to)
    }

    /// Whether a branch ends here.
    pub fn sees_end(&self, stopper: Token) -> bool {
        self.sees(Token::Or) || self.sees(stopper) || self.sees(Token::Eos)
    }

    /// An expression up to its end, or to the parenthesis that closes it.
    pub fn parse(&mut self, stopper: Token, in_lacon: bool, init: Id, fin: Id) -> Re<Id> {
        let branches = self.node(Op::Or, LONGER, init, fin)?;
        let mut last = NIL;
        loop {
            let left = self.nfa.new_state()?;
            let right = self.nfa.new_state()?;
            self.empty_arc(init, left)?;
            self.empty_arc(right, fin)?;
            let branch = self.branch(stopper, in_lacon, left, right)?;
            match last {
                NIL => self.at(branches).child = branch,
                last => self.at(last).sibling = branch,
            }
            let flags = self.at(branches).flags | self.at(branch).flags;
            self.at(branches).flags |= up(flags);
            last = branch;
            if !self.eat(Token::Or)? {
                break;
            }
        }
        if !self.sees(stopper) {
            return Err(Code::Paren.into());
        }
        if last == self.at(branches).child {
            return Ok(last);
        }
        if !is_messy(self.at(branches).flags) {
            self.at(branches).child = NIL;
            self.at(branches).op = Op::Automaton;
        }
        Ok(branches)
    }

    /// The parts of a branch, one after the other.
    pub fn branch(&mut self, stopper: Token, in_lacon: bool, left: Id, right: Id) -> Re<Id> {
        let mut t = self.node(Op::Automaton, 0, left, right)?;
        let mut from = left;
        let mut has_content = false;
        while !self.sees_end(stopper) {
            if has_content {
                from = self.nfa.new_state()?;
                self.nfa.move_ins(right, from)?;
            }
            has_content = true;
            t = self.quantified_atom(stopper, in_lacon, (from, right), t)?;
        }
        if !has_content {
            self.empty_arc(left, right)?;
        }
        Ok(t)
    }

    fn arcs(&mut self, ends: (Id, Id), arcs: &[(Kind, Color)]) -> Re<()> {
        for (kind, color) in arcs {
            self.nfa.new_arc(*kind, *color, ends.0, ends.1)?;
        }
        Ok(())
    }

    /// A part that asks for something without taking a character; tells whether there was one.
    pub fn constraint(&mut self, (lp, rp): (Id, Id)) -> Re<bool> {
        let token = self.lexer.token;
        let edges: &[(bool, bool)] = match token {
            Token::LineStart | Token::LineEnd | Token::TextStart | Token::TextEnd => {
                let (kind, beside) = match token {
                    Token::LineStart | Token::TextStart => (Kind::Begin, Kind::Behind),
                    _ => (Kind::End, Kind::Ahead),
                };
                self.arcs((lp, rp), &[(kind, 1)])?;
                if matches!(token, Token::TextStart | Token::TextEnd) {
                    self.arcs((lp, rp), &[(kind, 0)])?;
                } else if let Some(newline) =
                    self.newline.filter(|_| self.lexer.has(flags::NEWLINE_ANCHORS))
                {
                    self.arcs((lp, rp), &[(beside, newline)])?;
                }
                self.next()?;
                return Ok(true);
            }
            Token::Lacon(look) => {
                self.next()?;
                let begin = self.nfa.new_state()?;
                let end = self.nfa.new_state()?;
                self.parse(Token::Close, true, begin, end)?;
                self.next()?;
                self.lacon(look, (begin, end), (lp, rp))?;
                return Ok(true);
            }
            Token::WordStart => &[(false, true)],
            Token::WordEnd => &[(true, false)],
            Token::WordEdge => &[(false, true), (true, false)],
            Token::NotWordEdge => &[(true, true), (false, false)],
            _ => return Ok(false),
        };
        let word = self.word()?;
        for (before, after) in edges {
            let s = self.nfa.new_state()?;
            self.beside_word(word, *before, Kind::Behind, (lp, s))?;
            self.beside_word(word, *after, Kind::Ahead, (s, rp))?;
        }
        self.next()?;
        Ok(true)
    }

    /// Asks for a character of a word on a side, or for none.
    fn beside_word(&mut self, word: Id, is_word: bool, kind: Kind, ends: (Id, Id)) -> Re<()> {
        if is_word {
            return self.nfa.clone_outs(word, ends.0, ends.1, kind);
        }
        let anchor = if kind == Kind::Ahead { Kind::End } else { Kind::Begin };
        self.arcs(ends, &[(anchor, 1), (anchor, 0)])?;
        color::complement(&mut self.nfa, &self.map, kind, word, ends)
    }

    /// The state with arcs for the characters of a word.
    fn word(&mut self) -> Re<Id> {
        if let Some(word) = self.word {
            return Ok(word);
        }
        let s = self.nfa.new_state()?;
        self.class(CharClass::Word, (s, s))?;
        self.settle()?;
        self.word = Some(s);
        Ok(s)
    }

    /// A lookaround constraint. One on only one character is of the arcs.
    fn lacon(&mut self, look: Look, (begin, end): (Id, Id), (lp, rp): (Id, Id)) -> Re<()> {
        if let Some(s) = self.nfa.single_color(begin, end) {
            let (kind, anchor) =
                if look.is_ahead { (Kind::Ahead, Kind::End) } else { (Kind::Behind, Kind::Begin) };
            if look.is_positive {
                return self.nfa.clone_outs(s, lp, rp, kind);
            }
            color::complement(&mut self.nfa, &self.map, kind, s, (lp, rp))?;
            return self.arcs((lp, rp), &[(anchor, 1), (anchor, 0)]);
        }
        self.lacons.push((look, begin, end));
        let n = Color::try_from(self.lacons.len()).map_err(|_| Code::Colors)?;
        self.nfa.new_arc(Kind::Lacon, n, lp, rp)
    }

    /// Ends the division of the colors.
    fn settle(&mut self) -> Re<()> {
        color::settle(&mut self.nfa, &mut self.map)
    }

    fn set(&mut self, set: &CharSet, (from, to): (Id, Id)) -> Re<()> {
        Painter::new(&mut self.map, &mut self.nfa, from, to).set(set)
    }

    fn cases(&self) -> bool {
        self.lexer.has(flags::NO_CASE)
    }

    fn character(&mut self, c: u32, (from, to): (Id, Id)) -> Re<()> {
        if self.cases() {
            let set = class::both_cases(&self.locale, c);
            return self.set(&set, (from, to));
        }
        Painter::new(&mut self.map, &mut self.nfa, from, to).character(c)
    }

    fn class(&mut self, class: CharClass, ends: (Id, Id)) -> Re<()> {
        let set = class::members(&self.locale, class, self.cases());
        self.set(&set, ends)
    }

    fn not_class(&mut self, class: CharClass, ends: (Id, Id)) -> Re<()> {
        let s = self.nfa.new_state()?;
        self.class(class, (s, s))?;
        self.settle()?;
        color::complement(&mut self.nfa, &self.map, Kind::Plain, s, ends)?;
        self.nfa.drop_state(s);
        Ok(())
    }

    /// A part that takes characters or a group, without its quantifier. The part of the tree is only for those that need
    /// one; the flag tells whether it is a group that counts or a reference.
    pub fn atom(&mut self, in_lacon: bool, (lp, rp): (Id, Id)) -> Re<(Option<Id>, bool)> {
        let value = self.lexer.value;
        match self.lexer.token {
            Token::Star | Token::Plus | Token::Question | Token::OpenBound => {
                return Err(Code::BadRepeat.into());
            }
            Token::Close if self.lexer.flags & flags::ADVANCED != flags::EXTENDED => {
                return Err(Code::Paren.into());
            }
            Token::Close | Token::Plain => {
                self.character(value, (lp, rp))?;
                self.settle()?;
            }
            Token::OpenSet => {
                if value == 1 {
                    self.bracket((lp, rp))?;
                } else {
                    self.excluding_bracket((lp, rp))?;
                }
            }
            Token::Class(class) => {
                self.class(class, (lp, rp))?;
                self.settle()?;
            }
            Token::NotClass(class) => self.not_class(class, (lp, rp))?,
            Token::Any => {
                let except = self.newline.filter(|_| self.lexer.has(flags::NEWLINE_STOPS));
                color::rainbow(&mut self.nfa, &self.map, except, lp, rp)?;
            }
            Token::Open => return self.group(in_lacon, (lp, rp)),
            Token::BackReference => {
                let n = value as usize;
                let group = self.groups.get(n.wrapping_sub(1)).copied().flatten();
                let group = group.filter(|_| !in_lacon).ok_or(Code::SubReference)?;
                let atom = self.node(Op::BackReference, BACK, lp, rp)?;
                self.at(atom).back = n;
                self.at(group).flags |= REFERRED;
                self.empty_arc(lp, rp)?;
                self.next()?;
                return Ok((Some(atom), true));
            }
            _ => return Err(Code::Assert.into()),
        }
        self.next()?;
        Ok((None, false))
    }

    fn group(&mut self, in_lacon: bool, (lp, rp): (Id, Id)) -> Re<(Option<Id>, bool)> {
        let counts = !in_lacon && self.lexer.value != 0;
        if counts {
            self.lexer.groups += 1;
            self.groups.push(None);
        }
        let number = self.lexer.groups;
        self.next()?;
        let s = self.nfa.new_state()?;
        let s2 = self.nfa.new_state()?;
        self.empty_arc(lp, s)?;
        self.empty_arc(s2, rp)?;
        let mut atom = self.parse(Token::Close, in_lacon, s, s2)?;
        self.next()?;
        if counts {
            if self.at(atom).group == 0 {
                self.at(atom).flags |= GROUP;
            } else {
                let flags = self.at(atom).flags | GROUP;
                let t = self.node(Op::Group, flags, s, s2)?;
                self.at(t).child = atom;
                atom = t;
            }
            self.at(atom).group = number;
            self.groups[number - 1] = Some(atom);
        }
        Ok((Some(atom), counts))
    }

    /// A set of characters.
    fn bracket(&mut self, ends: (Id, Id)) -> Re<()> {
        let mut excluded = vec![];
        self.next()?;
        while !self.sees(Token::CloseSet) {
            self.bracket_part(ends, &mut excluded)?;
        }
        self.settle()?;
        for class in class::all().filter(|c| excluded.contains(c)) {
            self.not_class(class, ends)?;
        }
        if !excluded.is_empty() {
            self.simplify_bracket(ends)?;
        }
        Ok(())
    }

    /// The characters that are not of a set.
    fn excluding_bracket(&mut self, ends: (Id, Id)) -> Re<()> {
        let left = self.nfa.new_state()?;
        let right = self.nfa.new_state()?;
        self.bracket((left, right))?;
        if let Some(newline) = self.newline.filter(|_| self.lexer.has(flags::NEWLINE_STOPS)) {
            self.nfa.new_arc(Kind::Plain, newline, left, right)?;
        }
        color::complement(&mut self.nfa, &self.map, Kind::Plain, left, ends)?;
        self.nfa.drop_state(left);
        self.nfa.free_state(right);
        Ok(())
    }

    fn bracket_part(&mut self, ends: (Id, Id), excluded: &mut Vec<CharClass>) -> Re<()> {
        let from = match self.lexer.token {
            Token::Range => return Err(Code::Range.into()),
            Token::Plain => {
                let c = self.lexer.value;
                self.next()?;
                if !self.sees(Token::Range) {
                    return self.character(c, ends);
                }
                c
            }
            Token::Element => self.element()?,
            Token::Equivalence => {
                let c = self.element()?;
                let set = class::equivalent(&self.locale, c, self.cases());
                return self.set(&set, ends);
            }
            Token::ClassName => {
                let name = self.name()?;
                if name.is_empty() {
                    return Err(Code::Ctype.into());
                }
                return self.class(class::by_name(name)?, ends);
            }
            Token::Class(class) => {
                self.class(class, ends)?;
                return self.next();
            }
            Token::NotClass(class) => {
                excluded.push(class);
                return self.next();
            }
            _ => return Err(Code::Assert.into()),
        };
        let mut to = from;
        if self.eat(Token::Range)? {
            to = match self.lexer.token {
                Token::Plain | Token::Range => {
                    let c = self.lexer.value;
                    self.next()?;
                    c
                }
                Token::Element => self.element()?,
                _ => return Err(Code::Range.into()),
            };
        }
        let set = class::range(&self.locale, from, to, self.cases())?;
        self.set(&set, ends)
    }

    /// A collating element, by itself or by its name.
    fn element(&mut self) -> Re<u32> {
        let name = self.name()?;
        if name.is_empty() { Err(Code::Collate.into()) } else { class::element(name) }
    }

    /// What there is in `[.`, `[=` or `[:`.
    fn name(&mut self) -> Re<&'a [u32]> {
        let start = self.lexer.now;
        self.next()?;
        let mut end = start;
        while self.sees(Token::Plain) {
            end = self.lexer.now;
            self.next()?;
        }
        self.next()?;
        Ok(self.lexer.text(start, end))
    }

    /// Makes a set with every color one arc.
    fn simplify_bracket(&mut self, (lp, rp): (Id, Id)) -> Re<()> {
        let colors: Vec<Color> = self.nfa.out_colors(lp).collect();
        let mut marked = vec![false; self.map.max() as usize + 1];
        for color in colors {
            if color == RAINBOW {
                return Ok(());
            }
            marked[color as usize] = true;
        }
        if self.map.of_characters().iter().any(|c| !marked[*c as usize]) {
            return Ok(());
        }
        while self.nfa.head(OUT, lp) != NIL {
            self.nfa.free_arc(self.nfa.head(OUT, lp));
        }
        self.nfa.new_arc(Kind::Plain, RAINBOW, lp, rp)
    }

    /// The bounds of the quantifier that follows, and what it prefers.
    pub fn quantifier(&mut self) -> Re<(i32, i32, u8)> {
        use super::INFINITE;
        let prefers = |value| if value != 0 { LONGER } else { tree::SHORTER };
        let (min, max) = match self.lexer.token {
            Token::Star => (0, INFINITE),
            Token::Plus => (1, INFINITE),
            Token::Question => (0, 1),
            Token::OpenBound => {
                self.next()?;
                let min = self.number()?;
                let (mut max, mut which) = (min, 0);
                if self.eat(Token::Comma)? {
                    max = INFINITE;
                    if matches!(self.lexer.token, Token::Digit) {
                        max = self.number()?;
                    }
                    if min > max {
                        return Err(Code::BadBraces.into());
                    }
                    which = prefers(self.lexer.value);
                }
                if !self.sees(Token::CloseBound) {
                    return Err(Code::BadBraces.into());
                }
                self.next()?;
                return Ok((min, max, which));
            }
            _ => return Ok((1, 1, 0)),
        };
        let which = prefers(self.lexer.value);
        self.next()?;
        Ok((min, max, which))
    }

    fn number(&mut self) -> Re<i32> {
        use super::MAX_REPEAT;
        let mut n = 0;
        while self.sees(Token::Digit) && n < MAX_REPEAT {
            n = n * 10 + self.lexer.value as i32;
            self.next()?;
        }
        if self.sees(Token::Digit) || n > MAX_REPEAT {
            return Err(Code::BadBraces.into());
        }
        Ok(n)
    }

    /// What a part above has from this one.
    pub fn combined(&mut self, prefers: u8, t: Id) -> u8 {
        combine(prefers, self.at(t).flags)
    }
}
