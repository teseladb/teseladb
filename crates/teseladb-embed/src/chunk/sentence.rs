//! The `sentence` strategy (026 T125, FR-022): whole sentences of UAX #29 packed while they fit `maxTokens`, the
//! overlap taken in whole sentences; a sentence longer than a window is cut as `fixed`.
//!
//! [`Groups`] holds the units of the sentence in progress, and with `structure` those of the block in progress too,
//! until the group ends or passes `maxTokens`. A group that ends within the window goes to the packer as one atom;
//! one that passes it gives its units on, to the sentence level for a block and to the packer for a sentence, and so
//! do the rest of its units as they come. A group never holds more than `maxTokens + 1` units with a token: a unit
//! without tokens that starts nothing joins the one before it.

use super::fixed::Atom;

/// A unit of the text with the groups it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Unit {
    /// The unit as an atom; `hard` for the first unit of a heading.
    pub atom: Atom,
    /// It starts a sentence.
    pub sentence_start: bool,
    /// It starts a block.
    pub block_start: bool,
}

/// The units of a sentence or block in progress.
#[derive(Debug, Default)]
struct Group {
    units: Vec<Unit>,
    tokens: usize,
    /// It passed `maxTokens`: its units went on and so do the rest of them.
    open: bool,
}

impl Group {
    /// Adds `unit`; true when the group passes `max` and its units must go on.
    fn add(&mut self, unit: Unit, max: usize) -> bool {
        let joins = unit.atom.tokens == 0 && !unit.sentence_start && !unit.block_start;
        match self.units.last_mut() {
            Some(last) if joins => last.atom.end = unit.atom.end,
            _ => self.units.push(unit),
        }
        self.tokens += unit.atom.tokens;
        self.tokens > max
    }

    /// The whole group as one atom, if it did not pass the window; the group starts over.
    fn close(&mut self) -> Option<Atom> {
        let whole = match (self.open, self.units.first(), self.units.last()) {
            (false, Some(first), Some(last)) => Some(Atom {
                start: first.atom.start,
                end: last.atom.end,
                tokens: self.tokens,
                hard: first.atom.hard,
            }),
            _ => None,
        };
        self.units.clear();
        self.tokens = 0;
        self.open = false;
        whole
    }
}

/// The sentence and block levels of a strategy.
#[derive(Debug)]
pub(crate) struct Groups {
    max: usize,
    sentence: Option<Group>,
    block: Option<Group>,
}

impl Groups {
    /// Groups by sentence if `sentences`, and by block too if `blocks`, for windows of `max` tokens.
    pub fn new(max: usize, sentences: bool, blocks: bool) -> Self {
        Self {
            max,
            sentence: (sentences || blocks).then(Group::default),
            block: blocks.then(Group::default),
        }
    }

    /// Units held.
    pub fn held(&self) -> usize {
        self.sentence.as_ref().map_or(0, |g| g.units.len())
            + self.block.as_ref().map_or(0, |g| g.units.len())
    }

    /// Adds the next unit and gives the atoms it releases to `out`.
    pub fn push(&mut self, unit: Unit, out: &mut impl FnMut(Atom)) {
        let max = self.max;
        let Self { sentence, block, .. } = self;
        let Some(block) = block else {
            to_sentence(sentence, unit, max, out);
            return;
        };
        if unit.block_start {
            close_block(block, sentence, out);
        }
        if block.open {
            to_sentence(sentence, unit, max, out);
        } else if block.add(unit, max) {
            block.open = true;
            for unit in block.units.drain(..) {
                to_sentence(sentence, unit, max, out);
            }
        }
    }

    /// Closes the groups in progress at the end of the text.
    pub fn finish(&mut self, out: &mut impl FnMut(Atom)) {
        let Self { sentence, block, .. } = self;
        match block {
            Some(block) => close_block(block, sentence, out),
            None => {
                if let Some(whole) = sentence.as_mut().and_then(Group::close) {
                    out(whole);
                }
            }
        }
    }
}

fn to_sentence(sentence: &mut Option<Group>, unit: Unit, max: usize, out: &mut impl FnMut(Atom)) {
    let Some(group) = sentence else {
        out(unit.atom);
        return;
    };
    if unit.sentence_start
        && let Some(whole) = group.close()
    {
        out(whole);
    }
    if group.open {
        out(unit.atom);
    } else if group.add(unit, max) {
        group.open = true;
        group.units.drain(..).for_each(|u| out(u.atom));
    }
}

fn close_block(block: &mut Group, sentence: &mut Option<Group>, out: &mut impl FnMut(Atom)) {
    if block.open
        && let Some(whole) = sentence.as_mut().and_then(Group::close)
    {
        out(whole);
    }
    if let Some(whole) = block.close() {
        out(whole);
    }
}
