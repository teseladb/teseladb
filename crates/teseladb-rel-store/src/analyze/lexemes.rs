//! Translated from tsearch/ts_typanalyze.c of the reference (see NOTICE): the words that come most in the documents of a
//! column.

use teseladb_rel_catalog::known::TEXT_EQUAL_OPERATOR;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;
use teseladb_rel_core::ids::pg_statistic as st;
use teseladb_rel_core::ids::pg_type::TEXTOID;
use teseladb_rel_core::{Datum, Session, SqlError, SqlResult};

use super::column::{Column, Slot, Stats, Values};
use super::elements::Elements;
use super::standard::all_distinct;

/// The bytes of the number of words, and of what is known of each one.
const NUMBER: usize = 4;
/// The bits of the length of a word, after the one that says whether it has places.
const LENGTH_BITS: u32 = 11;

/// The words of a `tsvector`: their number, four bytes for each one with its length and where it starts, and the texts.
fn words(value: &Datum) -> SqlResult<Vec<&[u8]>> {
    let bad = || SqlError::internal("a tsvector is cut short");
    let bytes = value.as_bytes()?;
    let (count, rest) = bytes.split_first_chunk::<NUMBER>().ok_or_else(bad)?;
    let count = u32::from_le_bytes(*count) as usize;
    let (entries, texts) = rest.split_at_checked(count.saturating_mul(NUMBER)).ok_or_else(bad)?;
    let word = |entry: &[u8; NUMBER]| {
        let entry = u32::from_le_bytes(*entry);
        let length = (entry >> 1 & ((1 << LENGTH_BITS) - 1)) as usize;
        let start = (entry >> (1 + LENGTH_BITS)) as usize;
        texts.get(start..start + length).ok_or_else(bad)
    };
    entries.as_chunks::<NUMBER>().0.iter().map(word).collect()
}

/// `compute_tsvector_stats`, when some document is not null.
pub fn compute(s: &mut Session, column: &Column, values: &Values<'_>) -> SqlResult<Stats> {
    let most = i64::from(column.target) * 10;
    let mut elements = Elements::new((most + 10) * 1000 / 7);
    let (mut present, mut width) = (0usize, 0.0);
    for (row, value) in values.values.iter().enumerate() {
        s.check()?;
        let Some(value) = value else { continue };
        present += 1;
        width += values.width(column, value);
        for word in words(value)? {
            // The shorter words go first.
            let mut key = (word.len() as u16).to_be_bytes().to_vec();
            key.extend_from_slice(word);
            elements.add(key, row, || Datum::bytes(word));
        }
    }
    let rows = values.values.len();
    let null_fraction = ((rows - present) as f64 / rows as f64) as f32;
    let common = elements.common(most as usize);
    let share = |rows: i64| (rows as f64 / present as f64) as f32;
    let mut numbers: Vec<f32> = common.found.iter().map(|(_, rows)| share(*rows)).collect();
    numbers.extend([common.limits.0, common.limits.1].map(share));
    let layout = s.type_info(TEXTOID)?.layout;
    let found = common.found.into_iter().map(|(word, _)| word).collect();
    Ok(Stats {
        null_fraction,
        width: column.mean_width(width, present),
        distinct: all_distinct(null_fraction),
        slots: vec![Slot {
            kind: st::STATISTIC_KIND_MCELEM as i16,
            operator: TEXT_EQUAL_OPERATOR,
            collation: DEFAULT_COLLATION_OID,
            numbers: Some(numbers),
            values: Some((TEXTOID, layout, found)),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_of_a_document_are_read() {
        let mut bytes = 2u32.to_le_bytes().to_vec();
        for (start, length) in [(0u32, 3u32), (3, 2)] {
            bytes.extend((1 | length << 1 | start << 12).to_le_bytes());
        }
        bytes.extend_from_slice(b"catrs");
        assert_eq!(words(&bytes.clone().into()).unwrap(), [&b"cat"[..], b"rs"]);
        assert!(words(&bytes[..10].to_vec().into()).is_err());
        assert!(words(&vec![255; 4].into()).is_err());
    }
}
