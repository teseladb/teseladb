//! The rows the tables of the reference server have in the catalogs, put in those of the session.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_rel_core::array::Array;
use teseladb_rel_core::ids::{CacheId, pg_statistic, pg_statistic_ext_data, pg_type as t};
use teseladb_rel_core::record::form;
use teseladb_rel_core::relation::{ElementLayout, Relation, Storage};
use teseladb_rel_core::{Datum, HashMap, Oid, Row, Session};
use teseladb_rel_testkit::Kit;

/// `pg_statistic::STATISTIC_KIND_BOUNDS_HISTOGRAM` as the file has it.
const BOUNDS_HISTOGRAM: &str = "7";
/// That of the lengths of the ranges, which are numbers, and the two whose values are those of the column.
const LENGTH_HISTOGRAM: &str = "6";
const VALUES: &str = "1";
const HISTOGRAM: &str = "2";
/// How a row is inside an array.
const ROW: ElementLayout = ElementLayout { length: -1, align: 8, storage: Storage::Bytes };

type Fields = Vec<Option<String>>;
/// The statistics of expressions, by the object they are of and whether they are of the children too.
type Expressions = HashMap<(String, String), Vec<Fields>>;

/// Reads a file of rows: the catalog and the text of each column, or `size`, the relation, its pages and its rows, or
/// `ends`, the relation, a column and its least and greatest values, or `expression`, what `CREATE STATISTICS` made of one.
pub fn load(kit: &mut Kit, text: &str) {
    let mut sizes = Vec::new();
    let mut ends: BTreeMap<Oid, Vec<(i16, [String; 2])>> = BTreeMap::new();
    let mut version = String::new();
    let mut expressions = Expressions::default();
    for line in text.lines() {
        let mut fields = line.split('\t');
        let catalog = fields.next().unwrap_or_default();
        let mut fields: Fields = fields.map(unescape).collect();
        if catalog == "expression" {
            let row = fields.split_off(2);
            let [Some(object), Some(inherit)] = &fields[..] else { panic!("whose they are") };
            expressions.entry((object.clone(), inherit.clone())).or_default().push(row);
            continue;
        }
        if catalog == "size" {
            sizes.push(fields.into_iter().flatten().collect::<Vec<_>>());
            continue;
        }
        if catalog == "ends" {
            let [Some(relation), Some(column), first, last] = &fields[..] else {
                panic!("two ends")
            };
            // The nulls of a boolean go first here.
            let (Some(first), Some(last)) = (first, last) else { continue };
            let column = column.parse().expect("a number");
            let both = [first.clone(), last.clone()];
            ends.entry(super::oid(relation)).or_default().push((column, both));
            continue;
        }
        catalog.clone_into(&mut version);
        insert(&mut kit.session, catalog, fields, &expressions);
    }
    for size in sizes {
        let [relation, pages, tuples] = &size[..] else { panic!("a size of three numbers") };
        let number = |text: &str| text.parse::<i32>().expect("a number");
        kit.sized(super::oid(relation), number(pages), number(tuples) as f32);
    }
    for (relation, columns) in ends {
        add_ends(kit, relation, &columns);
    }
}

/// A row with the least value of each column that is first in an index, and another with the greatest.
fn add_ends(kit: &mut Kit, relation: Oid, columns: &[(i16, [String; 2])]) {
    let desc = kit.session.relation(relation).expect("a table").desc.clone();
    let row = |kit: &mut Kit, end: usize| {
        let mut row = vec![None; desc.attributes.len()];
        for (column, both) in columns {
            let at = *column as usize - 1;
            row[at] = Some(datum(&mut kit.session, desc.attributes[at].type_oid, &both[end]));
        }
        row
    };
    let rows = vec![row(kit, 0), row(kit, 1)];
    kit.rows(relation, rows);
}

fn unescape(field: &str) -> Option<String> {
    if field == "\\N" {
        return None;
    }
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        match (c, if c == '\\' { chars.next() } else { None }) {
            (_, Some('t')) => out.push('\t'),
            (_, Some('n')) => out.push('\n'),
            (_, Some(other)) => out.push(other),
            (c, None) => out.push(c),
        }
    }
    Some(out)
}

fn insert(s: &mut Session, catalog: &str, fields: Fields, expressions: &Expressions) {
    let relation = catalog_named(s, catalog);
    let mut row = values(s, &relation, &fields);
    if catalog == "pg_statistic_ext_data"
        && let [Some(object), Some(inherit), ..] = &fields[..]
        && let Some(of) = expressions.get(&(object.clone(), inherit.clone()))
    {
        let statistics = catalog_named(s, "pg_statistic");
        let mut rows = Vec::with_capacity(of.len());
        for fields in of {
            // An expression without statistics has a null.
            let known = fields.iter().any(Option::is_some);
            rows.push(known.then(|| {
                let row = values(s, &statistics, fields);
                form(s, &statistics.desc, row).expect("the statistics of an expression")
            }));
        }
        let array = Array::vector(statistics.desc.type_oid, rows).to_datum(ROW);
        row = row.with(pg_statistic_ext_data::STXDEXPR, Some(array.expect("an array")));
    }
    s.catalog().insert(s, relation.oid, row).expect("the row");
}

fn catalog_named(s: &mut Session, catalog: &str) -> Rc<Relation> {
    let row = s.lookup(CacheId::Relnamensp, &[catalog.into(), Oid(11).into()]);
    let row = row.expect("the catalogs").unwrap_or_else(|| panic!("the catalog {catalog}"));
    let relation = row.oid(teseladb_rel_core::ids::pg_class::OID).expect("its identifier");
    s.relation(relation).expect("its columns")
}

/// The row of a catalog whose columns have some texts.
fn values(s: &mut Session, relation: &Relation, fields: &[Option<String>]) -> Row {
    let desc = &relation.desc;
    // The values of `pg_statistic` are of the type of the column, or of the one its operator says for the elements and for
    // the expressions.
    let element = |s: &mut Session, i: usize| -> Oid {
        let slot = i as i16 + 1 - pg_statistic::STAVALUES1;
        let field = |first: i16| fields[(first + slot) as usize - 1].clone().unwrap_or_default();
        let kind = field(pg_statistic::STAKIND1);
        if kind == LENGTH_HISTOGRAM {
            return t::FLOAT8OID;
        }
        let whole = [VALUES, HISTOGRAM, BOUNDS_HISTOGRAM].contains(&kind.as_str());
        let of_field = |n: i16| fields[n as usize - 1].clone().unwrap_or_default();
        let key = [
            super::oid(&of_field(pg_statistic::STARELID)).into(),
            Datum::Int2(of_field(pg_statistic::STAATTNUM).parse().expect("a column")),
        ];
        if whole && let Some(column) = s.lookup(CacheId::Attnum, &key).expect("the columns") {
            let of = column.oid(teseladb_rel_core::ids::pg_attribute::ATTTYPID).expect("its type");
            // The bounds of several ranges are those of one that covers them.
            return if of == t::INT4MULTIRANGEOID { t::INT4RANGEOID } else { of };
        }
        let op = super::oid(&field(pg_statistic::STAOP1));
        let op = s.need(CacheId::Operoid, &[op.into()]).expect("the operator");
        match op.oid(teseladb_rel_core::ids::pg_operator::OPRLEFT).expect("its type") {
            // The only columns that are arrays are of integers.
            t::ANYARRAYOID => t::INT4ARRAYOID,
            of => of,
        }
    };
    let mut values = Vec::with_capacity(fields.len());
    for (i, field) in fields.iter().enumerate() {
        let of = desc.attributes[i].type_oid;
        let value = field.as_ref().map(|text| match of {
            t::ANYARRAYOID => {
                let of = element(s, i);
                array(s, of, text)
            }
            of => datum(s, of, text),
        });
        values.push(value);
    }
    Row(values)
}

fn read(s: &mut Session, of: Oid, text: &str) -> Datum {
    let value = teseladb_rel_types::input::read(s, text, of, -1).expect("its function");
    value.expect("a value").expect("one that is not null")
}

/// A value from its text. What nobody reads in these tests is left empty.
fn datum(s: &mut Session, of: Oid, text: &str) -> Datum {
    let number = || text.parse::<i64>().unwrap_or_else(|_| panic!("{text:?} is not of {of}"));
    match of {
        t::BOOLOID => Datum::Bool(text.starts_with('t')),
        t::CHAROID => Datum::Char(text.bytes().next().unwrap_or(0)),
        t::INT2OID => Datum::Int2(number() as i16),
        t::INT4OID => Datum::Int4(number() as i32),
        t::INT8OID => Datum::Int8(number()),
        t::FLOAT4OID => Datum::Float4(text.parse().expect("a number")),
        t::FLOAT8OID => Datum::Float8(text.parse().expect("a number")),
        t::OIDOID | t::REGPROCOID | t::XIDOID => match text.parse::<u32>() {
            Ok(n) => Datum::Oid(Oid(n)),
            Err(_) if text == "-" => Datum::Oid(Oid::INVALID),
            Err(_) => Datum::Oid(function(s, text)),
        },
        t::INT2VECTOROID => vector(s, t::INT2OID, text),
        t::OIDVECTOROID => vector(s, t::OIDOID, text),
        t::FLOAT4ARRAYOID => array(s, t::FLOAT4OID, text),
        t::INT2ARRAYOID => array(s, t::INT2OID, text),
        t::OIDARRAYOID => array(s, t::OIDOID, text),
        t::TEXTARRAYOID => array(s, t::TEXTOID, text),
        t::CHARARRAYOID => array(s, t::CHAROID, text),
        t::INETOID
        | t::INT4RANGEOID
        | t::DATERANGEOID
        | t::NUMRANGEOID
        | t::BYTEAOID
        | t::INT4ARRAYOID
        | t::MONEYARRAYOID
        | t::JSONBOID
        | t::DATEOID
        | t::TIMESTAMPOID
        | t::TIMESTAMPTZOID
        | t::INTERVALOID
        | t::TIMEOID
        | t::TIMETZOID
        | t::NUMERICOID
        | t::UUIDOID
        | t::MACADDROID
        | t::MACADDR8OID
        | t::MONEYOID
        | t::VARBITOID => read(s, of, text),
        t::PG_NDISTINCTOID | t::PG_DEPENDENCIESOID | t::PG_MCV_LISTOID => {
            datum(s, t::BYTEAOID, text)
        }
        _ if s.type_info(of).expect("the type").kind == t::TYPTYPE_ENUM => read(s, of, text),
        _ => Datum::from(text.as_bytes().to_vec()),
    }
}

/// The function a name stands for.
fn function(s: &mut Session, name: &str) -> Oid {
    use teseladb_rel_core::ids::pg_proc;
    let filter = [(pg_proc::PRONAME, Datum::from(name))];
    let rows = s.catalog().scan(s, pg_proc::PROCEDURE_RELATION_ID, &filter).expect("the functions");
    rows.first().and_then(|r| r.oid(pg_proc::OID).ok()).unwrap_or_default()
}

fn layout(s: &mut Session, of: Oid) -> ElementLayout {
    s.type_info(of).expect("the type").layout
}

fn vector(s: &mut Session, of: Oid, text: &str) -> Datum {
    let values: Vec<_> = text.split_whitespace().map(|v| Some(datum(s, of, v))).collect();
    let mut array = Array::vector(of, values);
    (array.lengths, array.lower) = (vec![array.values.len() as i32], vec![0]);
    let layout = layout(s, of);
    array.to_datum(layout).expect("a vector")
}

/// `{1,"a b"}`.
fn array(s: &mut Session, of: Oid, text: &str) -> Datum {
    let inside = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')).expect("an array");
    let mut items = Vec::new();
    let (mut item, mut quoted, mut escaped, mut any) = (String::new(), false, false, false);
    for c in inside.chars() {
        any = true;
        match c {
            c if escaped => {
                item.push(c);
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => items.push(std::mem::take(&mut item)),
            c => item.push(c),
        }
    }
    if any {
        items.push(item);
    }
    let values: Vec<_> = items.iter().map(|v| Some(datum(s, of, v))).collect();
    let layout = layout(s, of);
    Array::vector(of, values).to_datum(layout).expect("an array")
}
