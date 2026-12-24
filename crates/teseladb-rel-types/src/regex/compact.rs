//! Translated from regex/regc_nfa.c and regex/regcomp.c of the reference (see NOTICE): the automaton in the form that it
//! runs in, and the one that looks for where a match can end.

use super::color::{Color, ColorMap, RAINBOW};
use super::nfa::{Edge, IN, Id, Kind, NIL, Nfa, OUT};
use super::{Code, INFINITE, Re};

/// An arc of a compact automaton. The color of one with a lookaround constraint is the number of colors plus its own.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct CompactArc {
    pub color: Color,
    pub to: u32,
}

/// An automaton in the form that it runs in.
#[derive(Debug)]
pub struct Compact {
    /// Where the arcs of each state start, and where the last ones end.
    starts: Vec<u32>,
    arcs: Vec<CompactArc>,
    /// The states where nothing of the match has been seen.
    pub no_progress: Vec<bool>,
    pub pre: u32,
    pub post: u32,
    pub bos: [Color; 2],
    pub eos: [Color; 2],
    pub colors: Color,
    pub has_lacons: bool,
    /// The fewest and the most characters, if it takes any text with a number of them.
    pub match_all: Option<(i32, i32)>,
}

impl Compact {
    /// How many states it has.
    pub fn states(&self) -> usize {
        self.no_progress.len()
    }

    /// The arcs that leave a state.
    pub fn outs(&self, s: usize) -> &[CompactArc] {
        &self.arcs[self.starts[s] as usize..self.starts[s + 1] as usize]
    }
}

/// Up to one character over the most that a quantifier can name, which stand for any number.
const LENGTHS: usize = INFINITE as usize + 2;

type Lengths = Vec<Option<Box<[bool; LENGTHS]>>>;

impl Nfa<'_> {
    /// Tells whether the automaton takes any text with a number of characters.
    pub fn check_match_all(&mut self, map: &ColorMap) -> Re<()> {
        if self.count > INFINITE as u32 * 2 {
            return Ok(());
        }
        let mut s = self.first;
        while s != NIL {
            let is_any = |a: &Edge| {
                let is_start = s == self.pre && self.bos.contains(&a.color);
                let is_end = a.to() == self.post && self.eos.contains(&a.color);
                a.color == RAINBOW || (map.is_pseudo(a.color) && (is_start || is_end))
            };
            if !self.list(OUT, s).all(|a| a.kind == Kind::Plain && is_any(a)) {
                return Ok(());
            }
            s = self.state(s).next;
        }
        for (side, s, colors) in [(OUT, self.pre, self.bos), (IN, self.post, self.eos)] {
            let mut any = self.ends_of(side, s, RAINBOW);
            any.sort_unstable();
            for color in colors {
                let mut ends = self.ends_of(side, s, color);
                ends.sort_unstable();
                if ends != any {
                    return Ok(());
                }
            }
        }
        let mut lengths: Lengths = vec![None; self.count as usize];
        if !self.lengths_from(self.pre, &mut lengths)? {
            return Ok(());
        }
        let Some(of_pre) = &lengths[self.state(self.pre).no as usize] else { return Ok(()) };
        let Some(min) = of_pre.iter().position(|has| *has) else { return Ok(()) };
        let max = of_pre[min..].iter().position(|has| !has).map_or(LENGTHS, |n| min + n) - 1;
        if !of_pre[max + 1..].contains(&true) {
            // The first and the last arc are not of characters of the match.
            self.match_all = Some((min as i32 - 1, max as i32 - 1));
        }
        Ok(())
    }

    /// The other ends of the arcs of a color of a list.
    fn ends_of(&self, side: usize, s: Id, color: Color) -> Vec<Id> {
        self.list(side, s).filter(|a| a.color == color).map(|a| a.end(1 - side)).collect()
    }

    /// Finds how many characters there are from a state to the end; tells whether it could.
    fn lengths_from(&mut self, s: Id, lengths: &mut Lengths) -> Re<bool> {
        if self.check_stack().is_err() {
            return Ok(false);
        }
        self.check()?;
        let mut has = Box::new([false; LENGTHS]);
        let (mut result, mut is_loop) = (false, false);
        self.state_mut(s).tmp = s;
        let mut a = self.head(OUT, s);
        while a != NIL {
            let (color, to) = (self.arc(a).color, self.arc(a).to());
            a = self.after(OUT, a);
            if color != RAINBOW {
                continue;
            }
            if to == self.post {
                result = true;
                has[0] = true;
            } else if to == s {
                is_loop = true;
            } else if self.state(to).tmp != NIL {
                // A loop of more than one state.
                result = false;
                break;
            } else {
                let no = self.state(to).no as usize;
                result = lengths[no].is_some() || self.lengths_from(to, lengths)?;
                let Some(next) = lengths[no].as_ref().filter(|_| result) else { break };
                if next[LENGTHS - 2] != next[LENGTHS - 1] {
                    // The most characters would be too many to tell.
                    result = false;
                    break;
                }
                for i in 0..LENGTHS - 2 {
                    has[i + 1] |= next[i];
                }
                has[LENGTHS - 1] |= next[LENGTHS - 1];
            }
        }
        if result && is_loop {
            let first = has.iter().position(|has| *has).unwrap_or(LENGTHS);
            has[first.min(LENGTHS - 1)..].fill(true);
        }
        lengths[self.state(s).no as usize] = Some(has);
        self.state_mut(s).tmp = NIL;
        Ok(result)
    }

    /// The automaton in the form that it runs in.
    pub fn compact(&self, map: &ColorMap) -> Re<Compact> {
        let colors = map.max() + 1;
        let mut compact = Compact {
            starts: vec![0],
            arcs: vec![],
            no_progress: vec![false; self.count as usize],
            pre: self.state(self.pre).no,
            post: self.state(self.post).no,
            bos: self.bos,
            eos: self.eos,
            colors,
            has_lacons: false,
            match_all: self.match_all,
        };
        let mut s = self.first;
        while s != NIL {
            let first = compact.arcs.len();
            for a in self.list(OUT, s) {
                let color = match a.kind {
                    Kind::Plain => a.color,
                    Kind::Lacon => {
                        compact.has_lacons = true;
                        colors.checked_add(a.color).ok_or(Code::Colors)?
                    }
                    _ => return Err(Code::Assert.into()),
                };
                compact.arcs.push(CompactArc { color, to: self.state(a.to()).no });
            }
            compact.arcs[first..].sort_unstable();
            compact.starts.push(compact.arcs.len() as u32);
            s = self.state(s).next;
        }
        for a in self.list(OUT, self.pre) {
            compact.no_progress[self.state(a.to()).no as usize] = true;
        }
        compact.no_progress[compact.pre as usize] = true;
        Ok(compact)
    }

    /// Makes the automaton take any text that ends with what it took.
    pub fn make_search(&mut self) -> Re<()> {
        let pre = self.pre;
        if !self.list(OUT, pre).all(|a| self.bos.contains(&a.color)) {
            self.new_arc(Kind::Plain, RAINBOW, pre, pre)?;
            for color in self.bos {
                self.new_arc(Kind::Plain, color, pre, pre)?;
            }
            if let Some((_, max)) = &mut self.match_all {
                *max = INFINITE;
            }
        }
        // The states after the first one are divided if there is a way back to them, to know that nothing has been seen.
        let mut divided = vec![];
        for a in self.list(OUT, pre) {
            let s = a.to();
            if self.list(IN, s).any(|b| b.from() != pre) && !divided.contains(&s) {
                divided.push(s);
            }
        }
        for s in divided.into_iter().rev() {
            let s2 = self.new_state()?;
            self.copy_list(OUT, s, s2)?;
            let mut a = self.head(IN, s);
            while a != NIL {
                let after = self.after(IN, a);
                let from = self.arc(a).from();
                if from != pre {
                    self.copy_arc(a, from, s2)?;
                    self.free_arc(a);
                }
                a = after;
            }
        }
        Ok(())
    }
}
