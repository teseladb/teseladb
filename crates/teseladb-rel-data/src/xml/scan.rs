//! The place in the text of a document, and the few things every part of the analysis reads.

use super::chars::{is_blank, is_in_name, starts_name};
use super::report::Place;

/// A text that is being read: the document, or the value of an entity.
#[derive(Clone, Debug)]
pub(super) struct Input {
    text: std::rc::Rc<str>,
    pub at: usize,
    pub line: u32,
}

impl Input {
    pub fn new(text: &str) -> Input {
        Input { text: text.into(), at: 0, line: 1 }
    }

    pub fn place(&self) -> Place<'_> {
        Place { text: self.text.as_bytes(), at: self.at, line: self.line }
    }

    /// The byte some places ahead; zero after the last one.
    pub fn ahead(&self, places: usize) -> u8 {
        self.text.as_bytes().get(self.at + places).copied().unwrap_or(0)
    }

    pub fn byte(&self) -> u8 {
        self.ahead(0)
    }

    pub fn is_at_end(&self) -> bool {
        self.at >= self.text.len()
    }

    pub fn rest(&self) -> &str {
        self.text.get(self.at..).unwrap_or("")
    }

    pub fn char(&self) -> Option<char> {
        self.rest().chars().next()
    }

    pub fn starts(&self, with: &str) -> bool {
        self.rest().as_bytes().starts_with(with.as_bytes())
    }

    /// Goes over some bytes.
    pub fn skip(&mut self, bytes: usize) {
        let end = (self.at + bytes).min(self.text.len());
        let over = self.text.as_bytes()[self.at..end].iter().filter(|b| **b == b'\n').count();
        self.line += over as u32;
        self.at = end;
    }

    /// Goes over a character and gives it. The end of a line is the same one in every system.
    pub fn next(&mut self) -> Option<char> {
        let c = self.char()?;
        if c == '\r' {
            self.skip(if self.ahead(1) == b'\n' { 2 } else { 1 });
            return Some('\n');
        }
        self.skip(c.len_utf8());
        Some(c)
    }

    /// Goes over a word if it is the next one.
    pub fn take(&mut self, word: &str) -> bool {
        let is_next = self.starts(word);
        if is_next {
            self.skip(word.len());
        }
        is_next
    }

    /// Goes over the blanks and says whether there were any.
    pub fn blanks(&mut self) -> bool {
        let count = self.rest().bytes().take_while(|b| is_blank(*b)).count();
        self.skip(count);
        count > 0
    }

    /// Goes over the characters of a kind and gives them.
    pub fn take_while(&mut self, test: impl Fn(char) -> bool) -> String {
        let rest = self.rest();
        let end = rest.find(|c| !test(c)).unwrap_or(rest.len());
        let taken = rest[..end].to_owned();
        self.skip(end);
        taken
    }

    pub fn name(&mut self) -> Option<String> {
        self.char().filter(|c| starts_name(*c))?;
        Some(self.take_while(is_in_name))
    }

    /// A name without colons.
    pub fn plain_name(&mut self) -> Option<String> {
        self.char().filter(|c| starts_name(*c) && *c != ':')?;
        Some(self.take_while(|c| is_in_name(c) && c != ':'))
    }

    pub fn token(&mut self) -> Option<String> {
        Some(self.take_while(is_in_name)).filter(|token| !token.is_empty())
    }
}
