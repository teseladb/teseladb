//! The removal of keys that nobody reads (036 FR-009).

use teseladb_hlc::Hlc;
use teseladb_range::host::Mutation;
use teseladb_range::mutate::Erase;

#[test]
fn an_erase_deletes_the_keys_that_are_there_and_says_no_change() {
    let keys = [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()];
    let current = [Some((0, b"1".as_slice())), None, Some((1, b"".as_slice()))];
    let done = Erase.eval_with(&keys, &current, Hlc::default()).unwrap();
    assert_eq!(done.deletes, [b"a".to_vec(), b"c".to_vec()]);
    assert!(done.puts.is_empty() && done.change.is_empty() && done.result.is_empty());
    assert!(Erase.purges(), "what a range has released does not hold it back");
    assert!(Erase.eval(&current, Hlc::default()).is_err(), "it has to know the keys");
}
