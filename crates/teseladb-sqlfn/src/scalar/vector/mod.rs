//! The vectors of SQL (026 FR-050, FR-051, contracts/sql-vector.md).
//!
//! `VECTOR(n)` is a fixed-size list of `n` Float32, the type of a field whose vectors have the dimensions of its index
//! or of `sqlSetSchema`. `VECTOR`, without `n`, is a list of Float32 whose rows each have their length: a field of BSON
//! vectors with nothing that gives `n`.

use std::rc::Rc;

use teseladb_columns::datatypes::{DataType, Field, FieldRef};
use teseladb_sqlparse::ast::DataType as SqlType;
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::expr::planner::TypePlanner;
use teseladb_sqlplan::plan_err;

/// The types of SQL the node adds to those of the planner: `VECTOR(n)` and `VECTOR`, in any case, as in
/// `CAST('[1, 2]' AS VECTOR(2))`.
#[derive(Debug, Default)]
pub struct VectorTypePlanner;

impl TypePlanner for VectorTypePlanner {
    fn plan_type_field(&self, sql_type: &SqlType) -> Result<Option<FieldRef>> {
        let SqlType::Custom(name, modifiers) = sql_type else { return Ok(None) };
        let [part] = name.0.as_slice() else { return Ok(None) };
        if !part.as_ident().value.eq_ignore_ascii_case(VECTOR_TYPE_NAME) {
            return Ok(None);
        }
        let data_type = match modifiers.as_slice() {
            [] => variable_vector_type(),
            [n] => match n.trim().parse::<i32>() {
                Ok(n) if n > 0 => vector_type(n),
                _ => return plan_err!("the dimensions of VECTOR are a positive number, not {n}"),
            },
            _ => return plan_err!("VECTOR takes one number of dimensions, not {modifiers:?}"),
        };
        Ok(Some(Rc::new(Field::new("", data_type, true))))
    }
}

pub mod distance;
pub mod embed;
pub mod planner;
pub mod rerank;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

make_udf_function!(distance::VecCosineDistance, vec_cosine_distance);
make_udf_function!(distance::VecL2Distance, vec_l2_distance);
make_udf_function!(distance::VecInnerProduct, vec_inner_product);
make_udf_function!(distance::VecDims, vec_dims);
make_udf_function!(distance::VecNorm, vec_norm);
make_udf_function!(embed::Embed, embed_without_node, embed::Embed::default);
make_udf_function!(rerank::Rerank, rerank_without_node, rerank::Rerank::default);

/// The vector functions, registered with the node's other scalar functions. `embed` and `rerank` are there without a
/// node, so that the catalogue lists them and a statement planned without one says why it refuses them; a statement of
/// a node gets its own ([`embed::embed_function_shared`], [`rerank::rerank_function`]).
pub fn functions() -> Vec<Rc<teseladb_sqlplan::expr::ScalarUDF>> {
    vec![
        vec_cosine_distance(),
        vec_l2_distance(),
        vec_inner_product(),
        vec_dims(),
        vec_norm(),
        embed_without_node(),
        rerank_without_node(),
    ]
}

/// The name of the vector type in SQL.
pub const VECTOR_TYPE_NAME: &str = "VECTOR";

/// `EmbeddingDimensionMismatch`: two vectors of different dimensions in one operation (026 contracts/options-metrics.md,
/// the block of TeselaDB's own codes of D-239).
pub const EMBEDDING_DIMENSION_MISMATCH: i32 = 1_000_000_009;
/// The name of [`EMBEDDING_DIMENSION_MISMATCH`].
pub const EMBEDDING_DIMENSION_MISMATCH_NAME: &str = "EmbeddingDimensionMismatch";

/// The element of a vector: a Float32 that may be NULL, as the lists of the columns name it.
pub fn vector_element() -> FieldRef {
    Rc::new(Field::new_list_field(DataType::Float32, true))
}

/// `VECTOR(dimensions)`.
pub fn vector_type(dimensions: i32) -> DataType {
    DataType::FixedSizeList(vector_element(), dimensions)
}

/// `VECTOR` without dimensions: each row has its own length.
pub fn variable_vector_type() -> DataType {
    DataType::List(vector_element())
}

/// The dimensions of a vector type: `Some(Some(n))` for `VECTOR(n)`, `Some(None)` for `VECTOR`, `None` for a type
/// that is not a vector.
pub fn vector_dimensions(data_type: &DataType) -> Option<Option<i32>> {
    match data_type {
        DataType::FixedSizeList(element, n) if element.data_type() == &DataType::Float32 => {
            Some(Some(*n))
        }
        DataType::List(element) if element.data_type() == &DataType::Float32 => Some(None),
        _ => None,
    }
}
