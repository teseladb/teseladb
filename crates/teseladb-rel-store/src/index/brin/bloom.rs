//! Translated from access/brin/brin_bloom.c of the reference (see NOTICE): a Bloom filter of the hashes of the values.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type::PG_BRIN_BLOOM_SUMMARYOID;
use teseladb_rel_core::index_support::{
    BrinAdd, BrinClass, BrinConsistent, BrinOpcInfo, Extra, OpclassOptions, PLACEHOLDER, context,
};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_types::hash::hash_u32_extended;

use super::{MOST_ROWS_PER_PAGE, lacks, unknown};
use crate::index::options::{self, Number};
use crate::key::corrupted;

type Result = SqlResult<Option<Datum>>;

/// The function the class adds, which hashes a value.
const HASH: usize = 11;
/// The strategy of `=`.
const EQUAL: u16 = 1;

/// `BLOOM_MIN_NDISTINCT_PER_RANGE`.
const LEAST_VALUES: f64 = 16.0;
/// `BloomMaxFilterSize`: what fits in a page of the reference.
const LARGEST: usize = 8144;
const SEEDS: [u64; 2] = [0x71d9_24af, 0xba48_b314];

const N_DISTINCT: Number = Number {
    name: "n_distinct_per_range",
    default: -0.1,
    least: -1.0,
    most: i32::MAX as f64,
    whole: false,
};
const FALSE_POSITIVES: Number =
    Number { name: "false_positive_rate", default: 0.01, least: 0.0001, most: 0.25, whole: false };

/// The bytes before those of the bits: the flags, the number of hashes, one for the alignment, the number of bits and
/// that of those that are set.
const HEADER: usize = 12;

struct Filter {
    hashes: u8,
    bits: u32,
    set: u32,
    data: Vec<u8>,
}

impl Filter {
    /// `bloom_init`, with `bloom_filter_size`.
    fn new(values: i32, rate: f64) -> SqlResult<Filter> {
        let (values, two) = (f64::from(values), std::f64::consts::LN_2);
        let bits = (-(values * rate.ln()) / two.powi(2)).ceil();
        let bytes = (bits as usize).div_ceil(8);
        if bytes > LARGEST {
            return Err(SqlError::internal(format!(
                "the bloom filter is too large ({bytes} > {LARGEST})"
            )));
        }
        let bits = bytes as u32 * 8;
        let hashes = (two * f64::from(bits) / values).round() as u8;
        Ok(Filter { hashes, bits, set: 0, data: vec![0; bytes] })
    }

    fn read(value: Option<&Datum>) -> SqlResult<Filter> {
        let bad = || corrupted("a summary of an index");
        let bytes = value.ok_or_else(bad)?.as_bytes()?;
        let (header, data) = bytes.split_first_chunk::<HEADER>().ok_or_else(bad)?;
        let word = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        let filter = Filter { hashes: header[2], bits: word(4), set: word(8), data: data.to_vec() };
        if filter.bits == 0 || filter.bits as usize != filter.data.len() * 8 {
            return Err(bad());
        }
        Ok(filter)
    }

    fn write(&self) -> Datum {
        let mut out = Vec::with_capacity(HEADER + self.data.len());
        out.extend([0, 0, self.hashes, 0]);
        out.extend(self.bits.to_le_bytes());
        out.extend(self.set.to_le_bytes());
        out.extend_from_slice(&self.data);
        Datum::bytes(out)
    }

    /// The byte and the bit in it of each of the hashes of a value.
    fn places(&self, value: u32) -> impl Iterator<Item = (usize, u8)> + use<> {
        let bits = u64::from(self.bits);
        let [a, b] = SEEDS.map(|seed| hash_u32_extended(value, seed) % bits);
        (0..u64::from(self.hashes)).map(move |i| {
            let bit = (a + i * b) % bits;
            ((bit / 8) as usize, 1 << (bit % 8))
        })
    }

    /// Whether the value was not there.
    fn add(&mut self, value: u32) -> bool {
        let before = self.set;
        for (byte, bit) in self.places(value) {
            if self.data[byte] & bit == 0 {
                self.data[byte] |= bit;
                self.set += 1;
            }
        }
        self.set != before
    }

    fn contains(&self, value: u32) -> bool {
        self.places(value).all(|(byte, bit)| self.data[byte] & bit != 0)
    }
}

/// `brin_bloom_get_ndistinct`, and the rate.
fn wanted(options: &Extra, pages: u32) -> (i32, f64) {
    let given = options.as_ref().and_then(|o| o.downcast_ref::<[f64; 2]>()).copied();
    let [values, rate] = given.unwrap_or([N_DISTINCT.default, FALSE_POSITIVES.default]);
    let rows = f64::from(MOST_ROWS_PER_PAGE) * f64::from(pages);
    let values = if values < 0.0 { -values * rows } else { values };
    (values.max(LEAST_VALUES).min(rows) as i32, rate)
}

fn hash(
    s: &mut Session,
    class: &BrinClass,
    (collation, attribute): (Oid, i16),
    value: &Datum,
) -> SqlResult<u32> {
    let function = class.function(HASH).ok_or_else(|| lacks(HASH, attribute))?;
    let hash = s.call(function, collation, &[Some(value.clone())])?;
    Ok(hash.map_or(Ok(0), |h| h.as_i32())? as u32)
}

fn info(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinOpcInfo>(c)?;
    *call.set() = BrinOpcInfo { stored: vec![PG_BRIN_BLOOM_SUMMARYOID], regular_nulls: true };
    Ok(None)
}

fn add_value(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinAdd>(c)?;
    let class = call.get().class.clone();
    let place = (c.collation, call.get().column.attribute);
    let value = hash(s, &class, place, c.arg(2)?)?;
    let mut call_data = call.set();
    let first = call_data.column.all_nulls;
    let mut filter = if first {
        let (values, rate) = wanted(&call.options, class.pages_per_range);
        Filter::new(values, rate)?
    } else {
        Filter::read(call_data.column.values.first().and_then(Option::as_ref))?
    };
    let changed = filter.add(value) || first;
    if changed {
        call_data.column.values = vec![Some(filter.write())];
        call_data.column.all_nulls = false;
    }
    Ok(Some(changed.into()))
}

fn union(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinAdd>(c)?;
    let mut call = call.set();
    let mut a = Filter::read(call.column.values.first().and_then(Option::as_ref))?;
    let b = Filter::read(call.other.values.first().and_then(Option::as_ref))?;
    a.data.iter_mut().zip(&b.data).for_each(|(a, b)| *a |= b);
    a.set = a.data.iter().map(|b| b.count_ones()).sum();
    call.column.values = vec![Some(a.write())];
    Ok(None)
}

fn consistent(s: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<BrinConsistent>(c)?;
    let (class, keys) = (call.get().class.clone(), call.get().keys.clone());
    let place = (c.collation, call.get().column.attribute);
    let filter = Filter::read(call.get().column.values.first().and_then(Option::as_ref))?;
    for key in keys.iter() {
        let Some(value) = &key.argument else { continue };
        if key.strategy != EQUAL {
            return Err(unknown(key.strategy));
        }
        if !filter.contains(hash(s, &class, place, value)?) {
            return Ok(Some(false.into()));
        }
    }
    Ok(Some(true.into()))
}

fn read_options(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let call = context::<OpclassOptions>(c)?;
    let made = options::read(&call.get().given, [N_DISTINCT, FALSE_POSITIVES])?;
    call.set().made = Some(Rc::new(made));
    Ok(Some(PLACEHOLDER))
}

/// The error of the input of a summary, which nobody writes.
pub(super) fn no_input(type_name: &str) -> SqlError {
    let message = format!("cannot accept a value of type {type_name}");
    SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
}

fn input(_: &mut Session, _: &mut FnCall<'_>) -> Result {
    Err(no_input("pg_brin_bloom_summary"))
}

fn output(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    let Filter { hashes, bits, set, .. } = Filter::read(Some(c.arg(0)?))?;
    let text = format!("{{mode: hashed  nhashes: {hashes}  nbits: {bits}  nbits_set: {set}}}");
    Ok(Some(Datum::text(text)))
}

/// A summary goes out as its bytes.
pub(super) fn send(_: &mut Session, c: &mut FnCall<'_>) -> Result {
    Ok(Some(c.arg(0)?.clone()))
}

/// Registers the functions.
pub fn register(table: &mut FnTable) {
    table.add(&[
        ("brin_bloom_opcinfo", info),
        ("brin_bloom_add_value", add_value),
        ("brin_bloom_consistent", consistent),
        ("brin_bloom_union", union),
        ("brin_bloom_options", read_options),
        ("brin_bloom_summary_in", input),
        ("brin_bloom_summary_out", output),
        ("brin_bloom_summary_recv", input),
        ("brin_bloom_summary_send", send),
    ]);
}
