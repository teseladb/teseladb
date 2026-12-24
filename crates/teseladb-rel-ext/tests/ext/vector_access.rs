//! What the access methods of `vector` say of themselves, and their variables against `pg_settings` of the reference.

use teseladb_rel_core::extension::{Setting, SettingChecks, SettingKind};
use teseladb_rel_core::ids::pg_type::BITOID;
use teseladb_rel_core::index_method::{
    DistanceMethod, DistanceType, ExtensionMethod, MethodAnswer, TypeAnswer,
};
use teseladb_rel_core::index_support::PLACEHOLDER;
use teseladb_rel_core::{Datum, Oid};
use teseladb_rel_ext::vector::EXTENSION;

use crate::common::{Library, int, text};

/// `name|setting|short_desc|extra_desc|context|vartype|min_val|max_val|enumvals` of the reference.
const SETTINGS: &str = "\
hnsw.ef_search|40|Sets the size of the dynamic candidate list for search||user|integer|1|1000|
hnsw.iterative_scan|strict_order|Sets the mode for iterative scans||user|enum|||{off,relaxed_order,strict_order}
hnsw.max_scan_tuples|20000|Sets the max number of tuples to visit for iterative scans||user|integer|1|2147483647|
hnsw.scan_mem_multiplier|1|Sets the multiple of work_mem to use for iterative scans||user|real|1|1000|
ivfflat.iterative_scan|off|Sets the mode for iterative scans||user|enum|||{off,relaxed_order}
ivfflat.max_probes|32768|Sets the max number of probes for iterative scans||user|integer|1|32768|
ivfflat.probes|-1|Sets the number of probes|-1 means use sqrt(lists).|user|integer|-1|32768|";

fn line(setting: &Setting) -> String {
    let (first, kind, limits) = match setting.kind {
        SettingKind::Int { default, min, max } => {
            (default.to_string(), "integer", format!("{min}|{max}|"))
        }
        SettingKind::Real { default, min, max } => {
            (default.to_string(), "real", format!("{min}|{max}|"))
        }
        SettingKind::Enum { default, values } => {
            (default.to_owned(), "enum", format!("||{{{}}}", values.join(",")))
        }
        kind => panic!("a variable of the kind {kind:?}"),
    };
    let (name, short, long) = (setting.name, setting.short, setting.long.unwrap_or_default());
    format!("{name}|{first}|{short}|{long}|{}|{kind}|{limits}", setting.context)
}

#[test]
fn the_variables_are_those_of_the_reference() {
    let mut given: Vec<_> = EXTENSION.settings.iter().map(line).collect();
    given.sort_unstable();
    assert_eq!(given.join("\n"), SETTINGS);
}

#[test]
fn the_probes_are_not_none() {
    let mut l = Library::new(&EXTENSION);
    teseladb_rel_ext::prepare(&mut l.kit.session);
    let checks = &l.kit.session.slot::<SettingChecks>().0;
    let (_, check) = checks.iter().find(|(name, _)| *name == "ivfflat.probes").unwrap();
    assert_eq!(["-1", "0", "7"].map(|v| check(v).is_ok()), [true, false, true]);
}

fn method(l: &mut Library, handler: &str) -> DistanceMethod {
    let args = [Some(PLACEHOLDER)];
    let made = l.support(handler, &args, Oid::INVALID, &None, MethodAnswer(None));
    match made.unwrap().1.0 {
        Some(ExtensionMethod::Distance(method)) => method,
        other => panic!("{other:?}"),
    }
}

fn kind(l: &mut Library, function: &str) -> DistanceType {
    l.support(function, &[None], Oid::INVALID, &None, TypeAnswer(None)).unwrap().1.0.unwrap()
}

#[test]
fn the_methods_have_their_options() {
    let l = &mut Library::new(&EXTENSION);
    let (hnsw, ivfflat) = (method(l, "hnswhandler"), method(l, "ivfflathandler"));
    let options = |m: &DistanceMethod| {
        m.options.iter().map(|o| (o.name, o.default, o.range)).collect::<Vec<_>>()
    };
    assert_eq!(options(&hnsw), [("m", 16, (2, 100)), ("ef_construction", 64, (4, 1000))]);
    assert_eq!(options(&ivfflat), [("lists", 100, (1, 32768))]);
    assert!((hnsw.check)(&[16, 32]).is_ok() && (ivfflat.check)(&[1]).is_ok());
    let error = (hnsw.check)(&[16, 31]).unwrap_err();
    assert_eq!(error.message, "ef_construction must be greater than or equal to 2 * m");

    // The list of candidates only ends a scan that does not go on after it.
    let s = &mut l.kit.session;
    assert_eq!(((hnsw.limit)(s), (ivfflat.limit)(s)), (None, None));
    s.guc.set("hnsw.iterative_scan", "off");
    assert_eq!((hnsw.limit)(s), Some(40));
    s.guc.set("hnsw.ef_search", "7");
    assert_eq!((hnsw.limit)(s), Some(7));
}

#[test]
fn the_types_know_their_values() {
    let l = &mut Library::new(&EXTENSION);
    let mut read = |name: &str, value: &str| {
        l.call(&format!("{name}_in"), &[text(value), int(0), int(-1)], &[]).unwrap().unwrap()
    };
    let (dense, half) = (read("vector", "[3,4]"), read("halfvec", "[3,4]"));
    let sparse = read("sparsevec", "{1:3,3:4}/5");
    let many: Vec<_> = (1..=1001).map(|i| format!("{i}:1")).collect();
    let few = read("sparsevec", &format!("{{{}}}/2000", many[1..].join(",")));
    let many = read("sparsevec", &format!("{{{}}}/2000", many.join(",")));
    let bits = l.read(BITOID, "10110");

    let of_method = method(l, "hnswhandler").default_type;
    let mut sees = |name: &str, kind: DistanceType, most, value: &Datum, one: Option<&str>| {
        let dimensions = (kind.dimensions)(value).unwrap();
        let unit = kind.normalized.map(|n| n(value).unwrap());
        let unit = unit.map(|u| l.call(&format!("{name}_out"), &[Some(u)], &[]).unwrap().unwrap());
        assert_eq!((kind.name, kind.most), (name, most));
        assert_eq!(unit.as_ref().map(|u| u.as_str().unwrap()), one);
        dimensions
    };
    assert_eq!(sees("vector", of_method, 2000, &dense, Some("[0.6,0.8]")), 2);
    for method in ["hnsw", "ivfflat"] {
        let l = &mut Library::new(&EXTENSION);
        let of_half = kind(l, &format!("{method}_halfvec_support"));
        assert_eq!(sees("halfvec", of_half, 4000, &half, Some("[0.60009766,0.7998047]")), 2);
        let of_bits = kind(l, &format!("{method}_bit_support"));
        assert_eq!(sees("bit", of_bits, 64_000, &bits, None), 5);
    }
    let of_sparse = kind(&mut Library::new(&EXTENSION), "hnsw_sparsevec_support");
    let unit = Some("{1:0.6,3:0.8}/5");
    assert_eq!(sees("sparsevec", of_sparse, 1_000_000_000, &sparse, unit), 5);
    let check = of_sparse.check.unwrap();
    assert!(check(&few).is_ok());
    let error = check(&many).unwrap_err();
    assert_eq!(
        (error.code.as_str(), &*error.message),
        ("54000", "sparsevec cannot have more than 1000 non-zero elements for hnsw index",)
    );
}

#[test]
fn a_scan_looks_at_a_part_of_the_index_before_its_first_row() {
    let l = &mut Library::new(&EXTENSION);
    let (hnsw, ivfflat) = (method(l, "hnswhandler"), method(l, "ivfflathandler"));
    let s = &mut l.kit.session;
    // Three layers of 16 rows, and 498.76 of the last one.
    let of_graph = (hnsw.first)(s, &hnsw.values(&[]), 10_000.0);
    assert!((of_graph - 0.054_676).abs() < 1e-5, "{of_graph}");
    assert_eq!([0.0, 20.0].map(|rows| (hnsw.first)(s, &[16, 64], rows)), [1.0, 1.0]);
    s.guc.set("hnsw.ef_search", "400");
    assert!((hnsw.first)(s, &[16, 64], 10_000.0) > of_graph);
    // By itself it looks at as many lists as the root of how many there are, rounded.
    assert_eq!((ivfflat.first)(s, &ivfflat.values(&[]), 1.0), 0.1);
    let three = ivfflat.values(&[("lists".to_owned(), "3".to_owned())]);
    assert_eq!((ivfflat.first)(s, &three, 1.0), 2.0 / 3.0);
    s.guc.set("ivfflat.probes", "7");
    assert_eq!([&[100][..], &three].map(|o| (ivfflat.first)(s, o, 1.0)), [0.07, 1.0]);
    assert_eq!((hnsw.in_order, ivfflat.in_order), (0.0, 0.5));
}
