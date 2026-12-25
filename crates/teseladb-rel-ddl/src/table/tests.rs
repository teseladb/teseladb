use teseladb_rel_catalog::dependency::{Deletion, drop_object, rows_of, rows_on};
use teseladb_rel_catalog::forms::{Form, PgAttribute, PgClass, PgConstraint, PgProc};
use teseladb_rel_catalog::increment;
use teseladb_rel_catalog::known::{PG_CATALOG_NAMESPACE, PG_PUBLIC_NAMESPACE};
use teseladb_rel_catalog::lsyscache::{get_class, get_relname_relid, get_typ_typrelid};
use teseladb_rel_catalog::object::ObjectAddress;
use teseladb_rel_core::ids::{pg_attribute, pg_proc, pg_type as t};
use teseladb_rel_core::{Oid, Session, SqlError, SqlResult, states};
use teseladb_rel_nodes::DropBehavior;
use teseladb_rel_nodes::definitions::{Definitions, ExprScope};
use teseladb_rel_nodes::hooks::{Coercer, ExpressionFacts};
use teseladb_rel_nodes::pipeline::Pipeline;
use teseladb_rel_nodes::{
    Const, ConstrType, Constraint, FuncExpr, Node, OpExpr, TableLikeClause, Var,
};

use super::*;
use crate::rows::{add, class, column as column_row, constraint, forms};
use crate::testing::{column, fails, kit, run, script};

const CASCADE: Deletion = Deletion {
    cascade: true,
    internal: false,
    concurrently: false,
    concurrent_lock: false,
    quietly: false,
    skip_original: false,
    skip_extensions: false,
};

/// The rows of the columns of a relation, those of the system too, in the order of their numbers.
fn columns(s: &mut Session, relation: Oid) -> SqlResult<Vec<PgAttribute>> {
    forms(s, &[(pg_attribute::ATTRELID, relation.into())])
}

fn table(s: &mut Session, name: &str, kind: u8, of: &[(&str, Oid)]) -> Oid {
    let owner = s.user;
    let columns = of.iter().map(|(n, type_oid)| column(s, n, *type_oid)).collect();
    let new = NewRelation { columns, ..NewRelation::new(name, PG_PUBLIC_NAMESPACE, owner, kind) };
    create_relation(s, new).unwrap()
}

fn var(number: i16, type_oid: Oid) -> Node {
    Node::Var(Box::new(Var {
        varno: 1,
        varattno: number,
        vartype: type_oid,
        vartypmod: -1,
        location: 7,
        ..Var::default()
    }))
}

fn int(value: Option<i32>) -> Node {
    Node::Const(Box::new(Const {
        consttype: t::INT4OID,
        consttypmod: -1,
        constvalue: value.map(Into::into),
        ..Const::default()
    }))
}

/// `x > 0` over a column.
fn positive(number: i16) -> Node {
    Node::OpExpr(Box::new(OpExpr {
        opno: Oid(521),
        opfuncid: Oid(147),
        opresulttype: t::BOOLOID,
        args: vec![var(number, t::INT4OID), int(Some(0))],
        ..OpExpr::default()
    }))
}

/// The other stages: an expression that comes analysed, which can only become its own type.
fn stages(s: &mut Session) {
    fn expression(_: &mut Session, node: &Node, _: &ExprScope) -> SqlResult<Node> {
        Ok(node.clone())
    }
    *s.slot::<Definitions>() = Definitions { expression, ..Definitions::default() };
    *s.slot::<Coercer>() = Coercer(|_, node, from, (to, _), _| Ok((from == to).then_some(node)));
    *s.slot::<ExpressionFacts>() = ExpressionFacts {
        mutable: |_, node| Ok(matches!(node, Node::FuncExpr(f) if f.funcid == Oid(1299))),
        functions: |s, node, ask| match node {
            Node::FuncExpr(f) => ask(s, f.funcid),
            _ => Ok(false),
        },
    };
}

fn check(name: Option<&str>, expr: Node) -> Constraint {
    Constraint {
        contype: ConstrType::ConstrCheck,
        conname: name.map(str::to_owned),
        raw_expr: Some(expr),
        is_enforced: true,
        initially_valid: true,
        ..Constraint::default()
    }
}

fn not_null(name: Option<&str>, column: &str) -> Constraint {
    Constraint {
        contype: ConstrType::ConstrNotnull,
        conname: name.map(str::to_owned),
        keys: vec![Node::string(column)],
        is_enforced: true,
        initially_valid: true,
        ..Constraint::default()
    }
}

fn rules<'a>(constraints: &'a [Constraint], local: bool) -> NewRules<'a> {
    let defaults = &[];
    NewRules { defaults, constraints, merge: !local, local, internal: false, text: "" }
}

fn give(s: &mut Session, table: Oid, rule: Constraint, local: bool) -> SqlResult<Vec<Rule>> {
    let made = add_rules(s, table, rules(&[rule], local))?;
    increment(s)?;
    Ok(made)
}

fn text(error: SqlError) -> String {
    error.message.clone()
}

#[test]
fn a_new_table_has_its_rows_its_types_and_its_space() {
    let mut kit = kit();
    let s = &mut kit.session;
    let a = table(s, "a", b'r', &[("x", t::INT4OID), ("y", t::TEXTOID)]);
    let form = class(s, a).unwrap();
    assert_eq!((form.relnatts, form.relkind, form.reltuples), (2, b'r', -1.0));
    let names: Vec<_> = columns(s, a).unwrap().into_iter().map(|c| c.attname).collect();
    assert_eq!(names, ["tableoid", "cmax", "xmax", "cmin", "xmin", "ctid", "x", "y"]);
    let row = crate::rows::type_row(s, form.reltype).unwrap();
    assert_eq!((row.typname.as_str(), row.typrelid, row.typtype), ("a", a, b'c'));
    let array = crate::rows::type_row(s, row.typarray).unwrap();
    assert_eq!((array.typname.as_str(), array.typelem), ("_a", row.oid));
    let own = ObjectAddress::new(PgClass::CATALOG, a);
    let on: Vec<_> = rows_on(s, own).unwrap().iter().map(|r| (r.objid, r.deptype)).collect();
    assert_eq!(on, [(row.oid, b'i')]);
    let needs = rows_of(s, own).unwrap();
    assert_eq!(needs.iter().map(|r| r.refobjid).collect::<Vec<_>>(), [PG_PUBLIC_NAMESPACE]);
    // The space is there: a row can go in.
    let relation = s.relation(a).unwrap();
    let values = teseladb_rel_core::Row(vec![Some(1.into()), None]);
    s.store().insert(s, &relation, &values, None).unwrap();
}

#[test]
fn a_dropped_table_leaves_nothing() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let a = table(s, "a", b'r', &[("x", t::INT4OID)]);
    let made = give(s, a, check(None, positive(1)), true).unwrap();
    let row_type = class(s, a).unwrap().reltype;
    drop_object(s, ObjectAddress::new(PgClass::CATALOG, a), Deletion::default()).unwrap();
    increment(s).unwrap();
    assert!(get_class(s, a).unwrap().is_none());
    assert!(columns(s, a).unwrap().is_empty());
    assert!(constraint(s, made[0].oid).is_err());
    assert!(!get_typ_typrelid(s, row_type).unwrap().is_valid());
    // Its name is free, and that of its array too.
    table(s, "a", b'r', &[("x", t::INT4OID)]);
}

#[test]
fn the_name_of_a_relation_has_to_be_free() {
    let mut kit = kit();
    let s = &mut kit.session;
    let owner = s.user;
    let a = table(s, "a", b'r', &[("x", t::INT4OID)]);
    let again = |name: &str, schema| NewRelation::new(name, schema, owner, b'r');
    let error = create_relation(s, again("a", PG_PUBLIC_NAMESPACE)).unwrap_err();
    assert_eq!(error.code, states::DUPLICATE_TABLE);
    assert_eq!(text(error), "relation \"a\" already exists");
    // The array of another type moves away.
    let b = table(s, "_a", b'r', &[("x", t::INT4OID)]);
    let name_of = |s: &mut Session, table: Oid| {
        let row = class(s, table).unwrap().reltype;
        let array = crate::rows::type_row(s, row).unwrap().typarray;
        crate::rows::type_row(s, array).unwrap().typname
    };
    assert_eq!((name_of(s, a), name_of(s, b)), ("__a".to_owned(), "__a_1".to_owned()));
    let error = create_relation(s, again("t", PG_CATALOG_NAMESPACE)).unwrap_err();
    assert_eq!(text(error), "permission denied to create \"pg_catalog.t\"");
}

#[test]
fn the_columns_have_names_and_types_a_table_can_have() {
    let mut kit = kit();
    let s = &mut kit.session;
    let mut fails = |of: &[(&str, Oid)], kind: u8| {
        let columns: Vec<_> = of.iter().map(|(n, ty)| column(s, n, *ty)).collect();
        text(check_columns(s, &columns, kind, ColumnUse::default()).unwrap_err())
    };
    assert_eq!(
        fails(&[("ctid", t::INT4OID)], b'r'),
        "column name \"ctid\" conflicts with a system column name"
    );
    assert_eq!(
        fails(&[("x", t::INT4OID), ("x", t::TEXTOID)], b'v'),
        "column name \"x\" specified more than once"
    );
    assert_eq!(fails(&[("x", t::RECORDOID)], b'r'), "column \"x\" has pseudo-type record");
    let many = vec![("x", t::INT4OID); 1601];
    assert_eq!(fails(&many, b'r'), "tables can have at most 1600 columns");
    let a = table(s, "a", b'r', &[("x", t::INT4OID)]);
    let own = class(s, a).unwrap().reltype;
    let mut of = column(s, "me", t::TEXTOID);
    of.attcollation = Oid::INVALID;
    let error = check_columns(s, &[of], b'r', ColumnUse::default()).unwrap_err();
    assert_eq!(text(error), "no collation was derived for column \"me\" with collatable type text");
    let of = ColumnUse { virtual_column: true, ..ColumnUse::default() };
    let error = check_column_type(s, Some("v"), own, Oid::INVALID, of).unwrap_err();
    assert_eq!(text(error), "virtual generated column \"v\" cannot have a user-defined type");
}

#[test]
fn a_check_takes_the_name_of_its_only_column() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let a = table(s, "a", b'r', &[("x", t::INT4OID), ("y", t::INT4OID)]);
    let names = |r: Vec<Rule>| r.into_iter().filter_map(|r| r.name).collect::<Vec<_>>();
    let made = add_rules(
        s,
        a,
        rules(&[check(None, positive(1)), check(None, positive(1)), check(None, int(None))], true),
    );
    assert_eq!(names(made.unwrap()), ["a_x_check", "a_x_check1", "a_check"]);
    increment(s).unwrap();
    assert_eq!(class(s, a).unwrap().relchecks, 3);
    let error = give(s, a, check(Some("a_check"), positive(1)), true).unwrap_err();
    assert_eq!(text(error), "constraint \"a_check\" for relation \"a\" already exists");
    // The constraint goes with its column.
    drop_object(s, ObjectAddress::column(a, 1), CASCADE).unwrap();
    increment(s).unwrap();
    let left = relation_constraints(s, a).unwrap();
    assert_eq!(left.iter().map(|c| c.conname.as_str()).collect::<Vec<_>>(), ["a_check"]);
    assert_eq!(class(s, a).unwrap().relchecks, 1);
    let gone = column_row(s, a, 1).unwrap();
    assert_eq!(gone.attname, "........pg.dropped.1........");
    assert!(gone.attisdropped && !gone.atttypid.is_valid());
    let twice = [check(Some("c"), positive(2)), check(Some("c"), positive(2))];
    let error = add_rules(s, a, rules(&twice, true)).unwrap_err();
    assert_eq!(text(error), "check constraint \"c\" already exists");
}

#[test]
fn a_check_of_a_parent_joins_the_one_there_is() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let a = table(s, "a", b'r', &[("x", t::INT4OID)]);
    let c = |of: Constraint| Constraint { conname: Some("c".to_owned()), ..of };
    let own = give(s, a, c(check(None, positive(1))), true).unwrap()[0].oid;
    let error = give(s, a, c(check(None, int(None))), false).unwrap_err();
    assert_eq!(text(error), "constraint \"c\" for relation \"a\" already exists");
    assert!(give(s, a, c(check(None, positive(1))), false).unwrap().is_empty());
    let form = constraint(s, own).unwrap();
    assert_eq!((form.conislocal, form.coninhcount), (true, 1));
    let alone = Constraint { is_no_inherit: true, ..check(None, positive(1)) };
    // It has one parent, and what a parent gives cannot stop there.
    let new = NewRules { merge: true, ..rules(&[], true) };
    let alone = [c(alone)];
    let error = add_rules(s, a, NewRules { constraints: &alone, ..new }).unwrap_err();
    assert_eq!(
        text(error),
        "constraint \"c\" conflicts with inherited constraint on relation \"a\""
    );
    let loose =
        Constraint { is_enforced: false, initially_valid: false, ..check(None, positive(1)) };
    let error = add_rules(s, a, NewRules { constraints: &[c(loose)], ..new }).unwrap_err();
    assert_eq!(
        text(error),
        "constraint \"c\" conflicts with NOT ENFORCED constraint on relation \"a\""
    );
    let told: Vec<_> = kit.notices.borrow().iter().map(|n| n.message.clone()).collect();
    assert_eq!(told, ["merging constraint \"c\" with inherited definition"]);
}

#[test]
fn a_not_null_that_is_there_counts_for_a_new_one() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let a = table(s, "a", b'r', &[("x", t::INT4OID), ("y", t::INT4OID)]);
    let made = give(s, a, not_null(None, "x"), true).unwrap();
    assert_eq!(made[0].name.as_deref(), Some("a_x_not_null"));
    assert!(give(s, a, not_null(None, "x"), true).unwrap().is_empty());
    let error = give(s, a, not_null(Some("n"), "x"), true).unwrap_err();
    assert_eq!(
        text(error),
        "cannot create not-null constraint \"n\" on column \"x\" of table \"a\""
    );
    let error = give(s, a, not_null(Some("a_x_not_null"), "y"), true).unwrap_err();
    assert_eq!(text(error), "constraint \"a_x_not_null\" for relation \"a\" already exists");
    let error = give(s, a, not_null(None, "z"), true).unwrap_err();
    assert_eq!(text(error), "column \"z\" of relation \"a\" does not exist");
    let error = give(s, a, not_null(None, "ctid"), true).unwrap_err();
    assert_eq!(text(error), "cannot add not-null constraint on system column \"ctid\"");
    let alone = Constraint { is_no_inherit: true, ..not_null(None, "x") };
    let error = give(s, a, alone, true).unwrap_err();
    assert_eq!(
        text(error),
        "cannot change NO INHERIT status of NOT NULL constraint \"a_x_not_null\" on relation \"a\""
    );
    let found = not_null_by_name(s, a, "x").unwrap().unwrap();
    assert_eq!(found.oid, made[0].oid);
    assert!(not_null_by_name(s, a, "y").unwrap().is_none());
}

#[test]
fn a_new_table_joins_its_not_nulls_with_those_of_its_parents() {
    let mut kit = kit();
    let s = &mut kit.session;
    let a = table(s, "a", b'r', &[("x", t::INT4OID), ("y", t::INT4OID)]);
    let old = |column, name: &str| Rule {
        kind: RuleKind::NotNull,
        column,
        name: Some(name.to_owned()),
        ..Rule::default()
    };
    let parents = [old(1, "p1"), old(2, "p2"), old(1, "p3"), old(2, "p4")];
    let given = [not_null(None, "x"), not_null(Some("own"), "x")];
    let names = ["p2".to_owned()];
    assert_eq!(add_not_nulls(s, a, &given, &parents, &names).unwrap(), [1, 2]);
    increment(s).unwrap();
    let made = |f: PgConstraint| (f.conname, f.conislocal, f.coninhcount);
    let all: Vec<_> = relation_constraints(s, a).unwrap().into_iter().map(made).collect();
    // The name of the first parent of `y` was taken.
    assert_eq!(all, [("own".to_owned(), true, 2), ("a_y_not_null".to_owned(), false, 2)]);
    let two = [not_null(Some("m"), "x"), not_null(Some("n"), "x")];
    let error = add_not_nulls(s, a, &two, &[], &[]).unwrap_err();
    assert_eq!(text(error), "conflicting not-null constraint names \"m\" and \"n\"");
    let alone = Constraint { is_no_inherit: true, ..not_null(None, "x") };
    let error = add_not_nulls(s, a, &[alone], &parents, &[]).unwrap_err();
    assert_eq!(text(error), "cannot define not-null constraint with NO INHERIT on column \"x\"");
}

#[test]
fn a_default_is_kept_with_its_column() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let a = table(s, "a", b'r', &[("x", t::INT4OID), ("y", t::TEXTOID)]);
    let default = |column, raw| NewDefault { column, raw, generated: false };
    let none = rules(&[], true);
    let defaults = [default(1, int(Some(5)))];
    let made = add_rules(s, a, NewRules { defaults: &defaults, ..none }).unwrap();
    increment(s).unwrap();
    assert_eq!(default_of(s, a, 1).unwrap(), Some(made[0].oid));
    assert!(column_row(s, a, 1).unwrap().atthasdef);
    // A null is no default.
    let defaults = [default(1, int(None))];
    assert!(add_rules(s, a, NewRules { defaults: &defaults, ..none }).unwrap().is_empty());
    let defaults = [default(2, int(Some(5)))];
    let error = add_rules(s, a, NewRules { defaults: &defaults, ..none }).unwrap_err();
    assert_eq!(
        text(error),
        "column \"y\" is of type text but default expression is of type integer"
    );
    remove_default(s, a, 1, Deletion::default(), true).unwrap();
    increment(s).unwrap();
    assert_eq!(default_of(s, a, 1).unwrap(), None);
    assert!(!column_row(s, a, 1).unwrap().atthasdef);
    let error = remove_default(s, a, 1, Deletion::default(), true).unwrap_err();
    assert_eq!(text(error), format!("could not find attrdef tuple for relation {a} attnum 1"));
}

#[test]
fn a_generated_column_reads_only_the_ordinary_ones() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let owner = s.user;
    let mut of = [column(s, "x", t::INT4OID), column(s, "g", t::INT4OID)];
    of[1].attgenerated = b'v';
    let new = NewRelation {
        columns: of.to_vec(),
        ..NewRelation::new("a", PG_PUBLIC_NAMESPACE, owner, b'r')
    };
    let a = create_relation(s, new).unwrap();
    let g = column_row(s, a, 2).unwrap();
    cook_default(s, &var(1, t::INT4OID), &g, "").unwrap();
    let error = cook_default(s, &var(2, t::INT4OID), &g, "create table a").unwrap_err();
    assert_eq!(error.fields.position, Some(8));
    let expected = "cannot use generated column \"g\" in column generation expression";
    assert_eq!(text(error), expected);
    // `ALTER TABLE` gives no text, so its errors have no place.
    let error = cook_default(s, &var(0, t::INT4OID), &g, "").unwrap_err();
    assert_eq!(error.fields.position, None);
    assert_eq!(text(error), "cannot use whole-row variable in column generation expression");
    let call = |function: Oid, args| {
        Node::FuncExpr(Box::new(FuncExpr {
            funcid: function,
            funcresulttype: t::INT4OID,
            args,
            ..FuncExpr::default()
        }))
    };
    let error = cook_default(s, &call(Oid(1299), Vec::new()), &g, "").unwrap_err();
    assert_eq!(text(error), "generation expression is not immutable");
    let own = Oid(90_002);
    let abs = forms::<PgProc>(s, &[(pg_proc::OID, Oid(1397).into())]).unwrap().remove(0);
    add(s, &PgProc { oid: own, proname: "own".into(), ..abs }).unwrap();
    increment(s).unwrap();
    let of_user = call(own, vec![var(1, t::INT4OID)]);
    let error = cook_default(s, &of_user, &g, "").unwrap_err();
    assert_eq!(text(error), "generation expression uses user-defined function");
}

#[test]
fn a_constraint_changes_its_name_and_its_parent() {
    let mut kit = kit();
    let s = &mut kit.session;
    stages(s);
    let a = table(s, "a", b'r', &[("x", t::INT4OID)]);
    let b = table(s, "b", b'r', &[("x", t::INT4OID)]);
    let one = give(s, a, check(Some("one"), positive(1)), true).unwrap()[0].oid;
    let two = give(s, a, check(Some("two"), positive(1)), true).unwrap()[0].oid;
    let error = rename_constraint(s, one, "two").unwrap_err();
    assert_eq!(text(error), "constraint \"two\" for relation \"a\" already exists");
    rename_constraint(s, one, "three").unwrap();
    increment(s).unwrap();
    assert!(constraint_name_is_used(s, ConstraintOwner::Relation(a), "three").unwrap());
    let part = give(s, b, check(Some("part"), positive(1)), true).unwrap()[0].oid;
    set_parent_constraint(s, part, Some(two), b).unwrap();
    increment(s).unwrap();
    let form = constraint(s, part).unwrap();
    assert_eq!((form.conparentid, form.conislocal, form.coninhcount), (two, false, 1));
    let error = set_parent_constraint(s, part, Some(one), b).unwrap_err();
    assert_eq!(text(error), format!("constraint {part} already has a parent constraint"));
    set_parent_constraint(s, part, None, b).unwrap();
    increment(s).unwrap();
    let form = constraint(s, part).unwrap();
    assert_eq!((form.conparentid, form.conislocal, form.coninhcount), (Oid::INVALID, true, 0));
    let mut moved = Vec::new();
    let owner = ConstraintOwner::Relation(a);
    move_constraints(s, owner, PG_PUBLIC_NAMESPACE, Oid(20000), &mut moved).unwrap();
    increment(s).unwrap();
    assert_eq!(moved.len(), 2);
    assert_eq!(constraint(s, one).unwrap().connamespace, Oid(20000));
}

#[test]
fn an_index_keeps_no_type_and_a_view_no_system_columns() {
    let mut kit = kit();
    let s = &mut kit.session;
    let v = table(s, "v", b'v', &[("x", t::INT4OID)]);
    assert_eq!(columns(s, v).unwrap().len(), 1);
    assert_eq!(class(s, v).unwrap().relfilenode, Oid::INVALID);
    let q = table(s, "q", b'S', &[("last_value", t::INT8OID)]);
    let form = class(s, q).unwrap();
    assert_eq!((form.reltype, form.relpages, form.reltuples), (Oid::INVALID, 1, 1.0));
    assert_eq!(column_row(s, q, 1).unwrap().attoptions, None);
    assert!(column_row(s, v, 1).unwrap().attoptions.unwrap()[0].starts_with("pg_attver="));
    assert_eq!(get_relname_relid(s, "q", PG_PUBLIC_NAMESPACE).unwrap(), q);
}

#[test]
fn create_table_says_and_leaves_what_the_reference_does() {
    script::check(&mut kit(), include_str!("../testing/data/create.out"));
}

#[test]
fn what_a_like_leaves_goes_before_the_steps_that_wait() {
    fn parsed(s: &mut Session, text: &str) -> SqlResult<Node> {
        let parse = s.slot::<Pipeline>().parse;
        let raw = parse(s, text)?.remove(0);
        raw.stmt.ok_or_else(|| SqlError::internal("no statement"))
    }
    let mut kit = kit();
    let s = &mut kit.session;
    let definitions = s.slot::<Definitions>();
    definitions.create_table = |s, stmt, _| {
        let like = TableLikeClause { options: 5, ..TableLikeClause::default() };
        let last = parsed(s, "drop sequence made")?;
        Ok(vec![Node::from(stmt.clone()), Node::from(like), last])
    };
    definitions.table_like = |s, table, like| {
        assert_eq!((class(s, table)?.relname.as_str(), like.options), ("t", 5));
        Ok(vec![parsed(s, "create sequence made")?, parsed(s, "create sequence stays")?])
    };
    run(s, "create table t (a int)").unwrap();
    assert_eq!(fails(s, "drop sequence made"), "sequence \"made\" does not exist");
    run(s, "drop sequence stays").unwrap();
}

#[test]
fn the_triggers_for_a_truncation_go_around_it() {
    use teseladb_rel_catalog::forms::PgTrigger;
    use teseladb_rel_core::ids::pg_class::RELKIND_RELATION;
    use teseladb_rel_core::ids::pg_trigger::TRIGGER_TYPE_TRUNCATE;

    let mut kit = kit();
    let s = &mut kit.session;
    let [with, without] =
        ["a", "b"].map(|name| table(s, name, RELKIND_RELATION, &[("x", t::INT4OID)]));
    for oid in [with, without] {
        let of = s.relation(oid).unwrap();
        s.store().insert(s, &of, &teseladb_rel_core::Row(vec![Some(1.into())]), None).unwrap();
    }
    let count = |s: &mut Session, oid: Oid| {
        let of = s.relation(oid).unwrap();
        s.store().placement(s, &of).unwrap().rows
    };
    // Without the triggers of the other crate, a table that has none is emptied all the same.
    truncate_tables(s, vec![without], DropBehavior::DropRestrict, false).unwrap();
    assert_eq!(count(s, without), 0.0);
    let trigger = PgTrigger {
        oid: Oid(90_000),
        tgrelid: with,
        tgname: "before".to_owned(),
        tgtype: TRIGGER_TYPE_TRUNCATE as i16,
        ..PgTrigger::default()
    };
    crate::rows::add(s, &trigger).unwrap();
    let form = PgClass { relhastriggers: true, ..class(s, with).unwrap() };
    crate::rows::save(s, &form).unwrap();
    assert!(truncate_tables(s, vec![with, without], DropBehavior::DropRestrict, false).is_err());
    assert_eq!(count(s, with), 1.0);
    s.slot::<crate::links::Links>().truncate_triggers = |s, tables, work| {
        let rows = |s: &mut Session| {
            let of = s.relation(tables[0].oid)?;
            s.store().placement(s, &of).map(|p| p.rows)
        };
        assert_eq!(tables.iter().map(|t| &*t.name).collect::<Vec<_>>(), ["a"]);
        assert_eq!(rows(s)?, 1.0);
        work(s)?;
        assert_eq!(rows(s)?, 0.0);
        Ok(())
    };
    truncate_tables(s, vec![with, without], DropBehavior::DropRestrict, false).unwrap();
    assert_eq!(count(s, with), 0.0);
}

/// The server the expected outputs come from has no lz4: the text is that of the reference with it.
#[test]
fn two_parents_with_another_compression_are_not_joined() {
    let mut kit = kit();
    let s = &mut kit.session;
    run(s, "create table one (f1 text compression pglz)").unwrap();
    run(s, "create table two (f1 text compression lz4)").unwrap();
    let error = run(s, "create table three () inherits (one, two)").unwrap_err();
    assert_eq!(error.message, "column \"f1\" has a compression method conflict");
    assert_eq!(error.fields.detail.as_deref(), Some("pglz versus lz4"));
}
