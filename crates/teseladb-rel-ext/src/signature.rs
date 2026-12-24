//! Signatures, the keys of the pages of several classes of operators for GiST: some bits that the parts of all the rows
//! below set. And how a page is split in two, which those classes do alike.

use std::rc::Rc;

use teseladb_rel_core::index_support::{
    GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, OpclassOptions, PLACEHOLDER, Support,
    context,
};
use teseladb_rel_core::{Datum, FnCall, SqlError, SqlResult};

use crate::support::{IntOption, int_option};

/// The first byte of a signature in an index: with bits, or nothing after it when all of them are set.
pub(crate) const SIGNATURE: u8 = 2;
const ALL: u8 = 4;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Signature {
    All,
    Bits(Vec<u8>),
}

/// Sets a bit.
pub(crate) fn set(bits: &mut [u8], bit: usize) {
    bits[bit / 8] |= 1 << (bit % 8);
}

/// Whether a bit is set.
pub(crate) fn has(bits: &[u8], bit: usize) -> bool {
    bits[bit / 8] & (1 << (bit % 8)) != 0
}

fn ones(bits: impl Iterator<Item = u8>) -> u32 {
    bits.map(u8::count_ones).sum()
}

fn merge(bits: &mut [u8], other: &[u8]) {
    bits.iter_mut().zip(other).for_each(|(b, o)| *b |= o);
}

impl Signature {
    pub(crate) fn read(key: &Datum) -> SqlResult<Signature> {
        match key.as_bytes()?.split_first() {
            Some((flags, _)) if flags & ALL != 0 => Ok(Signature::All),
            Some((_, bits)) => Ok(Signature::Bits(bits.to_vec())),
            None => Err(SqlError::internal("a signature is broken")),
        }
    }

    pub(crate) fn to_datum(&self) -> Datum {
        match self {
            Signature::All => vec![SIGNATURE | ALL].into(),
            Signature::Bits(bits) => [&[SIGNATURE], &bits[..]].concat().into(),
        }
    }

    /// The same signature in its shortest form.
    pub(crate) fn compress(self) -> Signature {
        match self {
            Signature::Bits(bits) if bits.iter().all(|b| *b == 0xff) => Signature::All,
            other => other,
        }
    }

    /// The bits in which two signatures of `width` bits differ.
    pub(crate) fn distance(&self, other: &Signature, width: usize) -> f32 {
        let bits = match (self, other) {
            (Signature::All, Signature::All) => 0,
            (Signature::All, Signature::Bits(b)) | (Signature::Bits(b), Signature::All) => {
                width as u32 - ones(b.iter().copied())
            }
            (Signature::Bits(a), Signature::Bits(b)) => ones(a.iter().zip(b).map(|(a, b)| a ^ b)),
        };
        bits as f32
    }

    /// Adds the bits of another one.
    pub(crate) fn join(&mut self, other: &Signature) {
        match (self, other) {
            (Signature::All, _) => {}
            (Signature::Bits(bits), Signature::All) => bits.fill(0xff),
            (Signature::Bits(bits), Signature::Bits(other)) => merge(bits, other),
        }
    }

    /// The signature with the bits of them all.
    pub(crate) fn union(length: usize, signatures: impl IntoIterator<Item = Signature>) -> Self {
        let mut bits = vec![0; length];
        for signature in signatures {
            match signature {
                Signature::All => return Signature::All,
                Signature::Bits(other) => merge(&mut bits, &other),
            }
        }
        Signature::Bits(bits)
    }
}

/// One of the two pages of a split.
pub(crate) struct Side<K> {
    pub key: K,
    pub members: Vec<usize>,
}

/// How a class of operators splits a page.
pub(crate) struct Splitter<W, G, J> {
    /// How bad it is to have two keys in the same page.
    pub waste: W,
    /// How much the first key grows to have the second.
    pub growth: G,
    /// Makes the first key have the second.
    pub join: J,
    /// How much it matters that both pages have as many keys.
    pub balance: f64,
}

impl<W, G, J> Splitter<W, G, J> {
    /// Splits the keys of a page, two at least.
    pub(crate) fn split<K: Clone>(&self, keys: &[K]) -> [Side<K>; 2]
    where
        W: Fn(&K, &K) -> f32,
        G: Fn(&K, &K) -> f32,
        J: Fn(&mut K, &K),
    {
        // The two worst together start the pages.
        let (mut seeds, mut worst) = ([0, 1], f32::NEG_INFINITY);
        for (i, a) in keys.iter().enumerate() {
            for (j, b) in keys.iter().enumerate().skip(i + 1) {
                let waste = (self.waste)(a, b);
                if waste > worst {
                    (seeds, worst) = ([i, j], waste);
                }
            }
        }
        let mut sides = seeds.map(|seed| Side { key: keys[seed].clone(), members: Vec::new() });
        // Those that fit one page much better than the other go last, when the pages are nearly made.
        let mut order: Vec<(f32, usize)> = keys
            .iter()
            .enumerate()
            .map(|(i, key)| {
                let [a, b] = seeds.map(|seed| (self.growth)(&keys[seed], key));
                ((a - b).abs(), i)
            })
            .collect();
        order.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        for (_, i) in order {
            let to = seeds.iter().position(|seed| *seed == i).unwrap_or_else(|| {
                let [a, b] = [0, 1].map(|n| f64::from((self.growth)(&sides[n].key, &keys[i])));
                let more = sides[0].members.len() as f64 - sides[1].members.len() as f64;
                usize::from(a >= b - more.powi(3) * self.balance)
            });
            let side = &mut sides[to];
            (self.join)(&mut side.key, &keys[i]);
            side.members.push(i);
        }
        sides
    }
}

/// A class of operators whose keys are all signatures: those of its functions that do not depend on what the bits are of.
pub(crate) struct Class {
    /// The option with the bytes of a signature.
    pub length: IntOption,
    /// How much it matters that both pages of a split have as many keys.
    pub balance: f64,
}

type Answer = SqlResult<Option<Datum>>;

impl Class {
    pub(crate) fn options(&self, c: &FnCall<'_>) -> Answer {
        let support = context::<OpclassOptions>(c)?;
        let mut options = support.set();
        options.made = Some(Rc::new(int_option(&options.given, &self.length)?));
        Ok(Some(PLACEHOLDER))
    }

    /// The bytes of a signature of the index.
    pub(crate) fn length<T>(&self, support: &Support<T>) -> usize {
        let given = support.options.as_ref().and_then(|o| o.downcast_ref::<i32>());
        given.copied().unwrap_or(self.length.default) as usize
    }

    /// Makes the key of a row, whose bits `sign` works out from its value and the bytes they take, or shortens that of a
    /// page.
    pub(crate) fn compress(
        &self,
        c: &FnCall<'_>,
        sign: impl FnOnce(&Datum, usize) -> SqlResult<Vec<u8>>,
    ) -> Answer {
        let support = context::<GistEntry>(c)?;
        let mut entry = support.set();
        let signature = if entry.leaf {
            Signature::Bits(sign(&entry.key, self.length(&support))?)
        } else {
            Signature::read(&entry.key)?.compress()
        };
        entry.key = signature.to_datum();
        Ok(Some(PLACEHOLDER))
    }

    pub(crate) fn union(&self, c: &FnCall<'_>) -> Answer {
        let support = context::<GistUnion>(c)?;
        let signatures =
            support.get().entries.iter().map(Signature::read).collect::<SqlResult<Vec<_>>>()?;
        Ok(Some(Signature::union(self.length(&support), signatures).to_datum()))
    }

    pub(crate) fn penalty(&self, c: &FnCall<'_>) -> Answer {
        let support = context::<GistPenalty>(c)?;
        let mut data = support.set();
        let (original, new) = (Signature::read(&data.original)?, Signature::read(&data.new)?);
        data.penalty = original.distance(&new, self.length(&support) * 8);
        Ok(Some(PLACEHOLDER))
    }

    pub(crate) fn pick_split(&self, c: &FnCall<'_>) -> Answer {
        let support = context::<GistSplit>(c)?;
        let width = self.length(&support) * 8;
        let mut data = support.set();
        let keys = data.entries.iter().map(Signature::read).collect::<SqlResult<Vec<_>>>()?;
        let distance = |a: &Signature, b: &Signature| a.distance(b, width);
        let splitter = Splitter {
            waste: distance,
            growth: distance,
            join: Signature::join,
            balance: self.balance,
        };
        let [left, right] = splitter.split(&keys);
        data.left_key = Some(left.key.to_datum());
        data.right_key = Some(right.key.to_datum());
        (data.left, data.right) = (left.members, right.members);
        Ok(Some(PLACEHOLDER))
    }
}

/// Whether two keys are the same one, when equal keys have equal bytes.
pub(crate) fn same(c: &FnCall<'_>) -> Answer {
    context::<GistSame>(c)?.set().same = c.arg_bytes(0)? == c.arg_bytes(1)?;
    Ok(Some(PLACEHOLDER))
}
