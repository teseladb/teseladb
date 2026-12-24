use teseladb_rel_testkit::Kit;

use super::*;

/// The messages of the reference for the statements that each test names.
fn bytes(hex: &str) -> Vec<u8> {
    let digit = |b: u8| char::from(b).to_digit(16).unwrap() as u8;
    hex.as_bytes().chunks(2).map(|c| digit(c[0]) << 4 | digit(c[1])).collect()
}

fn told(hex: &str) -> Message {
    read(&bytes(hex), &mut utf8).unwrap()
}

fn utf8(text: &[u8]) -> SqlResult<String> {
    Ok(String::from_utf8(text.to_vec()).unwrap())
}

fn text(value: &str) -> Value {
    Value::Text(value.as_bytes().to_vec())
}

const TABLE: Oid = Oid(0x4_DCFF);
const WHOLE: Oid = Oid(0x4_DD07);
const BEGIN: &str = "420000000076783dd0000306654d27d3e30002e648";
const COMMIT: &str = "43000000000076783dd00000000076783e00000306654d27d3e3";
const MESSAGE: &str = "4d00000000007678418870726500000000036e6f77";
const EMPTIED: &str = "5400000002030004dcff0004dd07";

#[test]
fn what_needs_no_table_is_written_as_the_reference_does() {
    let mut kit = Kit::new(&[]);
    let s = &mut kit.session;
    let of = Transaction {
        xid: 0x2_E648,
        commit: 0x7678_3DD0,
        end: 0x7678_3E00,
        time: 0x3_0665_4D27_D3E3,
    };
    let mut wrote = |how: &mut dyn FnMut(&mut Writer, &mut Session)| {
        let mut w = Writer::default();
        how(&mut w, s);
        w.out
    };
    assert_eq!(wrote(&mut |w, _| w.begin(&of)), bytes(BEGIN));
    assert_eq!(wrote(&mut |w, _| w.commit(&of)), bytes(COMMIT));
    let message = wrote(&mut |w, s| w.message(s, (0x7678_4188, false), "pre", b"now").unwrap());
    assert_eq!(message, bytes(MESSAGE));
    assert_eq!(wrote(&mut |w, _| w.truncate(&[TABLE, WHOLE], true, true)), bytes(EMPTIED));
    let origin = wrote(&mut |w, s| w.origin(s, "far", 7).unwrap());
    assert_eq!(read(&origin, &mut utf8).unwrap(), Message::Origin(7, "far".into()));
}

#[test]
fn a_transaction_is_read() {
    let of =
        Transaction { commit: 0x7678_3DD0, time: 0x3_0665_4D27_D3E3, ..Transaction::default() };
    assert_eq!(told(BEGIN), Message::Begin(Transaction { xid: 0x2_E648, ..of }));
    assert_eq!(told(COMMIT), Message::Commit(Transaction { end: 0x7678_3E00, ..of }));
    assert_eq!(told(MESSAGE), Message::Message);
    let tables = vec![TABLE, WHOLE];
    let emptied = Message::Truncate { tables, cascade: true, restart_sequences: true };
    assert_eq!(told(EMPTIED), emptied);
}

#[test]
fn a_table_and_its_types_are_read() {
    let mood = Oid(0x4_DCFB);
    let named = Message::Type(mood, "lane36p".into(), "mood".into());
    assert_eq!(told("590004dcfb6c616e65333670006d6f6f6400"), named);
    let table = told(
        "520004dcff6c616e65333670006b0064000401610000000017ffffffff00620000000019ffffffff0063000004dcfbffffffff006400000006a4000a0006",
    );
    let columns = vec![
        ("a".into(), Oid(23), true),
        ("b".into(), Oid(25), false),
        ("c".into(), mood, false),
        ("d".into(), Oid(1700), false),
    ];
    let of = RemoteTable {
        oid: TABLE,
        schema: "lane36p".into(),
        name: "k".into(),
        identity: b'd',
        kind: 0,
        columns,
    };
    assert_eq!(table, Message::Relation(of));
}

#[test]
fn the_rows_are_read() {
    let row = |a: &str, b: &str| vec![text(a), text(b), text("ok"), text("1.50")];
    assert_eq!(
        told("490004dcff4e00047400000001317400000003756e6f74000000026f6b7400000004312e3530"),
        Message::Insert(TABLE, row("1", "uno"))
    );
    let nulls = |a: &str| vec![text(a), Value::Null, Value::Null, Value::Null];
    // The key changed: what it was goes too.
    assert_eq!(
        told(
            "550004dcff4b00047400000001316e6e6e4e000474000000013374000000036f6e6574000000026f6b7400000004312e3530"
        ),
        Message::Update(TABLE, Some(nulls("1")), row("3", "one"))
    );
    assert_eq!(told("440004dcff4b00047400000001336e6e6e"), Message::Delete(TABLE, nulls("3")));
    let whole = |b: &str| vec![text("7"), text(b)];
    assert_eq!(
        told("550004dd074f00027400000001377400000001784e0002740000000137740000000179"),
        Message::Update(WHOLE, Some(whole("x")), whole("y"))
    );
    let binary = told("490004dcff4e00046200000004000000026e6e6e");
    let two = Value::Binary(vec![0, 0, 0, 2]);
    assert_eq!(binary, Message::Insert(TABLE, vec![two, Value::Null, Value::Null, Value::Null]));
}

#[test]
fn a_message_that_is_cut_or_unknown_is_an_error() {
    for whole in [BEGIN, COMMIT, EMPTIED, "440004dcff4b00047400000001336e6e6e"] {
        let whole = bytes(whole);
        for length in 0..whole.len() {
            assert!(read(&whole[..length], &mut utf8).is_err(), "{length} of {whole:?}");
        }
    }
    let unknown = read(b"z", &mut utf8).unwrap_err();
    assert_eq!(unknown.code, teseladb_rel_core::states::PROTOCOL_VIOLATION);
    assert_eq!(unknown.message, "invalid logical replication message type \"??? (122)\"");
}
