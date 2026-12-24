//! The cases of `txid` and `xid` of the battery over the values: the texts are those of its outputs.

use super::snapshot::PgSnapshot;
use super::table::{BLOCK, XidTable, join};
use teseladb_hlc::Hlc;
use teseladb_rel_core::states;

fn parse(text: &str) -> PgSnapshot {
    PgSnapshot::parse(text).unwrap()
}

#[test]
fn a_snapshot_is_read_and_written() {
    let long = "100:150:101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,\
                123,124,125,126,127,128,129,130,131";
    let same =
        ["12:13:", "12:18:14,16", "12:20:13,15,18", "100001:100009:100005,100007,100008", long];
    for text in same {
        assert_eq!(parse(text).to_string(), text);
    }
    assert_eq!(parse("12:16:14,14").to_string(), "12:16:14");
    let big = "1:9223372036854775807:3";
    assert_eq!(parse(big).to_string(), big);
}

#[test]
fn what_is_not_a_snapshot_is_refused() {
    for text in ["31:12:", "0:1:", "12:13:0", "12:16:14,13", "", "1:2", "a:b:", "12:16:14;"] {
        let e = PgSnapshot::parse(text).unwrap_err();
        assert_eq!(e.message, format!("invalid input syntax for type pg_snapshot: \"{text}\""));
        assert_eq!(e.code, states::INVALID_TEXT_REPRESENTATION);
    }
}

/// A limit whose low half is zero is no number of a transaction, though one of those in course may be.
#[test]
fn a_limit_is_valid_by_its_low_half() {
    let epoch = 1u64 << 32;
    let refused = [(1, 1 << 63), (1, epoch), (epoch, epoch + 1)];
    for (xmin, xmax) in refused {
        let e = PgSnapshot::parse(&format!("{xmin}:{xmax}:")).unwrap_err();
        assert_eq!(e.code, states::INVALID_TEXT_REPRESENTATION);
        let bytes: Vec<u8> =
            [0; 4].into_iter().chain([xmin, xmax].map(u64::to_be_bytes).concat()).collect();
        let e = PgSnapshot::decode(&bytes).unwrap_err();
        assert_eq!(e.message, "invalid external pg_snapshot data");
    }
    for text in ["1:4294967299:4294967296", "4294967297:4294967298:4294967297"] {
        assert_eq!(parse(text).to_string(), text);
    }
}

#[test]
fn a_snapshot_sees_those_that_ended() {
    let seen = |text: &str, ids: std::ops::RangeInclusive<u64>| {
        let s = parse(text);
        ids.map(|x| if s.sees(x) { 't' } else { 'f' }).collect::<String>()
    };
    assert_eq!(seen("12:20:13,15,18", 11..=21), "ttftfttftff");
    let long = (101..=131).map(|x| x.to_string()).collect::<Vec<_>>().join(",");
    let expected = ["t".repeat(11), "f".repeat(31), "t".repeat(18), "f".repeat(11)].concat();
    assert_eq!(seen(&format!("100:150:{long}"), 90..=160), expected);
}

#[test]
fn a_snapshot_travels() {
    let s = parse("12:20:13,15,18");
    let bytes = s.encode();
    assert_eq!(PgSnapshot::decode(&bytes).unwrap(), s);
    for cut in 0..bytes.len() {
        assert!(PgSnapshot::decode(&bytes[..cut]).is_err());
    }
    let raw = |count: i32, numbers: &[u64]| {
        let numbers = numbers.iter().flat_map(|n| n.to_be_bytes());
        PgSnapshot::decode(&count.to_be_bytes().into_iter().chain(numbers).collect::<Vec<_>>())
    };
    assert_eq!(raw(2, &[1, 9, 4, 4]).unwrap().to_string(), "1:9:4");
    let bad =
        [raw(-1, &[]), raw(0, &[0, 1]), raw(0, &[3, 2]), raw(2, &[1, 9, 5, 4]), raw(1, &[2, 9, 1])];
    for e in bad.map(Result::unwrap_err) {
        assert_eq!(e.message, "invalid external pg_snapshot data");
    }
}

fn ts(n: u64) -> Hlc {
    Hlc { physical: n, logical: 0 }
}

#[test]
fn a_core_gives_its_numbers_in_order_and_asks_for_more() {
    let mut t = XidTable::default();
    assert!(t.wants_block() && t.assign().is_none());
    t.add_block(3..5);
    t.add_block(100..101);
    assert_eq!(
        [t.assign(), t.assign(), t.assign(), t.assign()],
        [Some(3), Some(4), Some(100), None]
    );
    t.add_block(200..200 + BLOCK);
    assert!(!t.wants_block() && t.is_running(4) && !t.is_running(200));
}

#[test]
fn the_reports_of_the_cores_make_a_snapshot() {
    let (mut a, mut b) = (XidTable::default(), XidTable::default());
    a.add_block(3..7);
    b.add_block(7..11);
    assert_eq!(join(&[a.report(ts(1)), b.report(ts(1))]).to_string(), "3:3:");
    let (first, second) = (a.assign().unwrap(), a.assign().unwrap());
    let other = b.assign().unwrap();
    a.end(first, ts(10));
    b.end(other, ts(20));
    let at = |a: &XidTable, b: &XidTable, n| join(&[a.report(ts(n)), b.report(ts(n))]);
    // At 10 the other had not ended.
    assert_eq!(at(&a, &b, 10).to_string(), "4:4:");
    // At 20 it had: 4 runs and nobody has 5 and 6 yet.
    let s = at(&a, &b, 20);
    assert_eq!(s.to_string(), "4:8:4,5,6");
    assert!(s.sees(first) && s.sees(other) && !s.sees(second) && !s.sees(8));
    b.forget(ts(20));
    assert_eq!(at(&a, &b, 20), s);
    a.end(second, ts(30));
    assert_eq!(at(&a, &b, 25), s);
    assert_eq!(at(&a, &b, 30).to_string(), "5:8:5,6");
}
