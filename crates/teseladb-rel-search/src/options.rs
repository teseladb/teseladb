//! The options of an index: they and the types of the columns make its definition.

use teseladb_bson::{Document, Value, extjson};
use teseladb_names::ANALYZER_PREFIX;
use teseladb_rel_core::index_method::SearchColumn;
use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_search::analysis::analyzer::Analyzer;
use teseladb_search::definition::Definition;

use crate::embed::vector_field;
use crate::entry::{Kind, ValueType};
use crate::wrong;

/// The option with the language of the texts.
pub const LANGUAGE: &str = "language";
/// The option with an analyzer.
pub const ANALYZER: &str = "analyzer";
/// The option with the definitions of some columns.
pub const FIELDS: &str = "fields";
/// The option with the model that gives the texts their vectors.
pub const MODEL: &str = "model";

fn of_type(name: &str) -> Document {
    Document::new().with("type", name)
}

/// How a column is indexed when nothing else is written.
fn by_default(kind: Kind) -> Value {
    Value::Document(match kind {
        // The whole text as well, for its equality, its order and its facets.
        Kind::Text => {
            return Value::Array(vec![of_type("string").into(), of_type("token").into()]);
        }
        Kind::Number => of_type("number"),
        Kind::Boolean => of_type("boolean"),
        Kind::Date => of_type("date"),
        Kind::Uuid => of_type("uuid"),
        Kind::Json => of_type("document").with("dynamic", true),
    })
}

/// The definitions written for some columns.
fn written(text: &str, columns: &[(SearchColumn, ValueType)]) -> SqlResult<Document> {
    let fields = parsed(text)?;
    let known = |name: &str| columns.iter().any(|(c, _)| c.name == name);
    if let Some((name, _)) = fields.iter().find(|(name, _)| !known(name)) {
        let message = format!("option \"{FIELDS}\" names the column \"{name}\"");
        return Err(wrong(message).detail("The index does not have that column."));
    }
    Ok(fields)
}

/// The columns that say how they are indexed.
pub fn has_own(options: &[(String, String)]) -> SqlResult<Vec<String>> {
    let Some((_, text)) = options.iter().find(|(name, _)| name == FIELDS) else {
        return Ok(Vec::new());
    };
    Ok(parsed(text)?.iter().map(|(name, _)| name.to_owned()).collect())
}

fn parsed(text: &str) -> SqlResult<Document> {
    extjson::parse(text)
        .map_err(|_| wrong(format!("option \"{FIELDS}\" is not a valid JSON object")))
}

/// The analyzer of the texts, if the options say one.
fn analyzer(language: Option<&str>, analyzer: Option<&str>) -> SqlResult<Option<String>> {
    let (name, what, given) = match (language, analyzer) {
        (None, None) => return Ok(None),
        (Some(_), Some(_)) => {
            let message =
                format!("options \"{LANGUAGE}\" and \"{ANALYZER}\" are not given together");
            return Err(wrong(message));
        }
        (Some(language), None) => (format!("{ANALYZER_PREFIX}{language}"), LANGUAGE, language),
        (None, Some(name)) => (name.to_owned(), ANALYZER, name),
    };
    if Analyzer::builtin(&name).is_none() {
        return Err(wrong(format!("unrecognized search {what} \"{given}\"")));
    }
    Ok(Some(name))
}

/// Whether the texts of a column get a vector from the model of the index.
pub fn has_vector(value_type: ValueType) -> bool {
    value_type.kind == Kind::Text && !value_type.array
}

/// The definition of an index. `dimensions` is of the vectors of its model, if it has one.
pub fn definition(
    columns: &[(SearchColumn, ValueType)],
    options: &[(String, String)],
    dimensions: Option<usize>,
) -> SqlResult<Definition> {
    let option = |name: &str| options.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    let written = match option(FIELDS) {
        Some(text) => written(text, columns)?,
        None => Document::new(),
    };
    let mut fields = Document::new();
    for (column, value_type) in columns {
        // A dot in a path goes into a document.
        if column.name.contains('.') {
            let message = format!("column \"{}\" cannot be searched", column.name);
            return Err(SqlError::new(states::FEATURE_NOT_SUPPORTED, message)
                .detail("The name of a column of a search index cannot have a dot."));
        }
        let own = written.get(&column.name).cloned();
        fields.push(column.name.clone(), own.unwrap_or_else(|| by_default(value_type.kind)));
        if let Some(dimensions) = dimensions.filter(|_| has_vector(*value_type)) {
            let vector = of_type("vector")
                .with("numDimensions", i32::try_from(dimensions).unwrap_or(i32::MAX))
                .with("similarity", "cosine");
            fields.push(vector_field(&column.name), vector);
        }
    }
    let mappings = Document::new().with("dynamic", false).with("fields", fields);
    let mut all = Document::new().with("mappings", mappings);
    if let Some(name) = analyzer(option(LANGUAGE), option(ANALYZER))? {
        all.push(ANALYZER, name);
    }
    Definition::parse(&all).map_err(|e| {
        wrong("the definition of a column of the search index is wrong").detail(e.message(""))
    })
}
