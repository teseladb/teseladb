//! The embedding marks of a range (026 FR-044, FR-066, `contracts/derived-writes.md`): one local
//! key per search index of levels 2 and 3, which a split hands to the new range as the parent
//! has them and a merge joins taking the smaller of the two.

use teseladb_hlc::Hlc;
use teseladb_range::local_keys::{
    EmbedMark, embed_mark_of, embed_mark_writes, embed_marks_interval, merge_embed_marks,
};
use teseladb_range::sm::{embed_mark_key, gc_threshold_key};
use teseladb_types::GroupId;

fn at(p: u64) -> Hlc {
    Hlc { physical: p, logical: 1 }
}

#[test]
fn a_mark_per_index_is_a_local_key_of_its_range() {
    let key = embed_mark_key(GroupId(7), 42);
    assert_eq!(key[0], 0x00, "a local key");
    assert_eq!(&key[1..9], &7u64.to_be_bytes());
    assert_eq!(&key[10..], &42u64.to_be_bytes());
    // Its own kind: after the cold tier's and the intents' keys, apart from every other local key.
    assert_eq!(key[9], 0x12);
    assert_ne!(key[..10], gc_threshold_key(GroupId(7))[..]);
    let (lo, hi) = embed_marks_interval(GroupId(7));
    for index in [0, 42, u64::MAX] {
        let k = embed_mark_key(GroupId(7), index);
        assert!(k >= lo && k < hi);
        assert!(embed_mark_key(GroupId(8), index) >= hi);
        assert!(embed_mark_key(GroupId(6), index) < lo);
    }
    // The key and its stored value give the mark back.
    let (k, v) = &embed_mark_writes(GroupId(7), &[EmbedMark { index: 42, mark: at(9) }])[0];
    assert_eq!(k, &key);
    assert_eq!(embed_mark_of(k, v), Some(EmbedMark { index: 42, mark: at(9) }));
    assert_eq!(embed_mark_of(&k[..12], v), None);
    assert_eq!(embed_mark_of(k, &v[..11]), None);
    assert_eq!(embed_mark_of(&gc_threshold_key(GroupId(7)), v), None);
    // Another local key of the same length is no mark.
    let mut other = k.clone();
    other[9] = 0x13;
    assert_eq!(embed_mark_of(&other, v), None);
}

#[test]
fn a_split_hands_each_mark_to_the_new_range() {
    let marks = [EmbedMark { index: 1, mark: at(5) }, EmbedMark { index: 3, mark: at(2) }];
    let writes = embed_mark_writes(GroupId(20), &marks);
    assert_eq!(writes.len(), 2);
    let back: Vec<EmbedMark> = writes.iter().filter_map(|(k, v)| embed_mark_of(k, v)).collect();
    assert_eq!(back, marks);
    assert!(writes.iter().all(|(k, _)| k[1..9] == 20u64.to_be_bytes()));
}

#[test]
fn a_merge_goes_on_from_the_smaller_mark() {
    let left = [EmbedMark { index: 1, mark: at(5) }, EmbedMark { index: 2, mark: at(9) }];
    let right = [EmbedMark { index: 1, mark: at(7) }, EmbedMark { index: 2, mark: at(3) }];
    let merged = merge_embed_marks(&left, &right);
    assert_eq!(
        merged,
        vec![EmbedMark { index: 1, mark: at(5) }, EmbedMark { index: 2, mark: at(3) }]
    );
    // An index one side has no mark for has embedded nothing there yet: it starts from zero.
    let only_left = [EmbedMark { index: 4, mark: at(8) }];
    let only_right = [EmbedMark { index: 6, mark: at(8) }];
    let zero = Hlc { physical: 0, logical: 0 };
    assert_eq!(
        merge_embed_marks(&only_left, &only_right),
        vec![EmbedMark { index: 4, mark: zero }, EmbedMark { index: 6, mark: zero }]
    );
    assert_eq!(merge_embed_marks(&[], &[]), vec![]);
}
