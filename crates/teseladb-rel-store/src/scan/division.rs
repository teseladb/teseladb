//! Which session reads each key of a table when several nodes read it together ([`Store::divide`]): the one that asks looks
//! once at where the ranges are, and the cuts it chose travel to the others. A range that is cut or changes of leader in the
//! middle is read from further away, never twice nor by nobody, as the cuts are of keys.
//!
//! [`Store::divide`]: teseladb_rel_core::services::Store::divide

use teseladb_rel_core::SqlResult;

use crate::heap::Reader;
use crate::kv::{KvPart, Span};

/// The first byte of what goes to the others: it changes with its form.
const FORM: u8 = 1;

/// The keys of a table by the session that reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Division {
    /// Among how many sessions.
    of: u32,
    /// The keys of the table.
    whole: Span,
    /// Where each slice ends, in order, and whose it is. The last one ends with the table.
    slices: Vec<(Vec<u8>, u32)>,
}

/// The sessions that read a range: those in the node that leads it, or the least busy one when there is none. The session
/// that asks, whose node is `None`, is in that of what is here.
fn readers(part: &KvPart, nodes: &[Option<u64>], busy: &[u64]) -> Vec<usize> {
    let is_near = |i: &usize| match nodes[*i] {
        None => part.here,
        node => node == part.leader,
    };
    let near: Vec<usize> = (0..nodes.len()).filter(is_near).collect();
    if !near.is_empty() {
        return near;
    }
    (0..nodes.len()).min_by_key(|i| busy[*i]).into_iter().collect()
}

/// Gives out a table among sessions by the nodes they are in, `None` for the one that asks. `None` when only one would have anything
/// to read.
pub fn divide(reader: &Reader, nodes: &[Option<u64>]) -> SqlResult<Option<Division>> {
    let whole = Span::prefix(reader.table.row_key(&[]));
    let mut kv = reader.kv.borrow_mut();
    let parts = kv.parts(&whole)?;
    let mut busy = vec![0; nodes.len()];
    let mut slices: Vec<(Vec<u8>, u32)> = Vec::new();
    for part in &parts {
        let mut near = readers(part, nodes, &busy);
        // Who has the least goes first: it has something also of a part with fewer pieces than there are sessions.
        near.sort_by_key(|i| busy[*i]);
        let many = part.pieces.min(near.len() as u64).max(1);
        let places: Vec<u64> = (1..many).map(|i| i * part.pieces / many).collect();
        let mut ends = if places.is_empty() { Vec::new() } else { kv.part_cuts(part, &places)? };
        ends.push(part.end.clone());
        for (end, at) in ends.into_iter().zip(near) {
            busy[at] += part.pieces.div_ceil(many);
            match slices.last_mut() {
                Some(last) if last.1 == at as u32 => last.0 = end,
                _ => slices.push((end, at as u32)),
            }
        }
    }
    let Some(last) = slices.last_mut() else { return Ok(None) };
    last.0.clone_from(&whole.end);
    let division = Division { of: nodes.len() as u32, whole, slices };
    Ok(Some(division).filter(|d| d.slices.len() > 1 && d.is_whole()))
}

fn number(bytes: &mut &[u8]) -> Option<u32> {
    let (number, rest) = bytes.split_first_chunk()?;
    *bytes = rest;
    Some(u32::from_be_bytes(*number))
}

fn key(bytes: &mut &[u8]) -> Option<Vec<u8>> {
    let length = usize::try_from(number(bytes)?).ok()?;
    let (key, rest) = bytes.split_at_checked(length)?;
    *bytes = rest;
    Some(key.to_vec())
}

impl Division {
    /// Whether each key of the table is of one session, and only one.
    fn is_whole(&self) -> bool {
        let ends = self.slices.iter().map(|(end, _)| end);
        std::iter::once(&self.whole.start).chain(ends).is_sorted_by(|a, b| a < b)
            && self.slices.last().is_some_and(|(end, _)| *end == self.whole.end)
            && self.slices.iter().all(|(_, whose)| *whose < self.of)
    }

    /// What goes to the other sessions.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![FORM];
        let key = |out: &mut Vec<u8>, key: &[u8]| {
            out.extend((key.len() as u32).to_be_bytes());
            out.extend(key);
        };
        out.extend(self.of.to_be_bytes());
        key(&mut out, &self.whole.start);
        key(&mut out, &self.whole.end);
        for (end, whose) in &self.slices {
            out.extend(whose.to_be_bytes());
            key(&mut out, end);
        }
        out
    }

    /// The division of some bytes; `None` when they are not one.
    pub fn decode(bytes: &[u8]) -> Option<Division> {
        let (form, mut left) = bytes.split_first()?;
        if *form != FORM {
            return None;
        }
        let of = number(&mut left)?;
        let whole = Span { start: key(&mut left)?, end: key(&mut left)? };
        let mut slices = Vec::new();
        while !left.is_empty() {
            let whose = number(&mut left)?;
            slices.push((key(&mut left)?, whose));
        }
        Some(Division { of, whole, slices }).filter(Division::is_whole)
    }

    /// What a session reads of some spans in order; `None` when they are not of the rows of the table, or are for another
    /// number of sessions.
    pub fn part(&self, spans: &[Span], (mine, of): (u32, u32)) -> Option<Vec<Span>> {
        let inside = |s: &Span| self.whole.start <= s.start && s.end <= self.whole.end;
        if of != self.of || !spans.iter().all(inside) {
            return None;
        }
        let mut out = Vec::new();
        for span in spans {
            let mut from = &self.whole.start;
            for (to, whose) in &self.slices {
                let (start, end) = (from.max(&span.start), to.min(&span.end));
                if *whose == mine && start < end {
                    out.push(Span { start: start.clone(), end: end.clone() });
                }
                from = to;
            }
        }
        Some(out)
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
#[path = "division_tests.rs"]
mod tests;
