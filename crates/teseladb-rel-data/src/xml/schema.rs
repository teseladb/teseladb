//! The types of SQL and the shapes of the tables in XML Schema, by sections 9.4 to 9.15 of SQL/XML.

use std::rc::Rc;

use teseladb_rel_core::ids::pg_type as t;
use teseladb_rel_core::row::TupleDesc;
use teseladb_rel_core::{Oid, Session, SqlResult};

use super::export::{Shape, database_name, need_schema_name, relation_name, schema_name};
use super::names::{of_parts, to_xml};
use super::values::uses_base64;
use crate::support::typcache::base_type;

/// What the modifier of a type has added.
const HEADER: i32 = 4;

/// The parts of the modifier of a `numeric`.
fn precision(type_mod: i32) -> (i32, i32) {
    let value = type_mod - HEADER;
    (value >> 16 & 0xffff, value & 0xffff)
}

/// The name of a type.
fn type_name(s: &mut Session, type_oid: Oid, type_mod: i32) -> SqlResult<String> {
    let name = match type_oid {
        t::BPCHAROID | t::VARCHAROID => {
            let name = if type_oid == t::BPCHAROID { "CHAR" } else { "VARCHAR" };
            return Ok(match type_mod {
                -1 => name.to_owned(),
                _ => format!("{name}_{}", type_mod - HEADER),
            });
        }
        t::NUMERICOID if type_mod != -1 => {
            let (precision, scale) = precision(type_mod);
            return Ok(format!("NUMERIC_{precision}_{scale}"));
        }
        t::TIMEOID | t::TIMETZOID | t::TIMESTAMPOID | t::TIMESTAMPTZOID => {
            let name = match type_oid {
                t::TIMEOID => "TIME",
                t::TIMETZOID => "TIME_WTZ",
                t::TIMESTAMPOID => "TIMESTAMP",
                _ => "TIMESTAMP_WTZ",
            };
            return Ok(match type_mod {
                -1 => name.to_owned(),
                _ => format!("{name}_{type_mod}"),
            });
        }
        t::NUMERICOID => "NUMERIC",
        t::INT4OID => "INTEGER",
        t::INT2OID => "SMALLINT",
        t::INT8OID => "BIGINT",
        t::FLOAT4OID => "REAL",
        t::FLOAT8OID => "DOUBLE",
        t::BOOLOID => "BOOLEAN",
        t::DATEOID => "DATE",
        t::XMLOID => "XML",
        _ => {
            let info = s.type_info(type_oid)?;
            let kind = if info.kind == t::TYPTYPE_DOMAIN { "Domain" } else { "UDT" };
            let schema = info.row.oid(t::TYPNAMESPACE)?;
            let name = info.row.str(t::TYPNAME)?.to_owned();
            let (database, schema) = (database_name(s)?, schema_name(s, schema)?);
            return Ok(of_parts(kind, &[database.as_deref(), schema.as_deref(), Some(&name)]));
        }
    };
    Ok(name.to_owned())
}

fn restriction(base: &str, inside: &str) -> String {
    format!("  <xsd:restriction base=\"xsd:{base}\">\n{inside}  </xsd:restriction>\n")
}

fn whole(base: &str, most: i64, least: i64) -> String {
    let inside = format!(
        "    <xsd:maxInclusive value=\"{most}\"/>\n    <xsd:minInclusive value=\"{least}\"/>\n"
    );
    restriction(base, &inside)
}

/// The definition of a type without a modifier, as the columns are given.
fn definition(s: &mut Session, type_oid: Oid) -> SqlResult<String> {
    if type_oid == t::XMLOID {
        return Ok("<xsd:complexType mixed=\"true\">\n  <xsd:sequence>\n    <xsd:any name=\"element\" minOccurs=\"0\" maxOccurs=\"unbounded\" processContents=\"skip\"/>\n  </xsd:sequence>\n</xsd:complexType>\n".to_owned());
    }
    const DATE: &str = "\\p{Nd}{4}-\\p{Nd}{2}-\\p{Nd}{2}";
    const TIME: &str = "\\p{Nd}{2}:\\p{Nd}{2}:\\p{Nd}{2}(.\\p{Nd}+)?";
    const ZONE: &str = "(\\+|-)\\p{Nd}{2}:\\p{Nd}{2}";
    let pattern = |base: &str, parts: &[&str]| {
        restriction(base, &format!("    <xsd:pattern value=\"{}\"/>\n", parts.concat()))
    };
    let plain = |base: &str| format!("  <xsd:restriction base=\"xsd:{base}\"></xsd:restriction>\n");
    let inside = match type_oid {
        t::BPCHAROID | t::VARCHAROID | t::TEXTOID => restriction("string", ""),
        t::BYTEAOID => restriction(if uses_base64(s) { "base64Binary" } else { "hexBinary" }, ""),
        t::INT2OID => whole("short", i16::MAX.into(), i16::MIN.into()),
        t::INT4OID => whole("int", i32::MAX.into(), i32::MIN.into()),
        t::INT8OID => whole("long", i64::MAX, i64::MIN),
        t::FLOAT4OID => plain("float"),
        t::FLOAT8OID => plain("double"),
        t::BOOLOID => plain("boolean"),
        t::TIMEOID => pattern("time", &[TIME]),
        t::TIMETZOID => pattern("time", &[TIME, ZONE]),
        t::TIMESTAMPOID => pattern("dateTime", &[DATE, "T", TIME]),
        t::TIMESTAMPTZOID => pattern("dateTime", &[DATE, "T", TIME, ZONE]),
        t::DATEOID => pattern("date", &[DATE]),
        _ if s.type_info(type_oid)?.kind == t::TYPTYPE_DOMAIN => {
            let (base, type_mod) = base_of(s, type_oid)?;
            let name = type_name(s, base, type_mod)?;
            format!("  <xsd:restriction base=\"{name}\"/>\n")
        }
        _ => String::new(),
    };
    let name = type_name(s, type_oid, -1)?;
    Ok(format!("<xsd:simpleType name=\"{name}\">\n{inside}</xsd:simpleType>\n"))
}

/// The type under a domain and the modifier the domains give it.
fn base_of(s: &mut Session, mut type_oid: Oid) -> SqlResult<(Oid, i32)> {
    let mut type_mod = -1;
    loop {
        let info = s.type_info(type_oid)?;
        if info.kind != t::TYPTYPE_DOMAIN {
            return Ok((type_oid, type_mod));
        }
        type_mod = info.row.need(t::TYPTYPMOD)?.as_i32()?;
        type_oid = info.row.oid(t::TYPBASETYPE)?;
    }
}

/// The definitions of the types of some columns, and of those under their domains.
fn definitions(s: &mut Session, descs: &[Rc<TupleDesc>]) -> SqlResult<String> {
    let mut types: Vec<Oid> = Vec::new();
    let columns = descs.iter().flat_map(|desc| &desc.attributes);
    for column in columns.filter(|column| !column.dropped) {
        if !types.contains(&column.type_oid) {
            types.push(column.type_oid);
        }
    }
    let mut at = 0;
    while let Some(type_oid) = types.get(at).copied() {
        let base = base_type(s, type_oid)?;
        if !types.contains(&base) {
            types.push(base);
        }
        at += 1;
    }
    let mut out = String::new();
    for type_oid in types {
        out.push_str(&definition(s, type_oid)?);
        out.push('\n');
    }
    Ok(out)
}

fn start(shape: &Shape) -> String {
    let mut out = "<xsd:schema\n    xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\"".to_owned();
    if !shape.space.is_empty() {
        out.push_str(&format!(
            "\n    targetNamespace=\"{}\"\n    elementFormDefault=\"qualified\"",
            shape.space
        ));
    }
    out.push_str(">\n\n");
    out
}

const END: &str = "</xsd:schema>";

/// The schema of the rows of a table or of a query.
pub(super) fn of_table(
    s: &mut Session,
    desc: &Rc<TupleDesc>,
    relation: Option<Oid>,
    shape: &Shape,
) -> SqlResult<String> {
    let (name, table_type, row_type) = match relation {
        Some(relation) => {
            let schema = s.catalog().relation(s, relation)?.map(|r| r.namespace);
            let schema = schema.map(|schema| schema_name(s, schema)).transpose()?.flatten();
            let name = relation_name(s, relation)?.unwrap_or_default();
            let database = database_name(s)?;
            let parts = [database.as_deref(), schema.as_deref(), Some(name.as_str())];
            let types = (of_parts("TableType", &parts), of_parts("RowType", &parts));
            (to_xml(&name, true, false), types.0, types.1)
        }
        None => {
            let name = if shape.is_forest { "row" } else { "table" };
            (name.to_owned(), "TableType".to_owned(), "RowType".to_owned())
        }
    };
    let mut out = start(shape);
    out.push_str(&definitions(s, std::slice::from_ref(desc))?);
    out.push_str(&format!("<xsd:complexType name=\"{row_type}\">\n  <xsd:sequence>\n"));
    let null = if shape.nulls { "nillable=\"true\"" } else { "minOccurs=\"0\"" };
    for column in desc.attributes.iter().filter(|column| !column.dropped) {
        let name = to_xml(&column.name, true, false);
        let type_name = type_name(s, column.type_oid, -1)?;
        out.push_str(&format!(
            "    <xsd:element name=\"{name}\" type=\"{type_name}\" {null}></xsd:element>\n"
        ));
    }
    out.push_str("  </xsd:sequence>\n</xsd:complexType>\n\n");
    if shape.is_forest {
        out.push_str(&format!("<xsd:element name=\"{name}\" type=\"{row_type}\"/>\n\n"));
    } else {
        out.push_str(&format!(
            "<xsd:complexType name=\"{table_type}\">\n  <xsd:sequence>\n    <xsd:element name=\"row\" type=\"{row_type}\" minOccurs=\"0\" maxOccurs=\"unbounded\"/>\n  </xsd:sequence>\n</xsd:complexType>\n\n"
        ));
        out.push_str(&format!("<xsd:element name=\"{name}\" type=\"{table_type}\"/>\n\n"));
    }
    out.push_str(END);
    Ok(out)
}

/// The schema of the tables of a schema.
pub(super) fn of_schema(
    s: &mut Session,
    schema: Oid,
    relations: &[Oid],
    descs: &[Rc<TupleDesc>],
    shape: &Shape,
) -> SqlResult<String> {
    let mut out = start(shape);
    out.push_str(&definitions(s, descs)?);
    let database = database_name(s)?;
    let name = need_schema_name(s, schema)?;
    let type_name = of_parts("SchemaType", &[database.as_deref(), Some(&name)]);
    let (group, kind, times) = if shape.is_forest {
        ("sequence", "RowType", " minOccurs=\"0\" maxOccurs=\"unbounded\"")
    } else {
        ("all", "TableType", "")
    };
    out.push_str(&format!("<xsd:complexType name=\"{type_name}\">\n  <xsd:{group}>\n"));
    for relation in relations {
        let relation = relation_name(s, *relation)?.unwrap_or_default();
        let type_name = of_parts(kind, &[database.as_deref(), Some(&name), Some(&relation)]);
        let element = to_xml(&relation, true, false);
        out.push_str(&format!(
            "    <xsd:element name=\"{element}\" type=\"{type_name}\"{times}/>\n"
        ));
    }
    let element = to_xml(&name, true, false);
    out.push_str(&format!(
        "  </xsd:{group}>\n</xsd:complexType>\n\n<xsd:element name=\"{element}\" type=\"{type_name}\"/>\n\n{END}"
    ));
    Ok(out)
}

/// The schema of the schemas of the database.
pub(super) fn of_database(
    s: &mut Session,
    schemas: &[Oid],
    descs: &[Rc<TupleDesc>],
    shape: &Shape,
) -> SqlResult<String> {
    let mut out = start(shape);
    out.push_str(&definitions(s, descs)?);
    let database = database_name(s)?;
    let catalog_type = of_parts("CatalogType", &[database.as_deref()]);
    out.push_str(&format!("<xsd:complexType name=\"{catalog_type}\">\n  <xsd:all>\n"));
    for schema in schemas {
        // One that is gone was not read either.
        let Some(name) = schema_name(s, *schema)? else { continue };
        let type_name = of_parts("SchemaType", &[database.as_deref(), Some(&name)]);
        let element = to_xml(&name, true, false);
        out.push_str(&format!("    <xsd:element name=\"{element}\" type=\"{type_name}\"/>\n"));
    }
    let element = to_xml(&database.unwrap_or_default(), true, false);
    out.push_str(&format!(
        "  </xsd:all>\n</xsd:complexType>\n\n<xsd:element name=\"{element}\" type=\"{catalog_type}\"/>\n\n{END}"
    ));
    Ok(out)
}
