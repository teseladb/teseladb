//! Translated from access/gist/gist.c, gistsplit.c and gistutil.c of the reference (see NOTICE): how a tree grows. It
//! does it in memory and is written when it is done.

use std::rc::Rc;

use teseladb_rel_core::index_support::{GistPenalty, GistSame, GistSplit, GistUnion, PLACEHOLDER};
use teseladb_rel_core::{Datum, Session, SqlResult};

use super::function::{COMPRESS, DECOMPRESS, PENALTY, PICK_SPLIT, SAME, UNION};
use super::{Kept, Target, change, write_entry, write_node};
use crate::index::class::{ClassColumn, format};
use crate::index::tree::{Grow, Nodes};
use crate::row::RowFormat;
use crate::table::Index;

/// The bytes of a node.
const NODE_BYTES: usize = 8000;

type Keys = Vec<Option<Datum>>;

/// An entry of a node in memory.
#[derive(Clone)]
struct Item {
    /// Its keys as the functions of the class take them.
    keys: Keys,
    /// Its bytes in the node.
    size: usize,
    to: To,
}

#[derive(Clone)]
enum To {
    /// The bytes of the entry of a row.
    Row(Rc<[u8]>),
    /// The place of a node in memory.
    Node(usize),
}

struct Page {
    leaf: bool,
    items: Vec<Item>,
}

/// A GiST tree that grows.
pub struct GistGrow {
    classes: Rc<Index>,
    format: RowFormat,
    pages: Vec<Page>,
    root: usize,
    /// What decides between two equal choices.
    turn: u32,
}

/// What came of adding below an entry.
enum Added {
    /// The entries that take its place, if it is no longer right.
    Instead(Vec<Item>),
    Same,
}

/// The keys of the two sides of a split.
#[derive(Clone)]
struct Sides {
    left: Keys,
    right: Keys,
}

impl GistGrow {
    /// An empty tree of an index.
    pub fn new(index: Rc<Index>) -> GistGrow {
        let format = format(&index.classes);
        GistGrow { classes: index, format, pages: Vec::new(), root: 0, turn: 0 }
    }

    fn classes(&self) -> &[ClassColumn] {
        &self.classes.classes
    }

    fn coin(&mut self) -> bool {
        self.turn = self.turn.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        self.turn >> 16 & 1 != 0
    }

    fn page(&mut self, leaf: bool, items: Vec<Item>) -> usize {
        self.pages.push(Page { leaf, items });
        self.pages.len() - 1
    }

    /// The entry of a node, which holds all of its entries.
    fn above(&mut self, s: &mut Session, page: usize, keys: Keys) -> SqlResult<Item> {
        // Its size is that of the bytes it will have, whatever the number of the node is.
        let size = self.kept(s, u64::MAX >> 8, &keys)?.len();
        Ok(Item { keys, size, to: To::Node(page) })
    }

    fn kept(&self, s: &mut Session, node: u64, keys: &Keys) -> SqlResult<Vec<u8>> {
        let mut kept = Vec::with_capacity(keys.len());
        for (class, key) in self.classes().iter().zip(keys) {
            let key = key.clone().map(|k| change(s, class, COMPRESS, k, false));
            kept.push(key.transpose()?);
        }
        write_entry(s, &self.format, Kept { target: Target::Node(node), keys: kept })
    }

    /// `gistMakeUnionItVec`: the keys that hold those of some entries, from a column on.
    fn union(
        &self,
        s: &mut Session,
        items: &[&Item],
        from: usize,
        out: &mut Keys,
    ) -> SqlResult<()> {
        for (at, class) in self.classes().iter().enumerate().skip(from) {
            let mut entries: Vec<Datum> = items.iter().filter_map(|i| i.keys[at].clone()).collect();
            // The functions expect two at least.
            if let [one] = entries.as_slice() {
                entries.push(one.clone());
            }
            out[at] = if entries.is_empty() { None } else { join(s, class, entries)? };
        }
        Ok(())
    }

    /// `gistgetadjusted`: the keys of an entry once another is below it, if they change.
    fn adjusted(&self, s: &mut Session, old: &Keys, new: &Keys) -> SqlResult<Option<Keys>> {
        let (mut out, mut changed) = (Vec::with_capacity(old.len()), false);
        for (class, (old, new)) in self.classes().iter().zip(old.iter().zip(new)) {
            let both = match (old, new) {
                (Some(a), Some(b)) => join(s, class, vec![a.clone(), b.clone()])?,
                // A key alone is given twice.
                (Some(a), None) | (None, Some(a)) => join(s, class, vec![a.clone(), a.clone()])?,
                (None, None) => None,
            };
            if let (Some(both), Some(_)) = (&both, new) {
                changed |= match old {
                    Some(old) => !same(s, class, old, both)?,
                    None => true,
                };
            }
            out.push(both);
        }
        Ok(changed.then_some(out))
    }

    /// `gistchoose`: the entry of a node that costs the least to add another below.
    fn choose(&mut self, s: &mut Session, page: usize, new: &Keys) -> SqlResult<usize> {
        let classes = self.classes.clone();
        let count = classes.classes.len();
        let mut best = vec![-1.0_f32; count + 1];
        let (mut result, mut keep) = (0, None);
        for i in 0..self.pages[page].items.len() {
            let keys = self.pages[page].items[i].keys.clone();
            let (mut zero, mut done) = (true, true);
            for (at, class) in classes.classes.iter().enumerate() {
                let cost = penalty(s, class, keys[at].as_ref(), new[at].as_ref())?;
                zero &= cost <= 0.0;
                if best[at] < 0.0 || cost < best[at] {
                    (result, best[at], best[at + 1], keep) = (i, cost, -1.0, None);
                } else if best[at] < cost {
                    (zero, done) = (false, false);
                    break;
                }
            }
            if done && result != i {
                let stays = keep.unwrap_or_else(|| self.coin());
                keep = Some(stays);
                if !stays {
                    (result, keep) = (i, None);
                }
            }
            if zero {
                let stays = keep.unwrap_or_else(|| self.coin());
                keep = Some(stays);
                if stays {
                    break;
                }
            }
        }
        Ok(result)
    }

    /// Adds an entry of a row below a node.
    fn add_below(&mut self, s: &mut Session, page: usize, new: &Item) -> SqlResult<Added> {
        if self.pages[page].leaf {
            self.pages[page].items.push(new.clone());
            return self.fit(s, page);
        }
        s.check_stack()?;
        let at = self.choose(s, page, &new.keys)?;
        let item = self.pages[page].items[at].clone();
        let To::Node(child) = item.to else { return Ok(Added::Same) };
        match self.add_below(s, child, new)? {
            Added::Instead(items) => {
                self.pages[page].items.splice(at..=at, items);
                self.fit(s, page)
            }
            Added::Same => {
                // What is below holds it now, so the keys above have to.
                let Some(keys) = self.adjusted(s, &item.keys, &new.keys)? else {
                    return Ok(Added::Same);
                };
                self.pages[page].items[at] = self.above(s, child, keys)?;
                self.fit(s, page)
            }
        }
    }

    /// Splits a node that has grown too much.
    fn fit(&mut self, s: &mut Session, page: usize) -> SqlResult<Added> {
        let items = &self.pages[page].items;
        if items.len() < 2 || items.iter().map(|i| i.size).sum::<usize>() <= NODE_BYTES {
            return Ok(Added::Same);
        }
        let leaf = self.pages[page].leaf;
        let items = std::mem::take(&mut self.pages[page].items);
        let mut out = Vec::new();
        for (i, (part, keys)) in self.divide(s, items)?.into_iter().enumerate() {
            let place = if i == 0 {
                self.pages[page].items = part;
                page
            } else {
                self.page(leaf, part)
            };
            out.push(self.above(s, place, keys)?);
        }
        Ok(Added::Instead(out))
    }

    /// `gistSplit`: some entries in as many nodes as they need, with the keys of each.
    fn divide(&self, s: &mut Session, items: Vec<Item>) -> SqlResult<Vec<(Vec<Item>, Keys)>> {
        s.check_stack()?;
        let none = vec![None; self.classes().len()];
        let mut sides = Sides { left: none.clone(), right: none };
        let each: Vec<&Item> = items.iter().collect();
        let (left, right) = self.split(s, &each, 0, &mut sides)?;
        let mut out = Vec::new();
        for (part, keys) in [(left, sides.left), (right, sides.right)] {
            let part: Vec<Item> = part.into_iter().map(|i| items[i].clone()).collect();
            if part.len() > 1 && part.iter().map(|i| i.size).sum::<usize>() > NODE_BYTES {
                out.extend(self.divide(s, part)?);
            } else {
                out.push((part, keys));
            }
        }
        Ok(out)
    }

    /// `gistunionsubkey`: the keys of both sides, without the entries that will do in either.
    fn unions(
        &self,
        s: &mut Session,
        items: &[&Item],
        (left, right): (&[usize], &[usize]),
        sides: &mut Sides,
    ) -> SqlResult<()> {
        let of = |side: &[usize]| side.iter().map(|i| items[*i]).collect::<Vec<_>>();
        self.union(s, &of(left), 0, &mut sides.left)?;
        self.union(s, &of(right), 0, &mut sides.right)
    }

    /// `gistSplitByKey`: the places of the entries of each side. Those a column does not tell apart are split by the next.
    fn split(
        &self,
        s: &mut Session,
        items: &[&Item],
        at: usize,
        sides: &mut Sides,
    ) -> SqlResult<(Vec<usize>, Vec<usize>)> {
        let last = at + 1 == self.classes().len();
        let (nulls, others): (Vec<usize>, Vec<usize>) =
            (0..items.len()).partition(|i| items[*i].keys[at].is_none());
        let halves = if others.is_empty() {
            (sides.left[at], sides.right[at]) = (None, None);
            if last {
                // `gistSplitHalf`.
                let middle = (items.len() / 2).saturating_sub(1).max(1);
                ((middle..items.len()).collect(), (0..middle).collect())
            } else {
                self.split(s, items, at + 1, sides)?
            }
        } else if !nulls.is_empty() {
            sides.right[at] = None;
            if at == 0 && last {
                self.unions(s, items, (&others, &nulls), sides)?;
            }
            (others, nulls)
        } else {
            self.split_by_class(s, items, at, sides)?
        };
        if at == 0 && !last {
            self.unions(s, items, (&halves.0, &halves.1), sides)?;
        }
        Ok(halves)
    }

    /// `gistUserPicksplit`, and what comes after it.
    fn split_by_class(
        &self,
        s: &mut Session,
        items: &[&Item],
        at: usize,
        sides: &mut Sides,
    ) -> SqlResult<(Vec<usize>, Vec<usize>)> {
        let class = &self.classes()[at];
        let entries: Vec<Datum> = items.iter().filter_map(|i| i.keys[at].clone()).collect();
        let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
        let asked = GistSplit { entries: entries.clone(), ..GistSplit::default() };
        let mut split = class.call(s, PICK_SPLIT, &args, asked)?.1;
        if split.left.is_empty() || split.right.is_empty() {
            // `genericPickSplit`.
            let middle = entries.len() / 2;
            (split.left, split.right) = ((0..middle).collect(), (middle..entries.len()).collect());
            split.left_key = join(s, class, entries[..middle].to_vec())?;
            split.right_key = join(s, class, entries[middle..].to_vec())?;
        }
        self.keep_sides(s, at, &mut split, sides)?;
        let (mut left, mut right) = (split.left, split.right);
        (sides.left[at], sides.right[at]) = (split.left_key, split.right_key);
        if at + 1 == self.classes().len() {
            return Ok((left, right));
        }
        if let (Some(a), Some(b)) = (&sides.left[at], &sides.right[at])
            && same(s, class, a, b)?
        {
            return self.split(s, items, at + 1, sides);
        }
        // `findDontCares`: the entries that cost nothing in the other side.
        let mut either = Vec::new();
        for (side, other) in [(&mut left, &sides.right[at]), (&mut right, &sides.left[at])] {
            let mut stay = Vec::with_capacity(side.len());
            for i in side.drain(..) {
                let free = penalty(s, class, other.as_ref(), Some(&entries[i]))? == 0.0;
                if free { either.push(i) } else { stay.push(i) }
            }
            *side = stay;
        }
        if either.is_empty() {
            return Ok((left, right));
        }
        either.sort_unstable();
        if left.is_empty() || right.is_empty() {
            return self.split(s, items, at + 1, sides);
        }
        self.unions(s, items, (&left, &right), sides)?;
        if let [one] = either.as_slice() {
            // `placeOne`.
            let mut to_left = true;
            for (next, class) in self.classes().iter().enumerate().skip(at + 1) {
                let key = items[*one].keys[next].as_ref();
                let costs = (
                    penalty(s, class, sides.left[next].as_ref(), key)?,
                    penalty(s, class, sides.right[next].as_ref(), key)?,
                );
                if costs.0 != costs.1 {
                    to_left = costs.0 < costs.1;
                    break;
                }
            }
            if to_left {
                left.push(*one)
            } else {
                right.push(*one)
            }
            return Ok((left, right));
        }
        let some: Vec<&Item> = either.iter().map(|i| items[*i]).collect();
        let more = self.split(s, &some, at + 1, sides)?;
        left.extend(more.0.into_iter().map(|i| either[i]));
        right.extend(more.1.into_iter().map(|i| either[i]));
        Ok((left, right))
    }

    /// `supportSecondarySplit`: puts the new sides with those a column before has already given keys to.
    fn keep_sides(
        &self,
        s: &mut Session,
        at: usize,
        split: &mut GistSplit,
        sides: &Sides,
    ) -> SqlResult<()> {
        let class = &self.classes()[at];
        let (old_left, old_right) = (&sides.left[at], &sides.right[at]);
        let (new_left, new_right) = (split.left_key.clone(), split.right_key.clone());
        let mut cost =
            |a: &Option<Datum>, b: &Option<Datum>| penalty(s, class, a.as_ref(), b.as_ref());
        let stays = match (old_left, old_right) {
            (None, None) => return Ok(()),
            (Some(_), Some(_)) => {
                cost(old_left, &new_left)? + cost(old_right, &new_right)?
                    <= cost(old_left, &new_right)? + cost(old_right, &new_left)?
            }
            (left, right) => {
                let old = if left.is_some() { left } else { right };
                let nearer = cost(old, &new_left)? < cost(old, &new_right)?;
                if nearer { left.is_some() } else { right.is_some() }
            }
        };
        if !stays {
            std::mem::swap(&mut split.left, &mut split.right);
            std::mem::swap(&mut split.left_key, &mut split.right_key);
        }
        for (old, new) in [(old_left, &mut split.left_key), (old_right, &mut split.right_key)] {
            if let (Some(old), Some(key)) = (old, new.clone()) {
                *new = join(s, class, vec![old.clone(), key])?;
            }
        }
        Ok(())
    }
}

fn join(s: &mut Session, class: &ClassColumn, entries: Vec<Datum>) -> SqlResult<Option<Datum>> {
    let args = [Some(PLACEHOLDER), Some(PLACEHOLDER)];
    Ok(class.call(s, UNION, &args, GistUnion { entries })?.0)
}

/// `gistKeyIsEQ`.
fn same(s: &mut Session, class: &ClassColumn, a: &Datum, b: &Datum) -> SqlResult<bool> {
    let args = [Some(a.clone()), Some(b.clone()), Some(PLACEHOLDER)];
    Ok(class.call(s, SAME, &args, GistSame::default())?.1.same)
}

/// `gistpenalty`.
fn penalty(
    s: &mut Session,
    class: &ClassColumn,
    original: Option<&Datum>,
    new: Option<&Datum>,
) -> SqlResult<f32> {
    let (Some(original), Some(new)) = (original, new) else {
        // A null goes with the nulls.
        let both = original.is_none() && new.is_none();
        return Ok(if both { 0.0 } else { f32::INFINITY });
    };
    let data = GistPenalty { original: original.clone(), new: new.clone(), penalty: 0.0 };
    let args = [const { Some(PLACEHOLDER) }; 3];
    let cost = class.call(s, PENALTY, &args, data)?.1.penalty;
    Ok(if cost.is_nan() || cost < 0.0 { 0.0 } else { cost })
}

impl Grow for GistGrow {
    fn add(
        &mut self,
        s: &mut Session,
        (suffix, number): (Vec<u8>, u64),
        values: Keys,
    ) -> SqlResult<()> {
        let index = self.classes.clone();
        let (mut kept, mut keys) = (Vec::new(), Vec::new());
        for (class, value) in index.classes.iter().zip(values) {
            let key = value.map(|v| change(s, class, COMPRESS, v, true)).transpose()?;
            kept.push(key.clone());
            keys.push(key.map(|k| change(s, class, DECOMPRESS, k, false)).transpose()?);
        }
        let kept = Kept { target: Target::Row(suffix, number), keys: kept };
        let bytes: Rc<[u8]> = write_entry(s, &self.format, kept)?.into();
        let item = Item { keys, size: bytes.len(), to: To::Row(bytes) };
        if self.pages.is_empty() {
            self.root = self.page(true, vec![item]);
            return Ok(());
        }
        if let Added::Instead(items) = self.add_below(s, self.root, &item)? {
            self.root = self.page(false, items);
        }
        Ok(())
    }

    fn finish(&mut self, s: &mut Session, nodes: &mut Nodes<'_>) -> SqlResult<u64> {
        let numbers: Vec<u64> = self.pages.iter().map(|_| nodes.number()).collect();
        for (page, number) in self.pages.iter().zip(&numbers) {
            let mut entries = Vec::with_capacity(page.items.len());
            for item in &page.items {
                entries.push(match &item.to {
                    To::Row(bytes) => bytes.to_vec(),
                    To::Node(place) => self.kept(s, numbers[*place], &item.keys)?,
                });
            }
            nodes.write(*number, write_node(page.leaf, &entries))?;
        }
        self.pages.clear();
        Ok(numbers[self.root])
    }
}
