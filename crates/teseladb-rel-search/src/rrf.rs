//! `tesela_rrf`: one score from the places a row has in several lists (reciprocal rank fusion).

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::pg_type::INT8OID;
use teseladb_rel_core::{Datum, FnCall, Session, SqlResult};

use crate::wrong;

/// How much the first places weigh over the next ones, as in 026.
const RANK_CONSTANT: f64 = 60.0;

/// `tesela_rrf(VARIADIC ranks)`: a list where the row is not there gives a null and adds nothing.
pub fn rrf(s: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    let layout = s.type_info(INT8OID)?.layout;
    let mut score = 0.0;
    for rank in Array::from_datum(c.arg(0)?, layout)?.values.iter().flatten() {
        let rank = rank.as_i64()?;
        if rank < 1 {
            return Err(wrong("the places of a list start at 1"));
        }
        score += 1.0 / (RANK_CONSTANT + rank as f64);
    }
    Ok(Some(score.into()))
}
