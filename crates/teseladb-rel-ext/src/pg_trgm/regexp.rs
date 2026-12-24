//! What trigrams a text needs to match a regular expression.
//!
//! The expression becomes an automaton whose arcs are colors, sets of characters it does not tell apart. From it comes a
//! graph whose arcs are trigrams of colors: a state of the graph is one of the automaton and the two colors read before
//! it. A text that matches has the trigrams of some way from the initial state to the final one. The trigrams that would
//! make too many are taken out, and the states they join are made one.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::{HashMap, Oid, Session, SqlResult};
use teseladb_rel_types::collation::Locale;
use teseladb_rel_types::regex::{self, flags};
use teseladb_rel_types::regexp_fns;

use super::trigram::Trigram;
use crate::support::{database_locale, is_word};

/// The most states and arcs of the graph; past them it stops growing and what is left matches anything.
const MAX_STATES: usize = 128;
const MAX_ARCS: usize = 1024;
/// The most trigrams to look for, and the penalty from which they are taken out.
const MAX_TRIGRAMS: usize = 256;
const WISHED_PENALTY: f32 = 16.0;
/// A color with more characters is not expanded.
const MAX_CHARACTERS: usize = 256;
/// What each trigram of a color costs by where its blanks are, a bit for each place: how many rows have one, more or less.
const PENALTIES: [f32; 8] = [1.0, 3.5, 0.0, 0.0, 4.2, 2.1, 25.0, 0.0];

/// An automaton as the regular expressions leave it.
#[derive(Debug, Default)]
struct Automaton {
    /// The state where it starts.
    initial: usize,
    /// The state where it ends.
    last: usize,
    /// The arcs that go out of each state: what they read and where they go.
    arcs: Vec<Vec<(Label, usize)>>,
    /// The characters of each color; `None` when they are not known.
    colors: Vec<Option<Vec<char>>>,
}

/// What an arc of the automaton reads.
#[derive(Clone, Copy, Debug)]
enum Label {
    /// The start of the text or of a line.
    Begin,
    /// The end.
    End,
    /// Any character.
    Any,
    /// A character of a color.
    Color(usize),
}

/// What is known of a character read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Color {
    Unknown,
    /// One that is not of a word, whichever it is.
    Blank,
    /// One of a word, of this color.
    Word(usize),
}

/// The characters of a color that can be in a trigram.
#[derive(Default)]
struct ColorInfo {
    known: bool,
    blank: bool,
    word: Vec<char>,
}

/// A state of the automaton with the two colors before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    prefix: [Color; 2],
    state: usize,
}

impl Key {
    /// Whether every text that gets to the other key gets to this one.
    fn covers(&self, other: &Key) -> bool {
        self.state == other.state
            && match self.prefix {
                [_, Color::Unknown] => true,
                [Color::Unknown, last] => last == other.prefix[1],
                prefix => prefix == other.prefix,
            }
    }

    /// Whether reading a color from here makes a trigram that the texts have: neither three blanks nor one with a blank
    /// after a character of a word and something more.
    fn makes_trigram(&self, read: Color) -> bool {
        match self.prefix {
            [Color::Unknown, _] => false,
            [Color::Blank, Color::Blank] => read != Color::Blank,
            [Color::Blank, _] => true,
            [_, last] => last != Color::Blank,
        }
    }

    fn after(&self, read: Color, state: usize) -> Key {
        Key { prefix: [self.prefix[1], read], state }
    }
}

type ColorTrigram = [Color; 3];

/// A state of the graph while it is made.
struct State {
    key: Key,
    arcs: Vec<(ColorTrigram, usize)>,
    last: bool,
}

/// The graph as the queries use it. The initial state is 0 and the final one 1.
#[derive(Debug, PartialEq)]
pub(super) struct Graph {
    /// How many trigrams each trigram of colors is, in the order of the trigrams.
    groups: Vec<usize>,
    /// The arcs of each state: the trigram of colors and where they go.
    states: Vec<Vec<(usize, usize)>>,
}

impl Graph {
    /// Whether a text with these trigrams can match. Taking for present one that is not never makes it say no.
    pub fn matches(&self, present: &[bool]) -> bool {
        let mut rest = present.iter();
        let active: Vec<bool> = self
            .groups
            .iter()
            .map(|n| rest.by_ref().take(*n).filter(|p| **p).count() > 0)
            .collect();
        let mut seen = vec![false; self.states.len()];
        let mut queue = vec![0];
        seen[0] = true;
        while let Some(state) = queue.pop() {
            for (trigram, to) in &self.states[state] {
                if !active[*trigram] || std::mem::replace(&mut seen[*to], true) {
                    continue;
                }
                if *to == 1 {
                    return true;
                }
                queue.push(*to);
            }
        }
        false
    }
}

/// The automaton of a regular expression that ignores the case.
fn compile(s: &mut Session, pattern: &str, collation: Oid) -> SqlResult<Automaton> {
    let kind = flags::ADVANCED | flags::NO_GROUPS | flags::NO_CASE;
    let regex = regexp_fns::compile(s, pattern, kind, collation)?;
    let label = |color| match usize::try_from(color) {
        _ if regex.is_start(color) => Label::Begin,
        _ if regex.is_end(color) => Label::End,
        Ok(color) => Label::Color(color),
        // The one that stands for all of them.
        Err(_) => Label::Any,
    };
    let arcs_of = |state| -> SqlResult<Vec<(Label, usize)>> {
        let arcs = regex
            .out_arcs(s, state)
            .map_err(|e| regexp_fns::invalid("invalid regular expression", e))?;
        Ok(arcs.into_iter().map(|(color, to)| (label(color), to)).collect())
    };
    let characters = |color| -> Option<Vec<char>> {
        let characters = regex.color_characters(color)?;
        Some(characters.into_iter().filter_map(char::from_u32).collect())
    };
    Ok(Automaton {
        initial: regex.initial_state(),
        last: regex.final_state(),
        arcs: (0..regex.search_states()).map(arcs_of).collect::<SqlResult<_>>()?,
        colors: (0..regex.colors()).map(|color| characters(color as regex::Color)).collect(),
    })
}

/// The trigrams that a regular expression needs, as `of_automaton` gives them.
pub(super) fn analyse(
    s: &mut Session,
    pattern: &str,
    collation: Oid,
) -> SqlResult<Option<(Vec<Trigram>, Rc<Graph>)>> {
    let automaton = compile(s, pattern, collation)?;
    Ok(of_automaton(&*database_locale(s)?, &automaton))
}

/// The trigrams to look for and the graph that says which are enough; `None` when any text could match.
fn of_automaton(locale: &Locale, automaton: &Automaton) -> Option<(Vec<Trigram>, Rc<Graph>)> {
    let colors: Vec<ColorInfo> =
        automaton.colors.iter().map(|c| color_info(locale, c.as_deref())).collect();
    let states = Builder::new(automaton, &colors).run();
    if states[0].last {
        return None;
    }
    select(&states, &colors).map(|chosen| {
        let (trigrams, graph) = pack(&states, &colors, &chosen);
        (trigrams, Rc::new(graph))
    })
}

/// The index has its words in lower case, and the expression, compiled to ignore the case, has both in each color: the
/// characters that are not in lower case are left out.
fn color_info(locale: &Locale, characters: Option<&[char]>) -> ColorInfo {
    let Some(characters) = characters.filter(|c| c.len() <= MAX_CHARACTERS) else {
        return ColorInfo::default();
    };
    let mut info = ColorInfo { known: true, ..ColorInfo::default() };
    for &c in characters {
        if c == '\0' || locale.lower_char(c.into()) != u32::from(c) {
            continue;
        }
        if is_word(locale, c) {
            info.word.push(c);
        } else {
            info.blank = true;
        }
    }
    info
}

/// Makes the graph.
struct Builder<'a> {
    automaton: &'a Automaton,
    colors: &'a [ColorInfo],
    states: Vec<State>,
    by_key: HashMap<Key, usize>,
    arcs: usize,
}

impl<'a> Builder<'a> {
    fn new(automaton: &'a Automaton, colors: &'a [ColorInfo]) -> Self {
        Builder { automaton, colors, states: Vec::new(), by_key: HashMap::default(), arcs: 0 }
    }

    fn run(mut self) -> Vec<State> {
        self.state(Key { prefix: [Color::Unknown; 2], state: self.automaton.initial });
        let mut full = false;
        let mut next = 0;
        while next < self.states.len() {
            if full {
                self.states[next].last = true;
            } else {
                self.process(next);
            }
            full |= self.arcs > MAX_ARCS || self.states.len() > MAX_STATES;
            next += 1;
        }
        self.states
    }

    /// The state of a key, a new one if there is none.
    fn state(&mut self, key: Key) -> usize {
        *self.by_key.entry(key).or_insert_with(|| {
            self.states.push(State { key, arcs: Vec::new(), last: false });
            self.states.len() - 1
        })
    }

    /// Finds the keys that trigrams cannot tell apart from that of a state and adds the arcs that go out of them all.
    fn process(&mut self, number: usize) {
        let mut queue = vec![self.states[number].key];
        let mut keys: Vec<Key> = Vec::new();
        let mut next = 0;
        while let Some(&key) = queue.get(next) {
            next += 1;
            if keys.iter().any(|k| k.covers(&key)) {
                continue;
            }
            if key.state == self.automaton.last {
                // What comes after does not matter to a text that matches already.
                self.states[number].last = true;
                return;
            }
            keys.retain(|k| !key.covers(k));
            keys.push(key);
            self.reach(&key, &mut queue);
        }
        self.add_arcs(number, &keys);
    }

    /// Adds the keys that can be reached from one without a trigram that is known.
    fn reach(&self, key: &Key, queue: &mut Vec<Key>) {
        for &(label, state) in &self.automaton.arcs[key.state] {
            // Trigrams take the start of a line for that of a word, which has two blanks before it.
            let blank = Key { prefix: [Color::Blank; 2], state };
            match label {
                Label::Begin => queue.push(blank),
                Label::Color(color) if self.colors[color].known => {
                    let info = &self.colors[color];
                    if info.blank && !key.makes_trigram(Color::Blank) {
                        queue.push(blank);
                    }
                    let word = Color::Word(color);
                    if !info.word.is_empty() && !key.makes_trigram(word) {
                        queue.push(key.after(word, state));
                    }
                }
                Label::End | Label::Any | Label::Color(_) => {
                    queue.push(Key { prefix: [Color::Unknown; 2], state });
                }
            }
        }
    }

    fn add_arcs(&mut self, number: usize, keys: &[Key]) {
        let (automaton, colors) = (self.automaton, self.colors);
        for key in keys {
            for &(label, state) in &automaton.arcs[key.state] {
                let Label::Color(color) = label else { continue };
                let info = &colors[color];
                let reads = [
                    info.blank.then_some(Color::Blank),
                    (!info.word.is_empty()).then_some(Color::Word(color)),
                ];
                for read in reads.into_iter().flatten() {
                    let to = key.after(read, state);
                    // The arc is of no use if the same place is reached without its trigram.
                    if !key.makes_trigram(read) || keys.iter().any(|k| k.covers(&to)) {
                        continue;
                    }
                    let to = self.state(to);
                    let [a, b] = key.prefix;
                    self.states[number].arcs.push(([a, b, read], to));
                    self.arcs += 1;
                }
            }
        }
    }
}

/// The states made one: each points to another of its group until the one that stands for it.
#[derive(Clone)]
struct Merged {
    parent: Vec<usize>,
    initial: Vec<bool>,
    last: Vec<bool>,
}

impl Merged {
    fn root(&self, mut state: usize) -> usize {
        while self.parent[state] != state {
            state = self.parent[state];
        }
        state
    }

    /// Joins the ends of some arcs, unless the initial state and a final one would be the same.
    fn join(mut self, arcs: &[(usize, usize)]) -> Option<Merged> {
        for (from, to) in arcs {
            let (from, to) = (self.root(*from), self.root(*to));
            self.initial[from] |= self.initial[to];
            self.last[from] |= self.last[to];
            if self.initial[from] && self.last[from] {
                return None;
            }
            self.parent[to] = from;
        }
        Some(self)
    }
}

/// The trigrams of colors that are looked for, each with how many trigrams it is, and the states once the others are out.
struct Chosen {
    trigrams: BTreeMap<ColorTrigram, usize>,
    merged: Merged,
}

/// How many trigrams a trigram of colors is and what they cost.
fn cost(trigram: &ColorTrigram, colors: &[ColorInfo]) -> (usize, f32) {
    let (mut count, mut blanks) = (1, 0);
    for color in trigram {
        blanks *= 2;
        match color {
            Color::Word(color) => count *= colors[*color].word.len(),
            Color::Blank | Color::Unknown => blanks += 1,
        }
    }
    (count, PENALTIES[blanks] * count as f32)
}

/// Takes out trigrams of colors, those that cost most first, until few are left; `None` when they are still too many.
fn select(states: &[State], colors: &[ColorInfo]) -> Option<Chosen> {
    let mut arcs: BTreeMap<ColorTrigram, Vec<(usize, usize)>> = BTreeMap::new();
    for (from, state) in states.iter().enumerate() {
        for (trigram, to) in &state.arcs {
            arcs.entry(*trigram).or_default().push((from, *to));
        }
    }
    let mut trigrams: BTreeMap<ColorTrigram, usize> =
        arcs.keys().map(|t| (*t, cost(t, colors).0)).collect();
    let mut by_penalty: Vec<(f32, ColorTrigram)> =
        arcs.keys().map(|t| (cost(t, colors).1, *t)).collect();
    by_penalty.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut penalty: f32 = by_penalty.iter().map(|(p, _)| p).sum();
    let mut merged = Merged {
        parent: (0..states.len()).collect(),
        initial: (0..states.len()).map(|n| n == 0).collect(),
        last: states.iter().map(|s| s.last).collect(),
    };
    for (cost, trigram) in by_penalty {
        if penalty <= WISHED_PENALTY {
            break;
        }
        if let Some(joined) = merged.clone().join(&arcs[&trigram]) {
            merged = joined;
            trigrams.remove(&trigram);
            penalty -= cost;
        }
    }
    (trigrams.values().sum::<usize>() <= MAX_TRIGRAMS).then_some(Chosen { trigrams, merged })
}

/// The trigrams of the trigrams of colors chosen, those of each one together, and the graph.
fn pack(states: &[State], colors: &[ColorInfo], chosen: &Chosen) -> (Vec<Trigram>, Graph) {
    let mut trigrams = Vec::with_capacity(chosen.trigrams.values().sum());
    for trigram in chosen.trigrams.keys() {
        let [a, b, c] = trigram.map(|color| match color {
            Color::Word(color) => &colors[color].word[..],
            Color::Blank | Color::Unknown => &[' '],
        });
        for x in a {
            for y in b {
                for z in c {
                    trigrams.push(Trigram::of(String::from_iter([x, y, z]).as_bytes()));
                }
            }
        }
    }
    let merged = &chosen.merged;
    // The states that are left, after the initial one and the final ones, which are all the same.
    let mut left: Vec<usize> = (0..states.len()).map(|n| merged.root(n)).collect();
    left.retain(|root| !merged.initial[*root] && !merged.last[*root]);
    left.sort_unstable();
    left.dedup();
    let number = |state: usize| match merged.root(state) {
        root if merged.initial[root] => 0,
        root if merged.last[root] => 1,
        root => 2 + left.binary_search(&root).unwrap_or_default(),
    };
    let places: HashMap<&ColorTrigram, usize> =
        chosen.trigrams.keys().enumerate().map(|(i, t)| (t, i)).collect();
    let mut packed: Vec<Vec<(usize, usize)>> = vec![Vec::new(); left.len() + 2];
    for (from, state) in states.iter().enumerate() {
        for (trigram, to) in &state.arcs {
            let (from, to) = (number(from), number(*to));
            // The ends of an arc whose trigram was taken out are the same.
            if let Some(place) = places.get(trigram).filter(|_| from != to) {
                packed[from].push((*place, to));
            }
        }
    }
    for arcs in &mut packed {
        arcs.sort_unstable();
        arcs.dedup();
    }
    (trigrams, Graph { groups: chosen.trigrams.values().copied().collect(), states: packed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use teseladb_rel_testkit::Kit;

    /// The automaton of one of some words, each character with a color of its own, between other arcs.
    fn words(words: &[&str], before: Label, after: Label) -> Automaton {
        let mut all: Vec<char> = words.concat().chars().collect();
        all.sort_unstable();
        all.dedup();
        let mut arcs = vec![vec![(before, 1)], Vec::new(), Vec::new()];
        for word in words {
            let mut from = 1;
            for c in word.chars() {
                arcs.push(Vec::new());
                let to = arcs.len() - 1;
                arcs[from].push((Label::Color(all.binary_search(&c).unwrap()), to));
                from = to;
            }
            arcs[from].push((after, 2));
        }
        let colors = all.iter().map(|c| Some(vec![*c, c.to_ascii_uppercase()])).collect();
        Automaton { initial: 0, last: 2, arcs, colors }
    }

    /// The trigrams of an automaton, and whether each text can match by those it has.
    fn check(automaton: &Automaton, texts: &[(&str, bool)]) -> Vec<String> {
        let mut kit = Kit::new(&[]);
        let s = &mut kit.session;
        let locale = database_locale(s).unwrap();
        let (trigrams, graph) = of_automaton(&locale, automaton).unwrap();
        for (text, expected) in texts {
            let of_text = super::super::trigram::generate(s, text).unwrap();
            let present: Vec<bool> = trigrams.iter().map(|t| of_text.contains(t)).collect();
            assert_eq!(graph.matches(&present), *expected, "{text}");
        }
        trigrams.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn the_trigrams_of_a_word_are_all_needed() {
        let inside = words(&["abcd"], Label::Any, Label::Any);
        let texts = [("xabcdx", true), ("ABCD", true), ("abc bcd", true), ("abcx", false)];
        assert_eq!(check(&inside, &texts), ["abc", "bcd"]);
    }

    #[test]
    fn one_of_several_ways_is_enough() {
        let either = words(&["abef", "cdef"], Label::Any, Label::Any);
        let texts = [("abef", true), ("cdef", true), ("abe def", false), ("ef", false)];
        assert_eq!(check(&either, &texts), ["abe", "bef", "cde", "def"]);
    }

    #[test]
    fn the_start_of_a_line_is_that_of_a_word() {
        let start = words(&["ab"], Label::Begin, Label::Any);
        assert_eq!(check(&start, &[("ab", true), ("x abc", true), ("xab", false)]), [" ab"]);
    }

    #[test]
    fn what_has_no_trigram_can_match_anything() {
        let locale = database_locale(&mut Kit::new(&[]).session).unwrap();
        let short = words(&["ab"], Label::Any, Label::Any);
        assert_eq!(of_automaton(&locale, &short), None);
        // A color whose characters are not known reads anything.
        let mut unknown = words(&["abcd"], Label::Any, Label::Any);
        unknown.colors[1] = None;
        assert_eq!(of_automaton(&locale, &unknown), None);
    }

    #[test]
    fn a_color_of_many_characters_is_left_out_of_the_trigrams() {
        // `[a-t][a-t]abcd`: the trigrams that start with the first two would be hundreds.
        let mut many = words(&["zyabcd"], Label::Any, Label::Any);
        let any: Vec<char> = ('a'..='t').collect();
        for color in [4, 5] {
            many.colors[color] = Some(any.clone());
        }
        let trigrams = check(&many, &[("xxabcd", true), ("xxabc", false)]);
        assert_eq!(trigrams, ["abc", "bcd"]);
    }
}
