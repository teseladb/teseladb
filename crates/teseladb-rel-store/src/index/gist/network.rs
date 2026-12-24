//! Translated from utils/adt/network_gist.c of the reference (see NOTICE): the class of operators of the network
//! addresses. A key has the bits that everything below it shares and the shortest of their masks.

use teseladb_rel_core::index_support::{
    GistConsistent, GistEntry, GistPenalty, GistSame, GistSplit, GistUnion, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlResult};
use teseladb_rel_types::inet::Inet;
use teseladb_rel_types::support::Arg;

use crate::index::network::{meets, order, strategy as by};
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// `GistInetKey`. That of a row has all its bits in common.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    /// Whether it has addresses of the two versions, and then nothing else is known.
    mixed: bool,
    /// The address, whose bits are those of the shortest mask.
    network: Inet,
    /// How many bits are the same in all of them.
    common: u8,
}

const MIXED: u8 = 0;
const V4: u8 = 4;
const V6: u8 = 6;

impl Key {
    fn read(value: &Datum) -> SqlResult<Key> {
        let read = |bytes: &[u8]| {
            let [version @ (MIXED | V4 | V6), bits, common, rest @ ..] = bytes else {
                return None;
            };
            let mut network = match *version {
                V6 => Inet::v6(rest.try_into().ok()?),
                _ => Inet::v4(rest.try_into().ok()?),
            };
            let most = network.max_bits();
            network.bits = *bits;
            (*bits <= most && *common <= most).then_some(Key {
                mixed: *version == MIXED,
                network,
                common: *common,
            })
        };
        read(value.as_bytes()?).ok_or_else(|| corrupted("a tree of an index"))
    }

    fn datum(&self) -> Datum {
        Datum::bytes(
            [&[self.family(), self.network.bits, self.common], self.network.bytes()].concat(),
        )
    }

    /// The version, 0 for a key with both.
    fn family(&self) -> u8 {
        match (self.mixed, self.network.is_v6) {
            (true, _) => MIXED,
            (_, true) => V6,
            _ => V4,
        }
    }

    /// `build_inet_union_key` with `calc_inet_union_params`: the key of all of them.
    fn of(keys: &[Key]) -> Option<Key> {
        let first = keys.first()?;
        let mixed = first.mixed || keys.iter().any(|k| k.family() != first.family());
        if mixed {
            let network = Inet { bits: 0, ..Inet::v4([0; 4]) };
            return Some(Key { mixed, network, common: 0 });
        }
        let bits = keys.iter().map(|k| k.network.bits).min()?;
        let common = keys.iter().fold(first.common, |common, k| {
            k.network.common_bits(&first.network, common.min(k.common))
        });
        let network = Inet { bits: common, ..first.network }.network();
        Some(Key { mixed, network: Inet { bits, ..network }, common })
    }
}

fn consistent(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistConsistent>(c)?;
    let mut call = call.set();
    call.recheck = false;
    let (key, leaf) = (Key::read(&call.key)?, call.leaf);
    let (query, strategy) = (Inet::read(c.arg(1)?)?, c.arg(2)?.as_i16()? as u16);
    Ok(Some(met(&key, leaf, &query, strategy)?.into()))
}

fn met(key: &Key, leaf: bool, query: &Inet, strategy: u16) -> SqlResult<bool> {
    if key.mixed {
        return Ok(true);
    }
    let within =
        matches!(strategy, by::OVERLAP | by::SUB | by::SUB_EQUAL | by::SUPER | by::SUPER_EQUAL);
    if key.network.is_v6 != query.is_v6 {
        return if within {
            Ok(false)
        } else {
            meets(strategy, key.network.is_v6.cmp(&query.is_v6))
        };
    }
    let bits = key.network.bits;
    let too_far = match strategy {
        by::SUB => leaf && bits <= query.bits,
        by::SUB_EQUAL => leaf && bits < query.bits,
        by::SUPER_EQUAL | by::EQUAL => bits > query.bits,
        by::SUPER => bits >= query.bits,
        _ => false,
    };
    if too_far {
        return Ok(false);
    }
    let shared = order(&key.network, query, key.common.min(bits).min(query.bits));
    if within {
        return Ok(shared.is_eq());
    }
    if shared.is_ne() {
        return meets(strategy, shared);
    }
    if !leaf {
        return Ok(true);
    }
    let masks = bits.cmp(&query.bits);
    meets(strategy, masks.then_with(|| key.network.address.cmp(&query.address)))
}

fn read_all(keys: &[Datum]) -> SqlResult<Vec<Key>> {
    keys.iter().map(Key::read).collect()
}

fn union(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let keys = read_all(&context::<GistUnion>(c)?.get().entries)?;
    Ok(Key::of(&keys).map(|k| k.datum()))
}

fn compress(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistEntry>(c)?;
    let mut call = call.set();
    if call.leaf {
        let network = Inet::read(&call.key)?;
        call.key = Key { mixed: false, network, common: network.max_bits() }.datum();
    }
    Ok(None)
}

fn fetch(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistEntry>(c)?;
    let mut call = call.set();
    call.key = Key::read(&call.key)?.network.into();
    Ok(None)
}

fn penalty(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistPenalty>(c)?;
    let mut call = call.set();
    let (original, new) = (Key::read(&call.original)?, Key::read(&call.new)?);
    call.penalty = if original.family() != new.family() {
        4.0
    } else if original.network.bits > new.network.bits {
        3.0
    } else {
        match new.network.common_bits(&original.network, original.common.min(new.common)) {
            0 => 2.0,
            common => 1.0 / f32::from(common),
        }
    };
    Ok(None)
}

/// The places of the keys of each side: by version, or by the first bit that is not the same in all of them.
fn sides(keys: &[Key], all: &Key) -> (Vec<usize>, Vec<usize>) {
    let places = 0..keys.len();
    let last = keys.iter().map(Key::family).max();
    if keys.iter().any(|k| Some(k.family()) != last) {
        return places.partition(|i| Some(keys[*i].family()) != last);
    }
    let address = |i: usize| keys[i].network.address;
    for bit in usize::from(all.common)..usize::from(all.network.max_bits()) {
        let mask = 0x80 >> (bit % 8);
        let (left, right): (Vec<_>, Vec<_>) =
            places.clone().partition(|i| address(*i)[bit / 8] & mask == 0);
        if !left.is_empty() && !right.is_empty() {
            return (left, right);
        }
    }
    places.partition(|i| *i < keys.len() / 2)
}

fn pick_split(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<GistSplit>(c)?;
    let mut call = call.set();
    let keys = read_all(&call.entries)?;
    let all = Key::of(&keys).ok_or_else(|| corrupted("a tree of an index"))?;
    let (left, right) = sides(&keys, &all);
    let around = |places: &[usize]| {
        let of: Vec<Key> = places.iter().map(|i| keys[*i]).collect();
        Key::of(&of).map(|k| k.datum())
    };
    (call.left_key, call.right_key) = (around(&left), around(&right));
    (call.left, call.right) = (left, right);
    Ok(None)
}

fn same(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let same = Key::read(c.arg(0)?)? == Key::read(c.arg(1)?)?;
    context::<GistSame>(c)?.set().same = same;
    Ok(None)
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("inet_gist_consistent", consistent),
        ("inet_gist_union", union),
        ("inet_gist_compress", compress),
        ("inet_gist_fetch", fetch),
        ("inet_gist_penalty", penalty),
        ("inet_gist_picksplit", pick_split),
        ("inet_gist_same", same),
    ]);
}
