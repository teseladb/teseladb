use super::*;
use crate::bootstrap::BOOTSTRAP_SUPERUSER;
use crate::forms::{Form, PgClass, PgOperator, PgProc, Vector};
use crate::known::{PG_CATALOG_NAMESPACE, PG_PUBLIC_NAMESPACE};
use crate::testing::{kit, role};
use teseladb_rel_core::ids::{pg_class, pg_collation, pg_operator, pg_proc, pg_type as t};
use teseladb_rel_core::services::Isolation;
use teseladb_rel_core::{Datum, Oid, Session, SqlError};
use teseladb_rel_nodes::{Node, RangeVar};

fn names(names: &[&str]) -> Vec<Node> {
    names.iter().map(|n| Node::string(*n)).collect()
}

fn schema(s: &mut Session, name: &str) -> Oid {
    let oid = create(s, name, BOOTSTRAP_SUPERUSER).unwrap();
    crate::increment(s).unwrap();
    oid
}

fn table(s: &mut Session, oid: u32, name: &str, schema: Oid) -> Oid {
    let row = PgClass {
        oid: Oid(oid),
        relname: name.to_owned(),
        relnamespace: schema,
        relowner: BOOTSTRAP_SUPERUSER,
        relkind: pg_class::RELKIND_RELATION,
        relpersistence: pg_class::RELPERSISTENCE_PERMANENT,
        ..PgClass::default()
    };
    s.catalog().insert(s, PgClass::CATALOG, row.row()).unwrap();
    crate::increment(s).unwrap();
    Oid(oid)
}

fn function(oid: u32, name: &str, schema: Oid, args: &[Oid]) -> PgProc {
    PgProc {
        oid: Oid(oid),
        proname: name.to_owned(),
        pronamespace: schema,
        proowner: BOOTSTRAP_SUPERUSER,
        prokind: pg_proc::PROKIND_FUNCTION,
        pronargs: args.len() as i16,
        prorettype: t::INT4OID,
        proargtypes: Vector(args.to_vec()),
        ..PgProc::default()
    }
}

fn add(s: &mut Session, functions: &[PgProc]) {
    for f in functions {
        s.catalog().insert(s, PgProc::CATALOG, f.row()).unwrap();
    }
    crate::increment(s).unwrap();
}

fn var(schema: Option<&str>, name: &str) -> RangeVar {
    let mut parts: Vec<&str> = schema.into_iter().collect();
    parts.push(name);
    range_var(&names(&parts)).unwrap()
}

fn told<T: std::fmt::Debug>(result: Result<T, SqlError>) -> String {
    result.unwrap_err().message.to_string()
}

#[test]
fn a_list_of_names_is_cut_at_its_separators() {
    let cut = |text| split_identifiers(text, ',');
    let owned = |names: &[&str]| Some(names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>());
    assert_eq!(cut(""), owned(&[]));
    assert_eq!(cut(" A , \"B c\" ,\"d\"\"e\""), owned(&["a", "B c", "d\"e"]));
    assert_eq!(cut("\"\", a"), owned(&["", "a"]));
    for wrong in ["a,", ",a", "a b", "\"a", "a,,b"] {
        assert_eq!(cut(wrong), None, "{wrong}");
    }
    let long = "x".repeat(70);
    assert_eq!(cut(&long).unwrap()[0].len(), 63);
    assert!(check_search_path("\"$user\", public") && !check_search_path("a b"));
}

#[test]
fn a_name_without_a_schema_is_looked_for_along_the_path() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (a, b) = (schema(s, "a"), schema(s, "b"));
    let (in_a, in_b) = (table(s, 20001, "t", a), table(s, 20002, "t", b));
    assert_eq!(relation_by_name(s, "t").unwrap(), Oid::INVALID);
    s.guc.set("search_path", "nothing, a, b");
    assert_eq!(fetch_search_path(s, true).unwrap(), [PG_CATALOG_NAMESPACE, a, b]);
    assert_eq!(fetch_search_path(s, false).unwrap(), [a, b]);
    assert_eq!(creation_namespace(s, None).unwrap(), a);
    assert_eq!(relation_by_name(s, "t").unwrap(), in_a);
    assert_eq!(relation_by_name(s, "pg_class").unwrap(), PgClass::CATALOG);
    let visible = |s: &mut Session, oid| is_visible(s, PgClass::CATALOG, oid).unwrap();
    assert!(visible(s, in_a) && !visible(s, in_b) && visible(s, PgClass::CATALOG));
    let before = path_matcher(s).unwrap();
    s.guc.set("search_path", "b, a");
    assert!(!before.matches(s).unwrap());
    assert_eq!(relation_by_name(s, "t").unwrap(), in_b);
    s.guc.set("search_path", "a, b");
    assert!(before.matches(s).unwrap());
    // A relation of the path with the name of a catalog hides nothing unless its schema is written first.
    let hides = table(s, 20003, "pg_class", a);
    assert_eq!(relation_by_name(s, "pg_class").unwrap(), PgClass::CATALOG);
    s.guc.set("search_path", "a, pg_catalog");
    assert_eq!(relation_by_name(s, "pg_class").unwrap(), hides);
    s.guc.set("search_path", "");
    assert_eq!(told(creation_namespace(s, None)), "no schema has been selected to create in");
    assert_eq!(is_visible_or_missing(s, PgClass::CATALOG, Oid(1)).unwrap(), None);
}

#[test]
fn a_schema_the_role_cannot_use_is_left_out_of_the_path() {
    let mut kit = kit();
    let s = &mut kit.session;
    let own = schema(s, "ana");
    table(s, 20001, "t", own);
    role(s, Oid(20100), "ana", false);
    crate::increment(s).unwrap();
    s.user = Oid(20100);
    assert_eq!(fetch_search_path(s, false).unwrap(), [PG_PUBLIC_NAMESPACE]);
    let lookup = Lookup::default();
    let error = range_var_relid(s, &var(Some("ana"), "t"), lookup, None).unwrap_err();
    assert_eq!(error.message, "permission denied for schema ana");
    assert_eq!(told(lookup_creation_namespace(s, "public")), "permission denied for schema public");
    s.user = BOOTSTRAP_SUPERUSER;
    assert!(range_var_relid(s, &var(Some("ana"), "t"), lookup, None).unwrap().is_valid());
}

#[test]
fn the_names_with_too_many_parts_are_told() {
    let mut kit = kit();
    let s = &mut kit.session;
    let four = names(&["a", "b", "c", "d"]);
    let text = "improper qualified name (too many dotted names): a.b.c.d";
    assert_eq!(told(qualified_name(s, &four)), text);
    let text = "improper relation name (too many dotted names): a.b.c.d";
    assert_eq!(told(range_var(&four)), text);
    let other = names(&["other", "b", "c"]);
    let text = "cross-database references are not implemented: other.b.c";
    assert_eq!(told(qualified_name(s, &other)), text);
    let lookup = Lookup::default();
    let text = "cross-database references are not implemented: \"other.b.c\"";
    assert_eq!(told(range_var_relid(s, &range_var(&other).unwrap(), lookup, None)), text);
    let text = "relation \"no.t\" does not exist";
    let ok = Lookup { missing_ok: true, ..lookup };
    assert_eq!(range_var_relid(s, &var(Some("no"), "t"), ok, None).unwrap(), Oid::INVALID);
    assert_eq!(
        told(range_var_relid(s, &var(Some("no"), "t"), lookup, None)),
        "schema \"no\" does not exist"
    );
    schema(s, "no");
    assert_eq!(told(range_var_relid(s, &var(Some("no"), "t"), lookup, None)), text);
}

#[test]
fn the_temporary_schema_is_made_on_its_first_use_and_goes_with_its_transaction() {
    let mut kit = kit();
    let s = &mut kit.session;
    let missing = told(lookup_explicit_namespace(s, "pg_temp", false));
    assert_eq!(missing, "schema \"pg_temp\" does not exist");
    let txn = s.txn();
    txn.begin(s, Isolation::ReadCommitted, false, false).unwrap();
    let first = access_temp_namespace(s).unwrap();
    assert!(is_temp_namespace(s, first.schema) && is_temp_or_toast_namespace(s, first.toast));
    txn.rollback(s).unwrap();
    assert!(!fetch_search_path(s, true).unwrap().contains(&first.schema));
    let own = access_temp_namespace(s).unwrap();
    assert_ne!(own, first);
    assert_eq!(fetch_search_path(s, true).unwrap()[0], own.schema);
    // It hides the other tables and it is where nothing is created without saying so.
    let (public, temp) =
        (table(s, 20001, "t", PG_PUBLIC_NAMESPACE), table(s, 20002, "t", own.schema));
    assert_eq!(relation_by_name(s, "t").unwrap(), temp);
    assert!(!is_visible(s, PgClass::CATALOG, public).unwrap());
    assert_eq!(creation_namespace(s, None).unwrap(), PG_PUBLIC_NAMESPACE);
    assert_eq!(creation_namespace(s, Some("pg_temp")).unwrap(), own.schema);
    assert_eq!(temp_namespaces(s).unwrap().len(), 2);
    let text = "cannot move objects into or out of temporary schemas";
    assert_eq!(told(check_set_namespace(s, PG_PUBLIC_NAMESPACE, own.schema)), text);
}

#[test]
fn the_persistence_of_a_relation_goes_with_its_schema() {
    let mut kit = kit();
    let s = &mut kit.session;
    let own = access_temp_namespace(s).unwrap().schema;
    let other = schema(s, "pg_temp_7");
    assert!(is_other_temp_namespace(s, other).unwrap());
    let public = PG_PUBLIC_NAMESPACE;
    assert_eq!(adjust_persistence(s, b'p', own).unwrap(), b't');
    assert_eq!(adjust_persistence(s, b'u', public).unwrap(), b'u');
    let text = "cannot create relations in temporary schemas of other sessions";
    assert_eq!(told(adjust_persistence(s, b'p', other)), text);
    assert_eq!(told(adjust_persistence(s, b't', other)), text);
    let text = "cannot create temporary relation in non-temporary schema";
    assert_eq!(told(adjust_persistence(s, b't', public)), text);
    let text = "only temporary relations may be created in temporary schemas";
    assert_eq!(told(adjust_persistence(s, b'u', own)), text);
}

#[test]
fn a_function_is_looked_for_by_its_arguments() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (int, text) = (t::INT4OID, t::TEXTOID);
    let a = schema(s, "a");
    let public = PG_PUBLIC_NAMESPACE;
    let variadic =
        PgProc { provariadic: int, ..function(20003, "f", public, &[text, t::INT4ARRAYOID]) };
    let defaults = PgProc { pronargdefaults: 1, ..function(20004, "g", public, &[int, text]) };
    let named = PgProc {
        proargnames: Some(vec!["x".into(), "y".into(), "z".into()]),
        pronargdefaults: 1,
        ..function(20005, "h", public, &[int, text, t::BOOLOID])
    };
    let rows = [
        function(20001, "f", public, &[int]),
        function(20002, "f", a, &[int]),
        variadic,
        defaults,
        named,
    ];
    add(s, &rows);
    s.guc.set("search_path", "a, public");
    let f = names(&["f"]);
    let one = FunctionSearch { nargs: Some(1), ..FunctionSearch::default() };
    // The first schema of the path hides the other.
    let found = function_candidates(s, &f, one).unwrap();
    assert_eq!(found.list.iter().map(|c| c.oid).collect::<Vec<_>>(), [Oid(20002)]);
    assert_eq!(found.flags, FGC_NAME_EXISTS | FGC_NAME_VISIBLE | FGC_ARGCOUNT_MATCH);
    let spread = FunctionSearch { nargs: Some(4), expand_variadic: true, ..one };
    let found = function_candidates(s, &f, spread).unwrap().list;
    assert_eq!((found.len(), found[0].variadic, found[0].nominal), (1, 3, 2));
    assert_eq!(found[0].args, [text, int, int, int]);
    let g = names(&["public", "g"]);
    let found = function_candidates(s, &g, one).unwrap();
    assert!(found.list.is_empty() && found.flags & FGC_ARGCOUNT_MATCH == 0);
    assert!(found.flags & FGC_SCHEMA_EXISTS != 0);
    let short = FunctionSearch { expand_defaults: true, ..one };
    let found = function_candidates(s, &g, short).unwrap().list;
    assert_eq!((found[0].oid, found[0].defaults), (Oid(20004), 1));
    let none = function_candidates(s, &names(&["nothing"]), one).unwrap();
    assert_eq!((none.list.len(), none.flags), (0, 0));
    let hidden = names(&["a", "g"]);
    let found = function_candidates(s, &hidden, one).unwrap();
    assert_eq!(found.flags, FGC_SCHEMA_GIVEN | FGC_SCHEMA_EXISTS | FGC_NAME_EXISTS);
}

#[test]
fn a_call_with_names_puts_its_arguments_in_their_place() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (int, text, boolean) = (t::INT4OID, t::TEXTOID, t::BOOLOID);
    let named = PgProc {
        proargnames: Some(vec!["x".into(), "y".into(), "z".into()]),
        pronargdefaults: 1,
        ..function(20005, "h", PG_PUBLIC_NAMESPACE, &[int, text, boolean])
    };
    add(s, &[named]);
    let h = names(&["h"]);
    let mut call = |given: usize, by_name: &[&str]| {
        let by_name: Vec<String> = by_name.iter().map(|n| (*n).to_owned()).collect();
        let search = FunctionSearch {
            nargs: Some(given),
            names: &by_name,
            expand_defaults: true,
            ..FunctionSearch::default()
        };
        function_candidates(s, &h, search).unwrap()
    };
    let found = call(2, &["y", "x"]).list;
    assert_eq!(found[0].numbers.as_deref(), Some(&[1, 0, 2][..]));
    assert_eq!((found[0].args.as_slice(), found[0].defaults), (&[text, int, boolean][..], 1));
    let base = FGC_NAME_EXISTS | FGC_NAME_VISIBLE | FGC_ARGCOUNT_MATCH;
    assert_eq!(call(2, &["y", "w"]).flags, base);
    // The one given by its place is given again by its name.
    assert_eq!(call(2, &["x"]).flags, base | FGC_ARGNAMES_MATCH);
    // `y` is missing and has no default value.
    assert_eq!(call(2, &["z"]).flags, base | FGC_ARGNAMES_MATCH | FGC_ARGNAMES_NONDUP);
}

#[test]
fn an_operator_is_looked_for_by_its_types() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (int, big) = (t::INT4OID, t::INT8OID);
    let plus = names(&["+"]);
    assert_eq!(operator_by_types(s, &names(&["="]), int, int).unwrap(), Oid(96));
    assert_eq!(operator_by_types(s, &names(&["pg_catalog", "="]), int, big).unwrap(), Oid(15));
    assert_eq!(operator_by_types(s, &plus, int, t::POINTOID).unwrap(), Oid::INVALID);
    let prefix = operator_candidates(s, &plus, b'l', false).unwrap().list;
    let both = operator_candidates(s, &plus, 0, false).unwrap().list;
    assert!(prefix.iter().all(|c| !c.args[0].is_valid()) && both.len() > prefix.len());
    let a = schema(s, "a");
    let own = PgOperator {
        oid: Oid(20001),
        oprname: "+".to_owned(),
        oprnamespace: a,
        oprowner: BOOTSTRAP_SUPERUSER,
        oprkind: b'b',
        oprleft: int,
        oprright: int,
        oprresult: int,
        ..PgOperator::default()
    };
    s.catalog().insert(s, PgOperator::CATALOG, own.row()).unwrap();
    crate::increment(s).unwrap();
    s.guc.set("search_path", "a, pg_catalog");
    assert_eq!(operator_by_types(s, &plus, int, int).unwrap(), Oid(20001));
    let found = operator_candidates(s, &plus, b'b', false).unwrap().list;
    let ints: Vec<Oid> = found.iter().filter(|c| c.args == [int, int]).map(|c| c.oid).collect();
    assert_eq!(ints, [Oid(20001)]);
    assert!(!is_visible(s, pg_operator::OPERATOR_RELATION_ID, Oid(551)).unwrap());
}

#[test]
fn the_other_objects_are_found_by_their_name() {
    let mut kit = kit();
    let s = &mut kit.session;
    let catalog = pg_collation::COLLATION_RELATION_ID;
    let found = by_name(s, catalog, &names(&["C"]), false).unwrap();
    assert_eq!(found, Oid(950));
    assert!(is_visible(s, catalog, found).unwrap());
    let text = "collation \"public.nothing\" for encoding \"UTF8\" does not exist";
    assert_eq!(told(by_name(s, catalog, &names(&["public", "nothing"]), false)), text);
    assert_eq!(by_name(s, catalog, &names(&["nothing"]), true).unwrap(), Oid::INVALID);
    let config = teseladb_rel_core::ids::pg_ts_config::TSCONFIG_RELATION_ID;
    assert!(by_name(s, config, &names(&["simple"]), false).unwrap().is_valid());
    let text = "text search configuration \"nothing\" does not exist";
    assert_eq!(told(by_name(s, config, &names(&["nothing"]), false)), text);
    let btree = Datum::from(teseladb_rel_core::ids::pg_am::BTREE_AM_OID);
    let classes = teseladb_rel_core::ids::pg_opclass::OPERATOR_CLASS_RELATION_ID;
    assert_eq!(find_in_path(s, classes, &[btree], "int4_ops").unwrap(), Oid(1978));
}
