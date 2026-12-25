//! Translated from src/backend/access/common/attmap.c and tupconvert.c of the reference (see NOTICE): the rows of a type
//! given as the rows of another, column by column in their order.

use teseladb_rel_core::{Attribute, Row, Session, SqlError, SqlResult, TupleDesc, states};

use crate::types::format_type_with;

/// For each column expected, the place of the one that gives it; `None` for a dropped one, which is null. The error has
/// this message when the columns are not the ones expected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByPosition(Vec<Option<usize>>);

impl ByPosition {
    /// Matches the columns.
    pub fn new(
        s: &mut Session,
        given: &TupleDesc,
        expected: &TupleDesc,
        message: &str,
    ) -> SqlResult<ByPosition> {
        let mismatch = |detail| {
            Err(SqlError::new(states::DATATYPE_MISMATCH, message.to_owned()).detail(detail))
        };
        let mut inputs = given.attributes.iter().enumerate().filter(|(_, a)| !a.dropped);
        let (mut found, mut wanted) = (0, 0);
        let mut map = Vec::with_capacity(expected.len());
        for out in &expected.attributes {
            if out.dropped {
                map.push(None);
                continue;
            }
            wanted += 1;
            let Some((place, input)) = inputs.next() else {
                map.push(None);
                continue;
            };
            found += 1;
            let same_mod = out.type_mod == input.type_mod || out.type_mod < 0;
            if out.type_oid != input.type_oid || !same_mod {
                let returned = format_type_with(s, input.type_oid, input.type_mod)?;
                let needed = format_type_with(s, out.type_oid, out.type_mod)?;
                return mismatch(format!(
                    "Returned type {returned} does not match expected type {needed} in column \"{}\" (position {wanted}).",
                    out.name
                ));
            }
            map.push(Some(place));
        }
        found += inputs.count();
        if found != wanted {
            return mismatch(format!(
                "Number of returned columns ({found}) does not match expected column count ({wanted})."
            ));
        }
        Ok(ByPosition(map))
    }

    /// Whether the rows of these columns have to be made again to be of the others (`check_attrmap_match`).
    pub fn changes(&self, given: &TupleDesc, expected: &TupleDesc) -> bool {
        let layout = |a: &Attribute| a.kept.map(|k| (k.length, k.align));
        let stays = |(i, place): (usize, &Option<usize>)| {
            let given = &given.attributes[i];
            given.missing.is_none()
                && match place {
                    Some(place) => *place == i,
                    None => given.dropped && layout(given) == layout(&expected.attributes[i]),
                }
        };
        given.len() != expected.len() || !self.0.iter().enumerate().all(stays)
    }

    /// A row as one of the type expected.
    pub fn convert(&self, mut row: Row) -> Row {
        let take = |place: &Option<usize>| row.0.get_mut((*place)?).and_then(Option::take);
        Row(self.0.iter().map(take).collect())
    }
}

/// Whether the rows of a type can be taken as those of another without a change.
pub fn compatible(from: &TupleDesc, to: &TupleDesc) -> bool {
    from.len() == to.len()
        && from.attributes.iter().zip(&to.attributes).all(|(from, to)| {
            let same_mod = to.type_mod < 0 || to.type_mod == from.type_mod;
            from.dropped == to.dropped && (to.dropped || (to.type_oid == from.type_oid && same_mod))
        })
}

#[cfg(test)]
mod tests {
    use teseladb_rel_core::ids::pg_type::{INT4OID, INT8OID, TEXTOID};
    use teseladb_rel_core::{Datum, Oid};

    use super::*;
    use crate::double::kit;

    fn desc(types: &[Oid]) -> TupleDesc {
        let column = |t: &Oid| Attribute {
            dropped: !t.is_valid(),
            ..Attribute::new(format!("c{t}"), *t, -1, Oid::INVALID)
        };
        TupleDesc::new(types.iter().map(column).collect())
    }

    #[test]
    fn the_columns_are_matched_by_their_place() {
        let mut kit = kit();
        let s = &mut kit.session;
        let mut map = |a: &[Oid], b: &[Oid]| ByPosition::new(s, &desc(a), &desc(b), "wrong");
        let gone = Oid::INVALID;
        let same = map(&[gone, INT4OID, TEXTOID], &[INT4OID, gone, TEXTOID]).unwrap();
        assert!(same.changes(&desc(&[gone, INT4OID, TEXTOID]), &desc(&[INT4OID, gone, TEXTOID])));
        let (own, more) = (desc(&[INT4OID, gone]), desc(&[INT4OID, gone, TEXTOID]));
        assert!(!map(&[INT4OID, gone], &[INT4OID, gone]).unwrap().changes(&own, &own));
        assert!(map(&[INT4OID, gone], &[INT4OID]).unwrap().changes(&own, &desc(&[INT4OID])));
        let mut added = more.clone();
        added.attributes[2].missing = Some(Datum::text("x"));
        assert!(
            map(&[INT4OID, gone, TEXTOID], &[INT4OID, gone, TEXTOID])
                .unwrap()
                .changes(&added, &more)
        );
        let row = Row(vec![None, Some(1.into()), Some(Datum::text("a"))]);
        assert_eq!(same.convert(row).0, [Some(1.into()), None, Some(Datum::text("a"))]);
        let e = map(&[INT4OID, INT4OID], &[INT4OID, INT8OID]).unwrap_err();
        assert_eq!((e.code, &*e.message), (states::DATATYPE_MISMATCH, "wrong"));
        let detail = "Returned type integer does not match expected type bigint in column \"c20\" (position 2).";
        assert_eq!(e.fields.detail.as_deref(), Some(detail));
        for (a, b) in [(1, 2), (3, 2)] {
            let e = map(&vec![INT4OID; a], &vec![INT4OID; b]).unwrap_err();
            let detail = format!(
                "Number of returned columns ({a}) does not match expected column count ({b})."
            );
            assert_eq!(e.fields.detail, Some(detail));
        }
        assert!(!compatible(&desc(&[INT4OID]), &desc(&[INT8OID])));
        assert!(compatible(&desc(&[INT4OID, gone]), &desc(&[INT4OID, gone])));
    }
}
