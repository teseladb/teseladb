//! The evaluation of [`DocMutation::Rekey`] (018 FR-001): `shardCollection` moves a batch of
//! documents to the keys of their shard key in one write. A delete of the old keys with the old
//! rules, then an unordered insert at the new keys with the new rules that sees what the delete
//! left: a unique value a document keeps is no duplicate of itself. One write commits both at one
//! mark, so a failure leaves no document at neither key, and a search index sees each document
//! leave its key and take the new one in the same batch (026 FR-035).

use std::collections::{HashMap, HashSet};

use teseladb_bson::Document;
use teseladb_hlc::Hlc;
use teseladb_range::command::Put;

use super::{Checker, DocMutation, Evaluated, Image, Lookup, Rules, bad_rules, insert, modify};
use crate::error::CommandError;

/// What moving `docs` gives: `keys` holds the new key of each document, then its old key; the
/// documents left their old keys with the entries of `old` and go in at the new ones with those
/// of `checker`'s rules `new`. A document already at its new key keeps it, and its error in the
/// result says so (`DuplicateKey`).
pub(super) fn rekey(
    keys: &[Vec<u8>],
    docs: &[Document],
    (old, new): (&Rules, &Rules),
    mark: Option<Hlc>,
    checker: &Checker,
    lookup: &Lookup<'_>,
) -> Result<Evaluated, CommandError> {
    if keys.len() != 2 * docs.len() {
        return Err(bad_rules());
    }
    let (take, leave) = keys.split_at(docs.len());
    let gone = DocMutation::Delete {
        filter: Document::new(),
        multi: true,
        image: Image::None,
        rules: old.clone(),
    };
    let (left_puts, left, _) = modify(leave, &gone, mark, &Checker::new(old, true)?, lookup)?;
    let deleted: HashSet<&[u8]> = left.iter().map(Vec::as_slice).collect();
    let rewritten: HashMap<&[u8], &Put> = left_puts.iter().map(|p| (p.key.as_slice(), p)).collect();
    let after = |k: &[u8]| match rewritten.get(k) {
        Some(p) => Some((p.value_type, p.value.as_slice())),
        None if deleted.contains(k) => None,
        None => lookup(k),
    };
    let (puts, deletes, result) = insert(take, docs, false, new, mark, checker, &after)?;
    // What the insert writes to a key replaces what the delete wrote there.
    let taken: HashSet<&[u8]> = puts.iter().map(|p| p.key.as_slice()).collect();
    let mut all_puts: Vec<Put> =
        left_puts.iter().filter(|p| !taken.contains(p.key.as_slice())).cloned().collect();
    let mut all_deletes: Vec<Vec<u8>> =
        left.iter().filter(|k| !taken.contains(k.as_slice())).cloned().collect();
    all_puts.extend(puts);
    all_deletes.extend(deletes);
    Ok((all_puts, all_deletes, result))
}

#[cfg(test)]
mod tests {
    use teseladb_bson::Document;
    use teseladb_hlc::Hlc;

    use super::super::{Bound, DOCUMENT, DocMutation, Rules, Stored, stored_bytes};
    use crate::error::DUPLICATE_KEY;

    fn doc(i: i32) -> Document {
        Document::new().with("_id", i).with("t", "gato")
    }

    /// Old key `o<i>` and new key `n<i>` of document `i`.
    fn keys(i: i32) -> (Vec<u8>, Vec<u8>) {
        (format!("o{i}").into_bytes(), format!("n{i}").into_bytes())
    }

    fn bound(ids: &[i32]) -> Bound {
        let docs = ids.iter().map(|&i| doc(i)).collect();
        let rules = Rules { rekeys: true, ..Rules::default() };
        let (old, new): (Vec<_>, Vec<_>) = ids.iter().map(|&i| keys(i)).unzip();
        let mutation = DocMutation::Rekey { docs, old: Box::new(rules.clone()), rules };
        Bound { mutation, keys: new.into_iter().chain(old).collect() }
    }

    /// 018 FR-001: one write moves every document of a batch, the deletes of the old keys and the puts at the new
    /// ones together, and goes through its encoding unchanged. A document already at its new key stays there and only
    /// leaves its old one.
    #[test]
    fn a_rekey_moves_its_documents_in_one_write() {
        let b = bound(&[1, 2, 3]);
        let encoded = b.encode().expect("encodes");
        let again = Bound::decode(&encoded).expect("decodes");
        assert_eq!(again.encode().expect("encodes"), encoded);
        let stored: Vec<Vec<u8>> = [1, 2, 3]
            .iter()
            .map(|&i| stored_bytes(&doc(i), Stored::Insert).expect("stores"))
            .collect();
        let latch = b.latch_keys();
        let current = |at_new: &[usize]| {
            let mut c: Vec<Option<(u8, &[u8])>> = vec![None; 6];
            for (i, s) in stored.iter().enumerate() {
                c[3 + i] = Some((DOCUMENT, s.as_slice()));
                if at_new.contains(&i) {
                    c[i] = Some((DOCUMENT, s.as_slice()));
                }
            }
            c
        };
        let mark = Some(Hlc { physical: 1, logical: 0 });
        let e = b.evaluate(&latch, &current(&[]), mark).expect("evaluates");
        let put: Vec<&[u8]> =
            e.puts.iter().filter(|p| p.value_type == DOCUMENT).map(|p| p.key.as_slice()).collect();
        assert_eq!(put, [b"n1".as_slice(), b"n2", b"n3"]);
        assert_eq!(e.deletes, [b"o1".to_vec(), b"o2".to_vec(), b"o3".to_vec()]);
        assert_eq!((e.result.n, e.result.errors.len()), (3, 0));
        // Document 2 already at its new key: it keeps it, and leaves the old one.
        let e = b.evaluate(&latch, &current(&[1]), mark).expect("evaluates");
        let put: Vec<&[u8]> =
            e.puts.iter().filter(|p| p.value_type == DOCUMENT).map(|p| p.key.as_slice()).collect();
        assert_eq!(put, [b"n1".as_slice(), b"n3"]);
        assert_eq!(e.deletes, [b"o1".to_vec(), b"o2".to_vec(), b"o3".to_vec()]);
        let errors: Vec<_> = e.result.errors.iter().map(|w| (w.index, w.error.code)).collect();
        assert_eq!(errors, [(1, DUPLICATE_KEY)]);
    }
}
