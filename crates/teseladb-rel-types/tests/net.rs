//! What the vectors do not call of the addresses, the bits and `money`: the binary format, the modifiers of the types and
//! the ends of the connection.

use std::rc::Rc;

use teseladb_rel_core::fmgr::{FnInfo, FnState};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult};
use teseladb_rel_testkit::Kit;
use teseladb_rel_types::inet::{Connection, Inet};

fn table() -> FnTable {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    table
}

fn call(s: &mut Session, name: &str, args: &[Datum]) -> SqlResult<Option<Datum>> {
    let info = FnInfo {
        oid: Oid(1),
        name: Rc::from(name),
        source: Rc::from(name),
        language: Oid(12),
        strict: true,
        returns_set: false,
        arg_types: vec![],
        result_type: Oid::INVALID,
        variadic: false,
        function: table().get(name),
    };
    let args: Vec<_> = args.iter().cloned().map(Some).collect();
    let state = &mut FnState::default();
    s.invoke(&mut FnCall { args: &args, collation: Oid::INVALID, info: &info, state })
}

fn value(s: &mut Session, name: &str, args: &[Datum]) -> Datum {
    call(s, name, args).unwrap().unwrap()
}

fn error(s: &mut Session, name: &str, args: &[Datum]) -> String {
    let error = call(s, name, args).unwrap_err();
    format!("{} {}", error.code.as_str(), error.message)
}

/// The arguments of an input or a receive function of a type without a modifier.
fn given(first: Datum) -> [Datum; 3] {
    [first, Oid::INVALID.into(), (-1).into()]
}

#[test]
fn what_a_type_sends_is_what_it_receives() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    for (name, text) in [
        ("inet_", "10.1.2.3/8"),
        ("inet_", "2001:db8::1/64"),
        ("cidr_", "10.0.0.0/8"),
        ("macaddr_", "08:00:2b:01:02:03"),
        ("macaddr8_", "08:00:2b:01:02:03:04:05"),
        ("bit_", "10110"),
        ("varbit_", "101100111"),
        ("varbit_", ""),
        ("cash_", "-$1,234.56"),
    ] {
        let read = value(s, &format!("{name}in"), &given(text.into()));
        let sent = value(s, &format!("{name}send"), &[read]);
        let read = value(s, &format!("{name}recv"), &given(sent));
        let shown = value(s, &format!("{name}out"), &[read]);
        assert_eq!(shown.as_str().unwrap(), text, "{name}");
    }
}

#[test]
fn a_message_that_is_not_of_its_type_fails() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    for (name, message, text) in [
        (
            "inet_recv",
            &[4, 8, 0, 4, 1, 2, 3, 4][..],
            "22P03 invalid address family in external \"inet\" value",
        ),
        ("cidr_recv", &[2, 33, 1, 4, 1, 2, 3, 4], "22P03 invalid bits in external \"cidr\" value"),
        ("inet_recv", &[2, 8, 0, 5, 1, 2, 3, 4], "22P03 invalid length in external \"inet\" value"),
        ("cidr_recv", &[2, 8, 1, 4, 1, 2, 3, 4], "22P03 invalid external \"cidr\" value"),
        ("inet_recv", &[2, 8, 0, 4, 1, 2, 3], "08P01 insufficient data left in message"),
        ("macaddr8_recv", &[1, 2, 3, 4, 5, 6, 7], "08P01 insufficient data left in message"),
        ("bit_recv", &[0xff, 0, 0, 0], "22P03 invalid length in external bit string"),
    ] {
        assert_eq!(error(s, name, &given(Datum::bytes(message))), text, "{message:?}");
    }
    let bits = Datum::bytes([0, 0, 0, 3, 0xe0]);
    let limited = [bits, Oid::INVALID.into(), 2.into()];
    let text = "22026 bit string length 3 does not match type bit(2)";
    assert_eq!(error(s, "bit_recv", &limited), text);
    let text = "22001 bit string too long for type bit varying(2)";
    assert_eq!(error(s, "varbit_recv", &limited), text);
}

#[test]
fn a_message_of_six_bytes_is_an_address_of_eight() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    let read = value(s, "macaddr8_recv", &[Datum::bytes([1, 2, 3, 4, 5, 6])]);
    let shown = value(s, "macaddr8_out", &[read]);
    assert_eq!(shown.as_str().unwrap(), "01:02:03:ff:fe:04:05:06");
}

#[test]
fn the_bits_past_the_length_of_a_message_are_not_kept() {
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    let read = value(s, "varbit_recv", &given(Datum::bytes([0, 0, 0, 3, 0xff])));
    assert_eq!(read, value(s, "varbit_in", &given("111".into())));
}

#[test]
fn a_session_says_the_ends_of_its_connection() {
    const NAMES: [&str; 4] =
        ["inet_client_addr", "inet_client_port", "inet_server_addr", "inet_server_port"];
    let mut kit = Kit::with_table(table());
    let s = &mut kit.session;
    for name in NAMES {
        assert_eq!(call(s, name, &[]).unwrap(), None);
    }
    *s.slot::<Connection>() = Connection {
        client: Some((Inet::v4([10, 1, 2, 3]), 40000)),
        server: Some((Inet::v6(1u128.to_be_bytes()), 5432)),
    };
    let mut shown = |name| {
        let address = value(s, name, &[]);
        value(s, "inet_out", &[address]).as_str().unwrap().to_owned()
    };
    assert_eq!(shown(NAMES[0]), "10.1.2.3");
    assert_eq!(shown(NAMES[2]), "::1");
    assert_eq!(value(s, NAMES[1], &[]), 40000.into());
    assert_eq!(value(s, NAMES[3], &[]), 5432.into());
}
