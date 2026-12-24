//! The trees of the words and of the affixes. Translated from tsearch/spell.c of the reference (see NOTICE).

use std::cmp::Ordering;

use teseladb_rel_core::{Session, SqlResult};
use teseladb_rel_types::collation::Locale;

use super::super::files::{ConfigFile, broken, space};
use super::flags::{FlagMode, flag_number, next_flag, number};
use super::{
    Affix, AffixData, AffixTree, COMPOUND_FLAG, COMPOUND_MASK, COMPOUND_ONLY, COMPOUND_PERMIT,
    CompoundAffix, Ispell, Mask, NONE, SpellData, matches,
};
use crate::fts::dict::ispell::regis::Regis;
use crate::support::qsort::qsort;

/// A word with its flags.
#[derive(Debug)]
struct Word {
    text: String,
    flags: String,
    set: usize,
}

/// A flag that says how compound words are made.
#[derive(Debug)]
pub struct CompoundFlag {
    /// As it was written.
    pub flag: String,
    /// What it means.
    pub value: u8,
}

/// What is read before the trees are made.
#[derive(Debug, Default)]
pub struct Builder {
    pub(super) ispell: Ispell,
    words: Vec<Word>,
    pub(super) compound_flags: Vec<CompoundFlag>,
    /// The sets of flags are given by their number.
    pub(super) aliases: bool,
    /// How many of them the file says there are, with the empty one.
    pub(super) alias_count: usize,
}

/// Compares two texts from their ends.
fn compare_back(a: &str, b: &str) -> Ordering {
    a.bytes().rev().cmp(b.bytes().rev())
}

/// Compares the last bytes of two texts, `count` of them.
fn compare_back_n(a: &str, b: &str, count: usize) -> Ordering {
    a.bytes().rev().take(count).cmp(b.bytes().rev().take(count))
}

/// The byte of an affix some places from the end of the word that it is at.
pub(super) fn byte_at(text: &[u8], suffix: bool, level: usize) -> u8 {
    text[if suffix { text.len() - 1 - level } else { level }]
}

impl Builder {
    /// Reads the file of the words.
    pub fn read_words(&mut self, letters: &Locale, file: &ConfigFile) -> SqlResult<()> {
        file.lines(|line| {
            let (word, flags) = line.split_once('/').unwrap_or((line, ""));
            let end = flags.find(|c: char| !c.is_ascii_graphic()).unwrap_or(flags.len());
            let word = word.split(space).next().unwrap_or_default();
            self.words.push(Word {
                text: letters.lower(word),
                flags: flags[..end].to_owned(),
                set: 0,
            });
            Ok(true)
        })
    }

    /// Adds a rule.
    pub(super) fn add_affix(
        &mut self,
        s: &mut Session,
        letters: &Locale,
        mask: &str,
        affix: Affix,
    ) -> SqlResult<()> {
        let mask = if mask == "." || mask.is_empty() {
            Mask::Any
        } else if let Some(regis) = Regis::new(letters, mask, affix.suffix) {
            Mask::Regis(regis)
        } else {
            let mask = if affix.suffix { format!("{mask}$") } else { format!("^{mask}") };
            // Fails now if the expression is not right.
            matches(s, b"", &mask)?;
            Mask::Regex(mask)
        };
        let mut flags = affix.flags;
        if flags & (COMPOUND_ONLY | COMPOUND_PERMIT) != 0 && flags & COMPOUND_FLAG == 0 {
            flags |= COMPOUND_FLAG;
        }
        self.ispell.affixes.push(Affix { mask, flags, ..affix });
        Ok(())
    }

    fn compare_flags(&self, a: &str, b: &str) -> SqlResult<Ordering> {
        if self.ispell.flag_mode == FlagMode::Num {
            return Ok(flag_number(a)?.0.cmp(&flag_number(b)?.0));
        }
        Ok(a.cmp(b))
    }

    /// What the flags of a set say about compound words.
    pub(super) fn compound_value(&self, mut set: &str) -> SqlResult<u8> {
        let mut value = 0;
        if self.compound_flags.is_empty() {
            return Ok(0);
        }
        while !set.is_empty() {
            let flag = next_flag(self.ispell.flag_mode, &mut set)?;
            let (mut low, mut high) = (0, self.compound_flags.len());
            while low < high {
                let middle = (low + high) / 2;
                let known = &self.compound_flags[middle];
                match self.compare_flags(&flag, &known.flag)? {
                    Ordering::Equal => {
                        value |= known.value;
                        break;
                    }
                    Ordering::Less => high = middle,
                    Ordering::Greater => low = middle + 1,
                }
            }
        }
        Ok(value)
    }

    /// A set of flags, which may be given by its number.
    pub(super) fn flag_set<'a>(&'a self, text: &'a str) -> SqlResult<&'a str> {
        if !self.aliases || text.is_empty() {
            return Ok(text);
        }
        let invalid = || broken(format!("invalid affix alias \"{text}\""));
        let (set, _) = number(text).ok_or_else(invalid)?;
        match usize::try_from(set) {
            Ok(set) if set > self.alias_count => Err(invalid()),
            Ok(set) if set > 0 && set < self.alias_count => {
                self.ispell.flag_sets.get(set).map(String::as_str).ok_or_else(invalid)
            }
            _ => Ok(""),
        }
    }

    /// Joins two sets of flags.
    fn merge(&mut self, a: usize, b: usize) -> usize {
        let sets = &mut self.ispell.flag_sets;
        if sets[a].is_empty() {
            return b;
        }
        if sets[b].is_empty() {
            return a;
        }
        let comma = if self.ispell.flag_mode == FlagMode::Num { "," } else { "" };
        sets.push(format!("{}{comma}{}", sets[a], sets[b]));
        sets.len() - 1
    }

    /// Gives each word the number of its set of flags.
    fn number_sets(&mut self) -> SqlResult<()> {
        if !self.aliases {
            self.words.sort_by(|a, b| a.flags.cmp(&b.flags));
            for word in &mut self.words {
                if self.ispell.flag_sets.last() != Some(&word.flags) {
                    self.ispell.flag_sets.push(word.flags.clone());
                }
                word.set = self.ispell.flag_sets.len() - 1;
            }
            return Ok(());
        }
        for word in self.words.iter_mut().filter(|w| !w.flags.is_empty()) {
            let set = number(&word.flags)
                .and_then(|(set, _)| usize::try_from(set).ok())
                .filter(|set| *set < self.ispell.flag_sets.len());
            // The text after the number is not a letter: a number takes all its digits.
            let rest = number(&word.flags).map_or("", |(_, rest)| rest);
            let (true, Some(set)) = (rest.is_empty() || rest.starts_with(space), set) else {
                return Err(broken(format!("invalid affix alias \"{}\"", word.flags)));
            };
            word.set = set;
        }
        Ok(())
    }

    /// Makes the tree of the words from `low` to `high`, which are the same up to `level`.
    fn word_node(&mut self, s: &mut Session, words: &[Word], level: usize) -> SqlResult<usize> {
        s.check_stack()?;
        let first = words.iter().position(|w| w.text.len() > level).unwrap_or(words.len());
        let words = &words[first..];
        if words.is_empty() {
            return Ok(NONE);
        }
        let mut node = Vec::new();
        for same in words.chunk_by(|a, b| a.text.as_bytes()[level] == b.text.as_bytes()[level]) {
            let mut data =
                SpellData { byte: same[0].text.as_bytes()[level], ..SpellData::default() };
            for word in same.iter().filter(|w| w.text.len() == level + 1) {
                let mut both_ways = false;
                if data.word && data.affix != word.set {
                    let flags = self.set_value(word.set)?;
                    both_ways = COMPOUND_ONLY & data.compound & flags == 0;
                    data.affix = self.merge(data.affix, word.set);
                } else {
                    data.affix = word.set;
                }
                data.word = true;
                data.compound = self.set_value(data.affix)?;
                if data.compound & COMPOUND_ONLY != 0 && data.compound & COMPOUND_FLAG == 0 {
                    data.compound |= COMPOUND_FLAG;
                }
                if both_ways {
                    data.compound &= !COMPOUND_ONLY;
                }
            }
            data.node = self.word_node(s, same, level + 1)?;
            node.push(data);
        }
        self.ispell.words.push(node);
        Ok(self.ispell.words.len() - 1)
    }

    fn set_value(&self, set: usize) -> SqlResult<u8> {
        Ok(self.compound_value(&self.ispell.flag_sets[set])? & COMPOUND_MASK)
    }

    /// The affixes that compound words are cut at.
    fn compound_affixes(&self) -> SqlResult<Vec<CompoundAffix>> {
        let mut kept: Vec<CompoundAffix> = Vec::new();
        for affix in &self.ispell.affixes {
            if affix.flags & COMPOUND_FLAG == 0 || affix.add.is_empty() {
                continue;
            }
            let mut used = false;
            for set in 0..self.ispell.flag_sets.len() {
                used = used || self.ispell.has_flag(set, &affix.flag)?;
            }
            // Only the shortest of those that end the same stays.
            let known = |last: &CompoundAffix| {
                last.suffix == affix.suffix
                    && compare_back_n(&last.text, &affix.add, last.text.len()).is_eq()
            };
            if used && !kept.last().is_some_and(known) {
                kept.push(CompoundAffix { text: affix.add.clone(), suffix: affix.suffix });
            }
        }
        Ok(kept)
    }

    /// Makes the trees.
    pub fn finish(mut self, s: &mut Session) -> SqlResult<Ispell> {
        self.number_sets()?;
        let mut words = std::mem::take(&mut self.words);
        words.sort_by(|a, b| a.text.cmp(&b.text));
        self.ispell.root = self.word_node(s, &words, 0)?;
        if self.ispell.affixes.is_empty() {
            return Ok(self.ispell);
        }
        qsort(&mut self.ispell.affixes, &|a: &Affix, b: &Affix| {
            a.suffix.cmp(&b.suffix).then_with(|| match a.suffix {
                true => compare_back(&a.add, &b.add),
                false => a.add.cmp(&b.add),
            })
        });
        self.ispell.compound_affixes = self.compound_affixes()?;
        let affixes = &self.ispell.affixes;
        let first = affixes.iter().position(|a| a.suffix).unwrap_or(affixes.len());
        self.ispell.prefixes = Some(AffixTree::new(affixes, 0..first));
        self.ispell.suffixes = Some(AffixTree::new(affixes, first..affixes.len()));
        Ok(self.ispell)
    }
}

impl AffixTree {
    fn new(affixes: &[Affix], range: std::ops::Range<usize>) -> AffixTree {
        let empty = AffixData { node: NONE, ..AffixData::default() };
        let mut tree = AffixTree { empty, nodes: Vec::new() };
        let all: Vec<usize> = range.collect();
        tree.empty.affixes = all.iter().copied().filter(|a| affixes[*a].add.is_empty()).collect();
        tree.empty.node = tree.node(affixes, &all, 0);
        tree
    }

    fn node(&mut self, affixes: &[Affix], some: &[usize], level: usize) -> usize {
        let some: Vec<usize> =
            some.iter().copied().filter(|a| affixes[*a].add.len() > level).collect();
        if some.is_empty() {
            return NONE;
        }
        let byte = |a: usize| byte_at(affixes[a].add.as_bytes(), affixes[a].suffix, level);
        let mut node = Vec::new();
        for same in some.chunk_by(|a, b| byte(*a) == byte(*b)) {
            let ends = |a: &usize| affixes[*a].add.len() == level + 1;
            node.push(AffixData {
                byte: byte(same[0]),
                affixes: same.iter().copied().filter(ends).collect(),
                node: self.node(affixes, same, level + 1),
            });
        }
        self.nodes.push(node);
        self.nodes.len() - 1
    }
}
