//! The access method `tesela_search`: what it keeps of a row and the rows it finds.

use std::any::Any;
use std::rc::Rc;

use teseladb_bson::{Document, Value};
use teseladb_rel_catalog::lsyscache::get_collation_isdeterministic;
use teseladb_rel_core::index_method::{
    ExtensionMethod, Match, MethodAnswer, SearchColumn, SearchIndex, SearchMethod, SearchRows,
};
use teseladb_rel_core::index_support::{PLACEHOLDER, context};
use teseladb_rel_core::services::ScanKey;
use teseladb_rel_core::{Datum, FnCall, Session, SqlError, SqlResult, states};
use teseladb_search::definition::Definition;
use teseladb_search::index::{IndexError, MemIndex};
use teseladb_search::query::search;

use crate::embed::{Use, dimensions, vector, vector_field, with_vectors};
use crate::entry::ValueType;
use crate::filter::{Filtered, filter};
use crate::options::{ANALYZER, FIELDS, LANGUAGE, MODEL, definition, has_own, has_vector};
use crate::query::{Place, QUERY, TEXT, all_of, failed, of_key, to_datum};
use crate::wrong;

const METHOD: SearchMethod = SearchMethod {
    name: "tesela_search",
    options: &[LANGUAGE, ANALYZER, FIELDS, MODEL],
    searches: &[TEXT, QUERY],
    score: "tesela_score",
    open,
};

/// How many documents taken out, and at least as many as those left, make the index in memory be written again.
const MOST_GONE: usize = 1024;

/// `tesela_search_handler`
pub fn handler(_: &mut Session, c: &mut FnCall<'_>) -> SqlResult<Option<Datum>> {
    context::<MethodAnswer>(c)?.set().0 = Some(ExtensionMethod::Search(METHOD));
    Ok(Some(PLACEHOLDER))
}

fn open(
    s: &mut Session,
    columns: &[SearchColumn],
    options: &[(String, String)],
) -> SqlResult<Rc<dyn SearchIndex>> {
    let mut typed = Vec::with_capacity(columns.len());
    for column in columns {
        typed.push((column.clone(), ValueType::of(s, column.type_oid)?));
    }
    let model = options.iter().find(|(name, _)| name == MODEL).map(|(_, model)| model.clone());
    let dimensions = match &model {
        Some(model) if !typed.iter().any(|(_, t)| has_vector(*t)) => {
            return Err(wrong(format!("option \"{MODEL}\" needs a column of text"))
                .detail(format!("The model is \"{model}\".")));
        }
        Some(model) => Some(dimensions(s, model)?),
        None => None,
    };
    let definition = definition(&typed, options, dimensions)?;
    let own = has_own(options)?;
    let column = |(column, value_type): (SearchColumn, ValueType)| Column {
        filtered: Filtered::of(value_type, own.contains(&column.name)),
        name: column.name,
        value_type,
    };
    let columns = typed.into_iter().map(column).collect();
    Ok(Rc::new(TextIndex { columns, definition, model }))
}

/// A column of an index.
#[derive(Debug)]
struct Column {
    name: String,
    value_type: ValueType,
    /// Which conditions the index looks for by itself.
    filtered: Option<Filtered>,
}

/// An index of `tesela_search`.
#[derive(Debug)]
pub struct TextIndex {
    columns: Rc<[Column]>,
    definition: Definition,
    /// The model of the vectors of its texts.
    model: Option<String>,
}

fn analysis(e: IndexError) -> SqlError {
    let detail = match e {
        IndexError::Analyzer(name) => format!("The analyzer \"{name}\" does not exist."),
        IndexError::Analysis(message) => message,
    };
    wrong("a text could not be analyzed for the search").detail(detail)
}

fn column_of<'a>(columns: &'a [Column], key: &ScanKey) -> SqlResult<&'a Column> {
    let column = usize::try_from(key.column - 1).ok().and_then(|at| columns.get(at));
    column.ok_or_else(|| SqlError::internal("a search in a column that is not there"))
}

/// The query of some conditions already prepared; `None` when all the rows meet it.
fn query_of(index: &MemIndex, columns: &[Column], keys: &[ScanKey]) -> SqlResult<Option<Document>> {
    let (mut queries, mut filters) = (Vec::new(), Vec::new());
    for key in keys {
        let column = column_of(columns, key)?;
        if [TEXT, QUERY].contains(&key.strategy) {
            let place = Place { index, column: &column.name, kind: column.value_type.kind };
            queries.push(place.complete(&of_key(key)?));
        } else if let Some(filtered) = column.filtered {
            filters.extend(filter(filtered, &column.name, key)?);
        }
    }
    Ok(all_of(queries, filters))
}

impl TextIndex {
    /// An index with some rows only.
    pub fn index<'a>(
        &self,
        entries: impl Iterator<Item = (&'a [u8], &'a [u8])>,
    ) -> SqlResult<MemIndex> {
        let mut index = MemIndex::new(self.definition.clone());
        for (key, entry) in entries {
            index.put(key, &document(entry)?).map_err(analysis)?;
        }
        Ok(index)
    }

    /// The query of some conditions already prepared.
    pub fn query(&self, index: &MemIndex, keys: &[ScanKey]) -> SqlResult<Option<Document>> {
        query_of(index, &self.columns, keys)
    }

    /// What it keeps of a row, with the vectors of its texts or without them.
    fn kept(
        &self,
        s: &mut Session,
        values: &[Option<Datum>],
        model: Option<&str>,
    ) -> SqlResult<Option<Vec<u8>>> {
        let mut document = Document::new();
        for (column, value) in self.columns.iter().zip(values) {
            let Some(value) = value else { continue };
            let value = column.value_type.value(s, value)?;
            if let (Some(model), true, Value::String(text)) =
                (model, has_vector(column.value_type), &value)
                && !text.is_empty()
            {
                let vector = vector(s, model, text, Use::Document)?;
                document.push(vector_field(&column.name), vector);
            }
            document.push(column.name.clone(), value);
        }
        // A row with nothing is there too: it meets a query of what a row must not have.
        entry_of(&document).map(Some)
    }
}

fn document(entry: &[u8]) -> SqlResult<Document> {
    Document::from_stored(entry.to_vec())
        .map_err(|_| SqlError::new(states::INDEX_CORRUPTED, "an entry of a search index is wrong"))
}

fn entry_of(document: &Document) -> SqlResult<Vec<u8>> {
    document.to_bytes().map_err(|_| {
        SqlError::new(states::PROGRAM_LIMIT_EXCEEDED, "the row is too large for a search index")
    })
}

impl SearchIndex for TextIndex {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn entry(&self, s: &mut Session, values: &[Option<Datum>]) -> SqlResult<Option<Vec<u8>>> {
        self.kept(s, values, self.model.as_deref())
    }

    fn asks(&self) -> bool {
        self.model.is_some()
    }

    /// The vectors come from the texts, and asking for them again costs as much as the first time.
    fn name_of(&self, s: &mut Session, values: &[Option<Datum>]) -> SqlResult<Option<Vec<u8>>> {
        self.kept(s, values, None)
    }

    fn name_in(&self, entry: &[u8]) -> SqlResult<Vec<u8>> {
        if self.model.is_none() {
            return Ok(entry.to_vec());
        }
        let vectors: Vec<String> = self.columns.iter().map(|c| vector_field(&c.name)).collect();
        let mut name = Document::new();
        for (field, value) in document(entry)?.iter() {
            if !vectors.iter().any(|v| v == field) {
                name.push(field, value.clone());
            }
        }
        entry_of(&name)
    }

    fn prepare(&self, s: &mut Session, keys: &[ScanKey]) -> SqlResult<Vec<ScanKey>> {
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            if [TEXT, QUERY].contains(&key.strategy) {
                let column = column_of(&self.columns, key)?;
                let query = with_vectors(s, &of_key(key)?, &column.name, self.model.as_deref())?;
                let argument = Some(to_datum(&query)?);
                out.push(ScanKey { strategy: QUERY, argument, ..key.clone() });
            } else if !key.collation.is_valid() || get_collation_isdeterministic(s, key.collation)?
            {
                // With another collation two texts can be equal and have different bytes.
                out.push(key.clone());
            }
        }
        Ok(out)
    }

    fn rows(&self) -> Box<dyn SearchRows> {
        let index = MemIndex::new(self.definition.clone());
        Box::new(TextRows { columns: self.columns.clone(), index, gone: 0 })
    }
}

/// The rows of an index in memory.
#[derive(Debug)]
struct TextRows {
    columns: Rc<[Column]>,
    index: MemIndex,
    /// The documents taken out, whose numbers are still there.
    gone: usize,
}

impl TextRows {
    /// The index without what was left of the documents taken out.
    fn written_again(&self) -> SqlResult<MemIndex> {
        let mut index = MemIndex::new(self.index.definition().clone());
        for key in self.index.keys() {
            if let Some(document) = self.index.document_of(key) {
                index.put(key, document).map_err(analysis)?;
            }
        }
        Ok(index)
    }
}

impl SearchRows for TextRows {
    fn put(&mut self, key: &[u8], entry: Option<&[u8]>) -> SqlResult<()> {
        self.gone += usize::from(self.index.document_of(key).is_some());
        match entry {
            Some(entry) => self.index.put(key, &document(entry)?).map_err(analysis)?,
            None => self.index.delete(key),
        }
        if self.gone >= MOST_GONE.max(self.index.len()) {
            self.index = self.written_again()?;
            self.gone = 0;
        }
        Ok(())
    }

    fn entry(&self, key: &[u8]) -> SqlResult<Option<Vec<u8>>> {
        self.index.document_of(key).map(entry_of).transpose()
    }

    fn find(&self, keys: &[ScanKey], most: Option<usize>) -> SqlResult<Vec<Match>> {
        let matched = |key: &[u8], score: f32| -> SqlResult<Option<Match>> {
            let entry = self.entry(key)?;
            Ok(entry.map(|entry| Match { key: key.to_vec(), entry: entry.into(), score }))
        };
        let Some(query) = query_of(&self.index, &self.columns, keys)? else {
            let all = self.index.keys().take(most.unwrap_or(usize::MAX));
            return all.filter_map(|key| matched(key, 0.0).transpose()).collect();
        };
        let hits = match most {
            Some(most) => search::run_top(&self.index, &query, most),
            None => search::run(&self.index, &query),
        };
        let hits = hits.map_err(failed)?;
        hits.iter().filter_map(|hit| matched(&hit.key, hit.score).transpose()).collect()
    }

    fn bytes(&self) -> u64 {
        self.index.memory_bytes()
    }
}
