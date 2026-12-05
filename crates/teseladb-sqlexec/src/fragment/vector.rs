//! The search of a vector index in the specification of a fragment (026 FR-053).

use teseladb_bson::{Document, Value};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::logical_plan::vector_search::VectorSimilarity;

use super::{ExprSpec, array, bad, boolean, document, get, int, string};

/// The search of a vector index a fragment reads its range by: the node of the range searches the index of the column
/// with the query and gives the `k` rows nearest among those that meet the prefilter.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorSearchSpec {
    /// The index's name.
    pub index: String,
    /// The column of the vectors, one of the scan's.
    pub column: String,
    /// The index's similarity, by its name in the definition (`cosine`, `euclidean`, `dotProduct`).
    pub similarity: String,
    /// The query vector, finite components.
    pub query: Vec<f32>,
    /// The rows the range gives, at least one.
    pub k: i64,
    /// The candidates of the search, at least `k`.
    pub candidates: i64,
    /// Whether the index compares every vector.
    pub exact: bool,
    /// The distance of a row to the query, over the scan's columns: what an exact search ranks by.
    pub distance: ExprSpec,
    /// The conditions every row given meets, over the scan's columns.
    pub prefilter: Option<ExprSpec>,
}

impl VectorSearchSpec {
    pub(super) fn to_value(&self) -> Value {
        let query = self.query.iter().map(|v| Value::Double(f64::from(*v))).collect();
        let mut doc = Document::new();
        doc.push("index", self.index.clone());
        doc.push("column", self.column.clone());
        doc.push("similarity", self.similarity.clone());
        doc.push("query", Value::Array(query));
        doc.push("k", Value::Int64(self.k));
        doc.push("candidates", Value::Int64(self.candidates));
        doc.push("exact", self.exact);
        doc.push("distance", self.distance.to_value());
        if let Some(prefilter) = &self.prefilter {
            doc.push("prefilter", prefilter.to_value());
        }
        Value::Document(doc)
    }

    /// The search of `value`, in a fragment that reads `columns`: one the node can run, or an error.
    pub(super) fn from_value(value: &Value, columns: &[String]) -> Result<Self> {
        let doc = document(value, "vector")?;
        let query = array(doc, "query")?
            .iter()
            .map(|v| match v {
                // The components travel as doubles that came from Float32: back to Float32 they are the same.
                Value::Double(d) if d.is_finite() => Ok(*d as f32),
                _ => Err(bad("query vector")),
            })
            .collect::<Result<Vec<f32>>>()?;
        let similarity = string(doc, "similarity")?;
        let column = string(doc, "column")?;
        let (k, candidates) = (int(doc, "k")?, int(doc, "candidates")?);
        let known = VectorSimilarity::from_name(&similarity).is_some();
        if !known || query.is_empty() || k < 1 || candidates < k || !columns.contains(&column) {
            return Err(bad("vector search"));
        }
        Ok(Self {
            index: string(doc, "index")?,
            column,
            similarity,
            query,
            k,
            candidates,
            exact: boolean(doc, "exact")?,
            distance: ExprSpec::from_value(get(doc, "distance")?, "distance")?,
            prefilter: doc
                .get("prefilter")
                .map(|value| ExprSpec::from_value(value, "prefilter"))
                .transpose()?,
        })
    }
}
