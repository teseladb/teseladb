//! The casts between the types of the catalogs, with the answers of the reference, and the types the polymorphic ones take.

use teseladb_rel_core::Oid;
use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_nodes::CoercionContext;

use super::*;
use crate::testing::kit;

const CASTS: &str = include_str!("data/casts.txt");

#[test]
fn the_types_go_to_each_other_in_the_contexts_of_the_reference() {
    let mut kit = kit();
    let mut lines = CASTS.lines().filter(|l| !l.starts_with('#'));
    let types: Vec<Oid> =
        lines.next().unwrap().split(' ').map(|oid| Oid(oid.parse().unwrap())).collect();
    let mut wrong = Vec::new();
    for (from, line) in types.iter().zip(lines) {
        for (to, expected) in types.iter().zip(line.chars()) {
            let mut first = '.';
            for (context, letter) in [
                (CoercionContext::CoercionImplicit, 'i'),
                (CoercionContext::CoercionAssignment, 'a'),
                (CoercionContext::CoercionExplicit, 'e'),
            ] {
                if can_coerce_type(&mut kit.session, *from, *to, context).unwrap() {
                    first = letter;
                    break;
                }
            }
            if first != expected {
                wrong.push(format!("{from} to {to}: {first} and not {expected}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_declared_types_take_those_of_the_call() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut check = |actual: &[Oid], declared: &[Oid], result, allow| {
        let mut declared = declared.to_vec();
        enforce_generic_type_consistency(s, actual, &mut declared, result, allow)
            .map(|oid| (oid, declared))
            .map_err(|e| (e.message.to_string(), e.fields.detail.clone().unwrap_or_default()))
    };
    let resolved = check(
        &[t::INT4OID, t::UNKNOWNOID],
        &[t::ANYELEMENTOID, t::ANYARRAYOID],
        t::ANYARRAYOID,
        false,
    );
    let declared = vec![t::ANYELEMENTOID, t::INT4ARRAYOID];
    assert_eq!(resolved, Ok((t::INT4ARRAYOID, declared)));
    let common = [t::ANYCOMPATIBLEOID, t::ANYCOMPATIBLEARRAYOID];
    let resolved = check(&[t::NUMERICOID, t::INT4ARRAYOID], &common, t::INT4OID, false);
    assert_eq!(resolved, Ok((t::INT4OID, vec![t::NUMERICOID, t::NUMERICARRAYOID])));
    let poly = check(&[t::ANYELEMENTOID], &[t::ANYELEMENTOID], t::ANYARRAYOID, true);
    assert_eq!(poly, Ok((t::ANYARRAYOID, vec![t::ANYELEMENTOID])));
    let alike = check(
        &[t::INT4OID, t::TEXTOID],
        &[t::ANYELEMENTOID, t::ANYELEMENTOID],
        t::ANYELEMENTOID,
        false,
    );
    let message = "arguments declared \"anyelement\" are not all alike".to_owned();
    assert_eq!(alike, Err((message, "integer versus text".to_owned())));
    let array = check(
        &[t::INT4ARRAYOID, t::TEXTOID],
        &[t::ANYARRAYOID, t::ANYELEMENTOID],
        t::ANYELEMENTOID,
        false,
    );
    let message =
        "argument declared anyarray is not consistent with argument declared anyelement".to_owned();
    assert_eq!(array, Err((message, "integer[] versus text".to_owned())));
    assert!(check_valid_internal_signature(t::INTERNALOID, &[t::INT4OID]).is_some());
    assert!(check_valid_internal_signature(t::INTERNALOID, &[t::INTERNALOID]).is_none());
}
