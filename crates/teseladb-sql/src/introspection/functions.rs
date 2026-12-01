//! The functions of the introspection (contracts/bi-wire.md): `version()`, `current_database()`, `current_schema()`,
//! `current_schemas(bool)`, `current_user`, `pg_get_expr`, `format_type`, `pg_table_is_visible`, `obj_description`,
//! `col_description`, `pg_encoding_to_char`, `has_schema_privilege`, `has_table_privilege` and `pg_backend_pid()`.
//! Their values are the session's, so they are made for each statement. A collection has no defaults and no
//! comments; what the user cannot list is not in the catalogue, so every privilege asked for there holds.

use std::collections::BTreeMap;
use std::rc::Rc;

use teseladb_columns::array::{
    Array, ArrayRef, Int64Array, ListBuilder, StringArray, StringBuilder,
};
use teseladb_columns::datatypes::DataType;
use teseladb_names::sql_wire_types::ANNOUNCED_SERVER_VERSION;
use teseladb_sqlplan::common::{Result as PlanResult, ScalarValue, SqlError};
use teseladb_sqlplan::expr::{ColumnarValue, ScalarUDF, Volatility, create_udf};

use super::{INFORMATION_SCHEMA, PG_CATALOG, Visible, information_schema, pg_catalog, pg_types};
use crate::schema::ID_COLUMN;
use crate::vars::Vars;

/// What the session gives the functions besides what the user can list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFacts {
    /// The text of `version()`.
    pub version: String,
    /// The number of `pg_backend_pid()`: the connection's.
    pub backend_pid: i64,
}

fn constant(name: &str, inputs: Vec<DataType>, value: ScalarValue) -> Rc<ScalarUDF> {
    let data_type = value.data_type();
    let fun = Rc::new(move |_: &[ColumnarValue]| Ok(ColumnarValue::Scalar(value.clone())));
    // Made for each statement: within it the value never changes, so planning may fold it.
    Rc::new(create_udf(name, inputs, data_type, Volatility::Immutable, fun))
}

/// The number of rows of the arguments: that of their first array, or one.
fn rows(args: &[ColumnarValue]) -> Option<usize> {
    args.iter().find_map(|arg| match arg {
        ColumnarValue::Array(array) => Some(array.len()),
        ColumnarValue::Scalar(_) => None,
    })
}

/// `format_type(type, typmod)`: the name of the type of identifier `type`, NULL for an unknown one.
fn format_type() -> Rc<ScalarUDF> {
    let name_of = |oid: Option<i64>| oid.and_then(pg_types::by_oid).map(|t| t.sql_name);
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        let Some(first) = args.first() else {
            return Err(SqlError::Plan("format_type takes two arguments".into()));
        };
        match first {
            ColumnarValue::Scalar(ScalarValue::Int64(oid)) => {
                Ok(ColumnarValue::Scalar(ScalarValue::Utf8(name_of(*oid).map(str::to_owned))))
            }
            ColumnarValue::Scalar(_) => Ok(ColumnarValue::Scalar(ScalarValue::Utf8(None))),
            ColumnarValue::Array(array) => {
                let oids = array.as_any().downcast_ref::<Int64Array>().ok_or_else(|| {
                    SqlError::Plan("format_type takes the identifier of a type".into())
                })?;
                let names: StringArray = oids.iter().map(name_of).collect();
                Ok(ColumnarValue::Array(Rc::new(names) as ArrayRef))
            }
        }
    });
    let inputs = vec![DataType::Int64, DataType::Int64];
    Rc::new(create_udf("format_type", inputs, DataType::Utf8, Volatility::Immutable, fun))
}

/// A function that gives `value` for every row of its arguments.
fn per_row(name: &str, inputs: Vec<DataType>, value: ScalarValue) -> Rc<ScalarUDF> {
    let data_type = value.data_type();
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        Ok(match rows(args) {
            Some(rows) => ColumnarValue::Array(value.to_array_of_size(rows)?),
            None => ColumnarValue::Scalar(value.clone()),
        })
    });
    Rc::new(create_udf(name, inputs, data_type, Volatility::Stable, fun))
}

/// The error of a function given a value of another type than its own.
fn wrong_type(name: &str) -> SqlError {
    SqlError::Plan(format!("{name} was given a value of another type"))
}

/// A function of one integer that gives a text, value by value; NULL gives NULL.
fn int_to_text(name: &str, f: impl Fn(i64) -> Option<String> + 'static) -> Rc<ScalarUDF> {
    let label = name.to_owned();
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        match args.first() {
            Some(ColumnarValue::Scalar(ScalarValue::Int64(value))) => {
                Ok(ColumnarValue::Scalar(ScalarValue::Utf8(value.and_then(&f))))
            }
            Some(ColumnarValue::Scalar(_)) => Ok(ColumnarValue::Scalar(ScalarValue::Utf8(None))),
            Some(ColumnarValue::Array(array)) => {
                let ints = array
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .ok_or_else(|| wrong_type(&label))?;
                let out: StringArray = ints.iter().map(|value| value.and_then(&f)).collect();
                Ok(ColumnarValue::Array(Rc::new(out) as ArrayRef))
            }
            None => Err(wrong_type(&label)),
        }
    });
    Rc::new(create_udf(name, vec![DataType::Int64], DataType::Utf8, Volatility::Stable, fun))
}

/// A function of one text that gives an integer, value by value; NULL gives NULL.
fn text_to_int(name: &str, f: impl Fn(&str) -> Option<i64> + 'static) -> Rc<ScalarUDF> {
    let label = name.to_owned();
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        match args.first() {
            Some(ColumnarValue::Scalar(ScalarValue::Utf8(value))) => {
                Ok(ColumnarValue::Scalar(ScalarValue::Int64(value.as_deref().and_then(&f))))
            }
            Some(ColumnarValue::Scalar(_)) => Ok(ColumnarValue::Scalar(ScalarValue::Int64(None))),
            Some(ColumnarValue::Array(array)) => {
                let texts = array
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .ok_or_else(|| wrong_type(&label))?;
                let out: Int64Array = texts.iter().map(|value| value.and_then(&f)).collect();
                Ok(ColumnarValue::Array(Rc::new(out) as ArrayRef))
            }
            None => Err(wrong_type(&label)),
        }
    });
    Rc::new(create_udf(name, vec![DataType::Utf8], DataType::Int64, Volatility::Stable, fun))
}

/// A function of one text that gives a text, value by value; NULL gives NULL.
fn text_to_text(name: &str, f: impl Fn(&str) -> Option<String> + 'static) -> Rc<ScalarUDF> {
    let label = name.to_owned();
    let fun = Rc::new(move |args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        match args.first() {
            Some(ColumnarValue::Scalar(ScalarValue::Utf8(value))) => {
                Ok(ColumnarValue::Scalar(ScalarValue::Utf8(value.as_deref().and_then(&f))))
            }
            Some(ColumnarValue::Scalar(_)) => Ok(ColumnarValue::Scalar(ScalarValue::Utf8(None))),
            Some(ColumnarValue::Array(array)) => {
                let texts = array
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .ok_or_else(|| wrong_type(&label))?;
                let out: StringArray = texts.iter().map(|value| value.and_then(&f)).collect();
                Ok(ColumnarValue::Array(Rc::new(out) as ArrayRef))
            }
            None => Err(wrong_type(&label)),
        }
    });
    Rc::new(create_udf(name, vec![DataType::Utf8], DataType::Utf8, Volatility::Stable, fun))
}

/// `quote_ident(text)`: the name as the protocol writes an identifier, in double quotes unless it is made only of
/// lower-case letters, digits and underscores and does not start with a digit.
pub fn quote_ident(name: &str) -> String {
    let plain = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain { name.to_owned() } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

/// The parts of a qualified name such as `shop."Big Orders"`: unquoted parts in lower case, quoted ones as written.
pub fn identifier_parts(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = text.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            '.' if !quoted => parts.push(std::mem::take(&mut current)),
            c if quoted => current.push(c),
            c => current.extend(c.to_lowercase()),
        }
    }
    parts.push(current);
    parts
}

/// `parse_ident(text)`: the parts of a qualified name, as a list of texts.
fn parse_ident() -> Rc<ScalarUDF> {
    let list_type = DataType::new_list(DataType::Utf8, true);
    let fun = Rc::new(|args: &[ColumnarValue]| -> PlanResult<ColumnarValue> {
        let parts_of = |text: &str| {
            let parts: Vec<ScalarValue> = identifier_parts(text)
                .into_iter()
                .map(|part| ScalarValue::Utf8(Some(part)))
                .collect();
            ScalarValue::List(ScalarValue::new_list_nullable(&parts, &DataType::Utf8))
        };
        match args.first() {
            Some(ColumnarValue::Scalar(ScalarValue::Utf8(Some(text)))) => {
                Ok(ColumnarValue::Scalar(parts_of(text)))
            }
            Some(ColumnarValue::Array(array)) => {
                let texts = array
                    .as_any()
                    .downcast_ref::<StringArray>()
                    .ok_or_else(|| wrong_type("parse_ident"))?;
                let mut lists = ListBuilder::new(StringBuilder::new());
                for text in texts.iter() {
                    match text {
                        Some(text) => {
                            for part in identifier_parts(text) {
                                lists.values().append_value(part);
                            }
                            lists.append(true);
                        }
                        None => lists.append(false),
                    }
                }
                Ok(ColumnarValue::Array(Rc::new(lists.finish()) as ArrayRef))
            }
            Some(ColumnarValue::Scalar(_)) => Ok(ColumnarValue::Scalar(ScalarValue::List(
                ScalarValue::new_list_nullable(&[], &DataType::Utf8),
            ))),
            None => Err(wrong_type("parse_ident")),
        }
    });
    Rc::new(create_udf("parse_ident", vec![DataType::Utf8], list_type, Volatility::Immutable, fun))
}

/// The number the protocol gives a version such as `16.0` (160000), as `server_version_num` shows it.
fn version_number(version: &str) -> String {
    let mut numbers = version
        .split(|c: char| !c.is_ascii_digit())
        .take_while(|part| !part.is_empty())
        .map(|part| part.parse::<u32>().unwrap_or(0));
    let major = numbers.next().unwrap_or(0);
    let minor = numbers.next().unwrap_or(0);
    (major * 10_000 + minor).to_string()
}

/// What the session's names of relations, schemas, indexes and constraints stand for, for the functions that turn
/// an identifier into a name or a name into an identifier.
struct Names {
    /// The relations and indexes by identifier, with the name the protocol writes (qualified outside the session's
    /// schema).
    relations: BTreeMap<i64, String>,
    /// The identifiers of the relations by schema and name.
    by_name: BTreeMap<(String, String), i64>,
    /// The schemas by identifier.
    schemas: BTreeMap<i64, String>,
    /// The definition of each primary key's index.
    index_definitions: BTreeMap<i64, String>,
    /// The definition of each primary key's constraint.
    constraint_definitions: BTreeMap<i64, String>,
}

impl Names {
    fn of(visible: &Visible, schema: &str) -> Self {
        let mut names = Self {
            relations: BTreeMap::new(),
            by_name: BTreeMap::new(),
            schemas: BTreeMap::from([
                (pg_catalog::PG_CATALOG_OID, PG_CATALOG.to_owned()),
                (pg_catalog::INFORMATION_SCHEMA_OID, INFORMATION_SCHEMA.to_owned()),
            ]),
            index_definitions: BTreeMap::new(),
            constraint_definitions: BTreeMap::new(),
        };
        let written = |relation_schema: &str, name: &str| {
            if relation_schema == schema {
                quote_ident(name)
            } else {
                format!("{}.{}", quote_ident(relation_schema), quote_ident(name))
            }
        };
        for numbered in pg_catalog::numbered(visible) {
            let name = &numbered.relation.name;
            names.schemas.insert(numbered.schema_oid, numbered.schema.to_owned());
            names.relations.insert(numbered.oid, written(numbered.schema, name));
            names.by_name.insert((numbered.schema.to_owned(), name.clone()), numbered.oid);
            if numbered.keyed {
                let key = information_schema::primary_key_name(name);
                names.relations.insert(numbered.index_oid(), written(numbered.schema, &key));
                names.index_definitions.insert(
                    numbered.index_oid(),
                    format!(
                        "CREATE UNIQUE INDEX {} ON {} USING btree ({})",
                        quote_ident(&key),
                        written(numbered.schema, name),
                        quote_ident(ID_COLUMN)
                    ),
                );
                names.constraint_definitions.insert(
                    numbered.constraint_oid,
                    format!("PRIMARY KEY ({})", quote_ident(ID_COLUMN)),
                );
            }
        }
        names
    }

    /// The identifier of a relation written as text: its number, or its name with or without its schema (then
    /// looked for in `schema`; `pg_class` is the catalogue's own).
    fn oid_of(&self, text: &str, schema: &str) -> Option<i64> {
        let text = text.trim();
        if let Ok(number) = text.parse::<i64>() {
            return Some(number);
        }
        let parts = identifier_parts(text);
        match parts.as_slice() {
            [table] if table == "pg_class" => Some(pg_catalog::PG_CLASS_OID),
            [table] => self.by_name.get(&(schema.to_owned(), table.clone())).copied(),
            [db, table] if db == PG_CATALOG && table == "pg_class" => {
                Some(pg_catalog::PG_CLASS_OID)
            }
            [db, table] => self.by_name.get(&(db.clone(), table.clone())).copied(),
            _ => None,
        }
    }
}

/// The functions that turn identifiers into names and back, and the definitions of keys: `pg_get_userbyid`,
/// `pg_get_indexdef`, `pg_get_constraintdef`, `to_regclass` and `pg_partition_ancestors` (the relation itself: a
/// collection has no partitions), and those the syntax of casts becomes (`regclass_name`, `regnamespace_name`).
fn naming_functions(visible: &Visible, schema: &str) -> Vec<Rc<ScalarUDF>> {
    let names = Rc::new(Names::of(visible, schema));
    let user = visible.user.clone();
    let (relations, schemas, indexes, constraints, by_text, ancestors) = (
        Rc::clone(&names),
        Rc::clone(&names),
        Rc::clone(&names),
        Rc::clone(&names),
        Rc::clone(&names),
        Rc::clone(&names),
    );
    let (schema_a, schema_b) = (schema.to_owned(), schema.to_owned());
    vec![
        int_to_text("pg_get_userbyid", move |oid| {
            (oid == pg_catalog::USER_OID).then(|| user.clone())
        }),
        int_to_text("pg_get_indexdef", move |oid| indexes.index_definitions.get(&oid).cloned()),
        int_to_text("pg_get_constraintdef", move |oid| {
            constraints.constraint_definitions.get(&oid).cloned()
        }),
        int_to_text("regclass_name", move |oid| {
            Some(relations.relations.get(&oid).cloned().unwrap_or_else(|| oid.to_string()))
        }),
        int_to_text("regnamespace_name", move |oid| {
            Some(schemas.schemas.get(&oid).cloned().unwrap_or_else(|| oid.to_string()))
        }),
        text_to_int("to_regclass", move |text| by_text.oid_of(text, &schema_a)),
        text_to_int("pg_partition_ancestors", move |text| ancestors.oid_of(text, &schema_b)),
    ]
}

/// `current_setting(name)`: the session's variable, or what the protocol's tools read of the server: its version
/// (the one announced, not the text of `version()`, which starts with the protocol's name), its number and the
/// search path (the session's schema).
fn current_setting(vars: &Vars, schema: &str) -> Rc<ScalarUDF> {
    let version = ANNOUNCED_SERVER_VERSION.to_owned();
    let number = version_number(&version);
    let search_path = format!("\"$user\", {}", quote_ident(schema));
    let vars = vars.clone();
    text_to_text("current_setting", move |name| match name.to_ascii_lowercase().as_str() {
        "server_version" => Some(version.clone()),
        "server_version_num" => Some(number.clone()),
        "search_path" => Some(search_path.clone()),
        other => vars.get(other).map(str::to_owned),
    })
}

/// The functions of the introspection for a statement of a session.
pub fn functions(visible: &Visible, vars: &Vars, facts: &SessionFacts) -> Vec<Rc<ScalarUDF>> {
    let text = |value: &str| ScalarValue::Utf8(Some(value.to_owned()));
    let no_text = ScalarValue::Utf8(None);
    let schema = vars.database().unwrap_or(&visible.current_database).to_owned();
    let schemas = ScalarValue::List(ScalarValue::new_list_nullable(
        &[text(&schema), text(PG_CATALOG)],
        &DataType::Utf8,
    ));
    let mut out = naming_functions(visible, &schema);
    out.push(current_setting(vars, &schema));
    out.push(text_to_text("quote_ident", |name| Some(quote_ident(name))));
    out.push(parse_ident());
    out.push(per_row(
        "pg_relation_is_publishable",
        vec![DataType::Utf8],
        ScalarValue::Boolean(Some(false)),
    ));
    out.push(per_row(
        "has_any_column_privilege",
        vec![DataType::Utf8, DataType::Utf8],
        ScalarValue::Boolean(Some(true)),
    ));
    out.push(per_row(
        "pg_get_statisticsobjdef_columns",
        vec![DataType::Int64],
        ScalarValue::Utf8(None),
    ));
    out.extend([
        constant("version", Vec::new(), text(&facts.version)),
        constant("current_database", Vec::new(), text(&visible.current_database)),
        constant("current_schema", Vec::new(), text(&schema)),
        constant("current_schemas", vec![DataType::Boolean], schemas),
        constant("current_user", Vec::new(), text(&visible.user)),
        constant("pg_backend_pid", Vec::new(), ScalarValue::Int64(Some(facts.backend_pid))),
        // The ODBC driver of the protocol asks for it at connect: the node speaks UTF8 only.
        constant("pg_client_encoding", Vec::new(), text("UTF8")),
        format_type(),
        per_row("pg_get_expr", vec![DataType::Utf8, DataType::Int64], no_text.clone()),
        per_row("pg_table_is_visible", vec![DataType::Int64], ScalarValue::Boolean(Some(true))),
        per_row("obj_description", vec![DataType::Int64, DataType::Utf8], no_text.clone()),
        per_row("col_description", vec![DataType::Int64, DataType::Int64], no_text),
        per_row("pg_encoding_to_char", vec![DataType::Int64], text("UTF8")),
        per_row(
            "has_schema_privilege",
            vec![DataType::Utf8, DataType::Utf8],
            ScalarValue::Boolean(Some(true)),
        ),
        per_row(
            "has_table_privilege",
            vec![DataType::Utf8, DataType::Utf8],
            ScalarValue::Boolean(Some(true)),
        ),
    ]);
    out
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_columns::datatypes::{Field, Schema};
    use teseladb_sqlplan::common::config::ConfigOptions;
    use teseladb_sqlplan::expr::ScalarFunctionArgs;

    use super::*;
    use crate::introspection::{Relation, RelationKind, VisibleDatabase};

    /// `function` called with `args` over as many rows as the first array has, or one.
    fn call(function: &ScalarUDF, args: Vec<ColumnarValue>) -> PlanResult<ColumnarValue> {
        let number_rows = rows(&args).unwrap_or(1);
        function.invoke_with_args(ScalarFunctionArgs {
            args,
            arg_fields: Vec::new(),
            number_rows,
            return_field: Rc::new(Field::new("out", DataType::Utf8, true)),
            config_options: Rc::new(ConfigOptions::default()),
        })
    }

    fn texts(values: &[Option<&str>]) -> ColumnarValue {
        ColumnarValue::Array(Rc::new(StringArray::from(values.to_vec())))
    }

    fn ints(values: &[Option<i64>]) -> ColumnarValue {
        ColumnarValue::Array(Rc::new(Int64Array::from(values.to_vec())))
    }

    fn visible() -> Visible {
        let schema = Rc::new(Schema::new(vec![Field::new(ID_COLUMN, DataType::Int64, true)]));
        Visible {
            user: "ana".into(),
            current_database: "shop".into(),
            databases: vec![VisibleDatabase {
                name: "shop".into(),
                relations: vec![Relation {
                    name: "orders".into(),
                    kind: RelationKind::Table,
                    schema,
                }],
            }],
        }
    }

    #[test]
    fn an_identifier_is_quoted_unless_it_is_plain_lower_case() {
        assert_eq!(quote_ident("orders_2"), "orders_2");
        assert_eq!(quote_ident(""), "\"\"");
        assert_eq!(quote_ident("2nd"), "\"2nd\"");
        assert_eq!(quote_ident("Big"), "\"Big\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }

    #[test]
    fn a_qualified_name_splits_at_its_dots_outside_quotes() {
        assert_eq!(identifier_parts(" Shop.\"Big \"\"x\"\".y\" "), vec!["shop", "Big \"x\".y"]);
        assert_eq!(identifier_parts("a"), vec!["a"]);
    }

    #[test]
    fn a_function_given_a_value_of_another_type_or_none_is_refused() {
        let message = |result: PlanResult<ColumnarValue>| result.unwrap_err().to_string();
        let to_text = int_to_text("int_fn", |n| Some(n.to_string()));
        assert!(message(call(&to_text, vec![texts(&[Some("a")])])).contains("int_fn was given"));
        assert!(message(call(&to_text, Vec::new())).contains("int_fn was given"));
        let to_int = text_to_int("text_fn", |_| Some(1));
        assert!(message(call(&to_int, vec![ints(&[Some(1)])])).contains("text_fn was given"));
        assert!(message(call(&to_int, Vec::new())).contains("text_fn was given"));
        let same = text_to_text("same_fn", |t| Some(t.to_owned()));
        assert!(message(call(&same, vec![ints(&[Some(1)])])).contains("same_fn was given"));
        assert!(message(call(&same, Vec::new())).contains("same_fn was given"));
        let parse = parse_ident();
        assert!(message(call(&parse, vec![ints(&[Some(1)])])).contains("parse_ident was given"));
        assert!(message(call(&parse, Vec::new())).contains("parse_ident was given"));
        let format = format_type();
        assert!(message(call(&format, vec![texts(&[Some("a")])])).contains("identifier of a type"));
        assert!(message(call(&format, Vec::new())).contains("takes two arguments"));
    }

    #[test]
    fn a_relation_or_schema_without_a_name_is_written_as_its_number() {
        let functions = naming_functions(&visible(), "shop");
        let by_name = |name: &str| functions.iter().find(|f| f.name() == name).unwrap();
        let out = call(
            by_name("regclass_name"),
            vec![ints(&[Some(999_999), Some(pg_catalog::PG_CLASS_OID), None])],
        )
        .unwrap();
        let ColumnarValue::Array(out) = out else { panic!("an array") };
        let out = out.as_any().downcast_ref::<StringArray>().unwrap();
        assert_eq!(out.value(0), "999999");
        assert!(out.is_null(2));
        let out = call(
            by_name("regnamespace_name"),
            vec![ints(&[Some(pg_catalog::PG_CATALOG_OID), Some(77)])],
        )
        .unwrap();
        let ColumnarValue::Array(out) = out else { panic!("an array") };
        let out = out.as_any().downcast_ref::<StringArray>().unwrap();
        assert_eq!((out.value(0), out.value(1)), (PG_CATALOG, "77"));
    }

    #[test]
    fn a_relation_written_as_text_is_found_by_number_name_or_qualified_name() {
        let visible = visible();
        let names = Names::of(&visible, "shop");
        let orders = names.oid_of("orders", "shop").expect("the session's relation");
        assert_eq!(names.oid_of("shop.orders", "other"), Some(orders));
        assert_eq!(names.oid_of(" 42 ", "shop"), Some(42));
        assert_eq!(names.oid_of("pg_class", "shop"), Some(pg_catalog::PG_CLASS_OID));
        assert_eq!(names.oid_of("pg_catalog.pg_class", "shop"), Some(pg_catalog::PG_CLASS_OID));
        assert_eq!(names.oid_of("pg_catalog.pg_type", "shop"), None);
        assert_eq!(names.oid_of("other.pg_class", "shop"), None);
        assert_eq!(names.oid_of("missing", "shop"), None);
        assert_eq!(names.oid_of("a.b.c", "shop"), None);
    }
}
