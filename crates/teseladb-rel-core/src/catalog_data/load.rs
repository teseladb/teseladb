//! Reads `seed.txt`: the definitions and the first rows of the catalogs.

use crate::HashMap;
use crate::array::Array;
use crate::datum::{Datum, Oid};
use crate::error::{SqlError, SqlResult};
use crate::ids::pg_type as t;
use crate::relation::ElementLayout;
use crate::row::Row;

const SEED: &str = include_str!("seed.txt");
/// The statements that make the constraints of the catalogs, one per line.
pub const CONSTRAINTS: &str = include_str!("constraints.sql");

/// A catalog.
#[derive(Clone, Debug)]
pub struct CatalogDef {
    /// Its identifier.
    pub oid: Oid,
    /// Its name.
    pub name: &'static str,
    /// Whether every database shares it.
    pub shared: bool,
    /// The identifier of the type of its rows, 0 when it is given on creation.
    pub row_type: Oid,
    /// The columns: name, type and whether it takes no null, when the seed says so.
    pub columns: Vec<(&'static str, Oid, Option<bool>)>,
    /// Its first rows.
    pub rows: Vec<Row>,
}

/// An index of a catalog.
#[derive(Clone, Debug)]
pub struct IndexDef {
    /// Its identifier.
    pub oid: Oid,
    /// Its name.
    pub name: &'static str,
    /// The catalog.
    pub table: &'static str,
    /// Whether it is unique.
    pub unique: bool,
    /// Its columns with their classes of operators.
    pub columns: Vec<(&'static str, &'static str)>,
}

/// What the seed holds.
#[derive(Clone, Debug, Default)]
pub struct Seed {
    /// The catalogs, in the order they are made.
    pub catalogs: Vec<CatalogDef>,
    /// Their indexes.
    pub indexes: Vec<IndexDef>,
    /// The tables for their large values: identifier, identifier of its index and catalog.
    pub toast: Vec<(Oid, Oid, &'static str)>,
}

/// The names the marks of the seed stand for (D-247).
#[derive(Clone, Copy, Debug)]
pub struct Names<'a> {
    /// The name of the first role.
    pub superuser: &'a str,
    /// The name of the product the clients know, as `@N@`, in lower case as `@n@` and in its short form as `@P@`.
    pub product: [&'a str; 3],
}

fn type_named(name: &str) -> SqlResult<(Oid, Option<Oid>)> {
    let element = |oid| {
        (
            match oid {
                t::OIDOID => t::OIDARRAYOID,
                t::TEXTOID => t::TEXTARRAYOID,
                t::CHAROID => t::CHARARRAYOID,
                t::FLOAT4OID => t::FLOAT4ARRAYOID,
                t::INT2OID => t::INT2ARRAYOID,
                _ => t::ACLITEMARRAYOID,
            },
            Some(oid),
        )
    };
    Ok(match name {
        "bool" => (t::BOOLOID, None),
        "bytea" => (t::BYTEAOID, None),
        "char" => (t::CHAROID, None),
        "name" => (t::NAMEOID, None),
        "int2" => (t::INT2OID, None),
        "int4" => (t::INT4OID, None),
        "int8" => (t::INT8OID, None),
        "float4" => (t::FLOAT4OID, None),
        "float8" => (t::FLOAT8OID, None),
        "oid" => (t::OIDOID, None),
        "regproc" => (t::REGPROCOID, None),
        "text" => (t::TEXTOID, None),
        "xid" => (t::XIDOID, None),
        "pg_lsn" => (t::PG_LSNOID, None),
        "timestamptz" => (t::TIMESTAMPTZOID, None),
        "pg_node_tree" => (t::PG_NODE_TREEOID, None),
        "pg_ndistinct" => (t::PG_NDISTINCTOID, None),
        "pg_dependencies" => (t::PG_DEPENDENCIESOID, None),
        "pg_mcv_list" => (t::PG_MCV_LISTOID, None),
        "anyarray" => (t::ANYARRAYOID, None),
        // The type of the rows of a catalog has its identifier when the catalog is made.
        "_pg_statistic" => (Oid::INVALID, None),
        "int2vector" => (t::INT2VECTOROID, Some(t::INT2OID)),
        "oidvector" => (t::OIDVECTOROID, Some(t::OIDOID)),
        "_oid" => element(t::OIDOID),
        "_text" => element(t::TEXTOID),
        "_char" => element(t::CHAROID),
        "_float4" => element(t::FLOAT4OID),
        "_int2" => element(t::INT2OID),
        "_aclitem" => element(t::ACLITEMOID),
        other => {
            return Err(SqlError::internal(format!(
                "the seed has a column of unknown type {other}"
            )));
        }
    })
}

/// The words of a line: between quotes, a quote is written twice.
fn words(line: &str) -> Vec<(String, bool)> {
    let (mut out, mut chars) = (Vec::new(), line.chars().peekable());
    while let Some(c) = chars.next() {
        if c.is_whitespace() {
            continue;
        }
        let mut word = String::new();
        if c == '\'' {
            while let Some(c) = chars.next() {
                if c != '\'' {
                    word.push(c);
                } else if chars.next_if_eq(&'\'').is_some() {
                    word.push('\'');
                } else {
                    break;
                }
            }
            out.push((word, true));
            continue;
        }
        word.push(c);
        while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
            word.push(c);
        }
        out.push((word, false));
    }
    out
}

/// The elements of an array written as `{a, "b c", NULL}`. The spaces around an element are not of it.
fn elements(text: &str) -> Vec<Option<String>> {
    let inner = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')).unwrap_or(text);
    if inner.is_empty() {
        return Vec::new();
    }
    let (mut out, mut word, mut quoted, mut was_quoted) = (Vec::new(), String::new(), false, false);
    // How much of the word is not spaces at its end.
    let mut kept = 0;
    let mut chars = inner.chars().chain([',']);
    while let Some(c) = chars.next() {
        match c {
            '\\' => word.extend(chars.next()),
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            ',' if !quoted => {
                word.truncate(kept);
                let element = std::mem::take(&mut word);
                out.push((was_quoted || element != "NULL").then_some(element));
                (was_quoted, kept) = (false, 0);
                continue;
            }
            c if !quoted && c.is_whitespace() => {
                if !word.is_empty() {
                    word.push(c);
                }
                continue;
            }
            c => word.push(c),
        }
        kept = word.len();
    }
    out
}

/// The bits of the privileges by their letters, in the order of the bits.
const PRIVILEGES: &str = "arwdDxtXUCTcsAm";

fn acl_item(text: &str, roles: &HashMap<String, Oid>) -> SqlResult<Datum> {
    let bad = || SqlError::internal(format!("the seed has a wrong privilege {text}"));
    let role = |name: &str| {
        if name.is_empty() { Ok(Oid::INVALID) } else { roles.get(name).copied().ok_or_else(bad) }
    };
    let (grantee, rest) = text.split_once('=').ok_or_else(bad)?;
    // Without a grantor it is the first role.
    let (letters, grantor) = rest.split_once('/').unwrap_or((rest, "@U@"));
    let (mut bits, mut last) = (0u64, 0u64);
    for c in letters.chars() {
        if c == '*' {
            bits |= last << 32;
            continue;
        }
        last = 1 << PRIVILEGES.find(c).ok_or_else(bad)?;
        bits |= last;
    }
    let mut out = role(grantee)?.0.to_le_bytes().to_vec();
    out.extend(role(grantor)?.0.to_le_bytes());
    out.extend(bits.to_le_bytes());
    Ok(Datum::from(out))
}

fn scalar(oid: Oid, text: &str, roles: &HashMap<String, Oid>) -> SqlResult<Datum> {
    let bad = |_| SqlError::internal(format!("the seed has a wrong value {text} of type {oid}"));
    Ok(match oid {
        t::BOOLOID => Datum::Bool(text == "t"),
        t::CHAROID => Datum::Char(match text.as_bytes() {
            [b'\\', digits @ ..] if digits.len() == 3 => {
                u8::from_str_radix(&text[1..], 8).map_err(bad)?
            }
            bytes => bytes.first().copied().unwrap_or(0),
        }),
        t::INT2OID => Datum::Int2(text.parse().map_err(bad)?),
        t::INT4OID => Datum::Int4(text.parse().map_err(bad)?),
        t::INT8OID | t::PG_LSNOID | t::TIMESTAMPTZOID => Datum::Int8(text.parse().map_err(bad)?),
        t::OIDOID | t::XIDOID | t::REGPROCOID => {
            Datum::Oid(Oid(if text == "-" { 0 } else { text.parse().map_err(bad)? }))
        }
        t::FLOAT4OID => Datum::Float4(
            text.parse()
                .map_err(|_| SqlError::internal(format!("the seed has a wrong number {text}")))?,
        ),
        t::ACLITEMOID => acl_item(text, roles)?,
        _ => Datum::text(text),
    })
}

fn value(
    oid: Oid,
    element: Option<Oid>,
    text: &str,
    roles: &HashMap<String, Oid>,
) -> SqlResult<Datum> {
    let Some(element) = element else { return scalar(oid, text, roles) };
    let vector = matches!(oid, t::INT2VECTOROID | t::OIDVECTOROID);
    let items: Vec<Option<String>> = if vector {
        text.split_whitespace().map(|w| Some(w.to_owned())).collect()
    } else {
        elements(text)
    };
    let values = items
        .iter()
        .map(|i| i.as_deref().map(|i| scalar(element, i, roles)).transpose())
        .collect::<SqlResult<Vec<_>>>()?;
    let layout = ElementLayout::builtin(element)
        .ok_or_else(|| SqlError::internal("the seed has an array of a type without layout"))?;
    let mut array = Array::vector(element, values);
    if vector {
        // The two vectors of the catalogs count from 0 and keep their dimension when they are empty.
        (array.lengths, array.lower) = (vec![array.values.len() as i32], vec![0]);
    }
    array.to_datum(layout)
}

/// Reads the seed.
pub fn seed(names: Names<'_>) -> SqlResult<Seed> {
    let bad = |line: &str| SqlError::internal(format!("the seed has a wrong line: {line}"));
    let mut roles: HashMap<String, Oid> = HashMap::default();
    roles.insert("@U@".to_owned(), Oid(10));
    for line in SEED
        .lines()
        .skip_while(|l| !l.starts_with("create pg_authid "))
        .skip_while(|l| !l.starts_with("insert"))
    {
        if !line.starts_with("insert") {
            break;
        }
        if let [_, _, (oid, _), (name, _), ..] = words(line).as_slice() {
            roles.insert(name.clone(), Oid(oid.parse().map_err(|_| bad(line))?));
        }
    }
    let mut out = Seed::default();
    let mut lines = SEED.lines();
    while let Some(line) = lines.next() {
        let parts: Vec<&'static str> = line.split_whitespace().collect();
        match parts.as_slice() {
            ["create", name, oid, options @ ..] => {
                let row_type = options
                    .iter()
                    .position(|o| *o == "rowtype_oid")
                    .and_then(|i| options.get(i + 1));
                let mut def = CatalogDef {
                    oid: Oid(oid.parse().map_err(|_| bad(line))?),
                    name,
                    shared: options.contains(&"shared_relation"),
                    row_type: Oid(row_type.map_or(Ok(0), |o| o.parse()).map_err(|_| bad(line))?),
                    columns: Vec::new(),
                    rows: Vec::new(),
                };
                for column in lines.by_ref().skip(1).take_while(|l| l.trim() != ")") {
                    let mut parts = column.trim().trim_end_matches(',').split_whitespace();
                    let (Some(name), Some("="), Some(kind)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        return Err(bad(column));
                    };
                    let null = match parts.collect::<Vec<_>>().as_slice() {
                        ["FORCE", "NOT", "NULL"] => Some(true),
                        ["FORCE", "NULL"] => Some(false),
                        _ => None,
                    };
                    def.columns.push((name, type_named(kind)?.0, null));
                }
                out.catalogs.push(def);
            }
            ["insert", ..] => {
                let def = out.catalogs.last_mut().ok_or_else(|| bad(line))?;
                let words = words(line);
                let values =
                    words.get(2..words.len().saturating_sub(1)).ok_or_else(|| bad(line))?;
                if values.len() != def.columns.len() {
                    return Err(bad(line));
                }
                let mut row = Vec::with_capacity(values.len());
                for ((text, quoted), (_, kind, _)) in values.iter().zip(&def.columns) {
                    if text == "_null_" && !quoted {
                        row.push(None);
                        continue;
                    }
                    let element = element_of(*kind);
                    let text = if element == Some(t::ACLITEMOID) || !text.contains('@') {
                        text.clone()
                    } else {
                        let [full, lower, short] = names.product;
                        text.replace("@U@", names.superuser)
                            .replace("@N@", full)
                            .replace("@n@", lower)
                            .replace("@P@", short)
                    };
                    row.push(Some(value(*kind, element, &text, &roles)?));
                }
                def.rows.push(Row(row));
            }
            ["declare", "toast", table, index, "on", catalog] => {
                let oid = |t: &str| t.parse().map(Oid).map_err(|_| bad(line));
                out.toast.push((oid(table)?, oid(index)?, catalog));
            }
            ["declare", rest @ ..] => {
                let unique = rest.first() == Some(&"unique");
                let rest = if unique { &rest[1..] } else { rest };
                let ["index", name, oid, "on", table, "using", ..] = rest else {
                    return Err(bad(line));
                };
                let (open, close) = (
                    line.find('(').ok_or_else(|| bad(line))?,
                    line.rfind(')').ok_or_else(|| bad(line))?,
                );
                let columns = line[open + 1..close]
                    .split(',')
                    .filter_map(|c| c.trim().split_once(' '))
                    .collect();
                out.indexes.push(IndexDef {
                    oid: Oid(oid.parse().map_err(|_| bad(line))?),
                    name,
                    table,
                    unique,
                    columns,
                });
            }
            _ => {}
        }
    }
    Ok(out)
}

fn element_of(oid: Oid) -> Option<Oid> {
    Some(match oid {
        t::INT2VECTOROID | t::INT2ARRAYOID => t::INT2OID,
        t::OIDVECTOROID | t::OIDARRAYOID => t::OIDOID,
        t::TEXTARRAYOID => t::TEXTOID,
        t::CHARARRAYOID => t::CHAROID,
        t::FLOAT4ARRAYOID => t::FLOAT4OID,
        t::ACLITEMARRAYOID => t::ACLITEMOID,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{pg_class, pg_proc, pg_type};

    fn load() -> Seed {
        seed(Names { superuser: "admin", product: ["Name", "name", "Short"] }).unwrap()
    }

    #[test]
    fn every_catalog_comes_with_its_rows() {
        let seed = load();
        assert_eq!(seed.catalogs.len(), 64);
        let rows = |name: &str| seed.catalogs.iter().find(|c| c.name == name).unwrap().rows.len();
        assert_eq!(rows("pg_proc"), 3415);
        assert_eq!(
            seed.catalogs.iter().map(|c| c.rows.len()).sum::<usize>(),
            SEED.lines().filter(|l| l.starts_with("insert")).count()
        );
        assert!(
            seed.indexes
                .iter()
                .all(|i| !i.columns.is_empty() && seed.catalogs.iter().any(|c| c.name == i.table))
        );
    }

    #[test]
    fn the_rows_have_the_values_of_their_types() {
        let seed = load();
        let procs = &seed.catalogs[0];
        assert_eq!((procs.name, procs.oid), ("pg_proc", pg_proc::PROCEDURE_RELATION_ID));
        let boolin =
            procs.rows.iter().find(|r| r.oid(1).unwrap() == crate::functions::F_BOOLIN).unwrap();
        assert_eq!(boolin.str(pg_proc::PROSRC).unwrap(), "boolin");
        assert_eq!(
            crate::session::oid_vector(
                boolin.need(pg_proc::PROARGTYPES).unwrap().as_bytes().unwrap()
            )
            .unwrap(),
            [t::CSTRINGOID]
        );
        let class = seed.catalogs.iter().find(|c| c.oid == pg_class::RELATION_RELATION_ID).unwrap();
        assert_eq!(class.columns.len(), pg_class::RELPARTBOUND as usize);
        assert!(
            seed.catalogs
                .iter()
                .flat_map(|c| &c.rows)
                .flat_map(|r| &r.0)
                .flatten()
                .all(|v| !v.as_str().is_ok_and(|v| v.contains("@N@")))
        );
    }

    #[test]
    fn the_columns_by_value_have_the_layout_of_their_type() {
        let seed = load();
        let types = seed.catalogs.iter().find(|c| c.oid == pg_type::TYPE_RELATION_ID).unwrap();
        for (catalog, (name, column, _)) in
            seed.catalogs.iter().flat_map(|c| c.columns.iter().map(move |column| (c.name, column)))
        {
            let row = types.rows.iter().find(|r| r.oid(1).unwrap() == *column);
            let need = |number: i16| row.unwrap().need(number).unwrap();
            if row.is_none() || !need(pg_type::TYPBYVAL).as_bool().unwrap() {
                continue;
            }
            let length = need(pg_type::TYPLEN).as_i16().unwrap();
            let align = need(pg_type::TYPALIGN).as_char().unwrap();
            let layout = ElementLayout::of(*column, length, true, align);
            assert_eq!(ElementLayout::builtin(*column), Some(layout), "{catalog}.{name}");
        }
    }

    #[test]
    fn words_and_elements_keep_their_quotes() {
        assert_eq!(words("( 1 'it''s' _null_ )").len(), 5);
        assert_eq!(elements("{a,\"b,c\",NULL}"), [Some("a".into()), Some("b,c".into()), None]);
        let words = ["a", " b", "c d", ""].map(|word| Some(word.to_owned()));
        assert_eq!(elements("{a, \" b\" , c d ,\"\"}"), words);
    }
}
