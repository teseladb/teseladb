//! Nested vectors (026 FR-073): the prefilters of a search and the element a nested
//! `filter` reads.

use teseladb_bson::{Document, RawDoc, Value};
use teseladb_mql::{Filter, FilterUse};

use crate::query::search::{SearchError, value_at};

/// The prefilter `f`, ready to match stored documents.
pub(super) fn compile(f: Option<&Document>) -> Result<Option<Filter>, SearchError> {
    let Some(f) = f else { return Ok(None) };
    let bytes = f.to_bytes().map_err(|e| SearchError(format!("{e:?}")))?;
    let raw = RawDoc::from_bytes(&bytes).map_err(|e| SearchError(format!("{e:?}")))?;
    Ok(Some(Filter::parse(raw, FilterUse::Query).map_err(|e| SearchError(e.message))?))
}

/// The bytes of `doc` with the value at `root` replaced by its nested element `ordinal` alone,
/// as `filter` reads a nested element (026 FR-073); none when the element is not there.
pub(super) fn element_bytes(doc: &Document, root: &str, ordinal: u32) -> Option<Vec<u8>> {
    let element = match value_at(doc, root)? {
        Value::Array(items) => items.get(ordinal as usize)?.clone(),
        v @ Value::Document(_) if ordinal == 0 => v.clone(),
        _ => return None,
    };
    replace_at(doc, root, element).to_bytes().ok()
}

/// `doc` with the value at dotted `path` set to `value`, through embedded documents.
fn replace_at(doc: &Document, path: &str, value: Value) -> Document {
    let (head, rest) = match path.split_once('.') {
        Some((h, r)) => (h, Some(r)),
        None => (path, None),
    };
    let mut out = Document::new();
    for (k, v) in doc.iter() {
        let v = match (k == head, rest, v) {
            (true, None, _) => value.clone(),
            (true, Some(r), Value::Document(inner)) => {
                Value::Document(replace_at(inner, r, value.clone()))
            }
            _ => v.clone(),
        };
        out.push(k, v);
    }
    out
}
