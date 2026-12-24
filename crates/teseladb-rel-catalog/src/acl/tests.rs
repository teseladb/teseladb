//! The answers are those of the reference for the same roles and objects.

use super::*;
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::forms::{Form, PgAuthMembers};
use crate::testing::{kit_with, role};
use teseladb_rel_core::error::Severity;
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_auth_members;
use teseladb_rel_core::{FnCall, PgFn, Session, SqlError, SqlResult, states};
use teseladb_rel_testkit::Kit;

const L31: Oid = Oid(20_000);
const L31M: Oid = Oid(20_001);
const SPACED: Oid = Oid(20_002);
const NOWHERE: Oid = Oid(4_000_000);

/// What the hash of a number with a seed is given.
fn seeded(_: &mut Session, call: &mut FnCall) -> SqlResult<Option<Datum>> {
    assert_eq!((call.arg_i32(0)?, call.arg_i64(1)?), (28, 7));
    Ok(Some(7_554_665_200_119_081_400_i64.into()))
}

fn kit() -> Kit {
    let mut all = [functions(), crate::describe::functions()].concat();
    all.push(("hashint4extended", seeded as PgFn));
    let mut kit = kit_with(&all);
    let s = &mut kit.session;
    role(s, L31, "l31", false);
    role(s, L31M, "l31m", false);
    role(s, SPACED, "a b", false);
    let member = PgAuthMembers {
        oid: Oid(20_003),
        roleid: L31,
        member: L31M,
        grantor: BOOTSTRAP_SUPERUSER,
        admin_option: false,
        inherit_option: true,
        set_option: true,
    };
    s.catalog().insert(s, pg_auth_members::AUTH_MEM_RELATION_ID, member.row()).unwrap();
    crate::increment(s).unwrap();
    kit
}

fn call(s: &mut Session, function: Oid, args: &[Datum]) -> SqlResult<Option<Datum>> {
    let args: Vec<_> = args.iter().cloned().map(Some).collect();
    s.call(function, Oid::INVALID, &args)
}

fn texts(args: &[&str]) -> Vec<Datum> {
    args.iter().map(|a| Datum::from(*a)).collect()
}

fn make(s: &mut Session, grantee: Oid, grantor: Oid, text: &str, option: bool) -> SqlResult<Datum> {
    let args = [grantee.into(), grantor.into(), text.into(), option.into()];
    call(s, f::F_MAKEACLITEM, &args).map(Option::unwrap)
}

#[test]
fn an_entry_reads_and_writes_as_in_the_reference() {
    let mut kit = kit();
    let s = &mut kit.session;
    for (text, want) in [
        ("l31=r*w/\"a b\"", "l31=r*w/\"a b\""),
        ("\"a b\"=X*U/l31m", "\"a b\"=X*U/l31m"),
        ("=UC/\"a b\"", "=UC/\"a b\""),
        (" user l31 =r/ l31 ", "l31=r/l31"),
        ("group l31=r/l31", "l31=r/l31"),
        ("=/l31", "=/l31"),
    ] {
        let item = call(s, f::F_ACLITEMIN, &texts(&[text])).unwrap().unwrap();
        let back = call(s, f::F_ACLITEMOUT, &[item]).unwrap().unwrap();
        assert_eq!(back.as_str().unwrap(), want);
    }
    let long = "0123456789".repeat(7);
    let long = format!("{}=r/l31", &long[..64]);
    let hint = "ACL key word must be \"group\" or \"user\".";
    let bad = states::INVALID_TEXT_REPRESENTATION;
    for (text, code, message, hint) in [
        ("foo l31=r/l31", bad, "unrecognized key word: \"foo\"", hint),
        ("user =r/l31", states::UNDEFINED_OBJECT, "role \"user\" does not exist", ""),
        ("l31", bad, "unrecognized key word: \"l31\"", hint),
        ("user l31", bad, "missing \"=\" sign", ""),
        ("l31=q/l31", bad, "invalid mode character: must be one of \"arwdDxtXUCTcsAm\"", ""),
        ("l31=r/", bad, "a name must follow the \"/\" sign", ""),
        ("l31=r/l31 x", bad, "extra garbage at the end of the ACL specification", ""),
        ("nobody=r/l31", states::UNDEFINED_OBJECT, "role \"nobody\" does not exist", ""),
        ("l31=r/nobody", states::UNDEFINED_OBJECT, "role \"nobody\" does not exist", ""),
        (&*long, states::NAME_TOO_LONG, "identifier too long", ""),
    ] {
        let error = read_item(s, text).unwrap().unwrap_err();
        let got = (error.code, &*error.message, error.fields.hint.as_deref().unwrap_or_default());
        assert_eq!(got, (code, message, hint), "{text}");
    }
}

#[test]
fn an_entry_without_a_grantor_is_of_the_first_role() {
    let mut kit = kit();
    let item = read_item(&mut kit.session, "=r").unwrap().unwrap();
    assert_eq!((item.grantee, item.grantor), (PUBLIC, BOOTSTRAP_SUPERUSER));
    let notices = kit.notices.borrow();
    assert_eq!(notices[0].severity, Severity::Warning);
    assert_eq!(notices[0].message, "defaulting grantor to user ID 10");
}

#[test]
fn entries_are_made_compared_and_hashed() {
    let mut kit = kit();
    let s = &mut kit.session;
    let ten = BOOTSTRAP_SUPERUSER;
    let [upper, lower] = ["SELECT", "select"].map(|t| make(s, ten, ten, t, true).unwrap());
    assert_eq!(call(s, f::F_ACLITEMEQ, &[upper, lower]).unwrap(), Some(true.into()));
    let item = make(s, PUBLIC, L31, " select , Insert,temp", false).unwrap();
    assert_eq!(
        write_item(s, AclItem::from_bytes(item.as_bytes().unwrap()).unwrap()).unwrap(),
        "=arT/l31"
    );
    for text in ["SELECT, fake", ""] {
        let error = make(s, ten, ten, text, true).unwrap_err();
        assert_eq!(error.code, states::INVALID_PARAMETER_VALUE);
        let last = text.rsplit(", ").next().unwrap();
        assert_eq!(error.message, format!("unrecognized privilege type: \"{last}\""));
    }
    let item = make(s, Oid(16), ten, "SELECT", true).unwrap();
    assert_eq!(call(s, f::F_HASH_ACLITEM, std::slice::from_ref(&item)).unwrap(), Some(28.into()));
    for (seed, want) in [(0_i64, 28_i64), (7, 7_554_665_200_119_081_400)] {
        let got = call(s, f::F_HASH_ACLITEM_EXTENDED, &[item.clone(), seed.into()]).unwrap();
        assert_eq!(got, Some(want.into()));
    }
}

#[test]
fn each_kind_of_object_starts_with_its_privileges() {
    let mut kit = kit();
    let s = &mut kit.session;
    for (kind, want) in [
        (b'c', ""),
        (b'r', "16=arwdDxtm/16"),
        (b's', "16=rwU/16"),
        (b'd', "=Tc/16,16=CTc/16"),
        (b'f', "=X/16,16=X/16"),
        (b'l', "=U/16,16=U/16"),
        (b'L', "16=rw/16"),
        (b'n', "16=UC/16"),
        (b'p', "16=sA/16"),
        (b't', "16=C/16"),
        (b'F', "16=U/16"),
        (b'S', "16=U/16"),
        (b'T', "=U/16,16=U/16"),
    ] {
        let acl = call(s, f::F_ACLDEFAULT, &[Datum::Char(kind), Oid(16).into()]).unwrap().unwrap();
        let items = Acl::from_datum(&acl).unwrap().0;
        let items: Vec<_> = items.into_iter().map(|i| write_item(s, i).unwrap()).collect();
        assert_eq!(items.join(","), want);
    }
    let error = call(s, f::F_ACLDEFAULT, &[Datum::Char(b'z'), Oid(16).into()]).unwrap_err();
    assert_eq!(error.message, "unrecognized object type abbreviation: z");
}

#[test]
fn a_list_contains_the_entries_that_ask_for_less() {
    let mut kit = kit();
    let s = &mut kit.session;
    let owner = Oid(16);
    let acl = call(s, f::F_ACLDEFAULT, &[Datum::Char(b'd'), owner.into()]).unwrap().unwrap();
    for (who, text, option, want) in [
        (PUBLIC, "TEMP", false, true),
        (PUBLIC, "CREATE", false, false),
        (owner, "CREATE", true, false),
    ] {
        let item = make(s, who, owner, text, option).unwrap();
        let got = call(s, f::F_ACLCONTAINS, &[acl.clone(), item]).unwrap();
        assert_eq!(got, Some(want.into()));
    }
    let error = call(s, f::F_ACLINSERT, &[acl.clone(), acl]).unwrap_err();
    let want = (states::FEATURE_NOT_SUPPORTED, "aclinsert is no longer supported");
    assert_eq!((error.code, &*error.message), want);
}

/// The answers to a question by the names of a role and of an object.
fn asks(s: &mut Session, function: Oid, cases: &[(&[&str], bool)]) {
    for (args, want) in cases {
        let got = call(s, function, &texts(args)).unwrap();
        assert_eq!(got, Some((*want).into()), "{args:?}");
    }
}

/// The error of a question.
fn fails(s: &mut Session, function: Oid, args: &[&str]) -> SqlError {
    call(s, function, &texts(args)).unwrap_err()
}

#[test]
fn a_role_has_the_privileges_of_a_new_cluster() {
    let mut kit = kit();
    let s = &mut kit.session;
    asks(
        s,
        f::F_HAS_TABLE_PRIVILEGE_NAME_TEXT_TEXT,
        &[
            (&["l31", "pg_authid", "select"], false),
            (&["l31", "pg_class", "select"], true),
            (&["l31", "pg_class", "insert, select"], true),
            (&["public", "pg_class", "select"], true),
            (&["l31", "pg_class", "SELECT WITH GRANT OPTION"], false),
        ],
    );
    asks(
        s,
        f::F_HAS_COLUMN_PRIVILEGE_NAME_TEXT_TEXT_TEXT,
        &[
            (&["l31", "pg_class", "relname", "select"], true),
            (&["l31", "pg_authid", "rolname", "select"], false),
        ],
    );
    asks(
        s,
        f::F_HAS_ANY_COLUMN_PRIVILEGE_NAME_TEXT_TEXT,
        &[
            (&["l31", "pg_class", "select"], true),
            (&["l31", "pg_authid", "select"], false),
            (&["l31", "pg_subscription", "select"], true),
        ],
    );
    asks(
        s,
        f::F_HAS_SCHEMA_PRIVILEGE_NAME_TEXT_TEXT,
        &[(&["l31", "pg_catalog", "usage"], true), (&["l31", "pg_catalog", "create"], false)],
    );
    asks(
        s,
        f::F_HAS_LANGUAGE_PRIVILEGE_NAME_TEXT_TEXT,
        &[(&["l31", "internal", "usage"], true), (&["l31", "sql", "usage"], true)],
    );
    asks(
        s,
        f::F_HAS_TABLESPACE_PRIVILEGE_NAME_TEXT_TEXT,
        &[(&["l31", "pg_default", "create"], false)],
    );
    asks(s, f::F_HAS_PARAMETER_PRIVILEGE_NAME_TEXT_TEXT, &[(&["l31", "work_mem", "set"], false)]);
    asks(
        s,
        f::F_PG_HAS_ROLE_NAME_NAME_TEXT,
        &[
            (&["l31m", "l31", "member"], true),
            (&["l31m", "l31", "usage"], true),
            (&["l31m", "l31", "set"], true),
            (&["l31m", "l31", "member with admin option"], false),
            (&["l31", "l31m", "member"], false),
        ],
    );
}

#[test]
fn an_identifier_of_nothing_has_no_answer() {
    let mut kit = kit();
    let s = &mut kit.session;
    for (function, text) in [
        (f::F_HAS_TABLE_PRIVILEGE_OID_OID_TEXT, "select"),
        (f::F_HAS_ANY_COLUMN_PRIVILEGE_OID_OID_TEXT, "select"),
        (f::F_HAS_SCHEMA_PRIVILEGE_OID_OID_TEXT, "usage"),
        (f::F_HAS_LANGUAGE_PRIVILEGE_OID_OID_TEXT, "usage"),
        (f::F_HAS_TABLESPACE_PRIVILEGE_OID_OID_TEXT, "create"),
        (f::F_HAS_LARGEOBJECT_PRIVILEGE_OID_OID_TEXT, "select"),
    ] {
        let got = call(s, function, &[L31.into(), NOWHERE.into(), text.into()]).unwrap();
        assert_eq!(got, None, "{function}");
    }
    let class = Oid(1259);
    for (table, column) in [(class, 99_i16), (NOWHERE, 1)] {
        let args = [L31.into(), table.into(), column.into(), "select".into()];
        assert_eq!(call(s, f::F_HAS_COLUMN_PRIVILEGE_OID_OID_INT2_TEXT, &args).unwrap(), None);
    }
    let args = [L31.into(), NOWHERE.into(), "x".into(), "select".into()];
    assert_eq!(call(s, f::F_HAS_COLUMN_PRIVILEGE_OID_OID_TEXT_TEXT, &args).unwrap(), None);
}

#[test]
fn a_name_of_nothing_is_an_error_and_so_is_a_privilege_of_another_kind() {
    let mut kit = kit();
    let s = &mut kit.session;
    let table = f::F_HAS_TABLE_PRIVILEGE_NAME_TEXT_TEXT;
    let sequence = f::F_HAS_SEQUENCE_PRIVILEGE_NAME_TEXT_TEXT;
    let bad = states::INVALID_PARAMETER_VALUE;
    let none = states::UNDEFINED_OBJECT;
    let cases: [(Oid, &[&str], _, &str); 12] = [
        (table, &["nobody", "pg_class", "select"], none, "role \"nobody\" does not exist"),
        (
            table,
            &["l31", "nope", "select"],
            states::UNDEFINED_TABLE,
            "relation \"nope\" does not exist",
        ),
        (table, &["l31", "pg_class", "sel"], bad, "unrecognized privilege type: \"sel\""),
        (
            table,
            &["l31", "nope", "sel"],
            states::UNDEFINED_TABLE,
            "relation \"nope\" does not exist",
        ),
        (sequence, &["l31", "nope", "sel"], bad, "unrecognized privilege type: \"sel\""),
        (
            sequence,
            &["l31", "pg_class", "select"],
            states::WRONG_OBJECT_TYPE,
            "\"pg_class\" is not a sequence",
        ),
        (
            f::F_HAS_COLUMN_PRIVILEGE_NAME_TEXT_TEXT_TEXT,
            &["l31", "pg_class", "nope", "select"],
            states::UNDEFINED_COLUMN,
            "column \"nope\" of relation \"pg_class\" does not exist",
        ),
        (
            f::F_HAS_SCHEMA_PRIVILEGE_NAME_TEXT_TEXT,
            &["l31", "nope", "usage"],
            states::UNDEFINED_SCHEMA,
            "schema \"nope\" does not exist",
        ),
        (
            f::F_HAS_LANGUAGE_PRIVILEGE_NAME_TEXT_TEXT,
            &["l31", "nope", "usage"],
            none,
            "language \"nope\" does not exist",
        ),
        (
            f::F_HAS_TABLESPACE_PRIVILEGE_NAME_TEXT_TEXT,
            &["l31", "nope", "create"],
            none,
            "tablespace \"nope\" does not exist",
        ),
        (
            f::F_PG_HAS_ROLE_NAME_NAME_TEXT,
            &["public", "l31", "member"],
            none,
            "role \"public\" does not exist",
        ),
        (
            f::F_PG_HAS_ROLE_NAME_NAME_TEXT,
            &["l31m", "l31", "select"],
            bad,
            "unrecognized privilege type: \"select\"",
        ),
    ];
    for (function, args, code, message) in cases {
        let error = fails(s, function, args);
        assert_eq!((error.code, &*error.message), (code, message), "{args:?}");
    }
}
