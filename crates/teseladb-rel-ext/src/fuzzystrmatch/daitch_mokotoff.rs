//! The Daitch-Mokotoff coding of names. A name can sound in several ways, so the codes are built as a tree, a digit at a time,
//! and every branch that ends is a code.

use super::chart::{CHART, Codes};

/// The digits of a code.
const DIGITS: usize = 6;

/// The upper case ASCII letter of the characters U+0060 to U+00FF.
const LATIN1_TO_ASCII: &[u8; 160] =
    b"`ABCDEFGHIJKLMNOPQRSTUVWXYZ{|}~                                  !                             ?AAAAAAECEEEEIIIIDNOOOOO*OUUUUYDSAAAAAAECEEEEIIIIDNOOOOO/OUUUUYDY";

/// What follows the last letter.
const END: Codes = &[[b"X", b"X", b"X"]];

/// A node of the tree: what a code is so far.
#[derive(Clone, Default)]
struct Node {
    /// The digits of the code.
    code: Vec<u8>,
    /// Whether it is among those the next letter goes on from.
    leaf: bool,
    /// The letter that changed it last.
    letter: usize,
    /// The one or two last digits that led here, one of them `X` if there are two, and those the current letter leads by.
    before: [u8; 2],
    after: [u8; 2],
    /// The columns of the chart, 1 and 2 in a mask, used by the letter before and by the current one.
    columns_before: usize,
    columns_after: usize,
    /// The nodes a digit more leads to.
    children: [Option<usize>; 10],
}

impl Node {
    fn start_letter(&mut self, letter: usize) {
        if self.letter < letter {
            self.before = std::mem::take(&mut self.after);
            self.columns_before = std::mem::take(&mut self.columns_after);
            self.leaf = false;
            self.letter = letter;
        }
    }

    fn lead_by(&mut self, column: usize, digit: u8) {
        self.columns_after |= column;
        if self.after[0] == 0 {
            self.after[0] = digit;
        } else if self.after[0] != digit {
            self.after[1] = digit;
        }
    }
}

struct Tree {
    nodes: Vec<Node>,
    /// The nodes the current letter ends at.
    leaves: Vec<usize>,
    /// The codes with all their digits.
    done: Vec<Vec<u8>>,
}

/// The step from one letter to the next.
struct Step {
    /// The number of the letter.
    letter: usize,
    /// The column the letter before must have used.
    column_before: usize,
    /// The column of this one.
    column: usize,
    /// Its digits.
    digits: &'static [u8],
}

impl Tree {
    /// The node `digit` leads to from `parent`, or `None` if its code is complete.
    fn child(&mut self, parent: usize, digit: u8) -> Option<usize> {
        let slot = usize::from(digit - b'0');
        if let Some(child) = self.nodes[parent].children[slot] {
            return (self.nodes[child].code.len() < DIGITS).then_some(child);
        }
        let mut code = self.nodes[parent].code.clone();
        code.push(digit);
        let complete = code.len() == DIGITS;
        if complete {
            self.done.push(code.clone());
        }
        let child = self.nodes.len();
        self.nodes.push(Node { code, ..Node::default() });
        self.nodes[parent].children[slot] = Some(child);
        (!complete).then_some(child)
    }

    /// Adds the digits of a letter from the one at `place`.
    fn update(&mut self, at: usize, step: &Step, mut place: usize) {
        let digit = step.digits[place];
        let node = &mut self.nodes[at];
        node.start_letter(step.letter);
        if node.columns_before != 0 && node.columns_before & step.column_before == 0 {
            // The sound this code takes the letter before for is another one: only `J` is a vowel and a consonant.
            return;
        }
        let before = node.before;
        let repeated = place == 0 && before.contains(&digit);
        let mut changed = [None; 2];
        if digit == b'X' || repeated {
            changed[0] = Some(at);
        }
        if digit != b'X' && (place > 0 || before[0] != digit || before[1] != 0) {
            changed[1] = self.child(at, digit);
            if let Some(child) = changed[1] {
                self.nodes[child].start_letter(step.letter);
            }
        }
        for at in changed.into_iter().flatten() {
            self.nodes[at].lead_by(step.column, digit);
            // The second node goes on from one digit further, as in the reference.
            place += 1;
            if place < step.digits.len() {
                self.update(at, step, place);
            } else if !self.nodes[at].leaf {
                self.nodes[at].leaf = true;
                self.leaves.push(at);
            }
        }
    }

    /// Goes on from every leaf with a letter, which sounds one way or two, and so does the one after it.
    fn letter(&mut self, letter: usize, codes: Codes, next: Codes) {
        for at in std::mem::take(&mut self.leaves) {
            for code in codes {
                let column_before = 1 + usize::from(code[0][0] > b'1');
                for next in next {
                    let column = match letter {
                        0 => 0,
                        _ if next[0][0] <= b'1' => 1,
                        _ => 2,
                    };
                    self.update(
                        at,
                        &Step { letter, column_before, column, digits: code[column] },
                        0,
                    );
                }
            }
        }
    }
}

/// The letters of a text as the chart has them.
fn chart_letters(text: &str) -> Vec<u8> {
    text.chars()
        .filter_map(|c| match c {
            '['..=']' => None,
            '\0'..='_' => Some(c as u8),
            '`'..='ÿ' => LATIN1_TO_ASCII.get(c as usize - 0x60).copied(),
            'Ą' | 'ą' => Some(b'['),
            'Ę' | 'ę' => Some(b'\\'),
            'Ţ' | 'ţ' | 'Ț' | 'ț' => Some(b']'),
            _ => None,
        })
        .filter(|c| (b'A'..=b']').contains(c))
        .collect()
}

/// The codes of the longest sequence of the chart the letters start with, which it takes from them.
fn next_codes(letters: &mut &[u8]) -> Option<Codes> {
    let first = *letters.first()?;
    let (sequence, codes) =
        CHART[usize::from(first - b'A')].iter().find(|(s, _)| letters.starts_with(s))?;
    *letters = &letters[sequence.len()..];
    Some(codes)
}

/// The codes of a name, or `None` if it has no letter of the chart.
pub(super) fn codes(text: &str) -> Option<Vec<Vec<u8>>> {
    let letters = chart_letters(text);
    let mut rest = letters.as_slice();
    let mut current = next_codes(&mut rest);
    current?;
    let mut tree = Tree { nodes: vec![Node::default()], leaves: vec![0], done: Vec::new() };
    let mut letter = 0;
    while let Some(codes) = current
        && !tree.leaves.is_empty()
    {
        let next = next_codes(&mut rest);
        tree.letter(letter, codes, next.unwrap_or(END));
        current = next;
        letter += 1;
    }
    let Tree { nodes, leaves, mut done } = tree;
    for leaf in leaves {
        let mut code = nodes[leaf].code.clone();
        code.resize(DIGITS, b'0');
        done.push(code);
    }
    Some(done)
}
