//! Translated from common/hashfn.c and access/hash/hashfunc.c of the reference (see NOTICE): the hash of the values, which
//! places the rows of a partition by hash and so gives the same numbers (029 FR-011).

use teseladb_rel_core::ids::pg_type;
use teseladb_rel_core::relation::ElementLayout;
use teseladb_rel_core::{Datum, FnTable, Oid, SqlError, SqlResult};

use crate::collation;
use crate::support::{Ret, f, get, ok};

const SEED: u32 = 0x9e37_79b9u32.wrapping_add(3_923_095);

struct State {
    a: u32,
    b: u32,
    c: u32,
}

impl State {
    fn new(length: u32, seed: u64) -> State {
        let start = SEED.wrapping_add(length);
        let mut state = State { a: start, b: start, c: start };
        if seed != 0 {
            state.a = state.a.wrapping_add((seed >> 32) as u32);
            state.b = state.b.wrapping_add(seed as u32);
            state.mix();
        }
        state
    }

    fn mix(&mut self) {
        let State { mut a, mut b, mut c } = *self;
        // a -= c; a ^= rot(c, 4); c += b; and so on around the three words.
        a = a.wrapping_sub(c) ^ c.rotate_left(4);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a) ^ a.rotate_left(6);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b) ^ b.rotate_left(8);
        b = b.wrapping_add(a);
        a = a.wrapping_sub(c) ^ c.rotate_left(16);
        c = c.wrapping_add(b);
        b = b.wrapping_sub(a) ^ a.rotate_left(19);
        a = a.wrapping_add(c);
        c = c.wrapping_sub(b) ^ b.rotate_left(4);
        b = b.wrapping_add(a);
        *self = State { a, b, c };
    }

    fn finish(mut self) -> (u32, u32) {
        let step = |x: u32, y: u32, k: u32| (x ^ y).wrapping_sub(y.rotate_left(k));
        self.c = step(self.c, self.b, 14);
        self.a = step(self.a, self.c, 11);
        self.b = step(self.b, self.a, 25);
        self.c = step(self.c, self.b, 16);
        self.a = step(self.a, self.c, 4);
        self.b = step(self.b, self.a, 14);
        self.c = step(self.c, self.b, 24);
        (self.b, self.c)
    }

    fn add(&mut self, block: &[u8; 12]) {
        let word =
            |i: usize| u32::from_le_bytes([block[i], block[i + 1], block[i + 2], block[i + 3]]);
        self.a = self.a.wrapping_add(word(0));
        self.b = self.b.wrapping_add(word(4));
        self.c = self.c.wrapping_add(word(8));
    }
}

fn hash_words(bytes: &[u8], seed: u64) -> (u32, u32) {
    let mut state = State::new(bytes.len() as u32, seed);
    let (blocks, rest) = bytes.as_chunks::<12>();
    for block in blocks {
        state.add(block);
        state.mix();
    }
    // The lowest byte of the last word is kept for the length, so the bytes from the ninth go one place up.
    let mut last = [0; 12];
    for (i, byte) in rest.iter().enumerate() {
        last[if i < 8 { i } else { i + 1 }] = *byte;
    }
    state.add(&last);
    state.finish()
}

/// The hash of some bytes, `hash_any`.
pub fn hash_bytes(bytes: &[u8]) -> u32 {
    hash_words(bytes, 0).1
}

/// The hash of some bytes with a seed, `hash_any_extended`.
pub fn hash_bytes_extended(bytes: &[u8], seed: u64) -> u64 {
    let (b, c) = hash_words(bytes, seed);
    (u64::from(b) << 32) | u64::from(c)
}

/// The hash of a number of four bytes.
pub fn hash_u32(value: u32) -> u32 {
    let mut state = State::new(4, 0);
    state.a = state.a.wrapping_add(value);
    state.finish().1
}

/// The same with a seed.
pub fn hash_u32_extended(value: u32, seed: u64) -> u64 {
    let mut state = State::new(4, seed);
    state.a = state.a.wrapping_add(value);
    let (b, c) = state.finish();
    (u64::from(b) << 32) | u64::from(c)
}

/// The two halves of a number of eight bytes as one, so that it hashes as the same number of four.
pub fn fold_i64(value: i64) -> u32 {
    let high = (value >> 32) as u32;
    value as u32 ^ if value >= 0 { high } else { !high }
}

/// The bytes a float hashes: zeros and values that are not a number have one form each. `None` is zero.
pub fn float_bytes(value: f64) -> Option<[u8; 8]> {
    if value == 0.0 {
        return None;
    }
    let bits = if value.is_nan() { 0x7ff8_0000_0000_0000 } else { value.to_bits() };
    Some(bits.to_le_bytes())
}

fn float(value: f64) -> i32 {
    float_bytes(value).map_or(0, |b| hash_bytes(&b) as i32)
}

fn float_extended(value: f64, seed: u64) -> i64 {
    float_bytes(value).map_or(seed, |b| hash_bytes_extended(&b, seed)) as i64
}

fn oid_vector_bytes(value: &Datum) -> SqlResult<Vec<u8>> {
    Ok(crate::vector::values(value, pg_type::OIDOID)?
        .iter()
        .flat_map(|v: &Oid| v.0.to_le_bytes())
        .collect())
}

macro_rules! pair {
    ($type:ty, $name:literal, $extended:literal, |$v:ident| $bits:expr) => {
        [
            ($name, f!(|$v: $type| hash_u32($bits) as i32)),
            ($extended, f!(|$v: $type, seed: u64| hash_u32_extended($bits, seed) as i64)),
        ]
    };
}
macro_rules! pair_bytes {
    ($type:ty, $name:literal, $extended:literal, |$v:ident| $bytes:expr) => {
        [
            ($name, f!(|$v: $type| hash_bytes($bytes.as_ref()) as i32)),
            (
                $extended,
                f!(|$v: $type, seed: u64| hash_bytes_extended($bytes.as_ref(), seed) as i64),
            ),
        ]
    };
}

fn text(s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>) -> Ret {
    let key: &[u8] = get(c.args, 0)?;
    let key = collation::hash_key(s, c.collation, key)?;
    ok(hash_bytes(&key) as i32)
}

fn text_extended(s: &mut teseladb_rel_core::Session, c: &mut teseladb_rel_core::FnCall<'_>) -> Ret {
    let key: &[u8] = get(c.args, 0)?;
    let key = collation::hash_key(s, c.collation, key)?;
    ok(hash_bytes_extended(&key, get(c.args, 1)?) as i64)
}

pub(crate) fn register(table: &mut FnTable) {
    table.add(&pair!(u8, "hashchar", "hashcharextended", |v| v as i8 as u32));
    table.add(&pair!(i16, "hashint2", "hashint2extended", |v| v as u32));
    table.add(&pair!(i32, "hashint4", "hashint4extended", |v| v as u32));
    table.add(&pair!(i64, "hashint8", "hashint8extended", |v| fold_i64(v)));
    table.add(&pair!(i64, "hashoid8", "hashoid8extended", |v| fold_i64(v)));
    table.add(&pair!(i64, "hashxid8", "hashxid8extended", |v| fold_i64(v)));
    table.add(&pair!(i64, "pg_lsn_hash", "pg_lsn_hash_extended", |v| fold_i64(v)));
    table.add(&pair!(u32, "hashoid", "hashoidextended", |v| v));
    table.add(&pair!(u32, "hashenum", "hashenumextended", |v| v));
    table.add(&pair!(u32, "hashxid", "hashxidextended", |v| v));
    table.add(&pair!(u32, "hashcid", "hashcidextended", |v| v));
    table.add(&pair!(bool, "hashbool", "hashboolextended", |v| u32::from(v)));
    table.add(&pair_bytes!(&[u8], "hashname", "hashnameextended", |v| v));
    table.add(&pair_bytes!(&[u8], "hashvarlena", "hashvarlenaextended", |v| v));
    table.add(&pair_bytes!(&[u8], "hashbytea", "hashbyteaextended", |v| v));
    table.add(&pair_bytes!(&[u8], "hashtid", "hashtidextended", |v| v));
    table.add(&pair_bytes!(&Datum, "hashoidvector", "hashoidvectorextended", |v| {
        oid_vector_bytes(v)?
    }));
    table.add(&[
        ("hashfloat4", f!(|v: f32| float(f64::from(v)))),
        ("hashfloat4extended", f!(|v: f32, seed: u64| float_extended(f64::from(v), seed))),
        ("hashfloat8", f!(|v: f64| float(v))),
        ("hashfloat8extended", f!(|v: f64, seed: u64| float_extended(v, seed))),
        ("hashtext", text),
        ("hashtextextended", text_extended),
    ]);
}

/// The layout of an element type of the initial catalogs.
pub(crate) fn layout(element: Oid) -> SqlResult<ElementLayout> {
    ElementLayout::builtin(element)
        .ok_or_else(|| SqlError::internal(format!("the type {element} has no known layout")))
}
