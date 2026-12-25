//! The initial rows against those of a new cluster of the reference, in `testdata/`.

use super::*;
use crate::acl::{Acl, PUBLIC};
use teseladb_rel_core::Datum;
use teseladb_rel_core::ids::{pg_index, pg_proc};
use teseladb_rel_nodes::Node;
use teseladb_rel_nodes::from_text;

#[test]
fn a_cluster_starts_with_its_catalogs_described() {
    let initial = initial().unwrap();
    let classes = initial.forms::<PgClass>().unwrap();
    let kinds = |k: u8| classes.iter().filter(|c| c.relkind == k).count();
    assert_eq!(kinds(b'r'), 64);
    assert_eq!(kinds(b't'), kinds(b'i') - load_seed().unwrap().indexes.len());
    for c in &classes {
        let attributes = initial.forms::<PgAttribute>().unwrap();
        let own = attributes.iter().filter(|a| a.attrelid == c.oid && a.attnum > 0).count();
        assert_eq!(own, c.relnatts as usize, "{}", c.relname);
        if c.oid.0 > 1300 {
            break;
        }
    }
}

#[test]
fn no_identifier_is_given_twice() {
    let initial = initial().unwrap();
    for (catalog, rows) in &initial.tables {
        let def = load_seed().unwrap();
        let def = def.catalogs.iter().find(|c| c.oid == *catalog).unwrap();
        if def.columns[0].0 != "oid" {
            continue;
        }
        let mut oids: Vec<Oid> = rows.iter().map(|r| r.oid(1).unwrap()).collect();
        oids.sort_unstable();
        let count = oids.len();
        oids.dedup();
        assert_eq!(oids.len(), count, "{}", def.name);
    }
}

#[test]
fn every_catalog_with_a_key_has_its_primary_index() {
    let initial = initial().unwrap();
    let indexes = initial.forms::<PgIndex>().unwrap();
    let of = |t: Oid| indexes.iter().find(|i| i.indrelid == t && i.indisprimary);
    assert_eq!(of(pg_class::RELATION_RELATION_ID).unwrap().indexrelid, Oid(2662));
    assert_eq!(of(pg_attribute::ATTRIBUTE_RELATION_ID).unwrap().indkey.0, [1, 5]);
    assert_eq!(of(pg_proc::PROCEDURE_RELATION_ID).unwrap().indclass.0.len(), 1);
    assert!(of(pg_index::INDEX_RELATION_ID).is_some());
    let constraints = initial.forms::<PgConstraint>().unwrap();
    let own = constraints.iter().filter(|c| c.contype != pg_constraint::CONSTRAINT_NOTNULL);
    assert_eq!(own.count(), CONSTRAINTS.lines().count());
}

/// The names by identifier of the objects the vectors name.
struct Names {
    types: HashMap<Oid, String>,
    classes: HashMap<Oid, String>,
    opclasses: HashMap<Oid, String>,
    roles: HashMap<Oid, String>,
}

impl Names {
    fn of(i: &Initial) -> Names {
        Names {
            types: i.forms::<PgType>().unwrap().into_iter().map(|t| (t.oid, t.typname)).collect(),
            classes: i
                .forms::<PgClass>()
                .unwrap()
                .into_iter()
                .map(|c| (c.oid, c.relname))
                .collect(),
            roles: i.forms::<PgAuthid>().unwrap().into_iter().map(|r| (r.oid, r.rolname)).collect(),
            opclasses: i
                .forms::<PgOpclass>()
                .unwrap()
                .into_iter()
                .map(|c| (c.oid, c.opcname))
                .collect(),
        }
    }
}

fn name(names: &HashMap<Oid, String>, oid: Oid) -> String {
    if oid.is_valid() { names[&oid].clone() } else { "-".to_owned() }
}

fn letter(b: u8) -> String {
    char::from(b).to_string()
}

fn list<T: std::fmt::Display>(values: &[T], separator: &str) -> String {
    values.iter().map(T::to_string).collect::<Vec<_>>().join(separator)
}

fn acl(roles: &HashMap<Oid, String>, value: Option<&Datum>) -> String {
    let Some(value) = value else { return "-".to_owned() };
    let who = |oid: Oid| match oid {
        BOOTSTRAP_SUPERUSER => "owner",
        PUBLIC => "",
        role => roles[&role].as_str(),
    };
    let item = |i: &crate::acl::AclItem| {
        let bits: String = crate::acl::ALL_LETTERS
            .chars()
            .enumerate()
            .filter(|(n, _)| i.bits & (1 << n) != 0)
            .map(|(_, c)| c)
            .collect();
        format!("{}={bits}/{}", who(i.grantee), who(i.grantor))
    };
    format!(
        "{{{}}}",
        Acl::from_datum(value).unwrap().0.iter().map(item).collect::<Vec<_>>().join(",")
    )
}

fn compare(file: &str, vectors: &str, mut lines: Vec<String>) {
    let mut expected: Vec<&str> = vectors.lines().collect();
    expected.sort_unstable();
    lines.sort_unstable();
    let missing: Vec<_> =
        expected.iter().filter(|l| lines.binary_search(&(**l).to_owned()).is_err()).collect();
    let extra: Vec<_> =
        lines.iter().filter(|l| expected.binary_search(&l.as_str()).is_err()).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{file}: {} missing and {} extra\n{missing:#?}\n{extra:#?}",
        missing.len(),
        extra.len()
    );
    assert_eq!(expected.len(), lines.len(), "{file}");
}

macro_rules! line {
    ($separator:expr, $($value:expr),* $(,)?) => { [$($value.to_string()),*].join($separator) };
}

#[test]
fn the_relations_are_those_of_the_reference() {
    let i = initial().unwrap();
    let n = Names::of(&i);
    let line = |c: PgClass| {
        line!(
            "\t",
            c.oid,
            c.relname,
            c.relnamespace,
            letter(c.relkind),
            name(&n.types, c.reltype),
            c.relowner,
            c.relam,
            c.reltablespace,
            u8::from(!c.relfilenode.is_valid()),
            name(&n.classes, c.reltoastrelid),
            u8::from(c.relhasindex),
            u8::from(c.relisshared),
            letter(c.relpersistence),
            c.relnatts,
            c.relchecks,
            u8::from(c.relhasrules),
            u8::from(c.relispopulated),
            letter(c.relreplident),
            acl(&n.roles, c.relacl.as_ref()),
        )
    };
    let lines = i.forms::<PgClass>().unwrap().into_iter().map(line).collect();
    compare("classes", include_str!("../../testdata/classes.tsv"), lines);
}

#[test]
fn the_columns_are_those_of_the_reference() {
    let i = initial().unwrap();
    let n = Names::of(&i);
    let mut columns: HashMap<Oid, Vec<(i16, String)>> = HashMap::default();
    for a in i.forms::<PgAttribute>().unwrap() {
        let line = line!(
            ",",
            a.attnum,
            a.attname,
            name(&n.types, a.atttypid),
            a.attlen,
            a.atttypmod,
            a.attndims,
            u8::from(a.attbyval),
            letter(a.attalign),
            letter(a.attstorage),
            u8::from(a.attnotnull),
            u8::from(a.attislocal),
            a.attcollation,
            a.attacl.map_or("-", |_| "acl"),
        );
        columns.entry(a.attrelid).or_default().push((a.attnum, line));
    }
    let line = |(relation, mut columns): (Oid, Vec<(i16, String)>)| {
        columns.sort_unstable();
        let columns: Vec<String> = columns.into_iter().map(|c| c.1).collect();
        format!("{relation}\t{}", columns.join(" "))
    };
    let lines = columns.into_iter().map(line).collect();
    compare("attributes", include_str!("../../testdata/attributes.tsv"), lines);
}

#[test]
fn the_indexes_are_those_of_the_reference() {
    let i = initial().unwrap();
    let n = Names::of(&i);
    let line = |x: PgIndex| {
        let classes: Vec<String> = x.indclass.0.iter().map(|c| name(&n.opclasses, *c)).collect();
        line!(
            "\t",
            x.indexrelid,
            x.indrelid,
            x.indnatts,
            x.indnkeyatts,
            u8::from(x.indisunique),
            u8::from(x.indnullsnotdistinct),
            u8::from(x.indisprimary),
            u8::from(x.indisexclusion),
            u8::from(x.indimmediate),
            u8::from(x.indisclustered),
            u8::from(x.indisvalid),
            u8::from(x.indcheckxmin),
            u8::from(x.indisready),
            u8::from(x.indislive),
            u8::from(x.indisreplident),
            list(&x.indkey.0, " "),
            list(&x.indcollation.0, " "),
            classes.join(" "),
            list(&x.indoption.0, " "),
        )
    };
    let lines = i.forms::<PgIndex>().unwrap().into_iter().map(line).collect();
    compare("indexes", include_str!("../../testdata/indexes.tsv"), lines);
}

#[test]
fn the_constraints_are_those_of_the_reference() {
    let line = |c: PgConstraint| {
        line!(
            "\t",
            c.conname,
            c.connamespace,
            letter(c.contype),
            u8::from(c.condeferrable),
            u8::from(c.condeferred),
            u8::from(c.conenforced),
            u8::from(c.convalidated),
            c.conrelid,
            c.contypid,
            c.conindid,
            c.conparentid,
            c.confrelid,
            letter(c.confupdtype),
            letter(c.confdeltype),
            letter(c.confmatchtype),
            u8::from(c.conislocal),
            c.coninhcount,
            u8::from(c.connoinherit),
            u8::from(c.conperiod),
            c.conkey.map_or(String::new(), |k| format!("{{{}}}", list(&k, ","))),
        )
    };
    let lines = initial().unwrap().forms::<PgConstraint>().unwrap().into_iter().map(line).collect();
    compare("constraints", include_str!("../../testdata/constraints.tsv"), lines);
}

#[test]
fn the_first_privileges_are_those_of_the_reference() {
    let i = initial().unwrap();
    let n = Names::of(&i);
    let line = |p: PgInitPrivs| {
        line!(
            "\t",
            p.classoid,
            p.objoid,
            p.objsubid,
            letter(p.privtype),
            acl(&n.roles, p.initprivs.as_ref())
        )
    };
    let lines = i.forms::<PgInitPrivs>().unwrap().into_iter().map(line).collect();
    compare("init_privs", include_str!("../../testdata/init_privs.tsv"), lines);
}

#[test]
fn the_types_of_the_rows_are_those_of_the_reference() {
    let i = initial().unwrap();
    let n = Names::of(&i);
    let forms = i.forms::<PgType>().unwrap();
    let relations: HashMap<Oid, Oid> = forms.iter().map(|t| (t.oid, t.typrelid)).collect();
    // Those of the seed keep their identifier; the vectors have those made with their catalog.
    let vectors = include_str!("../../testdata/row_types.tsv");
    let known: Vec<&str> = vectors.lines().filter_map(|l| l.split('\t').next()).collect();
    let line = |t: &PgType| {
        line!(
            "\t",
            t.typname,
            t.typnamespace,
            t.typowner,
            t.typlen,
            u8::from(t.typbyval),
            letter(t.typtype),
            letter(t.typcategory),
            u8::from(t.typispreferred),
            u8::from(t.typisdefined),
            letter(t.typdelim),
            if t.typrelid.is_valid() { name(&n.classes, t.typrelid) } else { String::new() },
            t.typsubscript,
            name(&n.types, t.typelem),
            name(&n.types, t.typarray),
            t.typinput,
            t.typoutput,
            t.typreceive,
            t.typsend,
            t.typmodin,
            t.typmodout,
            t.typanalyze,
            letter(t.typalign),
            letter(t.typstorage),
            u8::from(t.typnotnull),
            t.typbasetype,
            t.typtypmod,
            t.typndims,
            t.typcollation,
        )
    };
    let of_rows = |t: &&PgType| {
        t.typrelid.is_valid() || relations.get(&t.typelem).is_some_and(|r| r.is_valid())
    };
    let own = |t: &&PgType| known.contains(&t.typname.as_str());
    let all = forms.iter().filter(of_rows);
    assert!(all.clone().count() >= known.len());
    compare("row_types", vectors, all.filter(own).map(line).collect());
}

#[test]
fn what_is_made_has_the_identifiers_of_the_reference() {
    let i = initial().unwrap();
    let made = |oid: &Oid| (10000..12000).contains(&oid.0);
    let types = i.forms::<PgType>().unwrap().into_iter().map(|t| ("type", t.oid, t.typname));
    let constraints = i.forms::<PgConstraint>().unwrap();
    let constraints = constraints.into_iter().map(|c| ("constraint", c.oid, c.conname));
    let of = types.chain(constraints).filter(|(_, oid, _)| made(oid));
    let lines = of.map(|(kind, oid, name)| format!("{kind}\t{oid}\t{name}")).collect();
    compare("identifiers", include_str!("../../testdata/identifiers.tsv"), lines);
}

#[test]
fn the_default_values_of_the_first_functions_are_constants() {
    let functions = initial().unwrap().forms::<PgProc>().unwrap();
    let mut seen = 0;
    for line in include_str!("../../testdata/arg_defaults.tsv").lines() {
        let (oid, expected) = line.split_once('\t').unwrap();
        let of = functions.iter().find(|p| p.oid.to_string() == oid).unwrap();
        let tree = from_text(of.proargdefaults.as_deref().unwrap()).unwrap();
        let Node::List(defaults) = tree else { panic!("{oid}: not a list") };
        assert_eq!(usize::try_from(of.pronargdefaults), Ok(defaults.len()), "{oid}");
        let written: Vec<String> = defaults.iter().map(constant).collect();
        // An array has another layout here.
        let own = |t: &str| t.split('|').take(5).collect::<Vec<_>>().join("|");
        for (got, want) in written.iter().zip(expected.split('\t')) {
            match want.starts_with("1009|") {
                true => assert_eq!(own(got), own(want), "{oid}"),
                false => assert_eq!(got, want, "{oid}"),
            }
        }
        assert_eq!(written.len(), expected.split('\t').count(), "{oid}");
        seen += 1;
    }
    assert_eq!(seen, functions.iter().filter(|p| p.proargdefaults.is_some()).count());
}

/// A constant with the bytes of its value: the eight of a word when it goes by value.
fn constant(node: &Node) -> String {
    let Node::Const(c) = node else { panic!("not a constant: {node:?}") };
    let word = |n: i64| n.to_le_bytes().to_vec();
    let bytes = c.constvalue.as_ref().map(|v| match v {
        Datum::Bool(b) => word((*b).into()),
        Datum::Int4(n) => word((*n).into()),
        Datum::Int8(n) => word(*n),
        Datum::Float8(n) => n.to_le_bytes().to_vec(),
        other => other.as_bytes().unwrap().to_vec(),
    });
    let bytes = bytes
        .map_or("null".to_owned(), |b| b.iter().map(u8::to_string).collect::<Vec<_>>().join(" "));
    format!(
        "{}|{}|{}|{}|{}|{bytes}",
        c.consttype, c.consttypmod, c.constcollid, c.constlen, c.constbyval
    )
}

#[test]
fn the_functions_of_the_operators_are_described() {
    let initial = initial().unwrap();
    let of_functions: Vec<_> = initial
        .forms::<PgDescription>()
        .unwrap()
        .into_iter()
        .filter(|d| d.classoid == PgProc::CATALOG)
        .collect();
    let ours = |d: &&PgDescription| d.description.starts_with("implementation of ");
    assert_eq!((of_functions.len(), of_functions.iter().filter(ours).count()), (3415, 791));
    let said = |oid| of_functions.iter().find(|d| d.objoid == Oid(oid)).map(|d| &*d.description);
    // int4eq.
    assert_eq!(said(65), Some("implementation of = operator"));
}
