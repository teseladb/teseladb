//! What the requests of the models and of their providers ask of the node that has them: Group 0, the store of the weights and
//! the node's own copy of a file. [`NodeClient`] is the node that runs, and the tests have one in memory.

use std::time::Duration;

use crate::embed_models::EmbedModelsView;
use crate::error::{CommandError, INTERNAL_ERROR};
use teseladb_auth::audit::AuditType;
use teseladb_bson::Document;
use teseladb_io::engine::wait;
use teseladb_meta::command::Group0Command;
use teseladb_meta::embedding_models::ModelEntry;
use teseladb_meta::embedding_providers::{KeyUse, SealedSecret};
use teseladb_meta::group0::Group0Error;

use crate::model_store::{Load, ModelStore, Sha};
use crate::node_client::NodeClient;

/// Between two looks at what the nodes announced.
const PAUSE: Duration = Duration::from_millis(100);

/// The node that a request of models runs on. Every method fails when what it asks does not answer in time.
#[allow(clippy::missing_errors_doc, reason = "the one of all of them is that of the trait")]
pub trait ModelNode {
    /// The catalog of the models and the providers.
    fn models(&mut self) -> Result<EmbedModelsView, CommandError>;
    /// Changes Group 0; what it refused, if it did.
    fn change(&mut self, cmd: Group0Command) -> Result<Result<(), Group0Error>, CommandError>;
    /// The milliseconds of the wall clock.
    fn now_ms(&self) -> u64;
    /// Waits a little; whether there is any use in waiting more.
    fn pause(&mut self) -> bool;
    /// Writes a portion of a file.
    fn put_portion(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError>;
    /// The portion of a file that starts at an offset, if it came.
    fn portion(&mut self, sha: &Sha, offset: u64) -> Result<Option<Vec<u8>>, CommandError>;
    /// Writes how a load goes.
    fn put_load(&mut self, load: &Load) -> Result<(), CommandError>;
    /// The load of a file, if one is in progress.
    fn load(&mut self, sha: &Sha) -> Result<Option<Load>, CommandError>;
    /// The loads in progress.
    fn loads(&mut self) -> Result<Vec<Load>, CommandError>;
    /// A load ended, and its portions stay.
    fn end_load(&mut self, sha: &Sha) -> Result<(), CommandError>;
    /// Removes the portions of a file and its load.
    fn forget(&mut self, sha: &Sha) -> Result<(), CommandError>;
    /// Writes a part of the node's own copy of a file.
    fn copy_put(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError>;
    /// Checks the node's own copy of a file of `total` bytes: the model it has, or why it has none.
    fn copy_check(&mut self, sha: &Sha, total: u64) -> Result<ModelEntry, String>;
    /// Seals the key of a provider with that of the cluster.
    fn seal(&mut self, of: (u32, &str, KeyUse), plain: &[u8])
    -> Result<SealedSecret, CommandError>;
    /// Leaves an event for the audit.
    fn audit(&mut self, event: AuditType, param: Document);
}

impl ModelNode for NodeClient {
    fn models(&mut self) -> Result<EmbedModelsView, CommandError> {
        NodeClient::models(self)
    }

    fn change(&mut self, cmd: Group0Command) -> Result<Result<(), Group0Error>, CommandError> {
        self.command(cmd)
    }

    fn now_ms(&self) -> u64 {
        self.handle().time_ms()
    }

    fn pause(&mut self) -> bool {
        wait::sleep(PAUSE);
        !self.cancelled()
    }

    fn put_portion(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError> {
        ModelStore(self).put_portion(sha, offset, data)
    }

    fn portion(&mut self, sha: &Sha, offset: u64) -> Result<Option<Vec<u8>>, CommandError> {
        ModelStore(self).portion(sha, offset)
    }

    fn put_load(&mut self, load: &Load) -> Result<(), CommandError> {
        ModelStore(self).put_load(load)
    }

    fn load(&mut self, sha: &Sha) -> Result<Option<Load>, CommandError> {
        ModelStore(self).load(sha)
    }

    fn loads(&mut self) -> Result<Vec<Load>, CommandError> {
        ModelStore(self).loads()
    }

    fn end_load(&mut self, sha: &Sha) -> Result<(), CommandError> {
        ModelStore(self).end_load(sha)
    }

    fn forget(&mut self, sha: &Sha) -> Result<(), CommandError> {
        ModelStore(self).forget(sha)
    }

    fn copy_put(&mut self, sha: &Sha, offset: u64, data: &[u8]) -> Result<(), CommandError> {
        let h = self.handle();
        crate::embed_models::put_part(h.data_dir.as_deref(), h.node.0, sha, offset, data)
            .map_err(|e| CommandError::new(INTERNAL_ERROR, e))
    }

    fn copy_check(&mut self, sha: &Sha, total: u64) -> Result<ModelEntry, String> {
        let h = self.handle();
        crate::embed_models::check_part(h.data_dir.as_deref(), h.node.0, sha, total)
    }

    fn seal(
        &mut self,
        of: (u32, &str, KeyUse),
        plain: &[u8],
    ) -> Result<SealedSecret, CommandError> {
        self.seal_provider_key(of, plain)
    }

    fn audit(&mut self, event: AuditType, param: Document) {
        NodeClient::audit(self, event, param);
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod memory;
