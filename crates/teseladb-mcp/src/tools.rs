//! The only tool, `sql` (FR-021, 036 FR-013): its arguments, its result and the entry of `tools/list`.

use teseladb_json::{Number, Object, Value};

use crate::calls::{LIMIT_CONFIG_BYTES, LIMIT_CONFIG_ROWS, LIMIT_TOOL_BYTES};

/// Its name.
pub const SQL: &str = "sql";
/// The argument with the name of the database.
pub const DATABASE: &str = "database";
/// The argument with the statement.
pub const STATEMENT: &str = "sql";
/// The argument with the values of `$1`, `$2`…
pub const PARAMETERS: &str = "parameters";
/// The argument with the most bytes of the answer.
pub const BYTES: &str = "responseBytesLimit";

const DESCRIPTION: &str = "Run a read-only SQL statement on a database (SELECT, WITH, VALUES, TABLE, EXPLAIN, SHOW); its rows come as data. \
     The tables and their columns are in information_schema.columns.";

/// The kind of an argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    List,
    Count,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Text => "string",
            Kind::List => "array",
            Kind::Count => "integer",
        }
    }

    fn fits(self, v: &Value) -> bool {
        match self {
            Kind::Text => v.as_str().is_some(),
            Kind::List => v.as_array().is_some(),
            Kind::Count => v.as_u64().is_some(),
        }
    }
}

struct Arg {
    name: &'static str,
    kind: Kind,
    is_required: bool,
    description: &'static str,
}

const ARGS: [Arg; 4] = [
    Arg {
        name: DATABASE,
        kind: Kind::Text,
        is_required: true,
        description: "The database the statement runs on.",
    },
    Arg { name: STATEMENT, kind: Kind::Text, is_required: true, description: "One statement." },
    Arg {
        name: PARAMETERS,
        kind: Kind::List,
        is_required: false,
        description: "The values of $1, $2 and the next ones, in order.",
    },
    Arg {
        name: BYTES,
        kind: Kind::Count,
        is_required: false,
        description: "The most bytes of rows to answer, when it is under the limit of the server.",
    },
];

fn object(fields: impl IntoIterator<Item = (&'static str, Value)>) -> Object {
    let mut o = Object::new();
    for (name, value) in fields {
        o.insert(name, value);
    }
    o
}

fn typed(kind: &'static str) -> Value {
    Value::Object(object([("type", kind.into())]))
}

fn list_of(items: Value) -> Value {
    Value::Object(object([("type", "array".into()), ("items", items)]))
}

/// The schema of an object that has only some properties.
fn closed(properties: Object, required: Vec<Value>) -> Object {
    object([
        ("type", "object".into()),
        ("properties", Value::Object(properties)),
        ("required", Value::Array(required)),
        ("additionalProperties", Value::Bool(false)),
    ])
}

/// `inputSchema` (JSON Schema 2020-12).
#[must_use]
pub fn input_schema() -> Object {
    let property = |a: &Arg| {
        let mut o = object([("type", a.kind.name().into()), ("description", a.description.into())]);
        if a.kind == Kind::Count {
            o.insert("minimum", Value::Number(Number::Int(0)));
        }
        (a.name, Value::Object(o))
    };
    let required = ARGS.iter().filter(|a| a.is_required).map(|a| a.name.into()).collect();
    closed(object(ARGS.iter().map(property)), required)
}

/// `outputSchema`.
#[must_use]
pub fn output_schema() -> Object {
    let column = object([("name", typed("string")), ("type", typed("string"))]);
    let column = Value::Object(closed(column, vec!["name".into(), "type".into()]));
    let limits = [LIMIT_CONFIG_ROWS, LIMIT_CONFIG_BYTES, LIMIT_TOOL_BYTES].map(Value::from);
    let limit = object([("type", "string".into()), ("enum", Value::Array(limits.into()))]);
    let properties = object([
        ("columns", list_of(column)),
        ("rows", list_of(typed("object"))),
        ("count", typed("integer")),
        ("appliedLimits", list_of(Value::Object(limit))),
    ]);
    let required = properties.iter().map(|(name, _)| name.into()).collect();
    closed(properties, required)
}

/// The entry in `tools/list`.
#[must_use]
pub fn listing() -> Object {
    let annotations = object([
        ("title", SQL.into()),
        ("readOnlyHint", Value::Bool(true)),
        ("destructiveHint", Value::Bool(false)),
        ("openWorldHint", Value::Bool(true)),
    ]);
    object([
        ("name", SQL.into()),
        ("description", DESCRIPTION.into()),
        ("inputSchema", Value::Object(input_schema())),
        ("outputSchema", Value::Object(output_schema())),
        ("annotations", Value::Object(annotations)),
    ])
}

/// Checks `args` against the schema: no unknown names, the required ones present and each of its kind.
///
/// # Errors
///
/// The first fault.
pub fn check_args(args: &Object) -> Result<(), String> {
    for (name, v) in args.iter() {
        let Some(arg) = ARGS.iter().find(|a| a.name == name) else {
            return Err(format!("unknown argument {name}"));
        };
        if !arg.kind.fits(v) {
            return Err(format!("argument {name} has the wrong type"));
        }
    }
    match ARGS.iter().find(|a| a.is_required && args.get(a.name).is_none()) {
        Some(missing) => Err(format!("argument {} is required", missing.name)),
        None => Ok(()),
    }
}
