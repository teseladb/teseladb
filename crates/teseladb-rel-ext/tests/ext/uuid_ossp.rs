//! `uuid-ossp`: the names against what the reference answers, and the form of the others.

use crate::common::{Library, text};
use teseladb_rel_core::Datum;
use teseladb_rel_ext::uuid_ossp::EXTENSION;

fn hex(value: &Datum) -> String {
    value.as_bytes().unwrap().iter().map(|b| format!("{b:02x}")).collect()
}

fn made(library: &mut Library, name: &str) -> String {
    hex(&library.call(name, &[], &[]).unwrap().unwrap())
}

#[test]
fn the_names_give_what_the_reference_answers() {
    let mut library = Library::new(&EXTENSION);
    for (namespace, expected) in [
        ("uuid_nil", "00000000000000000000000000000000"),
        ("uuid_ns_dns", "6ba7b8109dad11d180b400c04fd430c8"),
        ("uuid_ns_url", "6ba7b8119dad11d180b400c04fd430c8"),
        ("uuid_ns_oid", "6ba7b8129dad11d180b400c04fd430c8"),
        ("uuid_ns_x500", "6ba7b8149dad11d180b400c04fd430c8"),
    ] {
        assert_eq!(made(&mut library, namespace), expected);
    }
    for (function, name, expected) in [
        ("uuid_generate_v3", "", "c87ee6744ddc3efea74edfe25da5d7b3"),
        ("uuid_generate_v3", "www.widgets.com", "3d813cbb47fb32ba91df831e1593ac29"),
        ("uuid_generate_v3", "ñandú €", "bddce5a1140b36fd9477aadf7823fbf6"),
        (
            "uuid_generate_v3",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "3bc1790b69bd3b109bc871c2f826f3fa",
        ),
        ("uuid_generate_v5", "", "4ebd020883285d698c44ec50939c0967"),
        ("uuid_generate_v5", "www.widgets.com", "21f7f8de80515b8986800195ef798b6a"),
        ("uuid_generate_v5", "ñandú €", "cd608e12b1535c78ad4d9055c626e876"),
        (
            "uuid_generate_v5",
            "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "50f7a70fb29453548e6a995c467e3b86",
        ),
    ] {
        let dns = library.call("uuid_ns_dns", &[], &[]).unwrap();
        let value = library.call(function, &[dns, text(name)], &[]).unwrap().unwrap();
        assert_eq!(hex(&value), expected, "{function} {name}");
    }
}

#[test]
fn the_others_have_their_version_and_do_not_repeat() {
    let mut library = Library::new(&EXTENSION);
    let mut seen = std::collections::BTreeSet::new();
    let mut nodes = std::collections::BTreeSet::new();
    for _ in 0..50 {
        for (name, version) in
            [("uuid_generate_v1", b'1'), ("uuid_generate_v1mc", b'1'), ("uuid_generate_v4", b'4')]
        {
            let id = made(&mut library, name);
            assert_eq!(id.as_bytes()[12], version, "{id}");
            assert!(b"89ab".contains(&id.as_bytes()[16]), "{id}");
            if name == "uuid_generate_v1" {
                nodes.insert(id[20..].to_owned());
            }
            if version == b'1' {
                let first = u8::from_str_radix(&id[20..22], 16).unwrap();
                assert_eq!(first & 3, 3, "the node is not a card's: {id}");
            }
            assert!(seen.insert(id));
        }
    }
    assert_eq!(nodes.len(), 1);
}

#[test]
fn the_time_is_that_of_the_clock() {
    let mut library = Library::new(&EXTENSION);
    // 2026-12-24 00:00:00 UTC.
    library.kit.clock.set(851_385_600_000_000);
    let id = made(&mut library, "uuid_generate_v1");
    let tick = u64::from_str_radix(&format!("{}{}{}", &id[13..16], &id[8..12], &id[..8]), 16);
    // Ticks of 100 nanoseconds from 1582-10-15 to 1970-01-01, and the seconds of the date since then.
    assert_eq!(tick.unwrap(), 122_192_928_000_000_000 + 1_798_070_400 * 10_000_000);
}
