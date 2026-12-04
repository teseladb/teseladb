//! The enumerations of an embedding model of the catalog (026 `data-model.md` §1), one definition for Group 0's
//! catalog (`teseladb-meta`) and for the check of index definitions against it (`teseladb-search`).

/// Which code computes a model's vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ModelLevel {
    /// Level 1: a static table in the node.
    Static,
    /// Level 2: an encoder on the cluster's inference threads.
    Encoder,
    /// Level 3: the tenant's provider, without weights in the cluster.
    Provider,
}

/// What a model produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelKind {
    /// A dense vector per text.
    Embedding,
    /// A score per pair of query and text.
    CrossEncoder,
    /// A sparse vector of weighted terms.
    Sparse,
}

impl ModelKind {
    /// Its name in the catalog.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ModelKind::Embedding => "embedding",
            ModelKind::CrossEncoder => "cross-encoder",
            ModelKind::Sparse => "sparse",
        }
    }
}

/// Where a model is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModelState {
    /// Registered; some node still lacks its executor or its copy.
    Registering,
    /// On every node: indexes may use it.
    Ready,
    /// Dropped; it leaves when no node has it projected.
    Retiring,
}

impl ModelState {
    /// Its name in the catalog.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ModelState::Registering => "REGISTERING",
            ModelState::Ready => "READY",
            ModelState::Retiring => "RETIRING",
        }
    }
}
