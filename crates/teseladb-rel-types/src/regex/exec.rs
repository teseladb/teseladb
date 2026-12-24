//! Translated from regex/regexec.c of the reference (see NOTICE): the search of a match, and of where its groups are.

use teseladb_rel_core::Session;

use super::dfa::{Back, Dfa};
use super::nfa::{Id, NIL};
use super::tree::{Op, SHORTER, children};
use super::{Code, INFINITE, Re, Regex, RegexError, flags};

/// Where something matches: its first character and the one after the last.
pub type Span = (usize, usize);

/// Where the last search of a lookbehind constraint was, and its set of states.
type LastBehind = Option<(usize, Option<u32>)>;

/// The ends of a text that are not those of a line.
#[derive(Clone, Copy, Default, Debug)]
pub struct Inside {
    /// Its start.
    pub start: bool,
    /// Its end.
    pub end: bool,
}

/// The search of a match in a text.
pub struct Match<'a> {
    pub session: &'a Session,
    pub regex: &'a Regex,
    pub text: &'a [u32],
    pub inside: Inside,
    pub groups: Vec<Option<Span>>,
    nodes: Vec<Option<Box<Dfa<'a>>>>,
    pub lacons: Vec<Option<Box<Dfa<'a>>>>,
    pub last_behind: Vec<LastBehind>,
}

impl Regex {
    /// Looks for the first match from a place of a text. Gives as many places as asked for: the one of the match and those
    /// of its groups.
    pub fn find(
        &self,
        session: &Session,
        text: &[u32],
        from: usize,
        wanted: usize,
    ) -> Result<Option<Vec<Option<Span>>>, RegexError> {
        self.find_with(session, text, from, wanted, Inside::default())
    }

    /// The same, in a text that may be inside of a line.
    pub fn find_with(
        &self,
        session: &Session,
        text: &[u32],
        from: usize,
        wanted: usize,
        inside: Inside,
    ) -> Result<Option<Vec<Option<Span>>>, RegexError> {
        if from > text.len() || self.is_impossible {
            return Ok(None);
        }
        let all = self.groups + 1;
        let count = if self.has_back_reference { all } else { wanted.min(all) };
        let mut search = Match {
            session,
            regex: self,
            text,
            inside,
            groups: vec![None; count],
            nodes: vec![],
            lacons: self.lacons.iter().map(|_| None).collect(),
            last_behind: vec![None; self.lacons.len()],
        };
        search.nodes.resize_with(self.nodes.len(), || None);
        let found = if self.has_back_reference {
            search.find_each(from)?
        } else {
            search.find_first(from)?
        };
        if !found {
            return Ok(None);
        }
        let mut groups = search.groups;
        if self.flags & flags::NO_GROUPS != 0 {
            groups.truncate(1);
        }
        groups.resize(wanted, None);
        Ok(Some(groups))
    }
}

impl<'a> Match<'a> {
    pub fn check_stack(&self) -> Re<()> {
        self.session.check_stack().map_err(|_| Code::TooBig.into())
    }

    /// Whether the text of a group is also at a place.
    pub fn is_same(&self, (from, to): Span, at: usize) -> bool {
        let (text, other) = (&self.text[from..to], &self.text[at..at + to - from]);
        if self.regex.flags & flags::NO_CASE == 0 {
            return text == other;
        }
        let lower = |c: u32| self.regex.locale.lower_char(c);
        text.iter().zip(other).all(|(a, b)| a == b || lower(*a) == lower(*b))
    }

    /// The end of the match of the whole expression that starts at a place and ends from `min` to `max`.
    fn whole(
        &mut self,
        d: &mut Dfa<'a>,
        begin: usize,
        min: usize,
        max: usize,
    ) -> Re<Option<usize>> {
        if self.prefers_less(self.regex.root) {
            Ok(self.shortest(d, begin, (min, max))?.map(|(end, _)| end))
        } else {
            self.longest(d, begin, max)
        }
    }

    fn prefers_less(&self, t: Id) -> bool {
        self.regex.nodes[t as usize].flags & SHORTER != 0
    }

    /// The search of an expression without references to its groups.
    fn find_first(&mut self, from: usize) -> Re<bool> {
        let regex = self.regex;
        let stop = self.text.len();
        let mut search = Dfa::new(&regex.search, None)?;
        let Some((close, open)) = self.shortest(&mut search, from, (from, stop))? else {
            return Ok(false);
        };
        if self.groups.is_empty() {
            return Ok(true);
        }
        let mut d = Dfa::new(regex.nodes[regex.root as usize].automaton()?, None)?;
        for begin in open..=close {
            let Some(end) = self.whole(&mut d, begin, begin, stop)? else { continue };
            self.groups[0] = Some((begin, end));
            return if self.groups.len() == 1 {
                Ok(true)
            } else {
                self.dissect(regex.root, begin, end)
            };
        }
        Err(Code::Assert.into())
    }

    /// The search of an expression with references, that has to try each possible end.
    fn find_each(&mut self, from: usize) -> Re<bool> {
        let regex = self.regex;
        let stop = self.text.len();
        let mut search = Dfa::new(&regex.search, None)?;
        let mut d = Dfa::new(regex.nodes[regex.root as usize].automaton()?, None)?;
        let is_less = self.prefers_less(regex.root);
        let mut close = from;
        loop {
            let Some((end, open)) = self.shortest(&mut search, close, (close, stop))? else {
                return Ok(false);
            };
            close = end;
            for begin in open..=close {
                let (mut min, mut max) = (begin, stop);
                while let Some(end) = self.whole(&mut d, begin, min, max)? {
                    if self.dissect(regex.root, begin, end)? {
                        self.groups[0] = Some((begin, end));
                        return Ok(true);
                    }
                    if is_less {
                        if end == max {
                            break;
                        }
                        min = end + 1;
                    } else {
                        if end == begin {
                            break;
                        }
                        max = end - 1;
                    }
                }
            }
            close += 1;
            if close >= stop {
                return Ok(false);
            }
        }
    }

    /// Runs something with the automaton of a part.
    fn with_node<T>(&mut self, t: Id, run: impl FnOnce(&mut Self, &mut Dfa<'a>) -> Re<T>) -> Re<T> {
        let regex = self.regex;
        let mut d = match self.nodes[t as usize].take() {
            Some(d) => d,
            None => {
                let node = &regex.nodes[t as usize];
                let back = Back { group: node.back, min: node.min, max: node.max };
                let back = (node.op == Op::BackReference).then_some(back);
                Box::new(Dfa::new(node.automaton()?, back)?)
            }
        };
        let result = run(self, &mut d)?;
        self.nodes[t as usize] = Some(d);
        Ok(result)
    }

    fn longest_of(&mut self, t: Id, begin: usize, stop: usize) -> Re<Option<usize>> {
        self.with_node(t, |s, d| s.longest(d, begin, stop))
    }

    fn shortest_of(&mut self, t: Id, begin: usize, min: usize, max: usize) -> Re<Option<usize>> {
        self.with_node(t, |s, d| Ok(s.shortest(d, begin, (min, max))?.map(|(end, _)| end)))
    }

    /// Forgets the groups of a part.
    fn forget(&mut self, t: Id) {
        let regex = self.regex;
        let group = regex.nodes[t as usize].group;
        if group > 0
            && let Some(place) = self.groups.get_mut(group)
        {
            *place = None;
        }
        for child in children(&regex.nodes, t) {
            self.forget(child);
        }
    }

    /// Finds where the groups of a part are, in a text that its automaton takes. Fails if a reference does not match.
    fn dissect(&mut self, t: Id, begin: usize, end: usize) -> Re<bool> {
        self.session.check()?;
        self.check_stack()?;
        let node = &self.regex.nodes[t as usize];
        let is_less = node.child != NIL && self.prefers_less(node.child);
        let found = match node.op {
            Op::Automaton => true,
            Op::BackReference => self.is_repeated(t, begin, end),
            Op::Concatenation => self.dissect_concatenation(t, (begin, end), is_less)?,
            Op::Or => self.dissect_or(t, begin, end)?,
            Op::Repetition if is_less => self.dissect_least_times(t, begin, end)?,
            Op::Repetition => self.dissect_most_times(t, begin, end)?,
            Op::Group => self.dissect(node.child, begin, end)?,
        };
        if found
            && node.group > 0
            && let Some(place) = self.groups.get_mut(node.group)
        {
            *place = Some((begin, end));
        }
        Ok(found)
    }

    fn dissect_concatenation(&mut self, t: Id, (begin, end): Span, is_less: bool) -> Re<bool> {
        let nodes = &self.regex.nodes;
        let left = nodes[t as usize].child;
        let right = nodes[left as usize].sibling;
        let mut middle = if is_less {
            self.shortest_of(left, begin, begin, end)?
        } else {
            self.longest_of(left, begin, end)?
        };
        while let Some(at) = middle {
            if self.longest_of(right, at, end)? == Some(end) && self.dissect(left, begin, at)? {
                if self.dissect(right, at, end)? {
                    return Ok(true);
                }
                self.forget(left);
            }
            if at == if is_less { end } else { begin } {
                return Ok(false);
            }
            middle = if is_less {
                self.shortest_of(left, begin, at + 1, end)?
            } else {
                self.longest_of(left, begin, at - 1)?
            };
        }
        Ok(false)
    }

    /// Whether a text is that of a group a number of times that the part takes.
    fn is_repeated(&self, t: Id, begin: usize, end: usize) -> bool {
        let node = &self.regex.nodes[t as usize];
        let Some(group @ (from, to)) = self.groups[node.back] else { return false };
        let len = to - from;
        if len == 0 {
            return begin == end && node.min <= node.max;
        }
        if begin == end {
            return node.min == 0;
        }
        let times = (end - begin) / len;
        (end - begin).is_multiple_of(len)
            && times >= node.min as usize
            && (node.max == INFINITE || times <= node.max as usize)
            && (0..times).all(|i| self.is_same(group, begin + i * len))
    }

    fn dissect_or(&mut self, t: Id, begin: usize, end: usize) -> Re<bool> {
        let regex = self.regex;
        for child in children(&regex.nodes, t) {
            if self.longest_of(child, begin, end)? == Some(end)
                && self.dissect(child, begin, end)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The fewest and the most times that a part can be in a text.
    fn times(&self, t: Id, len: usize) -> (usize, usize) {
        let node = &self.regex.nodes[t as usize];
        let min = node.min.max(1) as usize;
        let max = if node.max == INFINITE { len } else { len.min(node.max as usize) };
        (min, max.max(min))
    }

    /// Finds the groups of each time from the first one that is not known; gives the time that fails.
    fn verify(&mut self, child: Id, ends: &[usize], known: &mut usize) -> Re<Option<usize>> {
        for i in *known + 1..ends.len() {
            self.forget(child);
            if !self.dissect(child, ends[i - 1], ends[i])? {
                return Ok(Some(i));
            }
            *known = i;
        }
        Ok(None)
    }

    /// Divides a text in times of a part that prefers more. `ends[k]` is the end of the time `k`.
    fn dissect_most_times(&mut self, t: Id, begin: usize, end: usize) -> Re<bool> {
        let child = self.regex.nodes[t as usize].child;
        let (min, max) = self.times(t, end - begin);
        let mut ends = vec![begin];
        let mut known = 0;
        let mut limit = end;
        loop {
            // The last time of `ends` has to have another end, unless a time is added.
            let k = ends.len();
            match self.longest_of(child, ends[k - 1], limit)? {
                None => {}
                Some(at) => {
                    ends.push(at);
                    known = known.min(k - 1);
                    if at != end {
                        if k >= max {
                            ends.pop();
                        } else if at != ends[k - 1] || (k < min && min - k >= end - at) {
                            limit = end;
                            continue;
                        }
                    } else if k >= min {
                        match self.verify(child, &ends, &mut known)? {
                            None => return Ok(true),
                            Some(i) => ends.truncate(i + 1),
                        }
                    }
                }
            }
            // The last time that can be shorter.
            loop {
                let k = ends.len() - 1;
                if k == 0 {
                    let is_zero = self.regex.nodes[t as usize].min == 0 && begin == end;
                    return Ok(is_zero);
                }
                let (before, at) = (ends[k - 1], ends[k]);
                ends.pop();
                if at > before {
                    limit = at - 1;
                    if limit > before || (k < min && min - k >= end - before) {
                        break;
                    }
                }
            }
        }
    }

    /// Divides a text in times of a part that prefers less.
    fn dissect_least_times(&mut self, t: Id, begin: usize, end: usize) -> Re<bool> {
        if self.regex.nodes[t as usize].min <= 0 && begin == end {
            return Ok(true);
        }
        let child = self.regex.nodes[t as usize].child;
        let (min, max) = self.times(t, end - begin);
        let mut ends = vec![begin];
        let mut known = 0;
        let mut limit = begin;
        loop {
            let k = ends.len();
            if limit == ends[k - 1] && limit != end && (k >= min || min - k < end - limit) {
                limit += 1;
            }
            if k >= max {
                limit = end;
            }
            if let Some(at) = self.shortest_of(child, ends[k - 1], limit, end)? {
                ends.push(at);
                known = known.min(k - 1);
                if at != end {
                    if k < max {
                        limit = at;
                        continue;
                    }
                    ends.pop();
                } else if k >= min {
                    match self.verify(child, &ends, &mut known)? {
                        None => return Ok(true),
                        Some(i) => ends.truncate(i + 1),
                    }
                }
            }
            // The last time that can be longer.
            loop {
                let k = ends.len() - 1;
                if k == 0 {
                    return Ok(false);
                }
                let at = ends[k];
                ends.pop();
                if at < end {
                    limit = at + 1;
                    break;
                }
            }
        }
    }
}
