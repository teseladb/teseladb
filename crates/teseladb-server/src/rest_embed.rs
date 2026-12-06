//! What the node does for `POST /v1/embeddings` (026 FR-099, `contracts/rest-embeddings.md`): it authorizes the
//! caller as 019 does a request, embeds the texts with the statement's embedder of `embed()` of the SQL (the same
//! models, levels, limits of the tenant and errors, 026 FR-056, FR-071), cuts the vectors to the Matryoshka dimension
//! asked for and leaves the call's line in the audit log with the model and the number of texts.
//!
//! - A model of the cluster asks for a key or a user that reads some database; a provider's model asks for the
//!   `embed` privilege on some database (the embedder checks it on the database it is given, the first the caller
//!   may embed on).
//! - The usage counts the tokens of the texts with the model's own tokenizer for a model of the cluster (levels 1 and
//!   2), and as the client of the providers estimates them for a provider's model.

use teseladb_auth::actions::ActionType;
use teseladb_auth::audit::AuditType;
use teseladb_auth::audit_param::{ModelUseSource, embedding_model_use};
use teseladb_auth::authz::{self, Target};
use teseladb_auth::privileges::{Privilege, Resource};
use teseladb_embed::cache::EmbedMode;
use teseladb_rest::embeddings::{Embedded, EmbeddingsAsk, InputType};
use teseladb_wire::commands::sql::command_error;
use teseladb_wire::commands::{Backend, Shared};
use teseladb_wire::connection::Connection;
use teseladb_wire::error::{BAD_VALUE, CommandError, INTERNAL_ERROR, UNAUTHORIZED};

use crate::backend::ServerBackend;

/// The database a provider's model is checked on when the caller may embed on none.
const NO_DATABASE: &str = "admin";

/// The databases `privileges` name, then [`NO_DATABASE`].
fn named_databases(privileges: &[Privilege]) -> Vec<String> {
    let mut dbs: Vec<String> = privileges
        .iter()
        .filter_map(|p| match &p.resource {
            Resource::Ns { db, .. } if !db.is_empty() => Some(db.clone()),
            _ => None,
        })
        .collect();
    dbs.push(NO_DATABASE.to_owned());
    dbs.dedup();
    dbs
}

/// Whether `privileges` read some database: a key or a user without that embeds nothing.
fn reads_some_database(privileges: &[Privilege]) -> bool {
    privileges.iter().any(|p| p.actions.contains(&ActionType::Find))
}

/// The database the embedder checks a provider's model on: the first `privileges` may embed on.
fn embed_database(privileges: Option<&[Privilege]>) -> String {
    let Some(p) = privileges else { return NO_DATABASE.to_owned() };
    named_databases(p)
        .into_iter()
        .find(|db| authz::allows(p, &Target::database(db), ActionType::Embed))
        .unwrap_or_else(|| NO_DATABASE.to_owned())
}

/// The dimensions model `name` gives: its own (`native`) and its Matryoshka ones from the catalog.
fn allowed_dimensions(backend: &mut ServerBackend, name: &str, native: usize) -> Vec<usize> {
    let mut dims = vec![native];
    if let Ok(view) = backend.embed_models() {
        let shown = crate::sql_embed::catalog_name(name);
        if let Some(e) = crate::sql_passages::entry_of(&view.models, shown) {
            dims.extend(e.matryoshka_dimensions.iter().map(|d| *d as usize));
        }
    }
    dims
}

/// The first `dims` values of `v`, of length one again when the model's vectors are.
fn cut(v: &[f32], dims: usize) -> Vec<f32> {
    let mut out = v[..dims.min(v.len())].to_vec();
    let norm = out.iter().map(|x| f64::from(*x) * f64::from(*x)).sum::<f64>().sqrt();
    if dims < v.len() && norm > 0.0 {
        for x in &mut out {
            *x = (f64::from(*x) / norm) as f32;
        }
    }
    out
}

/// The vectors of `ask` for the caller of `conn`.
///
/// # Errors
///
/// `Unauthorized` for a caller that reads no database or may not embed with a provider's model; `BadValue` for
/// dimensions the model does not have; the embedder's errors otherwise.
pub(crate) fn embed(
    conn: &mut Connection,
    backend: &mut ServerBackend,
    shared: &Shared,
    ask: &EmbeddingsAsk,
) -> Result<Embedded, CommandError> {
    let privileges = teseladb_wire::commands::authorize::privileges_of(conn, &mut *backend)?;
    if let Some(p) = &privileges
        && !reads_some_database(p)
    {
        return Err(CommandError::new(
            UNAUTHORIZED,
            format!("not authorized to embed with {}: the caller reads no database", ask.model),
        ));
    }
    let database = embed_database(privileges.as_deref());
    // The caller's tenant: no command ran on the backend to set it.
    let tenant =
        conn.auth.user.as_ref().map_or(teseladb_meta::tenants::DEFAULT_TENANT, |u| u.tenant);
    let mut embedder = backend
        .sql_embedder(tenant, &database, privileges)
        .ok_or_else(|| CommandError::new(INTERNAL_ERROR, "this node has no embedding service"))?;
    let model = embedder.model(&ask.model).map_err(|e| command_error(&e))?;
    let dims = match ask.dimensions {
        None => model.dimensions,
        Some(d) => {
            let allowed = allowed_dimensions(backend, &ask.model, model.dimensions);
            if !allowed.contains(&d) {
                return Err(CommandError::new(
                    BAD_VALUE,
                    format!("model {} has no dimension {d}: it gives {allowed:?}", ask.model),
                ));
            }
            d
        }
    };
    let mode = match ask.input_type {
        InputType::Query => EmbedMode::Query,
        InputType::Document => EmbedMode::Document,
    };
    let texts: Vec<&str> = ask.texts.iter().map(String::as_str).collect();
    let mut out = Vec::with_capacity(texts.len() * model.dimensions);
    embedder.embed(&ask.model, mode, &texts, &mut out).map_err(|e| command_error(&e))?;
    if model.dimensions == 0 || out.len() != texts.len() * model.dimensions {
        return Err(CommandError::new(INTERNAL_ERROR, "the model gave vectors of another length"));
    }
    let vectors = out.chunks(model.dimensions).map(|v| cut(v, dims)).collect();
    let tokens = embedder.embedded_tokens().unwrap_or_else(|| {
        texts.iter().map(|t| teseladb_embed::provider::estimate_tokens(t)).sum()
    });
    let provider = embedder.provider_of(&ask.model);
    let line = embedding_model_use(
        ModelUseSource::Embeddings,
        &ask.model,
        provider.as_deref(),
        texts.len(),
    );
    teseladb_wire::commands::audit::record(
        shared,
        conn,
        backend,
        vec![(AuditType::EmbeddingModelUse, line)],
        0,
    );
    Ok(Embedded { vectors, tokens })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn privilege(db: &str, actions: &[ActionType]) -> Privilege {
        Privilege {
            resource: Resource::Ns { db: db.to_owned(), collection: String::new() },
            actions: actions.to_vec(),
        }
    }

    #[test]
    fn a_cut_vector_is_of_length_one_again() {
        let v = cut(&[3.0, 4.0, 12.0], 2);
        assert_eq!(v, [0.6, 0.8]);
        assert_eq!(cut(&[3.0, 4.0], 2), [3.0, 4.0], "the model's own dimensions stay as they are");
    }

    #[test]
    fn a_provider_model_is_checked_on_the_first_database_the_caller_may_embed_on() {
        let p = [privilege("app", &[ActionType::Find]), privilege("shop", &[ActionType::Embed])];
        assert!(reads_some_database(&p));
        assert_eq!(embed_database(Some(&p)), "shop");
        let none = [privilege("app", &[ActionType::Insert])];
        assert!(!reads_some_database(&none));
        assert_eq!(embed_database(Some(&none)), NO_DATABASE);
        assert_eq!(embed_database(None), NO_DATABASE);
    }
}
