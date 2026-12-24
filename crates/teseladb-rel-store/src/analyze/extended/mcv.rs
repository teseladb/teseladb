//! Translated from statistics/mcv.c of the reference (see NOTICE): the values that come most in some columns together.

use teseladb_rel_core::extended_stats::mcv::{BASIC, LENGTH, MAGIC, McvItem, McvList};
use teseladb_rel_core::relation::{ElementLayout, Storage};
use teseladb_rel_core::{Datum, HashMap, Oid, Session, SqlResult};

use super::data::{Data, Dimension};
use crate::analyze::order::{NULL, quick};

/// `get_mincount_for_mcv_list`: with fewer rows than these, a group says nothing of the whole table.
fn least_rows(rows: f64, total: f64) -> f64 {
    let below = total - rows + 0.04 * rows * (total - 1.0);
    if below == 0.0 { 0.0 } else { rows * (total - rows) / below }
}

/// The bytes a value takes when it is read in the reference.
fn aligned(length: usize) -> i32 {
    length.next_multiple_of(8) as i32
}

fn is_by_value(layout: ElementLayout) -> bool {
    !matches!(layout.storage, Storage::Bytes | Storage::Name)
}

/// `statext_mcv_build`; `None` when nothing comes enough.
pub fn build(data: &Data, total: f64, target: usize) -> Option<McvList> {
    let all: Vec<usize> = (0..data.dimensions.len()).collect();
    let mut rows: Vec<_> = data.narrow(&all).map(|row| (data.place(&all, row), row)).collect();
    rows.sort_unstable();
    let mut groups: Vec<(usize, usize)> =
        rows.chunk_by(|a, b| a.0 == b.0).map(|group| (group.len(), group[0].1)).collect();
    quick(&mut groups, &|a, b| b.0.cmp(&a.0));
    let least = least_rows(data.rows as f64, total);
    let kept = groups.iter().take(target).take_while(|group| group.0 as f64 >= least).count();
    if kept == 0 {
        return None;
    }
    let share = |count: usize| count as f64 / data.rows as f64;
    let frequencies: Vec<HashMap<u32, usize>> = data
        .dimensions
        .iter()
        .map(|d| {
            let mut counts = HashMap::default();
            for (count, row) in &groups {
                *counts.entry(d.places[*row]).or_default() += count;
            }
            counts
        })
        .collect();
    let item = |(count, row): &(usize, usize)| McvItem {
        values: data.dimensions.iter().map(|d| d.values[*row].clone()).collect(),
        frequency: share(*count),
        base_frequency: data
            .dimensions
            .iter()
            .zip(&frequencies)
            .fold(1.0, |base, (d, counts)| base * share(counts[&d.places[*row]])),
    };
    let items = groups[..kept].iter().map(item).collect();
    Some(McvList { types: data.dimensions.iter().map(|d| d.type_oid).collect(), items })
}

/// `statext_mcv_serialize`. The collations order the values.
pub fn to_datum(list: &McvList, s: &mut Session, collations: &[Oid]) -> SqlResult<Datum> {
    let mut dimensions = Vec::with_capacity(list.types.len());
    for (i, (type_oid, collation)) in list.types.iter().zip(collations).enumerate() {
        let values = list.items.iter().map(|item| item.values[i].clone()).collect();
        dimensions.push(Dimension::new(s, 0, (*type_oid, *collation), values)?);
    }
    let mut out = Vec::new();
    for number in [MAGIC, BASIC, list.items.len() as u32] {
        out.extend(number.to_le_bytes());
    }
    out.extend((list.types.len() as i16).to_le_bytes());
    list.types.iter().for_each(|t| out.extend(t.0.to_le_bytes()));
    let mut texts = Vec::new();
    for dimension in &dimensions {
        let (known, bytes) = dimension_bytes(dimension)?;
        out.extend(known);
        texts.extend(bytes);
    }
    out.extend(texts);
    for (row, item) in list.items.iter().enumerate() {
        out.extend(item.values.iter().map(|v| u8::from(v.is_none())));
        out.extend(item.frequency.to_le_bytes());
        out.extend(item.base_frequency.to_le_bytes());
        for dimension in &dimensions {
            let place = Some(dimension.places[row]).filter(|place| *place != NULL);
            out.extend((place.unwrap_or(0) as u16).to_le_bytes());
        }
    }
    Ok(out.into())
}

/// What is known of the different values of a dimension, and those values in their order.
fn dimension_bytes(dimension: &Dimension) -> SqlResult<(Vec<u8>, Vec<u8>)> {
    let layout = dimension.layout;
    let mut different: Vec<(u32, &Datum)> = dimension
        .places
        .iter()
        .zip(&dimension.values)
        .filter_map(|(place, value)| Some((*place, value.as_ref()?)))
        .collect();
    different.sort_by_key(|(place, _)| *place);
    different.dedup_by_key(|(place, _)| *place);
    let mut bytes = Vec::new();
    let mut when_read = 0;
    for (_, value) in &different {
        let tail: &[u8] = if layout.length == -2 { &[0] } else { &[] };
        if layout.length > 0 {
            ElementLayout { align: 1, ..layout }.write(value, &mut bytes)?;
            let length = usize::from(layout.length.unsigned_abs());
            when_read += if is_by_value(layout) { 0 } else { aligned(length) };
        } else {
            let value = value.as_bytes()?;
            let length = value.len() + tail.len();
            bytes.extend((length as u32).to_le_bytes());
            bytes.extend([value, tail].concat());
            when_read += aligned(if tail.is_empty() { length + LENGTH } else { length });
        }
    }
    let by_value = u8::from(is_by_value(layout));
    let numbers = [different.len() as i32, bytes.len() as i32, when_read, layout.length.into()];
    let mut known: Vec<u8> = numbers.into_iter().flat_map(i32::to_le_bytes).collect();
    known.extend([by_value, 0, 0, 0]);
    Ok((known, bytes))
}
