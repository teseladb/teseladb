//! Translated from regex/regexport.c and regex/regprefix.c of the reference (see NOTICE): what the indexes read of an
//! expression.

use teseladb_rel_core::Session;

use super::color::{COLORLESS, Color, RAINBOW};
use super::compact::{Compact, CompactArc};
use super::{Code, Regex, RegexError};

/// The characters that every match of an expression starts with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Prefix {
    /// There are none.
    None,
    /// It starts with them.
    Partial(Vec<u32>),
    /// It is only them.
    Exact(Vec<u32>),
}

impl Regex {
    /// How many states the automaton that looks for a match has.
    pub fn search_states(&self) -> usize {
        self.search.states()
    }

    /// Its first state.
    pub fn initial_state(&self) -> usize {
        self.search.pre as usize
    }

    /// Its last state.
    pub fn final_state(&self) -> usize {
        self.search.post as usize
    }

    /// The arcs that leave a state: the color that each one takes, or [`RAINBOW`] for any character, and the state that it
    /// goes to. The lookaround constraints are taken as true.
    pub fn out_arcs(
        &self,
        session: &Session,
        state: usize,
    ) -> Result<Vec<(Color, usize)>, RegexError> {
        let mut arcs = vec![];
        if state < self.search.states() {
            self.arcs_from(session, state, &mut arcs)?;
        }
        Ok(arcs)
    }

    fn arcs_from(
        &self,
        session: &Session,
        state: usize,
        arcs: &mut Vec<(Color, usize)>,
    ) -> Result<(), RegexError> {
        session.check_stack()?;
        for arc in self.search.outs(state) {
            if arc.color < self.search.colors {
                arcs.push((arc.color, arc.to as usize));
            } else {
                self.arcs_from(session, arc.to as usize, arcs)?;
            }
        }
        Ok(())
    }

    /// How many colors there are.
    pub fn colors(&self) -> usize {
        self.map.max() as usize + 1
    }

    /// Whether a color is the start of the text or of a line.
    pub fn is_start(&self, color: Color) -> bool {
        self.search.bos.contains(&color)
    }

    /// Whether a color is the end of the text or of a line.
    pub fn is_end(&self, color: Color) -> bool {
        self.search.eos.contains(&color)
    }

    /// The characters of a color, or `None` if there are too many to list or they are not known.
    pub fn color_characters(&self, color: Color) -> Option<Vec<u32>> {
        self.map.characters(color)
    }

    /// The characters that every match starts with, if the expression starts at the start of the text.
    pub fn prefix(&self) -> Result<Prefix, RegexError> {
        let automaton = self.nodes[self.root as usize].automaton()?;
        if self.is_impossible || automaton.match_all.is_some() {
            return Ok(Prefix::None);
        }
        let is_start = |a: &CompactArc| automaton.bos.contains(&a.color);
        let is_end = |a: &CompactArc| automaton.eos.contains(&a.color);
        let Some(first) = only_target(automaton, automaton.pre, is_start) else {
            return Ok(Prefix::None);
        };
        let mut state = first;
        let mut characters = vec![];
        loop {
            let mut color = COLORLESS;
            let mut next = None;
            for arc in automaton.outs(state as usize).iter().filter(|a| !is_start(a)) {
                let is_other = is_end(arc)
                    || arc.color == RAINBOW
                    || arc.color >= automaton.colors
                    || (color != COLORLESS && color != arc.color);
                if is_other {
                    color = COLORLESS;
                    break;
                }
                // Two states with the same color: the character is known, but not what follows.
                next = (color == COLORLESS).then_some(arc.to);
                color = arc.color;
            }
            if color == COLORLESS {
                break;
            }
            let Some(c) = self.map.single(&self.locale, color) else { break };
            if characters.len() >= automaton.states() {
                return Err(Code::Assert.into());
            }
            characters.push(c);
            let Some(next) = next else { break };
            state = next;
        }
        Ok(if only_target(automaton, state, is_end) == Some(automaton.post) {
            Prefix::Exact(characters)
        } else if characters.is_empty() {
            Prefix::None
        } else {
            Prefix::Partial(characters)
        })
    }
}

/// The state that all the arcs of another one go to, if they are all of a kind.
fn only_target(
    automaton: &Compact,
    state: u32,
    is_right: impl Fn(&CompactArc) -> bool,
) -> Option<u32> {
    let arcs = automaton.outs(state as usize);
    let to = arcs.first()?.to;
    arcs.iter().all(|a| is_right(a) && a.to == to).then_some(to)
}
