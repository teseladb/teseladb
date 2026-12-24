use teseladb_rel_catalog::forms::{Form, PgAmop, PgAmproc, PgOpclass, PgOpfamily};
use teseladb_rel_core::functions as f;
use teseladb_rel_core::ids::pg_type::{BOXOID, INT4ARRAYOID, INT4OID, INT8OID, TEXTOID};
use teseladb_rel_core::ids::{pg_am, pg_amop, pg_opclass};
use teseladb_rel_core::{FnTable, Oid};

use super::validate;
use crate::kv::memory::MemoryKv;
use crate::testing::Db;

const PUBLIC: Oid = Oid(2200);
const OWNER: Oid = Oid(10);

fn db() -> Db {
    let mut functions = FnTable::default();
    teseladb_rel_data::register(&mut functions);
    crate::register(&mut functions);
    Db::with(&MemoryKv::new(), functions)
}

#[test]
fn every_class_there_is_from_the_start_is_right() {
    let mut db = db();
    let s = &mut db.kit.session;
    let classes = s.catalog().scan(s, pg_opclass::OPERATOR_CLASS_RELATION_ID, &[]).unwrap();
    assert!(classes.len() > 150);
    for class in classes {
        let class = PgOpclass::of(&class).unwrap();
        let valid = validate(s, class.oid).unwrap();
        let said: Vec<_> = db.kit.notices.take().into_iter().map(|n| n.message).collect();
        assert!(valid && said.is_empty(), "{} {}: {said:?}", class.opcname, class.oid);
    }
    let error = validate(s, Oid(1)).unwrap_err();
    assert_eq!(error.message, "cache lookup failed for operator class 1");
}

/// Makes a class with a family of its own, each operator and function of two types.
struct Class {
    method: Oid,
    name: &'static str,
    input: Oid,
    key: Oid,
    operators: Vec<(i16, Oid, Oid, Oid)>,
    functions: Vec<(i16, Oid)>,
}

impl Class {
    /// Whether it is right and what is said of it.
    fn check(self) -> (bool, Vec<String>) {
        let mut db = db();
        let s = &mut db.kit.session;
        let (oid, family) = (Oid(20_000), Oid(20_001));
        let row = PgOpfamily {
            oid: family,
            opfmethod: self.method,
            opfname: self.name.into(),
            opfnamespace: PUBLIC,
            opfowner: OWNER,
        };
        s.catalog().insert(s, PgOpfamily::CATALOG, row.row()).unwrap();
        let row = PgOpclass {
            oid,
            opcmethod: self.method,
            opcname: self.name.into(),
            opcnamespace: PUBLIC,
            opcowner: OWNER,
            opcfamily: family,
            opcintype: self.input,
            opcdefault: false,
            opckeytype: self.key,
        };
        s.catalog().insert(s, PgOpclass::CATALOG, row.row()).unwrap();
        for (i, (strategy, left, right, operator)) in self.operators.into_iter().enumerate() {
            let row = PgAmop {
                oid: Oid(20_100 + i as u32),
                amopfamily: family,
                amoplefttype: left,
                amoprighttype: right,
                amopstrategy: strategy,
                amoppurpose: pg_amop::AMOP_SEARCH,
                amopopr: operator,
                amopmethod: self.method,
                amopsortfamily: Oid::INVALID,
            };
            s.catalog().insert(s, PgAmop::CATALOG, row.row()).unwrap();
        }
        for (i, (number, function)) in self.functions.into_iter().enumerate() {
            let row = PgAmproc {
                oid: Oid(20_200 + i as u32),
                amprocfamily: family,
                amproclefttype: self.input,
                amprocrighttype: self.input,
                amprocnum: number,
                amproc: function,
            };
            s.catalog().insert(s, PgAmproc::CATALOG, row.row()).unwrap();
        }
        let valid = validate(s, oid).unwrap();
        (valid, db.kit.notices.take().into_iter().map(|n| n.message.to_string()).collect())
    }
}

/// `<`, `=` and `>` of two integers, and `>` of an integer and a larger one.
const LESS: Oid = Oid(97);
const EQUAL: Oid = Oid(96);
const GREATER_THAN_LARGE: Oid = Oid(76);

/// The messages are those of the server of the reference for the same classes.
#[test]
fn what_a_class_lacks_is_said() {
    let family = |method: &str, name: &str, what: &str| {
        format!("operator family \"{name}\" of access method {method} {what}")
    };
    let class = |method: &str, name: &str, what: &str| {
        format!("operator class \"{name}\" of access method {method} {what}")
    };
    let btree = Class {
        method: pg_am::BTREE_AM_OID,
        name: "fb",
        input: INT4OID,
        key: Oid::INVALID,
        operators: vec![(1, INT4OID, INT4OID, LESS), (5, INT4OID, INT8OID, GREATER_THAN_LARGE)],
        functions: vec![(1, f::F_BTINT4CMP)],
    };
    let wanted = [
        "is missing operator(s) for types integer and bigint",
        "is missing support function for types integer and bigint",
        "is missing operator(s) for types integer and integer",
        "is missing cross-type operator(s)",
    ];
    assert_eq!(btree.check(), (false, wanted.map(|w| family("btree", "fb", w)).to_vec()));

    let hash = Class {
        method: pg_am::HASH_AM_OID,
        name: "oh",
        input: INT4OID,
        key: Oid::INVALID,
        operators: vec![(1, INT4OID, INT4OID, EQUAL)],
        functions: vec![],
    };
    let wanted = [
        "lacks support function for operator =(integer,integer)",
        "is missing cross-type operator(s)",
    ];
    assert_eq!(hash.check(), (false, wanted.map(|w| family("hash", "oh", w)).to_vec()));

    let gist = Class {
        method: pg_am::GIST_AM_OID,
        name: "og",
        input: BOXOID,
        key: Oid::INVALID,
        operators: vec![(3, BOXOID, BOXOID, Oid(500))],
        functions: vec![(1, f::F_GIST_BOX_CONSISTENT)],
    };
    let wanted = [2, 5, 6, 7].map(|n| format!("is missing support function {n}"));
    assert_eq!(gist.check(), (false, wanted.map(|w| class("gist", "og", &w)).to_vec()));

    let arrays = teseladb_rel_core::ids::pg_type::ANYARRAYOID;
    let gin = Class {
        method: pg_am::GIN_AM_OID,
        name: "oi",
        input: INT4ARRAYOID,
        key: Oid::INVALID,
        operators: vec![(1, arrays, arrays, Oid(2750))],
        functions: vec![(2, f::F_GINARRAYEXTRACT_ANYARRAY_INTERNAL_INTERNAL)],
    };
    let wanted = ["is missing support function 3", "is missing support function 4 or 6"];
    assert_eq!(gin.check(), (false, wanted.map(|w| class("gin", "oi", w)).to_vec()));

    let spgist = Class {
        method: pg_am::SPGIST_AM_OID,
        name: "os",
        input: TEXTOID,
        key: INT4OID,
        operators: vec![(1, TEXTOID, TEXTOID, Oid(98))],
        functions: vec![(1, f::F_SPG_TEXT_CONFIG)],
    };
    let wanted = [2, 3, 4, 5, 6].map(|n| format!("is missing support function {n} for type text"));
    assert_eq!(spgist.check(), (false, wanted.map(|w| family("spgist", "os", &w)).to_vec()));

    let brin = Class {
        method: pg_am::BRIN_AM_OID,
        name: "oc",
        input: INT4OID,
        key: Oid::INVALID,
        operators: vec![(1, INT4OID, INT4OID, LESS)],
        functions: vec![(1, f::F_BRIN_MINMAX_OPCINFO)],
    };
    let wanted = [2, 3, 4].map(|n| format!("is missing support function {n}"));
    assert_eq!(brin.check(), (false, wanted.map(|w| class("brin", "oc", &w)).to_vec()));
}

#[test]
fn what_does_not_belong_in_a_class_is_said() {
    let wrong = Class {
        method: pg_am::BTREE_AM_OID,
        name: "w",
        input: INT4OID,
        key: Oid::INVALID,
        operators: vec![(9, INT4OID, INT4OID, GREATER_THAN_LARGE)],
        functions: vec![(1, f::F_HASHINT4), (9, f::F_BTINT4CMP)],
    };
    let wanted = [
        "contains function hashint4(integer) with wrong signature for support number 1",
        "contains function btint4cmp(integer,integer) with invalid support number 9",
        "contains operator >(integer,bigint) with invalid strategy number 9",
        "contains operator >(integer,bigint) with wrong signature",
        "is missing operator(s) for types integer and integer",
    ];
    let said = wanted.map(|w| format!("operator family \"w\" of access method btree {w}"));
    assert_eq!(wrong.check(), (false, said.to_vec()));
}
