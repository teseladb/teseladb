//! The spans of an ordered index some conditions leave to read.

use teseladb_keys::rel::order::VALUE;
use teseladb_keys::rel::whole;
use teseladb_rel_core::array::Array;
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, Session, SqlResult};

use super::condition::{BTREE_EQUAL, element_layout};
use crate::key::KeyColumn;
use crate::kv::Span;

/// More spans than these are not made: the conditions left are looked at in each entry.
const MOST_SPANS: usize = 4096;

/// The spans to read, and the conditions they do not answer by themselves.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bounds {
    /// In order and apart from each other.
    pub spans: Vec<Span>,
    /// The conditions to look at in each entry, by their place in the list.
    pub rest: Vec<usize>,
}

fn encode(s: &mut Session, column: &KeyColumn, value: &Datum) -> SqlResult<Vec<u8>> {
    let mut out = Vec::new();
    column.encode(s, Some(value), &mut out)?;
    Ok(out)
}

/// The bytes a column has for each value of an equality; `None` when the condition is not one its bytes answer.
fn equal_to(s: &mut Session, column: &KeyColumn, key: &ScanKey) -> SqlResult<Option<Vec<Vec<u8>>>> {
    let Some(argument) = &key.argument else {
        return Ok((key.strategy == 0).then(|| vec![vec![column.null()]]));
    };
    if key.strategy != BTREE_EQUAL || !column.takes(key.subtype) {
        return Ok(None);
    }
    if !key.any_of {
        return Ok(Some(vec![encode(s, column, argument)?]));
    }
    let layout = element_layout(s, key.subtype)?;
    let array = Array::from_datum(argument, layout)?;
    let mut out = Vec::with_capacity(array.values.len());
    for value in array.values.iter().flatten() {
        out.push(encode(s, column, value)?);
    }
    out.sort();
    out.dedup();
    Ok(Some(out))
}

/// What a column leaves of the keys that start with a prefix.
struct Range {
    start: Vec<u8>,
    end: Vec<u8>,
    /// Whether a condition narrowed it.
    narrowed: bool,
}

impl Range {
    /// Narrows to one side of a value, in the order of the bytes, with the value or without it.
    fn narrow(&mut self, bytes: Vec<u8>, below: bool, with: bool) {
        let (first, after) = whole(bytes);
        if below {
            self.end = std::mem::take(&mut self.end).min(if with { after } else { first });
        } else {
            self.start = std::mem::take(&mut self.start).max(if with { first } else { after });
        }
        self.narrowed = true;
    }
}

fn range(
    s: &mut Session,
    column: &KeyColumn,
    keys: &[(usize, &ScanKey)],
    used: &mut Vec<usize>,
) -> SqlResult<Option<Range>> {
    let (start, end) = whole(vec![VALUE]);
    let mut range = Range { start, end, narrowed: false };
    for (at, key) in keys {
        let Some(argument) = &key.argument else {
            if key.strategy == 1 {
                range.narrowed = true;
                used.push(*at);
            }
            continue;
        };
        if key.any_of || !(1..=5).contains(&key.strategy) || !column.takes(key.subtype) {
            continue;
        }
        let bytes = encode(s, column, argument)?;
        match key.strategy {
            1 | 2 => range.narrow(bytes, !column.descending, key.strategy == 2),
            4 | 5 => range.narrow(bytes, column.descending, key.strategy == 4),
            _ => {
                range.narrow(bytes.clone(), true, true);
                range.narrow(bytes, false, true);
            }
        }
        used.push(*at);
    }
    Ok(range.narrowed.then_some(range))
}

/// The spans under a prefix that some conditions on the columns of an index leave.
pub fn bounds(
    s: &mut Session,
    prefix: Vec<u8>,
    columns: &[KeyColumn],
    keys: &[ScanKey],
) -> SqlResult<Bounds> {
    let mut used = Vec::new();
    let mut prefixes = vec![prefix];
    let mut last = None;
    for (number, column) in (1i16..).zip(columns).take_while(|(_, c)| c.ordered()) {
        let mine: Vec<_> = keys.iter().enumerate().filter(|(_, k)| k.column == number).collect();
        let mut equal = None;
        for (at, key) in &mine {
            let values = equal_to(s, column, key)?;
            if let Some(values) = values.filter(|v| v.len() * prefixes.len() <= MOST_SPANS) {
                used.push(*at);
                equal = Some(values);
                break;
            }
        }
        let Some(values) = equal else {
            last = range(s, column, &mine, &mut used)?;
            break;
        };
        prefixes = prefixes
            .iter()
            .flat_map(|p| values.iter().map(|v| [p.as_slice(), v].concat()))
            .collect();
    }
    let span = |prefix: Vec<u8>| match &last {
        None => Span::prefix(prefix),
        Some(range) => Span {
            start: [prefix.as_slice(), &range.start].concat(),
            end: [prefix.as_slice(), &range.end].concat(),
        },
    };
    let spans = prefixes.into_iter().map(span).filter(|s| !s.is_empty()).collect();
    let rest = (0..keys.len()).filter(|i| !used.contains(i)).collect();
    Ok(Bounds { spans, rest })
}
