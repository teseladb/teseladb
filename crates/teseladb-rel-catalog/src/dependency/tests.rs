//! The messages are those the reference gives for the same objects.

use teseladb_rel_core::ids::{pg_collation, pg_constraint, pg_language, pg_type as t};
use teseladb_rel_core::large_object::{LargeObjectUse, LargeObjects};
use teseladb_rel_core::states;
use teseladb_rel_nodes::{
    Alias, CmdType, Const, FuncExpr, Node, OnConflictExpr, OpExpr, Query, RTEKind, RangeTblEntry,
    RangeTblFunction, SortGroupClause, SubLink, TargetEntry, Var,
};
use teseladb_rel_testkit::Kit;

use super::*;
use crate::acl::{Acl, AclItem, PUBLIC};
use crate::forms::{
    PgAttribute, PgDefaultAcl, PgExtension, PgLargeobject, PgLargeobjectMetadata, PgNamespace,
    PgProc, PgRewrite, PgType, Vector,
};
use crate::increment;
use crate::lsyscache::get_class;
use crate::testing::{kit, relation, role, table};

const NORMAL: DependencyType = DependencyType::Normal;
const RELATIONS: Oid = pg_class::RELATION_RELATION_ID;
const CASCADE: Deletion = Deletion {
    cascade: true,
    internal: false,
    concurrently: false,
    concurrent_lock: false,
    quietly: false,
    skip_original: false,
    skip_extensions: false,
};

fn drop_relation(s: &mut Session, of: ObjectAddress, _: Deletion) -> SqlResult<()> {
    let catalog = s.catalog();
    let filter = [(pg_attribute::ATTRELID, of.object.into())];
    for row in catalog.scan(s, PgAttribute::CATALOG, &filter)? {
        if of.sub == 0 || i32::from(row.need(pg_attribute::ATTNUM)?.as_i16()?) == of.sub {
            catalog.delete(s, PgAttribute::CATALOG, &row)?;
        }
    }
    if of.sub == 0 { drop_by_id(s, of) } else { Ok(()) }
}

/// The objects of the script: a table `a` with its type, a view `v` over it, a view `w` over `v` and a function `f(a)`.
struct World {
    kit: Kit,
    a: Oid,
    v: Oid,
    w: Oid,
    f: Oid,
    row_type: Oid,
}

fn view(s: &mut Session, name: &str, over: Oid) -> Oid {
    let oid = relation(s, name, b'v', &[("x", t::INT4OID)]);
    let catalog = s.catalog();
    let rule = catalog.new_oid(s, PgRewrite::CATALOG).unwrap();
    let row = PgRewrite {
        oid: rule,
        rulename: "_RETURN".to_owned(),
        ev_class: oid,
        ev_type: b'1',
        ev_enabled: b'O',
        is_instead: true,
        ..PgRewrite::default()
    };
    catalog.insert(s, PgRewrite::CATALOG, row.row()).unwrap();
    let rule = ObjectAddress::new(PgRewrite::CATALOG, rule);
    let own = ObjectAddress::new(RELATIONS, oid);
    record(s, rule, own, DependencyType::Internal).unwrap();
    record(s, rule, ObjectAddress::column(over, 1), DependencyType::Normal).unwrap();
    record(s, own, ObjectAddress::new(PgNamespace::CATALOG, PG_PUBLIC_NAMESPACE), NORMAL).unwrap();
    oid
}

fn world() -> World {
    let mut kit = kit();
    let s = &mut kit.session;
    s.slot::<Droppers>().by_catalog.insert(RELATIONS, drop_relation);
    for of in [PgType::CATALOG, PgProc::CATALOG, PgRewrite::CATALOG] {
        s.slot::<Droppers>().by_catalog.insert(of, |s, of, _| drop_by_id(s, of));
    }
    let a = table(s, "a", &[("x", t::INT4OID), ("y", t::TEXTOID)]);
    let own = ObjectAddress::new(RELATIONS, a);
    let catalog = s.catalog();
    let row_type = catalog.new_oid(s, PgType::CATALOG).unwrap();
    let row = PgType {
        oid: row_type,
        typname: "a".to_owned(),
        typnamespace: PG_PUBLIC_NAMESPACE,
        typowner: s.user,
        typlen: -1,
        typtype: b'c',
        typcategory: b'C',
        typisdefined: true,
        typdelim: b',',
        typrelid: a,
        typalign: b'd',
        typstorage: b'x',
        typtypmod: -1,
        ..PgType::default()
    };
    catalog.insert(s, PgType::CATALOG, row.row()).unwrap();
    let of_type = ObjectAddress::new(PgType::CATALOG, row_type);
    record(s, of_type, own, DependencyType::Internal).unwrap();
    let schema = ObjectAddress::new(PgNamespace::CATALOG, PG_PUBLIC_NAMESPACE);
    record(s, own, schema, NORMAL).unwrap();
    let v = view(s, "v", a);
    let w = view(s, "w", v);
    let f = function(s, "f", row_type);
    record(s, ObjectAddress::new(PgProc::CATALOG, f), of_type, NORMAL).unwrap();
    increment(s).unwrap();
    World { kit, a, v, w, f, row_type }
}

fn function(s: &mut Session, name: &str, argument: Oid) -> Oid {
    let catalog = s.catalog();
    let oid = catalog.new_oid(s, PgProc::CATALOG).unwrap();
    let row = PgProc {
        oid,
        proname: name.to_owned(),
        pronamespace: PG_PUBLIC_NAMESPACE,
        proowner: s.user,
        prolang: pg_language::SQLLANGUAGE_ID,
        prokind: b'f',
        pronargs: 1,
        prorettype: t::INT4OID,
        proargtypes: Vector(vec![argument]),
        prosrc: "select 1".to_owned(),
        ..PgProc::default()
    };
    catalog.insert(s, PgProc::CATALOG, row.row()).unwrap();
    increment(s).unwrap();
    oid
}

fn failure(s: &mut Session, objects: &[ObjectAddress]) -> (String, String, String) {
    let error = drop_objects(s, objects, Deletion::default()).unwrap_err();
    assert_eq!(error.code, states::DEPENDENT_OBJECTS_STILL_EXIST);
    let text = |t: &Option<String>| t.clone().unwrap_or_default();
    (error.message.clone(), text(&error.fields.detail), text(&error.fields.hint))
}

const USE_CASCADE: &str = "Use DROP ... CASCADE to drop the dependent objects too.";

#[test]
fn without_cascade_what_depends_on_an_object_is_named() {
    let mut w = world();
    let s = &mut w.kit.session;
    let (message, detail, hint) = failure(s, &[ObjectAddress::new(RELATIONS, w.a)]);
    assert_eq!(message, "cannot drop table a because other objects depend on it");
    assert_eq!(
        detail,
        "function f(a) depends on type a\nview v depends on table a\nview w depends on view v"
    );
    assert_eq!(hint, USE_CASCADE);
    let (message, detail, _) = failure(s, &[ObjectAddress::column(w.a, 1)]);
    assert_eq!(message, "cannot drop column x of table a because other objects depend on it");
    assert_eq!(detail, "view v depends on column x of table a\nview w depends on view v");
}

#[test]
fn with_cascade_all_goes_and_the_client_is_told() {
    let mut w = world();
    let s = &mut w.kit.session;
    drop_object(s, ObjectAddress::new(RELATIONS, w.a), CASCADE).unwrap();
    for gone in [w.a, w.v, w.w] {
        assert!(get_class(s, gone).unwrap().is_none());
    }
    assert!(crate::syscache::object_row(s, PgProc::CATALOG, w.f).unwrap().is_none());
    assert!(rows(s, &[]).unwrap().is_empty());
    let told = w.kit.notices.borrow();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].message, "drop cascades to 3 other objects");
    assert_eq!(
        told[0].fields.detail.as_deref(),
        Some("drop cascades to function f(a)\ndrop cascades to view v\ndrop cascades to view w")
    );
}

#[test]
fn a_single_object_that_goes_too_is_told_in_the_message() {
    let mut w = world();
    drop_object(&mut w.kit.session, ObjectAddress::new(RELATIONS, w.v), CASCADE).unwrap();
    let told = w.kit.notices.borrow();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].message, "drop cascades to view w");
    assert_eq!(told[0].fields.detail, None);
}

#[test]
fn a_part_of_an_object_goes_with_the_whole_only() {
    let mut w = world();
    let s = &mut w.kit.session;
    let of_type = ObjectAddress::new(PgType::CATALOG, w.row_type);
    let (message, _, hint) = failure(s, &[of_type]);
    assert_eq!(message, "cannot drop type a because table a requires it");
    assert_eq!(hint, "You can drop table a instead.");
    // With the whole in the same command it is no error.
    let all = [of_type, ObjectAddress::new(RELATIONS, w.a)];
    let (message, ..) = failure(s, &all);
    let several = "cannot drop desired object(s) because other objects depend on them";
    assert_eq!(message, several);
    drop_objects(s, &all, CASCADE).unwrap();
    assert!(get_class(s, w.a).unwrap().is_none());
}

#[test]
fn what_is_of_the_system_stays() {
    let mut kit = kit();
    let s = &mut kit.session;
    let of = ObjectAddress::new(RELATIONS, pg_type::TYPE_RELATION_ID);
    let (message, ..) = failure(s, &[of]);
    let expected = "cannot drop table pg_type because it is required by the database system";
    assert_eq!(message, expected);
    // The schema everyone has is there from the start, and can go.
    drop_object(s, ObjectAddress::new(PgNamespace::CATALOG, PG_PUBLIC_NAMESPACE), CASCADE).unwrap();
}

#[test]
fn more_than_a_hundred_objects_are_counted() {
    let mut kit = kit();
    let s = &mut kit.session;
    let schema = ObjectAddress::new(PgNamespace::CATALOG, PG_PUBLIC_NAMESPACE);
    for i in 0..102 {
        let f = function(s, &format!("f{i}"), t::INT4OID);
        record(s, ObjectAddress::new(PgProc::CATALOG, f), schema, NORMAL).unwrap();
    }
    increment(s).unwrap();
    let (_, detail, _) = failure(s, &[schema]);
    let lines: Vec<&str> = detail.lines().collect();
    assert_eq!(lines.len(), 101);
    assert_eq!(lines[0], "function f0(integer) depends on schema public");
    assert_eq!(lines[100], "and 2 other objects (see server log for list)");
}

#[test]
fn a_member_of_an_extension_goes_with_it_or_by_its_script() {
    let mut w = world();
    let s = &mut w.kit.session;
    let row = PgExtension {
        oid: Oid(20000),
        extname: "cube".to_owned(),
        extversion: "1".to_owned(),
        ..PgExtension::default()
    };
    s.catalog().insert(s, PgExtension::CATALOG, row.row()).unwrap();
    increment(s).unwrap();
    let f = ObjectAddress::new(PgProc::CATALOG, w.f);
    s.slot::<CurrentExtension>().0 = Some(Oid(20000));
    let foreign = check_membership(s, f).unwrap_err();
    assert_eq!(foreign.message, "function f(a) is not a member of extension \"cube\"");
    let foreign = record_on_current_extension(s, f, true).unwrap_err();
    assert_eq!(
        foreign.fields.detail.as_deref(),
        Some("An extension is not allowed to replace an object that it does not own.")
    );
    record_on_current_extension(s, f, false).unwrap();
    increment(s).unwrap();
    assert_eq!(extension_of(s, f.catalog, f.object).unwrap(), Oid(20000));
    record_on_current_extension(s, f, true).unwrap();
    check_membership(s, f).unwrap();
    s.slot::<CurrentExtension>().0 = None;
    let (message, ..) = failure(s, &[f]);
    assert_eq!(message, "cannot drop function f(a) because extension cube requires it");
    s.slot::<CurrentExtension>().0 = Some(Oid(20000));
    drop_object(s, f, Deletion::default()).unwrap();
}

#[test]
fn a_dependency_moves_from_one_object_to_another() {
    let mut w = world();
    let s = &mut w.kit.session;
    let f = ObjectAddress::new(PgProc::CATALOG, w.f);
    let other = table(s, "b", &[("x", t::INT4OID)]);
    // To an object of the system there is nothing to note, and back from it the note is a normal one.
    let of = PgType::CATALOG;
    assert_eq!(change_reference(s, f, of, w.row_type, t::INT4OID).unwrap(), 1);
    increment(s).unwrap();
    assert!(rows_of(s, f).unwrap().is_empty());
    assert_eq!(change_reference(s, f, of, t::INT4OID, w.row_type).unwrap(), 1);
    increment(s).unwrap();
    assert_eq!(rows_of(s, f).unwrap()[0].refobjid, w.row_type);
    let moved = move_references(s, RELATIONS, w.v, other).unwrap();
    increment(s).unwrap();
    assert_eq!(moved, 2);
    assert!(rows_on(s, ObjectAddress::new(RELATIONS, w.v)).unwrap().is_empty());
    let error = move_references(s, of, t::INT4OID, w.row_type).unwrap_err();
    let expected = "cannot remove dependency on type integer because it is a system object";
    assert_eq!(error.message, expected);
    assert_eq!(delete_records(s, f.catalog, f.object, true).unwrap(), 1);
}

#[test]
fn what_is_not_there_any_more_cannot_be_depended_on() {
    let mut w = world();
    let s = &mut w.kit.session;
    let f = ObjectAddress::new(PgProc::CATALOG, w.f);
    let gone = ObjectAddress::new(PgType::CATALOG, Oid(99999));
    let error = record(s, f, gone, NORMAL).unwrap_err();
    assert_eq!(error.code, states::UNDEFINED_OBJECT);
    assert_eq!(error.message, "referenced type was concurrently dropped");
    let error = record_owner(s, f.catalog, f.object, Oid(99999)).unwrap_err();
    assert_eq!(error.message, "role 99999 was concurrently dropped");
}

#[test]
fn what_depends_on_a_role_is_named_and_follows_its_owner() {
    let mut w = world();
    let s = &mut w.kit.session;
    let (one, two) = (Oid(30001), Oid(30002));
    role(s, one, "dep_r1", false);
    role(s, two, "dep_r2", false);
    increment(s).unwrap();
    let a = ObjectAddress::new(RELATIONS, w.a);
    update_acl(s, a, s.user, &[], &[PUBLIC, one, s.user]).unwrap();
    record_owner(s, RELATIONS, w.v, one).unwrap();
    increment(s).unwrap();
    let roles = pg_authid::AUTH_ID_RELATION_ID;
    let what = shared_dependents(s, roles, one).unwrap();
    assert_eq!(what.as_deref(), Some("privileges for table a\nowner of view v"));
    assert_eq!(shared_dependents(s, roles, two).unwrap(), None);
    change_owner(s, RELATIONS, w.v, two).unwrap();
    // Who becomes the owner is no longer counted among those with privileges.
    change_owner(s, RELATIONS, w.a, one).unwrap();
    increment(s).unwrap();
    assert_eq!(shared_dependents(s, roles, one).unwrap().as_deref(), Some("owner of table a"));
    assert_eq!(shared_dependents(s, roles, two).unwrap().as_deref(), Some("owner of view v"));
    let pinned = shared_dependents(s, roles, s.user).unwrap_err();
    assert!(pinned.message.ends_with("because it is required by the database system"));
}

#[test]
fn a_new_large_object_has_its_owner_and_the_default_privileges() {
    let mut kit = kit();
    let s = &mut kit.session;
    let (owner, reader) = (Oid(30001), Oid(30002));
    role(s, owner, "lo_owner", false);
    role(s, reader, "lo_reader", false);
    let first = s.user;
    s.user = owner;
    let LargeObjects { create, remove, owns, allows } = LARGE_OBJECTS;
    increment(s).unwrap();
    let plain = create(s, Oid(40000)).unwrap();
    increment(s).unwrap();
    assert_eq!(plain, Oid(40000));
    let item = AclItem { grantee: reader, grantor: owner, bits: teseladb_rel_nodes::ACL_SELECT };
    let row = PgDefaultAcl {
        oid: Oid(40001),
        defaclrole: owner,
        defaclnamespace: Oid::INVALID,
        defaclobjtype: b'L',
        defaclacl: Some(Acl(vec![item]).to_datum().unwrap()),
    };
    s.catalog().insert(s, PgDefaultAcl::CATALOG, row.row()).unwrap();
    increment(s).unwrap();
    let shared = create(s, Oid::INVALID).unwrap();
    increment(s).unwrap();
    assert!(owns(s, shared).unwrap() && !allows(s, shared, LargeObjectUse::Write).unwrap());
    s.user = reader;
    assert!(!owns(s, shared).unwrap());
    assert!(allows(s, shared, LargeObjectUse::Read).unwrap());
    assert!(!allows(s, plain, LargeObjectUse::Read).unwrap());
    let what = shared_dependents(s, pg_authid::AUTH_ID_RELATION_ID, reader).unwrap();
    assert_eq!(what, Some(format!("privileges for large object {shared}")));
    s.user = first;
    let page = PgLargeobject { loid: shared, pageno: 0, data: Some(Datum::text("x")) };
    s.catalog().insert(s, PgLargeobject::CATALOG, page.row()).unwrap();
    increment(s).unwrap();
    remove(s, shared).unwrap();
    for catalog in [PgLargeobject::CATALOG, PgLargeobjectMetadata::CATALOG] {
        let left = s.catalog().scan(s, catalog, &[]).unwrap();
        assert_eq!(left.len(), usize::from(catalog == PgLargeobjectMetadata::CATALOG));
    }
    let error = remove(s, shared).unwrap_err();
    assert_eq!(error.code, states::UNDEFINED_OBJECT);
    assert_eq!(error.message, format!("large object {shared} does not exist"));
}

fn var(entry: i32, column: i16, up: u32) -> Node {
    let var = Var {
        varno: entry,
        varattno: column,
        vartype: t::INT4OID,
        vartypmod: -1,
        varlevelsup: up,
        ..Var::default()
    };
    Node::Var(Box::new(var))
}

fn constant(type_oid: Oid, value: impl Into<Datum>) -> Node {
    let constant = Const {
        consttype: type_oid,
        consttypmod: -1,
        constvalue: Some(value.into()),
        ..Const::default()
    };
    Node::Const(Box::new(constant))
}

fn entry(rte: RangeTblEntry) -> Node {
    Node::RangeTblEntry(Box::new(rte))
}

fn over(relid: Oid) -> Node {
    entry(RangeTblEntry { rtekind: RTEKind::RteRelation, relid, ..RangeTblEntry::default() })
}

fn target(expr: Node, resno: i16) -> Node {
    let target = TargetEntry { expr: Some(expr), resno, ..TargetEntry::default() };
    Node::TargetEntry(Box::new(target))
}

#[test]
fn a_query_needs_the_columns_it_reads_and_writes_and_those_of_the_query_around() {
    let mut w = world();
    let s = &mut w.kit.session;
    let inner = Query {
        rtable: vec![over(w.v)],
        target_list: vec![target(var(1, 1, 0), 1), target(var(1, 2, 1), 2)],
        sort_clause: vec![Node::SortGroupClause(Box::new(SortGroupClause {
            eqop: Oid(96),
            sortop: Oid(97),
            ..SortGroupClause::default()
        }))],
        ..Query::default()
    };
    let link = SubLink { subselect: Some(Node::Query(Box::new(inner))), ..SubLink::default() };
    let conflict = OnConflictExpr { constraint: Oid(50000), ..OnConflictExpr::default() };
    let query = Query {
        command_type: CmdType::CmdInsert,
        result_relation: 1,
        rtable: vec![over(w.a)],
        target_list: vec![target(Node::SubLink(Box::new(link)), 1)],
        on_conflict: Some(Box::new(conflict)),
        ..Query::default()
    };
    let found = references_of(s, &Node::Query(Box::new(query)), &[]).unwrap();
    let mut found = unique(found);
    found.sort();
    let mut expected = vec![
        ObjectAddress::column(w.a, 1),
        ObjectAddress::column(w.a, 2),
        ObjectAddress::column(w.v, 1),
        ObjectAddress::new(pg_operator::OPERATOR_RELATION_ID, Oid(96)),
        ObjectAddress::new(pg_operator::OPERATOR_RELATION_ID, Oid(97)),
        ObjectAddress::new(pg_constraint::CONSTRAINT_RELATION_ID, Oid(50000)),
    ];
    expected.sort();
    assert_eq!(found, expected);
}

#[test]
fn a_function_in_from_leads_to_the_relation_whose_rows_it_gives() {
    let mut w = world();
    let s = &mut w.kit.session;
    let call = FuncExpr { funcid: w.f, funcresulttype: w.row_type, ..FuncExpr::default() };
    let f = RangeTblFunction {
        funcexpr: Some(Node::FuncExpr(Box::new(call))),
        funccolcount: 2,
        ..RangeTblFunction::default()
    };
    let eref = Alias { aliasname: Some("f".to_owned()), ..Alias::default() };
    let table = entry(RangeTblEntry {
        rtekind: RTEKind::RteFunction,
        functions: vec![Node::RangeTblFunction(Box::new(f))],
        funcordinality: true,
        eref: Some(Box::new(eref)),
        ..RangeTblEntry::default()
    });
    let tables = std::slice::from_ref(&table);
    let found = references_of(s, &var(1, 2, 0), tables).unwrap();
    assert_eq!(found, [ObjectAddress::column(w.a, 2)]);
    assert!(references_of(s, &var(1, 3, 0), tables).unwrap().is_empty());
    let error = references_of(s, &var(1, 4, 0), tables).unwrap_err();
    assert_eq!(error.message, "column 4 of relation \"f\" does not exist");
    assert_eq!(error.code, states::UNDEFINED_COLUMN);
}

#[test]
fn a_constant_that_names_an_object_needs_it() {
    let mut w = world();
    let s = &mut w.kit.session;
    let types = |oid| ObjectAddress::new(PgType::CATALOG, oid);
    let found = references_of(s, &constant(t::REGCLASSOID, w.a), &[]).unwrap();
    assert_eq!(found, [types(t::REGCLASSOID), ObjectAddress::new(RELATIONS, w.a)]);
    // One that names nothing is only a value.
    let found = references_of(s, &constant(t::REGCLASSOID, Oid(99999)), &[]).unwrap();
    assert_eq!(found, [types(t::REGCLASSOID)]);
    let error = references_of(s, &constant(t::REGROLEOID, Oid(10)), &[]).unwrap_err();
    assert_eq!(error.message, "constant of the type regrole cannot be used here");
    assert_eq!(error.code, states::FEATURE_NOT_SUPPORTED);
    let text = Const {
        consttype: t::TEXTOID,
        constcollid: pg_collation::C_COLLATION_OID,
        ..Const::default()
    };
    let found = references_of(s, &Node::Const(Box::new(text)), &[]).unwrap();
    let collation =
        ObjectAddress::new(pg_collation::COLLATION_RELATION_ID, pg_collation::C_COLLATION_OID);
    assert_eq!(found, [types(t::TEXTOID), collation]);
}

#[test]
fn an_expression_of_a_table_can_depend_on_its_columns_in_another_way_or_the_reverse() {
    let mut w = world();
    let s = &mut w.kit.session;
    let call = FuncExpr {
        funcid: w.f,
        funcresulttype: t::INT4OID,
        args: vec![var(1, 1, 0)],
        ..FuncExpr::default()
    };
    let compared = OpExpr {
        opno: Oid(96),
        opresulttype: t::BOOLOID,
        args: vec![Node::FuncExpr(Box::new(call)), var(1, 2, 0)],
        ..OpExpr::default()
    };
    let compared = Node::OpExpr(Box::new(compared));
    let own = ObjectAddress::new(RELATIONS, w.w);
    delete_records(s, RELATIONS, w.w, false).unwrap();
    increment(s).unwrap();
    let auto = DependencyType::Auto;
    record_on_single_relation(s, own, &compared, w.a, NORMAL, auto, false).unwrap();
    increment(s).unwrap();
    let mut kinds: Vec<_> =
        rows_of(s, own).unwrap().iter().map(|r| (referenced(r), r.deptype)).collect();
    kinds.sort();
    let mut expected = vec![
        (ObjectAddress::column(w.a, 1), b'a'),
        (ObjectAddress::column(w.a, 2), b'a'),
        (ObjectAddress::new(PgProc::CATALOG, w.f), b'n'),
    ];
    expected.sort();
    assert_eq!(kinds, expected);
    delete_records(s, RELATIONS, w.w, false).unwrap();
    increment(s).unwrap();
    record_on_single_relation(s, own, &compared, w.a, NORMAL, auto, true).unwrap();
    increment(s).unwrap();
    let left = rows_of(s, own).unwrap();
    let f = ObjectAddress::new(PgProc::CATALOG, w.f);
    assert_eq!(left.iter().map(referenced).collect::<Vec<_>>(), [f]);
    let reverse = rows_of(s, ObjectAddress::column(w.a, 1)).unwrap();
    assert_eq!(reverse.iter().map(referenced).collect::<Vec<_>>(), [own]);
}

#[test]
fn a_whole_object_gives_its_place_to_a_part_of_it() {
    let (a, b) = (Oid(20001), Oid(20002));
    let list = vec![
        ObjectAddress::new(RELATIONS, a),
        ObjectAddress::column(a, 2),
        ObjectAddress::new(RELATIONS, b),
        ObjectAddress::column(a, 1),
        ObjectAddress::column(a, 2),
    ];
    let expected = [
        ObjectAddress::new(RELATIONS, b),
        ObjectAddress::column(a, 1),
        ObjectAddress::column(a, 2),
    ];
    assert_eq!(unique(list), expected);
}

#[test]
fn a_sequence_and_an_index_know_whom_they_are_of() {
    let mut w = world();
    let s = &mut w.kit.session;
    let q = relation(s, "q", b'S', &[]);
    let identity = relation(s, "i", b'S', &[]);
    increment(s).unwrap();
    let own = |oid| ObjectAddress::new(RELATIONS, oid);
    record(s, own(q), ObjectAddress::column(w.a, 2), DependencyType::Auto).unwrap();
    record(s, own(identity), ObjectAddress::column(w.a, 1), DependencyType::Internal).unwrap();
    increment(s).unwrap();
    assert_eq!(sequence_owner(s, q, DependencyType::Auto).unwrap(), Some((w.a, 2)));
    assert_eq!(sequence_owner(s, q, DependencyType::Internal).unwrap(), None);
    let mut all = owned_sequences(s, w.a, None, None).unwrap();
    all.sort_unstable();
    assert_eq!(all, [q, identity]);
    assert_eq!(owned_sequences(s, w.a, Some(2), None).unwrap(), [q]);
    assert_eq!(identity_sequence(s, w.a, 1, false).unwrap(), identity);
    assert_eq!(identity_sequence(s, w.a, 2, true).unwrap(), Oid::INVALID);
    let error = identity_sequence(s, w.a, 2, false).unwrap_err();
    assert_eq!(error.message, "no owned sequence found");
    assert_eq!(index_constraint(s, w.v).unwrap(), Oid::INVALID);
}
