//! What a client or another node writes never stops the session: it is read or refused.

use teseladb_rel_testkit::fuzz;
use teseladb_rel_txn::xid::snapshot::PgSnapshot;

#[test]
fn the_text_of_a_snapshot_is_read_or_refused() {
    let corpus = ["10:20:10,14,15", "1:1:", "3:9:4", "18446744073709551615:18446744073709551615:"];
    fuzz::run(&corpus, 20_000, |bytes| {
        let Ok(text) = std::str::from_utf8(bytes) else { return };
        if let Ok(read) = PgSnapshot::parse(text) {
            assert_eq!(PgSnapshot::parse(&read.to_string()).unwrap(), read);
            assert_eq!(PgSnapshot::decode(&read.encode()).unwrap(), read);
        }
    });
}

#[test]
fn the_bytes_of_a_snapshot_are_read_or_refused() {
    let written = PgSnapshot::parse("10:20:10,14,15").unwrap().encode();
    let corpus = [String::from_utf8(written).expect("small numbers are text")];
    fuzz::run(&[corpus[0].as_str()], 20_000, |bytes| {
        if let Ok(read) = PgSnapshot::decode(bytes) {
            assert_eq!(PgSnapshot::decode(&read.encode()).unwrap(), read);
        }
    });
}
