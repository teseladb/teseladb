//! `uuid-ossp`: identifiers made from the time, from a name or by chance.

use teseladb_hash::{Sha1, md5};
use teseladb_rel_core::{Datum, Extension, FnCall, PgFn, Session, SqlResult};

/// The extension.
pub static EXTENSION: Extension = Extension {
    name: "uuid-ossp",
    control: include_str!("../../sql/uuid-ossp/uuid-ossp.control"),
    scripts: &[
        ("1.1", include_str!("../../sql/uuid-ossp/uuid-ossp--1.1.sql")),
        ("1.0--1.1", include_str!("../../sql/uuid-ossp/uuid-ossp--1.0--1.1.sql")),
    ],
    library: "uuid-ossp",
    functions: FUNCTIONS,
    settings: &[],
};

const FUNCTIONS: &[(&str, PgFn)] = &[
    ("uuid_nil", |_, _| Ok(Some(Datum::bytes([0; 16])))),
    ("uuid_ns_dns", |_, _| Ok(Some(namespace(0x10)))),
    ("uuid_ns_url", |_, _| Ok(Some(namespace(0x11)))),
    ("uuid_ns_oid", |_, _| Ok(Some(namespace(0x12)))),
    ("uuid_ns_x500", |_, _| Ok(Some(namespace(0x14)))),
    ("uuid_generate_v1", |s, _| {
        let node = s.slot::<Clock>().node;
        let node = node.unwrap_or_else(|| random_node(s));
        s.slot::<Clock>().node = Some(node);
        Ok(Some(from_time(s, node)))
    }),
    ("uuid_generate_v1mc", |s, _| {
        let node = random_node(s);
        Ok(Some(from_time(s, node)))
    }),
    ("uuid_generate_v3", |_, c| from_name(c, 3)),
    ("uuid_generate_v4", |s, _| {
        let random = [s.env().random().to_be_bytes(), s.env().random().to_be_bytes()];
        let mut bytes = [0; 16];
        bytes.copy_from_slice(random.as_flattened());
        Ok(Some(of_version(bytes, 4)))
    }),
    ("uuid_generate_v5", |_, c| from_name(c, 5)),
];

/// Ticks of 100 nanoseconds from the start of the Gregorian calendar to 2000-01-01.
const TICKS_TO_2000: u64 = 0x01b2_1dd2_1381_4000 + 946_684_800 * 10_000_000;
/// Ticks in a microsecond.
const TICKS: u64 = 10;

/// What the identifiers made from the time remember in a session, so that no two are the same.
#[derive(Default)]
struct Clock {
    /// The last tick used and the number that tells this session from the others.
    last: Option<(u64, u16)>,
    /// The node of `uuid_generate_v1`.
    node: Option<[u8; 6]>,
}

/// One of the namespaces of the standard.
fn namespace(which: u8) -> Datum {
    let mut bytes = 0x6ba7_b800_9dad_11d1_80b4_00c0_4fd4_30c8_u128.to_be_bytes();
    bytes[3] = which;
    Datum::bytes(bytes)
}

fn of_version(mut bytes: [u8; 16], version: u8) -> Datum {
    bytes[6] = (bytes[6] & 0x0f) | (version << 4);
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Datum::bytes(bytes)
}

/// Six random bytes with the bits that say they are not the address of a network card.
fn random_node(s: &Session) -> [u8; 6] {
    let [a, b, c, d, e, f, ..] = s.env().random().to_be_bytes();
    [a | 0x03, b, c, d, e, f]
}

/// The identifier of a node now. A tick is not used twice, even if the clock goes back.
fn from_time(s: &mut Session, node: [u8; 6]) -> Datum {
    let now = s.env().now().wrapping_mul(TICKS as i64) as u64;
    let now = TICKS_TO_2000.wrapping_add(now);
    let random = s.env().random() as u16;
    let clock = s.slot::<Clock>();
    let (tick, sequence) = match clock.last {
        Some((last, sequence)) => (now.max(last + 1), sequence),
        None => (now, random),
    };
    clock.last = Some((tick, sequence));
    let mut bytes = [0; 16];
    let tick = tick.to_be_bytes();
    bytes[..4].copy_from_slice(&tick[4..]);
    bytes[4..6].copy_from_slice(&tick[2..4]);
    bytes[6..8].copy_from_slice(&tick[..2]);
    bytes[8..10].copy_from_slice(&sequence.to_be_bytes());
    bytes[10..].copy_from_slice(&node);
    of_version(bytes, 1)
}

/// The identifier of a name in a namespace: the start of their digest.
fn from_name(call: &FnCall<'_>, version: u8) -> SqlResult<Option<Datum>> {
    let (namespace, name) = (call.arg_bytes(0)?, call.arg_bytes(1)?);
    let digest = if version == 3 {
        md5(&[namespace, name].concat())
    } else {
        let mut sha1 = Sha1::new();
        sha1.update(namespace);
        sha1.update(name);
        let mut start = [0; 16];
        start.copy_from_slice(&sha1.finalize()[..16]);
        start
    };
    Ok(Some(of_version(digest, version)))
}
