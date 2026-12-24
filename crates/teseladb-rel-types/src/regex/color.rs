//! Translated from regex/regc_color.c of the reference (see NOTICE): the equivalence classes of characters, or colors, that
//! an expression tells apart.

use std::cmp::Ordering;

use super::class::{self, CLASSES, CharClass, CharSet};
use super::nfa::{Id, Kind, Nfa};
use super::{Code, Re};
use crate::collation::Locale;

/// The color of a character.
pub type Color = i16;

/// No color.
pub const COLORLESS: Color = -1;
/// Every color of a character.
pub const RAINBOW: Color = -2;
/// The color that all characters have at first.
pub const WHITE: Color = 0;
/// The last character whose color is in a table.
pub const MAX_SIMPLE: u32 = 0x7ff;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Use {
    Characters,
    /// A color without characters, for the ends of a text and of a line.
    Pseudo,
    Free,
}

#[derive(Clone, Debug)]
struct Desc {
    /// The characters in the table with this color.
    simple: i32,
    /// The entries of the table of the other characters with it.
    high: i32,
    /// The color it is being divided into, or the next free one.
    sub: Color,
    first: u32,
    used: Use,
}

impl Desc {
    fn new(used: Use) -> Desc {
        Desc { simple: 0, high: 0, sub: COLORLESS, first: 0, used }
    }
}

/// Characters over `MAX_SIMPLE` that the expression names, and their row in the table.
#[derive(Clone, Copy, Debug)]
struct Range {
    min: u32,
    max: u32,
    row: usize,
}

/// The color of every character. The ones over `MAX_SIMPLE` are in a table with a row for each range that the expression
/// names, the first for the others, and a column for each combination of the classes that it names.
#[derive(Debug)]
pub struct ColorMap {
    desc: Vec<Desc>,
    free: Color,
    simple: Vec<Color>,
    class_bits: [usize; CLASSES],
    ranges: Vec<Range>,
    high: Vec<Color>,
    rows: usize,
    columns: usize,
}

impl ColorMap {
    pub fn new() -> ColorMap {
        let white = Desc { simple: MAX_SIMPLE as i32 + 1, high: 1, ..Desc::new(Use::Characters) };
        ColorMap {
            desc: vec![white],
            free: 0,
            simple: vec![WHITE; MAX_SIMPLE as usize + 1],
            class_bits: [0; CLASSES],
            ranges: vec![],
            high: vec![WHITE],
            rows: 1,
            columns: 1,
        }
    }

    /// The color of a character.
    #[inline]
    pub fn color(&self, locale: &Locale, c: u32) -> Color {
        match self.simple.get(c as usize) {
            Some(color) => *color,
            None => self.high_color(locale, c),
        }
    }

    fn high_color(&self, locale: &Locale, c: u32) -> Color {
        let at = self.ranges.partition_point(|r| r.max < c);
        let row = self.ranges.get(at).filter(|r| r.min <= c).map_or(0, |r| r.row);
        let column = if self.columns > 1 { self.column(locale, c) } else { 0 };
        self.high[row * self.columns + column]
    }

    fn column(&self, locale: &Locale, c: u32) -> usize {
        let bits = |class: CharClass| match self.class_bits[class as usize] {
            0 => 0,
            bits if class.has(locale, c) => bits,
            _ => 0,
        };
        class::all().map(bits).sum()
    }

    /// The largest color in use.
    pub fn max(&self) -> Color {
        (self.desc.len() - 1) as Color
    }

    /// Whether a color is of no character.
    pub fn is_pseudo(&self, color: Color) -> bool {
        self.desc[color as usize].used == Use::Pseudo
    }

    /// The colors that characters have.
    pub fn of_characters(&self) -> Vec<Color> {
        let used = self.desc.iter().enumerate().filter(|(_, d)| d.used == Use::Characters);
        used.map(|(color, _)| color as Color).collect()
    }

    /// The only character of a color, if it has one.
    pub fn single(&self, locale: &Locale, color: Color) -> Option<u32> {
        let desc = &self.desc[color as usize];
        let only = desc.simple == 1 && desc.high == 0;
        // The first one may have gone to another color.
        (only && self.color(locale, desc.first) == color).then_some(desc.first)
    }

    /// The characters of a color, or `None` if they cannot be listed: it is `WHITE`, of no character, or of some over
    /// `MAX_SIMPLE`.
    pub fn characters(&self, color: Color) -> Option<Vec<u32>> {
        let desc = usize::try_from(color).ok().and_then(|c| self.desc.get(c))?;
        if color <= WHITE || desc.used == Use::Pseudo || desc.high != 0 {
            return None;
        }
        let of = self.simple.iter().enumerate().filter(|(_, c)| **c == color);
        Some(of.map(|(c, _)| c as u32).collect())
    }

    fn new_color(&mut self) -> Re<Color> {
        if self.free != 0 {
            let color = self.free;
            self.free = self.desc[color as usize].sub;
            self.desc[color as usize] = Desc::new(Use::Characters);
            return Ok(color);
        }
        if self.max() == Color::MAX {
            return Err(Code::Colors.into());
        }
        self.desc.push(Desc::new(Use::Characters));
        Ok(self.max())
    }

    fn free_color(&mut self, color: Color) {
        if color == WHITE {
            return;
        }
        self.desc[color as usize].used = Use::Free;
        if color != self.max() {
            self.desc[color as usize].sub = self.free;
            self.free = color;
            return;
        }
        let mut last = self.desc.len() - 1;
        while last > 0 && self.desc[last].used == Use::Free {
            last -= 1;
        }
        // The colors over the last one in use leave the chain of free ones. The one just freed was not in it.
        let last = last as Color;
        while self.free > last {
            self.free = self.desc[self.free as usize].sub;
        }
        let mut at = self.free;
        while at > 0 {
            let mut next = self.desc[at as usize].sub;
            while next > last {
                next = self.desc[next as usize].sub;
            }
            self.desc[at as usize].sub = next;
            at = next;
        }
        self.desc.truncate(last as usize + 1);
    }

    /// A color without characters.
    pub fn pseudo(&mut self) -> Re<Color> {
        let color = self.new_color()?;
        self.desc[color as usize] = Desc { high: 1, ..Desc::new(Use::Pseudo) };
        Ok(color)
    }

    /// The color that a color is being divided into.
    fn new_sub(&mut self, color: Color) -> Re<Color> {
        let desc = &self.desc[color as usize];
        if desc.sub != COLORLESS {
            return Ok(desc.sub);
        }
        if desc.simple + desc.high == 1 {
            return Ok(color);
        }
        let sub = self.new_color()?;
        self.desc[color as usize].sub = sub;
        self.desc[sub as usize].sub = sub;
        Ok(sub)
    }

    /// Moves a character of the table to the new color of the one it has.
    pub fn sub_color(&mut self, c: u32) -> Re<Color> {
        let color = self.simple[c as usize];
        let sub = self.new_sub(color)?;
        if color != sub {
            self.desc[color as usize].simple -= 1;
            let new = &mut self.desc[sub as usize];
            if new.simple == 0 {
                new.first = c;
            }
            new.simple += 1;
            self.simple[c as usize] = sub;
        }
        Ok(sub)
    }

    fn sub_color_high(&mut self, at: usize) -> Re<Color> {
        let color = self.high[at];
        let sub = self.new_sub(color)?;
        if color != sub {
            self.desc[color as usize].high -= 1;
            self.desc[sub as usize].high += 1;
            self.high[at] = sub;
        }
        Ok(sub)
    }

    /// A row like another one.
    fn new_row(&mut self, like: usize) -> usize {
        let from = like * self.columns;
        for at in from..from + self.columns {
            let color = self.high[at];
            self.desc[color as usize].high += 1;
            self.high.push(color);
        }
        self.rows += 1;
        self.rows - 1
    }

    /// Twice the columns, for one more class.
    fn new_columns(&mut self) {
        let mut wider = Vec::with_capacity(self.high.len() * 2);
        for row in self.high.chunks(self.columns) {
            wider.extend_from_slice(row);
            wider.extend_from_slice(row);
        }
        for color in &self.high {
            self.desc[*color as usize].high += 1;
        }
        self.high = wider;
        self.columns *= 2;
    }
}

/// Divides the colors of an expression as its parts are read, with an arc between two states for each new color.
pub struct Painter<'p, 'a> {
    map: &'p mut ColorMap,
    nfa: &'p mut Nfa<'a>,
    from: Id,
    to: Id,
    last: Color,
}

impl<'p, 'a> Painter<'p, 'a> {
    pub fn new(map: &'p mut ColorMap, nfa: &'p mut Nfa<'a>, from: Id, to: Id) -> Self {
        Painter { map, nfa, from, to, last: COLORLESS }
    }

    fn arc(&mut self, color: Color) -> Re<()> {
        if color != self.last {
            self.nfa.new_arc(Kind::Plain, color, self.from, self.to)?;
            self.last = color;
        }
        Ok(())
    }

    /// Divides the colors so that a set has its own.
    pub fn set(&mut self, set: &CharSet) -> Re<()> {
        for c in &set.chars {
            self.character(*c)?;
        }
        for (from, to) in &set.ranges {
            for c in *from..=(*to).min(MAX_SIMPLE) {
                let color = self.map.sub_color(c)?;
                self.arc(color)?;
            }
            let from = (*from).max(MAX_SIMPLE + 1);
            match from.cmp(to) {
                Ordering::Less => self.high_range(from, *to)?,
                Ordering::Equal => self.character(from)?,
                Ordering::Greater => {}
            }
        }
        let Some(class) = set.class else { return Ok(()) };
        if self.map.class_bits[class as usize] == 0 {
            self.map.class_bits[class as usize] = self.map.columns;
            self.map.new_columns();
        }
        let bit = self.map.class_bits[class as usize];
        for at in 0..self.map.high.len() {
            if (at % self.map.columns) & bit != 0 {
                let color = self.map.sub_color_high(at)?;
                self.arc(color)?;
            }
        }
        Ok(())
    }

    fn row(&mut self, row: usize) -> Re<()> {
        let from = row * self.map.columns;
        for at in from..from + self.map.columns {
            let color = self.map.sub_color_high(at)?;
            self.arc(color)?;
        }
        Ok(())
    }

    /// Divides the colors so that a character has its own.
    pub fn character(&mut self, c: u32) -> Re<()> {
        if c <= MAX_SIMPLE {
            let color = self.map.sub_color(c)?;
            return self.arc(color);
        }
        let old = std::mem::take(&mut self.map.ranges);
        let at = old.partition_point(|r| r.max < c);
        let mut new = old[..at].to_vec();
        let mut rest = at;
        let row = match old.get(at) {
            Some(range) if range.min <= c => {
                rest += 1;
                self.split(*range, c, c, &mut new)
            }
            _ => {
                let row = self.map.new_row(0);
                new.push(Range { min: c, max: c, row });
                row
            }
        };
        self.row(row)?;
        new.extend_from_slice(&old[rest..]);
        self.map.ranges = new;
        Ok(())
    }

    /// Divides a range in the characters before `from`, the ones up to `to`, whose row it gives, and the ones after.
    fn split(&mut self, range: Range, from: u32, to: u32, new: &mut Vec<Range>) -> usize {
        if from <= range.min && to >= range.max {
            new.push(range);
            return range.row;
        }
        if from > range.min {
            new.push(Range { max: from - 1, ..range });
        }
        let row = self.map.new_row(range.row);
        new.push(Range { min: from, max: to.min(range.max), row });
        if to < range.max {
            let after = if from > range.min { self.map.new_row(range.row) } else { range.row };
            new.push(Range { min: to + 1, max: range.max, row: after });
        }
        row
    }

    /// The same as `character` for a range, all over `MAX_SIMPLE`.
    fn high_range(&mut self, from: u32, to: u32) -> Re<()> {
        let mut from = from;
        let old = std::mem::take(&mut self.map.ranges);
        let mut at = old.partition_point(|r| r.max < from);
        let mut new = old[..at].to_vec();
        while let Some(range) = old.get(at).filter(|r| r.min <= to) {
            if from < range.min {
                // Characters that no range had.
                let row = self.map.new_row(0);
                new.push(Range { min: from, max: range.min - 1, row });
                self.row(row)?;
                from = range.min;
            }
            let row = self.split(*range, from, to, &mut new);
            from = range.max + 1;
            self.row(row)?;
            at += 1;
        }
        if from <= to {
            let row = self.map.new_row(0);
            new.push(Range { min: from, max: to, row });
            self.row(row)?;
        }
        new.extend_from_slice(&old[at..]);
        self.map.ranges = new;
        Ok(())
    }
}

/// Ends the division of the colors: the arcs of each divided one are also of its new color.
pub fn settle(nfa: &mut Nfa<'_>, map: &mut ColorMap) -> Re<()> {
    let mut at = 0;
    while at < map.desc.len() {
        let (color, desc) = (at as Color, &mut map.desc[at]);
        let sub = desc.sub;
        at += 1;
        if desc.used == Use::Free || sub == COLORLESS || sub == color {
            // It is not divided, or it is the new color of one that is.
            continue;
        }
        desc.sub = COLORLESS;
        let empty = desc.simple == 0 && desc.high == 0;
        map.desc[sub as usize].sub = COLORLESS;
        if empty {
            nfa.recolor(color, sub);
            map.free_color(color);
        } else {
            nfa.also_color(color, sub)?;
        }
    }
    Ok(())
}

/// Arcs between two states for every color, except one if it is given.
pub fn rainbow(
    nfa: &mut Nfa<'_>,
    map: &ColorMap,
    except: Option<Color>,
    from: Id,
    to: Id,
) -> Re<()> {
    let Some(except) = except else {
        return nfa.new_arc(Kind::Plain, RAINBOW, from, to);
    };
    for color in map.of_characters() {
        if map.desc[color as usize].sub != color && color != except {
            nfa.new_arc(Kind::Plain, color, from, to)?;
        }
    }
    Ok(())
}

/// Arcs between two states for the colors that do not leave another state.
pub fn complement(
    nfa: &mut Nfa<'_>,
    map: &ColorMap,
    kind: Kind,
    of: Id,
    (from, to): (Id, Id),
) -> Re<()> {
    if nfa.has_out(of, Kind::Plain, RAINBOW) {
        nfa.has_cant_match = true;
        return nfa.new_arc(Kind::CantMatch, 0, from, to);
    }
    let mut marked = vec![false; map.desc.len()];
    for color in nfa.out_colors(of) {
        marked[color as usize] = true;
    }
    for color in map.of_characters() {
        if !marked[color as usize] {
            nfa.new_arc(kind, color, from, to)?;
        }
    }
    Ok(())
}
