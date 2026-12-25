//! A node in memory for the tests of the requests of models: its Group 0, its store and its copies are maps.

use std::collections::BTreeMap;

use crate::embed_models::EmbedModelsView;
use crate::error::{CommandError, INTERNAL_ERROR, INVALID_OPTIONS};
use teseladb_auth::audit::AuditType;
use teseladb_bson::Document;
use teseladb_crypto::at_rest::{CipherMode, KeyRing};
use teseladb_meta::command::Group0Command;
use teseladb_meta::embedding_models::{ModelEntry, NodeInference};
use teseladb_meta::embedding_providers::{KeyUse, SealedSecret, seal_secret, secret_aad};
use teseladb_meta::group0::{Group0Error, Group0Result, Group0Sm};
use teseladb_types::NodeId;

use super::ModelNode;
use crate::model_store::{Load, Sha};

/// The node.
#[derive(Default)]
pub(crate) struct Memory {
    pub view: EmbedModelsView,
    /// Group 0 of the providers.
    pub group0: Option<Box<Group0Sm>>,
    /// The key of the cluster that seals those of the providers, as the first of `group0`.
    pub cluster_key: Option<[u8; 32]>,
    pub portions: BTreeMap<(Sha, u64), Vec<u8>>,
    pub loads: BTreeMap<Sha, Load>,
    /// What the check of a whole file gives.
    pub files: BTreeMap<Sha, Result<ModelEntry, String>>,
    pub copies: BTreeMap<Sha, Vec<u8>>,
    pub now: u64,
    /// What a node announces at the next pause.
    pub announces: Option<(NodeId, NodeInference)>,
    pub audited: Vec<(AuditType, Document)>,
}

fn nonce(out: &mut [u8]) -> std::io::Result<()> {
    out.fill(7);
    Ok(())
}

/// The ring of a key.
pub(crate) fn ring(key: &[u8; 32]) -> KeyRing {
    KeyRing::new(key, CipherMode::Gcm, nonce, "teseladb")
}

impl ModelNode for Memory {
    fn models(&mut self) -> Result<EmbedModelsView, CommandError> {
        let mut view = self.view.clone();
        if let Some(g) = &self.group0 {
            view.providers = (*g.embedding_providers).clone();
            view.models.provider_models = g.embedding_models.provider_models.clone();
        }
        Ok(view)
    }

    fn change(&mut self, cmd: Group0Command) -> Result<Result<(), Group0Error>, CommandError> {
        let live = self.view.live.clone();
        let models = &mut self.view.models;
        let went = match cmd {
            Group0Command::RegisterEmbeddingModel(e) => models.register(&e, &live),
            Group0Command::SetEmbeddingModelState { model, change } => {
                models.set_state(&model, change, &live)
            }
            other => {
                let g = self.group0.as_mut().expect("a Group 0 of the providers");
                let at = g.applied + 1;
                return Ok(match g.apply_command(at, &other) {
                    Group0Result::Err(e) => Err(e),
                    _ => Ok(()),
                });
            }
        };
        Ok(went.map_err(Group0Error::EmbeddingModel))
    }

    fn now_ms(&self) -> u64 {
        self.now
    }

    /// Each pause is a second.
    fn pause(&mut self) -> bool {
        self.now += 1_000;
        if let Some((node, inference)) = self.announces.take() {
            self.view.models.announce(node, inference);
        }
        true
    }

    fn put_portion(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError> {
        self.portions.insert((*sha, offset), data.to_vec());
        Ok(())
    }

    fn portion(&mut self, sha: &Sha, offset: u64) -> Result<Option<Vec<u8>>, CommandError> {
        Ok(self.portions.get(&(*sha, offset)).cloned())
    }

    fn put_load(&mut self, load: &Load) -> Result<(), CommandError> {
        self.loads.insert(load.sha256, load.clone());
        Ok(())
    }

    fn load(&mut self, sha: &Sha) -> Result<Option<Load>, CommandError> {
        Ok(self.loads.get(sha).cloned())
    }

    fn loads(&mut self) -> Result<Vec<Load>, CommandError> {
        Ok(self.loads.values().cloned().collect())
    }

    fn end_load(&mut self, sha: &Sha) -> Result<(), CommandError> {
        self.loads.remove(sha);
        Ok(())
    }

    fn forget(&mut self, sha: &Sha) -> Result<(), CommandError> {
        self.portions.retain(|(of, _), _| of != sha);
        self.end_load(sha)
    }

    fn copy_put(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError> {
        let copy = self.copies.entry(*sha).or_default();
        copy.truncate(usize::try_from(offset).expect("a small file"));
        copy.extend_from_slice(data);
        Ok(())
    }

    fn copy_check(&mut self, sha: &Sha, total: u64) -> Result<ModelEntry, String> {
        let whole = self.copies.get(sha).is_some_and(|c| c.len() as u64 == total);
        match self.files.get(sha) {
            Some(r) if whole => r.clone(),
            Some(_) => Err("the copy is not whole".to_owned()),
            None => Err("not a model file".to_owned()),
        }
    }

    fn seal(
        &mut self,
        (tenant, provider, key): (u32, &str, KeyUse),
        plain: &[u8],
    ) -> Result<SealedSecret, CommandError> {
        let Some(cluster) = self.cluster_key else {
            return Err(CommandError::new(INVALID_OPTIONS, "no cluster key"));
        };
        let sealed = seal_secret(&ring(&cluster), &secret_aad(tenant, provider, key), plain)
            .map_err(|e| CommandError::new(INTERNAL_ERROR, e.to_string()))?;
        Ok(SealedSecret { key_id: 1, sealed })
    }

    fn audit(&mut self, event: AuditType, param: Document) {
        self.audited.push((event, param));
    }
}
