//! `ts_stat`: how many times each lexeme is in the vectors of a query. Translated from utils/adt/tsvector_op.c of the
//! reference (see NOTICE).

use std::collections::BTreeMap;

use teseladb_rel_core::ids::pg_type::{INT4OID, TEXTOID, TSVECTOROID};
use teseladb_rel_core::row::{Attribute, TupleDesc};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Row, Session, SqlError, SqlResult, states};

use super::Vector;
use crate::composite::row::anonymous;
use crate::fts::rows::each_batch;
use crate::support::next_of;
use crate::support::typcache::binary_coercible;
use teseladb_rel_core::ids::pg_collation::DEFAULT_COLLATION_OID;

/// The weights that a text names; what is not one does not count.
fn weights(text: &str) -> u8 {
    text.bytes().fold(0, |set, b| {
        set | match b {
            b'A' | b'a' => 1 << 3,
            b'B' | b'b' => 1 << 2,
            b'C' | b'c' => 1 << 1,
            b'D' | b'd' => 1,
            _ => 0,
        }
    })
}

/// For each lexeme, in how many vectors it is and how many times. They are given from the last one to the first.
type Counts = BTreeMap<Vec<u8>, (i32, i32)>;

fn count(vector: &Vector<'_>, weights: u8, counts: &mut Counts) {
    for lexeme in vector.iter() {
        let times = match (lexeme.has_places(), weights) {
            (true, 0) => lexeme.places().len(),
            (true, _) => lexeme.places().filter(|p| p.bit() & weights != 0).count(),
            (false, 0) => 1,
            (false, _) => 0,
        };
        if times == 0 {
            continue;
        }
        if let Some((vectors, all)) = counts.get_mut(lexeme.word) {
            *vectors += 1;
            *all += times as i32;
        } else {
            counts.insert(lexeme.word.to_vec(), (1, times as i32));
        }
    }
}

fn stat(s: &mut Session, call: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    next_of(call, |call| {
        let weights = if call.args.len() > 1 { weights(call.arg_str(1)?) } else { 0 };
        let mut counts = Counts::new();
        let mut checked = false;
        each_batch(s, call.arg_str(0)?, &mut |s, result| {
            let right = match &result.desc.attributes[..] {
                _ if checked => true,
                [one] => binary_coercible(s, one.type_oid, TSVECTOROID)?,
                _ => false,
            };
            if !right {
                let message = "ts_stat query must return one tsvector column";
                return Err(SqlError::new(states::INVALID_PARAMETER_VALUE, message));
            }
            checked = true;
            for value in result.rows.iter().filter_map(|row| row.0.first()?.as_ref()) {
                count(&Vector::new(value)?, weights, &mut counts);
            }
            Ok(true)
        })?;
        let number = |name| Attribute::new(name, INT4OID, -1, Oid::INVALID);
        let word = Attribute::new("word", TEXTOID, -1, DEFAULT_COLLATION_OID);
        let desc = TupleDesc::new(vec![word, number("ndoc"), number("nentry")]);
        let mut rows = Vec::with_capacity(counts.len());
        for (word, (vectors, times)) in counts.into_iter().rev() {
            let row = vec![Some(Datum::bytes(word)), Some(vectors.into()), Some(times.into())];
            rows.push(anonymous(s, &desc, Row(row)).map(Some));
        }
        Ok(rows.into_iter())
    })
}

/// The functions of this module.
pub fn register(table: &mut FnTable) {
    table.add(&[("ts_stat1", stat), ("ts_stat2", stat)]);
}
