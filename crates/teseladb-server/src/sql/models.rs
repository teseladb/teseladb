//! The models of 026 for the relational SQL (038 FR-006): `tesela_embed`, `tesela_rerank` and the indexes with a model run
//! those of a statement of the native SQL, with its limits, its permissions, its time and its audit.

use teseladb_rel_core::{SqlError, SqlResult, SqlState, states};
use teseladb_rel_search::{Models, Use};
use teseladb_sql::embed::{EmbedMode, SqlEmbedder};
use teseladb_sqlexec::error::coded_of;
use teseladb_sqlplan::common::SqlError as NodeError;
use teseladb_wire::error::{
    BAD_VALUE, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_MODEL_REJECTED,
    EMBEDDING_PROVIDER_UNAVAILABLE, EMBEDDING_QUOTA_EXCEEDED, MAX_TIME_MS_EXPIRED, UNAUTHORIZED,
};

/// The models a statement of the relational SQL runs.
pub struct StatementModels(Box<dyn SqlEmbedder>);

impl StatementModels {
    /// Those of `embedder`, made for the statement.
    #[must_use]
    pub fn new(embedder: Box<dyn SqlEmbedder>) -> StatementModels {
        StatementModels(embedder)
    }
}

/// The class of an error of the node.
fn state_of(code: i32) -> SqlState {
    let classes = [
        (EMBEDDING_MODEL_NOT_FOUND, states::UNDEFINED_OBJECT),
        (EMBEDDING_MODEL_NOT_READY, states::OBJECT_NOT_IN_PREREQUISITE_STATE),
        (EMBEDDING_MODEL_REJECTED, states::OBJECT_NOT_IN_PREREQUISITE_STATE),
        (EMBEDDING_MODEL_KIND_MISMATCH, states::WRONG_OBJECT_TYPE),
        (EMBEDDING_INFERENCE_UNAVAILABLE, states::CANNOT_CONNECT_NOW),
        (EMBEDDING_PROVIDER_UNAVAILABLE, states::CONNECTION_FAILURE),
        (EMBEDDING_QUOTA_EXCEEDED, states::CONFIGURATION_LIMIT_EXCEEDED),
        (UNAUTHORIZED, states::INSUFFICIENT_PRIVILEGE),
        (BAD_VALUE, states::INVALID_PARAMETER_VALUE),
        (MAX_TIME_MS_EXPIRED, states::QUERY_CANCELED),
    ];
    let known = classes.iter().find(|(known, _)| known.code == code);
    known.map_or(states::INTERNAL_ERROR, |(_, state)| *state)
}

/// An error of the node as the relational SQL gives it.
fn failed(error: &NodeError) -> SqlError {
    match coded_of(error) {
        Some(coded) => SqlError::new(state_of(coded.code), coded.message.clone()),
        None => SqlError::internal(error.to_string()),
    }
}

impl Models for StatementModels {
    fn dimensions(&mut self, model: &str) -> SqlResult<usize> {
        self.0.model(model).map(|m| m.dimensions).map_err(|e| failed(&e))
    }

    fn embed(&mut self, model: &str, text: &str, what_for: Use) -> SqlResult<Vec<f32>> {
        let mode = match what_for {
            Use::Document => EmbedMode::Document,
            Use::Query => EmbedMode::Query,
        };
        let mut vector = Vec::new();
        self.0.embed(model, mode, &[text], &mut vector).map_err(|e| failed(&e))?;
        Ok(vector)
    }

    fn rerank(&mut self, model: &str, query: &str, text: &str) -> SqlResult<f64> {
        let mut scores = Vec::new();
        self.0.rerank(model, query, &[text], &mut scores).map_err(|e| failed(&e))?;
        scores.first().copied().ok_or_else(|| SqlError::internal("the model gave no score"))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use teseladb_sql::embed::SqlModel;
    use teseladb_sqlplan::common::Result as PlanResult;
    use teseladb_wire::error::CommandError;

    use super::*;
    use crate::sql_host::from_command;

    /// One model, `known`, whose vectors say how long a text is and what it is for.
    struct Known;

    impl SqlEmbedder for Known {
        fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
            if name == "known" {
                return Ok(SqlModel { dimensions: 2, at_planning: true, rows_per_statement: None });
            }
            let message = format!("embedding model not found: {name}");
            Err(from_command(CommandError::new(EMBEDDING_MODEL_NOT_FOUND, message)))
        }

        fn embed(
            &mut self,
            name: &str,
            mode: EmbedMode,
            texts: &[&str],
            out: &mut Vec<f32>,
        ) -> PlanResult<()> {
            self.model(name)?;
            let is_query = f32::from(u8::from(mode == EmbedMode::Query));
            out.extend(texts.iter().flat_map(|t| [t.len() as f32, is_query]));
            Ok(())
        }

        fn rerank(
            &mut self,
            _: &str,
            query: &str,
            texts: &[&str],
            out: &mut Vec<f64>,
        ) -> PlanResult<()> {
            out.extend(texts.iter().map(|t| if t.contains(query) { 1.0 } else { 0.0 }));
            Ok(())
        }
    }

    #[test]
    fn the_models_of_a_statement_answer_the_relational_sql() {
        let mut models = StatementModels::new(Box::new(Known));
        assert_eq!(models.dimensions("known"), Ok(2));
        assert_eq!(models.embed("known", "cat", Use::Document), Ok(vec![3.0, 0.0]));
        assert_eq!(models.embed("known", "cat", Use::Query), Ok(vec![3.0, 1.0]));
        assert_eq!(models.rerank("known", "cat", "a cat"), Ok(1.0));
        let error = models.dimensions("other").unwrap_err();
        assert_eq!(error.code, states::UNDEFINED_OBJECT);
        assert_eq!(error.message, "embedding model not found: other");
    }

    #[test]
    fn an_error_without_a_class_is_internal() {
        assert_eq!(state_of(0), states::INTERNAL_ERROR);
        assert_eq!(state_of(UNAUTHORIZED.code), states::INSUFFICIENT_PRIVILEGE);
        let error = failed(&NodeError::Plan("broken".to_owned()));
        assert_eq!(error.code, states::INTERNAL_ERROR);
    }
}
