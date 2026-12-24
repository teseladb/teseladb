//! `lquery`: a pattern of paths, such as `Top.*{0,2}.sport*@.!football|tennis`. As a value it is its text.

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_rel_types::collation::Locale;

use super::label::{self, Modifiers, Wanted};
use super::path::MAX_LEVELS;

/// The most bytes of a level as the reference keeps it, with 16 for itself and 8 for each variant, all rounded to 8.
const MAX_LEVEL_BYTES: usize = u16::MAX as usize;
/// The most variants of a level.
const MAX_VARIANTS: usize = u16::MAX as usize;

/// A part of a pattern.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Level {
    /// Whether the labels are the others.
    pub not: bool,
    /// The labels, or none for `*`.
    pub variants: Vec<Wanted>,
    /// How many labels in a row, the fewest and the most, if it says so.
    count: Option<(usize, usize)>,
}

impl Level {
    /// Whether it is just a label.
    fn is_plain(&self) -> bool {
        let [variant] = &self.variants[..] else { return false };
        !self.not && self.count.is_none() && variant.modifiers == Modifiers::default()
    }

    /// The fewest labels in a row that it asks for.
    pub(super) fn least(&self) -> usize {
        self.count.map_or(1, |(least, _)| least)
    }

    fn matches(&self, locale: &Locale, label: &str) -> bool {
        self.variants.is_empty()
            || self.not != self.variants.iter().any(|v| v.matches(locale, label))
    }

    fn check_size(&self) -> SqlResult<()> {
        let size = |v: &Wanted| (8 + v.text.len()).next_multiple_of(8);
        if 16 + self.variants.iter().map(size).sum::<usize>() <= MAX_LEVEL_BYTES {
            return Ok(());
        }
        let detail =
            format!("Total size of level exceeds the maximum allowed ({MAX_LEVEL_BYTES} bytes).");
        Err(too_much("lquery level is too large").detail(detail))
    }
}

/// A pattern.
#[derive(Debug, PartialEq)]
pub(super) struct Pattern {
    pub levels: Vec<Level>,
}

fn too_much(message: impl Into<String>) -> SqlError {
    SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, message)
}

fn syntax(position: usize) -> SqlError {
    let message = format!("lquery syntax error at character {position}");
    SqlError::new(states::SYNTAX_ERROR, message)
}

impl Pattern {
    pub(super) fn parse(locale: &Locale, text: &str) -> SqlResult<Pattern> {
        let items = text.matches('.').count() + 1;
        if items > MAX_LEVELS {
            return Err(too_much(format!(
                "number of lquery items ({items}) exceeds the maximum allowed ({MAX_LEVELS})"
            )));
        }
        let mut parser = Parser {
            locale,
            text,
            levels: Vec::with_capacity(items),
            start: 0,
            chars: 0,
            modifiers: Modifiers::default(),
        };
        let mut state = State::Level;
        let mut position = 1;
        for (at, c) in text.char_indices() {
            state = parser.step(state, at, c, position)?;
            position += 1;
        }
        match state {
            State::Label => parser.finish_label(text.len(), position)?,
            State::Star | State::End => {}
            _ => {
                return Err(SqlError::new(states::SYNTAX_ERROR, "lquery syntax error")
                    .detail("Unexpected end of input."));
            }
        }
        parser.levels.iter().try_for_each(Level::check_size)?;
        Ok(Pattern { levels: parser.levels })
    }

    /// The labels with which every path of the pattern starts.
    pub(super) fn start(&self) -> impl Iterator<Item = &str> + Clone {
        self.levels.iter().take_while(|l| l.is_plain()).map(|l| &*l.variants[0].text)
    }

    /// Whether a path is of the pattern.
    pub(super) fn matches(&self, locale: &Locale, labels: &[&str]) -> bool {
        // The places of the path to which the levels so far can arrive.
        let mut reached = vec![false; labels.len() + 1];
        reached[0] = true;
        for level in &self.levels {
            let (least, most) = level.count.unwrap_or((1, 1));
            let first = reached.iter().position(|r| *r);
            let last = reached.iter().rposition(|r| *r);
            let (Some(first), Some(last)) = (first, last) else { return false };
            let mut next = vec![false; reached.len()];
            // The labels in a row that match before a place, and the nearest start with enough of them.
            let (mut run, mut nearest) = (0, None);
            for end in first..=last.saturating_add(most).min(labels.len()) {
                if end > first {
                    run = if level.matches(locale, labels[end - 1]) { run + 1 } else { 0 };
                }
                if let Some(start) = end.checked_sub(least).filter(|start| reached[*start]) {
                    nearest = Some(start);
                }
                next[end] = nearest.is_some_and(|start| end - start <= most.min(run));
            }
            reached = next;
        }
        reached[labels.len()]
    }
}

impl std::fmt::Display for Pattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, level) in self.levels.iter().enumerate() {
            f.write_str(if i > 0 { "." } else { "" })?;
            f.write_str(if level.not { "!" } else { "" })?;
            for (i, variant) in level.variants.iter().enumerate() {
                write!(f, "{}{variant}", if i > 0 { "|" } else { "" })?;
            }
            let star = level.variants.is_empty();
            f.write_str(if star { "*" } else { "" })?;
            match level.count {
                None => {}
                Some((least, most)) if least == most => write!(f, "{{{least}}}")?,
                Some((0, MAX_LEVELS)) if star => {}
                Some((0, MAX_LEVELS)) => f.write_str("{,}")?,
                Some((0, most)) => write!(f, "{{,{most}}}")?,
                Some((least, MAX_LEVELS)) => write!(f, "{{{least},}}")?,
                Some((least, most)) => write!(f, "{{{least},{most}}}")?,
            }
        }
        Ok(())
    }
}

/// What the characters so far leave open.
#[derive(Clone, Copy)]
enum State {
    /// A level starts.
    Level,
    /// A variant after `|` starts.
    Variant,
    /// Inside a label.
    Label,
    /// After `*`.
    Star,
    /// After `{`.
    Least,
    /// Inside the first number.
    LeastDigits,
    /// After the comma.
    Most,
    /// Inside the second number.
    MostDigits,
    /// After `}`.
    End,
}

struct Parser<'a> {
    locale: &'a Locale,
    text: &'a str,
    levels: Vec<Level>,
    /// The label being read: where it starts, its characters and what follows them.
    start: usize,
    chars: usize,
    modifiers: Modifiers,
}

impl Parser<'_> {
    fn step(&mut self, state: State, at: usize, c: char, position: usize) -> SqlResult<State> {
        let is_label = label::is_part(self.locale, c);
        Ok(match (state, c) {
            (State::Level, '*') => {
                self.levels.push(Level { count: Some((0, MAX_LEVELS)), ..Level::default() });
                State::Star
            }
            (State::Level, '!') => {
                self.levels.push(Level { not: true, ..Level::default() });
                self.start_label(at + 1, 0)
            }
            (State::Level, _) if is_label => {
                self.levels.push(Level::default());
                self.start_label(at, 1)
            }
            (State::Variant, _) if is_label => {
                if self.level().variants.len() == MAX_VARIANTS {
                    let detail =
                        format!("Number of variants exceeds the maximum allowed ({MAX_VARIANTS}).");
                    return Err(too_much("lquery level has too many variants").detail(detail));
                }
                self.start_label(at, 1)
            }
            (State::Label, '|') => {
                self.finish_label(at, position)?;
                State::Variant
            }
            (State::Label, '{') => {
                self.finish_label(at, position)?;
                self.level().count = Some((0, 0));
                State::Least
            }
            (State::Label, '.') => {
                self.finish_label(at, position)?;
                State::Level
            }
            (State::Label, _) if is_label && self.modifiers == Modifiers::default() => {
                self.chars += 1;
                State::Label
            }
            (State::Label, _) if self.modifiers.add(c) => State::Label,
            (State::Star, '{') => State::Least,
            (State::Star | State::End, '.') => State::Level,
            (State::Least | State::LeastDigits, ',') => State::Most,
            (State::Least, '0'..='9') => {
                let least = self.limit("Low", at, position)?;
                self.level().count = Some((least, least));
                State::LeastDigits
            }
            (State::Most, '0'..='9') => {
                let (least, most) = (self.least(), self.limit("High", at, position)?);
                if least > most {
                    let detail = format!(
                        "Low limit ({least}) is greater than high limit ({most}), at character {position}."
                    );
                    return Err(
                        SqlError::new(states::SYNTAX_ERROR, "lquery syntax error").detail(detail)
                    );
                }
                self.level().count = Some((least, most));
                State::MostDigits
            }
            (State::Most, '}') => {
                self.level().count = Some((self.least(), MAX_LEVELS));
                State::End
            }
            (State::LeastDigits | State::MostDigits, '0'..='9') => state,
            (State::LeastDigits | State::MostDigits, '}') => State::End,
            _ => return Err(syntax(position)),
        })
    }

    /// The level being read.
    fn level(&mut self) -> &mut Level {
        let last = self.levels.len() - 1;
        &mut self.levels[last]
    }

    fn least(&self) -> usize {
        self.levels.last().and_then(|l| l.count).map_or(0, |(least, _)| least)
    }

    fn start_label(&mut self, start: usize, chars: usize) -> State {
        (self.start, self.chars, self.modifiers) = (start, chars, Modifiers::default());
        State::Label
    }

    fn finish_label(&mut self, end: usize, position: usize) -> SqlResult<()> {
        let whole = &self.text[self.start..end];
        let label = whole.trim_end_matches(['@', '*', '%']);
        let position = position - (whole.len() - label.len());
        if label.is_empty() {
            return Err(syntax(position).detail("Empty labels are not allowed."));
        }
        label::check_length(self.chars, position)?;
        let variant = Wanted::new(self.locale, label, self.modifiers);
        self.level().variants.push(variant);
        Ok(())
    }

    /// Reads a number of labels as the reference does: one that does not fit loses its highest bits.
    fn limit(&self, which: &str, at: usize, position: usize) -> SqlResult<usize> {
        let digits = self.text[at..].split(|c: char| !c.is_ascii_digit()).next();
        let value = digits.and_then(|d| d.parse().ok()).unwrap_or(i64::MAX) as i32;
        usize::try_from(value).ok().filter(|v| *v <= MAX_LEVELS).ok_or_else(|| {
            too_much("lquery syntax error").detail(format!(
                "{which} limit ({value}) exceeds the maximum allowed ({MAX_LEVELS}), at character {position}."
            ))
        })
    }
}
