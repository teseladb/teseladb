//! The build of a provider's index over the documents a range already held (026
//! `contracts/derived-writes.md`, 005 `range-commands.md` kind 32): `EmbedBackfill` leaves their
//! versions waiting, notes the definition built in local key `14`, and the key follows a split, a
//! merge and a restart.

use super::*;

/// The build of `documents` at their versions, for the current definition.
fn backfill(documents: &[(&[u8], Hlc)], last: bool) -> Command {
    backfill_of(DEFINITION, documents, last)
}

fn backfill_of(definition: u64, documents: &[(&[u8], Hlc)], last: bool) -> Command {
    let documents = documents.iter().map(|(d, v)| (d.to_vec(), *v)).collect();
    Command::EmbedBackfill { index: INDEX, definition, documents, last }
}

/// A replica whose documents `keys` were written at `at` before the index existed.
fn before_the_index(keys: &[&[u8]], at: Hlc) -> Replica {
    let mut r = Replica::with(None);
    for k in keys {
        r.write(k, at);
    }
    let shape = Some(IndexShape { definition: DEFINITION, dims: DIMS });
    r.sm.set_embed_catalog(Rc::new(Catalog { shape }));
    r
}

fn waiting(r: &Replica) -> Vec<(Vec<u8>, Hlc)> {
    r.sm.embed_pending(INDEX, 100).into_iter().map(|(v, d, _)| (d, v)).collect()
}

#[test]
fn a_backfill_is_a_command_of_format_9() {
    let c = backfill(&[(b"\x01b", ts(5)), (b"\x01c", ts(6))], true);
    assert_eq!(c.kind(), crate::command::KIND_EMBED_BACKFILL);
    assert_eq!(crate::command::KIND_EMBED_BACKFILL, 32);
    assert_eq!(c.format(), crate::command::FORMAT_DERIVED);
    assert_eq!(Command::decode(&c.encode()), Ok(c));
}

#[test]
fn the_documents_before_the_index_wait_and_the_last_order_notes_the_build() {
    let mut r = before_the_index(&[b"\x01b", b"\x01c"], ts(5));
    assert_eq!(r.sm.embed_unbuilt(INDEX), Some(None), "never built");
    r.write(b"\x01d", ts(8));
    let first = r.apply(ts(10), &backfill(&[(b"\x01b", ts(5))], false));
    assert_eq!(first, RangeOutput::Applied { ts: ts(10) });
    assert_eq!(r.sm.embed_backfilled(INDEX), None, "an order before the last notes nothing");
    // The version written after the index already waits; it is not noted twice. A document past
    // the range's end, or before its start, which a split gave another range, is not noted.
    let rest = [(&b"\x01c"[..], ts(5)), (b"\x01d", ts(8)), (b"\x01zz", ts(5)), (b"\x01", ts(5))];
    let rest = backfill(&rest, true);
    assert_eq!(r.apply(ts(11), &rest), RangeOutput::Applied { ts: ts(11) });
    assert_eq!(r.sm.embed_backfilled(INDEX), Some(DEFINITION));
    assert_eq!(r.sm.embed_unbuilt(INDEX), None);
    let expected =
        vec![(b"\x01b".to_vec(), ts(5)), (b"\x01c".to_vec(), ts(5)), (b"\x01d".to_vec(), ts(8))];
    assert_eq!(waiting(&r), expected);
    assert_eq!(r.sm.embed_mark(INDEX), below(ts(5)));
    for (d, v) in [(&b"\x01b"[..], ts(5)), (b"\x01c", ts(5)), (b"\x01d", ts(8))] {
        let out = r.derived(ts(12), &vectors(d, v, &[0], true));
        assert_eq!(out, RangeOutput::Applied { ts: ts(12) });
    }
    assert_eq!(r.sm.embed_mark(INDEX), ts(12));
    // The same build again, as a new leader may propose it, changes nothing.
    let again = r.apply(ts(13), &backfill(&[(b"\x01b", ts(5))], true));
    assert_eq!(again, RangeOutput::DerivedDiscarded);
    assert_eq!(waiting(&r), vec![]);
}

#[test]
fn a_backfill_of_a_dropped_index_or_of_another_definition_is_discarded() {
    let mut r = before_the_index(&[b"\x01b"], ts(5));
    let other = r.apply(ts(10), &backfill_of(DEFINITION + 1, &[(b"\x01b", ts(5))], true));
    assert_eq!(other, RangeOutput::DerivedDiscarded);
    r.sm.set_embed_catalog(Rc::new(Catalog { shape: None }));
    let dropped = r.apply(ts(11), &backfill(&[(b"\x01b", ts(5))], true));
    assert_eq!(dropped, RangeOutput::DerivedDiscarded);
    assert_eq!((waiting(&r), r.sm.embed_backfilled(INDEX)), (vec![], None));
}

#[test]
fn the_build_and_its_waiting_versions_survive_a_restart() {
    let mut r = before_the_index(&[b"\x01b"], ts(5));
    r.apply(ts(10), &backfill(&[(b"\x01b", ts(5))], true));
    let r = reopen(r);
    assert_eq!(r.sm.embed_backfilled(INDEX), Some(DEFINITION));
    assert_eq!(waiting(&r), vec![(b"\x01b".to_vec(), ts(5))]);
}

#[test]
fn a_split_copies_the_build_to_both_halves() {
    let mut r = before_the_index(&[b"\x01b", b"\x01n"], ts(5));
    r.apply(ts(10), &backfill(&[(b"\x01b", ts(5)), (b"\x01n", ts(5))], true));
    let right = split_in_two(&mut r, ts(11));
    assert_eq!(r.sm.embed_backfilled(INDEX), Some(DEFINITION));
    assert_eq!(right.embed_backfilled(INDEX), Some(DEFINITION));
    let r = reopen(r);
    assert_eq!(r.sm.embed_backfilled(INDEX), Some(DEFINITION));
    assert_eq!(waiting(&r), vec![(b"\x01b".to_vec(), ts(5))]);
}

#[test]
fn a_merge_keeps_the_build_only_if_both_halves_had_the_same() {
    let mut r = before_the_index(&[b"\x01b", b"\x01n"], ts(5));
    r.apply(ts(10), &backfill(&[(b"\x01b", ts(5)), (b"\x01n", ts(5))], true));
    let right = split_in_two(&mut r, ts(11));
    let merge = merge_of(&right, ts(11));
    assert_eq!(Command::decode(&merge.encode()), Ok(merge.clone()));
    r.apply(ts(12), &merge);
    assert_eq!(r.sm.embed_backfilled(INDEX), Some(DEFINITION), "both had it");

    let mut r = before_the_index(&[b"\x01b", b"\x01n"], ts(5));
    let right = split_in_two(&mut r, ts(6));
    r.apply(ts(10), &backfill(&[(b"\x01b", ts(5))], true));
    r.apply(ts(12), &merge_of(&right, ts(6)));
    assert_eq!(r.sm.embed_backfilled(INDEX), None, "the right half was never built");
    let r = reopen(r);
    assert_eq!(r.sm.embed_backfilled(INDEX), None, "the key went with the merge");
}

/// A range that never noted a build but applied derived writes of an index whose definition is
/// not its first may hold writes of an earlier definition: the build of the current one treats
/// them as the rebuild does, so the version's first order hides what it had.
#[test]
fn a_range_that_never_built_an_earlier_definition_retires_its_derived_writes_all_the_same() {
    let mut r = Replica::new();
    r.write(b"\x01b", ts(5));
    r.derived(ts(6), &vectors(b"\x01b", ts(5), &[0, 1, 2], true));
    let old = passages_size(b"\x01b", ts(5), &[0, 1, 2]);
    assert_eq!(r.sm.embed_backfilled(INDEX), None, "the range never built the index");

    let next = Some(IndexShape { definition: DEFINITION + 1, dims: DIMS });
    r.sm.set_embed_catalog(Rc::new(Catalog { shape: next }));
    assert_eq!(r.sm.embed_unbuilt(INDEX), Some(None));
    let build = backfill_of(DEFINITION + 1, &[(b"\x01b", ts(5))], true);
    assert_eq!(r.apply(ts(20), &build), RangeOutput::Applied { ts: ts(20) });
    assert_eq!(waiting(&r), vec![(b"\x01b".to_vec(), ts(5))]);
    let retired = r.sm.derived_bytes_before_reading(INDEX, b"\x01b", ts(5), &mut r.disk).unwrap();
    assert_eq!(retired, old, "the version's own passages of the earlier definition");

    let mut w = vectors(b"\x01b", ts(5), &[0], true);
    w.header.definition = DEFINITION + 1;
    w.retired = retired;
    assert_eq!(r.derived(ts(21), &w), RangeOutput::Applied { ts: ts(21) });
    let read = r.sm.stored_passages_reading(INDEX, b"\x01b", ts(5), &mut r.disk).unwrap();
    assert_eq!(read, Some(vec![passage(0)]), "the earlier passages 1 and 2 are hidden");
    r.gc(ts(22), ts(5));
    assert_eq!(r.sm.live_bytes(), passages_size(b"\x01b", ts(5), &[0]));
}

/// The first definition of an index: the derived writes a range applied before its first build
/// are of that definition, and the build leaves its versions as they are.
#[test]
fn a_first_build_of_the_first_definition_keeps_the_derived_writes_already_applied() {
    let first = IndexShape { definition: teseladb_embed::derived::FIRST_DEFINITION, dims: DIMS };
    let mut r = Replica::with(Some(first));
    r.write(b"\x01b", ts(5));
    let mut w = vectors(b"\x01b", ts(5), &[0], true);
    w.header.definition = first.definition;
    r.derived(ts(6), &w);
    let build = backfill_of(first.definition, &[(b"\x01b", ts(5))], true);
    assert_eq!(r.apply(ts(20), &build), RangeOutput::Applied { ts: ts(20) });
    let retired = r.sm.derived_bytes_before_reading(INDEX, b"\x01b", ts(5), &mut r.disk).unwrap();
    assert_eq!(retired, 0, "a waiting version of the first definition retires nothing of its own");
    // In memory, as the leader asks before it reads a block: the same.
    assert_eq!(r.sm.derived_bytes_before(INDEX, b"\x01b", ts(5)).unwrap(), Some(0));
}

/// A definition change builds again: the versions with derived writes of the earlier definition
/// wait again, the leader reads their own bytes as retired, and the first order of the new
/// definition hides the earlier passages before it writes its own.
#[test]
fn a_new_definition_embeds_again_and_its_first_order_retires_the_earlier_passages() {
    let mut r = before_the_index(&[b"\x01b"], ts(5));
    r.apply(ts(10), &backfill(&[(b"\x01b", ts(5))], true));
    r.derived(ts(11), &vectors(b"\x01b", ts(5), &[0, 1, 2], true));
    let old = passages_size(b"\x01b", ts(5), &[0, 1, 2]);
    assert_eq!(r.sm.live_bytes(), old);

    let next = Some(IndexShape { definition: DEFINITION + 1, dims: DIMS });
    r.sm.set_embed_catalog(Rc::new(Catalog { shape: next }));
    assert_eq!(r.sm.embed_unbuilt(INDEX), Some(Some(DEFINITION)));
    let rebuild = backfill_of(DEFINITION + 1, &[(b"\x01b", ts(5))], true);
    assert_eq!(r.apply(ts(20), &rebuild), RangeOutput::Applied { ts: ts(20) });
    assert_eq!(waiting(&r), vec![(b"\x01b".to_vec(), ts(5))]);
    let retired = r.sm.derived_bytes_before_reading(INDEX, b"\x01b", ts(5), &mut r.disk).unwrap();
    assert_eq!(retired, old, "the version's own passages of the earlier definition");

    let mut w = vectors(b"\x01b", ts(5), &[0], true);
    w.header.definition = DEFINITION + 1;
    w.retired = retired;
    assert_eq!(r.derived(ts(21), &w), RangeOutput::Applied { ts: ts(21) });
    let read = r.sm.stored_passages_reading(INDEX, b"\x01b", ts(5), &mut r.disk).unwrap();
    assert_eq!(read, Some(vec![passage(0)]), "the earlier passages 1 and 2 are hidden");
    r.gc(ts(22), ts(5));
    assert_eq!(r.sm.live_bytes(), passages_size(b"\x01b", ts(5), &[0]));
}
