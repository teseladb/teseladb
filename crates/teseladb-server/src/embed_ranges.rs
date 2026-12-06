//! The search indexes whose vectors come from derived writes (026 FR-065 to FR-070, `contracts/derived-writes.md`),
//! as the ranges and the embedding leader of this node see them.
//!
//! Core 0 builds [`EmbedIndexes`] from its copy of Group 0 with the rest of the ranges' view ([`crate::ranges::Ranges`])
//! and hands it to every core and to the node's embedding leader ([`crate::embed_driver`]). Each core keeps one
//! [`RangeCatalog`], shared by all its ranges ([`teseladb_range::sm::RangeSm::set_embed_catalog`]): a new view
//! replaces what it holds, so a range opened before sees an index created after. An index derives its vectors when
//! it is a `vectorSearch` index whose every pinned model is one of its tenant's provider (level 3) or a model of level
//! 2 of the catalog, which the leader's inference threads run ([`teseladb_meta::indexes::SearchIndexEntry::derives_in`],
//! 026 FR-084); the models of level 1 embed on the core that indexes.
//!
//! A write asks the catalog once per key it puts: without any such index the answer is an empty map's, so a node
//! without one pays one borrow and one comparison per key.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_keys::partition::Partitions;
use teseladb_meta::embedding_models::{EmbeddingModels, ModelKey};
use teseladb_meta::group0::Group0Sm;
use teseladb_meta::indexes::SearchIndexEntry;
use teseladb_range::sm::{EmbedCatalog, IndexShape};
use teseladb_search::definition::{PROVIDER_DEFAULT_DIMENSIONS, VectorDefinition, VectorField};

/// One index whose vectors come from derived writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbedIndex {
    /// Its identifier in Group 0.
    pub id: [u8; 12],
    /// The tenant of its collection.
    pub tenant: u32,
    /// Its collection.
    pub collection: u32,
    /// The version of its definition, which its orders carry.
    pub definition: u64,
    /// The dimensions of its vectors.
    pub dims: usize,
    /// The provider's name of its model, or the catalog's.
    pub model: String,
    /// The pin of its model of level 2, whose inference threads embed its texts; `None` for a provider's.
    pub encoder: Option<teseladb_meta::indexes::SearchModelPin>,
    /// Its definition as stored.
    pub spec: Vec<u8>,
    /// The keys of its collection, every partition included.
    pub span: (Vec<u8>, Vec<u8>),
}

impl EmbedIndex {
    /// The index's definition with its automatic embedding fields.
    ///
    /// # Errors
    ///
    /// The stored definition does not read back.
    pub fn read(&self) -> Result<VectorDefinition, String> {
        let (raw, _) = teseladb_wire::commands::search_indexes::split_definition(&self.spec)
            .map_err(|e| e.errmsg)?;
        VectorDefinition::read(&raw).map_err(|e| e.message(""))
    }
}

/// The indexes of the node's copy of Group 0 whose vectors come from derived writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmbedIndexes {
    /// The indexes of each collection, by tenant and collection.
    by_collection: BTreeMap<(u32, u32), Vec<u64>>,
    /// Each index by its identifier in the derived writes.
    indexes: BTreeMap<u64, EmbedIndex>,
}

impl EmbedIndexes {
    /// Those of `sm`.
    #[must_use]
    pub fn of(sm: &Group0Sm) -> EmbedIndexes {
        // Each collection with its tenant and the numbers of its partitions (D-186): its documents are under each.
        let collections: BTreeMap<u32, (u32, Partitions)> = sm
            .catalog
            .collections
            .values()
            .map(|c| (c.id, (c.tenant, c.partitions().unwrap_or(Partitions::single(c.id)))))
            .collect();
        let mut out = EmbedIndexes::default();
        let models = &*sm.embedding_models;
        for entry in sm.indexes.search.values().filter(|e| e.derives_in(models)) {
            let Some((tenant, parts)) = collections.get(&entry.collection) else { continue };
            let Some(mut index) = index_of(entry, *tenant, models) else { continue };
            index.span =
                (parts.start(*tenant).as_bytes().to_vec(), parts.end(*tenant).as_bytes().to_vec());
            let id = entry.derived_index();
            for number in parts.numbers() {
                out.by_collection.entry((*tenant, number)).or_default().push(id);
            }
            out.indexes.insert(id, index);
        }
        out
    }

    /// Whether no index derives its vectors.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.indexes.is_empty()
    }

    /// The index `id` of the derived writes names.
    #[must_use]
    pub fn get(&self, id: u64) -> Option<&EmbedIndex> {
        self.indexes.get(&id)
    }

    /// Every index with its identifier.
    pub fn iter(&self) -> impl Iterator<Item = (u64, &EmbedIndex)> {
        self.indexes.iter().map(|(id, e)| (*id, e))
    }

    /// The indexes over the collection of document `key`; none for a key that is not a document's.
    fn of_document(&self, key: &[u8]) -> &[u64] {
        if self.by_collection.is_empty() {
            return &[];
        }
        teseladb_changestream::changes::collection_of(key)
            .and_then(|c| self.by_collection.get(&c))
            .map_or(&[], Vec::as_slice)
    }
}

/// What the derived writes of `entry`, of a collection of `tenant`, carry with the catalog `models`: `None` for a
/// definition that does not read back or whose fields ask for vectors of different dimensions, which no single order
/// holds. A field of a model of level 2 without `numDimensions` takes the model's.
fn index_of(entry: &SearchIndexEntry, tenant: u32, models: &EmbeddingModels) -> Option<EmbedIndex> {
    let encoder = entry.models.iter().find(|p| !p.is_provider()).cloned();
    let model_dims = encoder.as_ref().and_then(|p| {
        let key = ModelKey { name: p.name.clone(), version: p.version };
        models.get(&key).map(|e| i64::from(e.dimensions))
    });
    let mut index = EmbedIndex {
        id: entry.id,
        tenant,
        collection: entry.collection,
        definition: u64::from(entry.version),
        dims: 0,
        model: String::new(),
        encoder,
        spec: entry.definition.clone(),
        span: (Vec::new(), Vec::new()),
    };
    let def = index.read().ok()?;
    let mut fields = def.fields.iter().filter_map(|f| match f {
        VectorField::AutoEmbed(a) => Some(a),
        _ => None,
    });
    let first = fields.next()?;
    let default = model_dims.unwrap_or(PROVIDER_DEFAULT_DIMENSIONS);
    let dims_of = |d: Option<i64>| usize::try_from(d.unwrap_or(default)).ok();
    let dims = dims_of(first.dimensions)?;
    if fields.any(|f| dims_of(f.dimensions) != Some(dims)) {
        return None;
    }
    index.dims = dims;
    index.model = first.catalog_name().to_owned();
    Some(index)
}

/// The catalog a core's ranges ask (`EmbedCatalog`), one per core, over the last [`EmbedIndexes`] the core received.
#[derive(Debug, Default)]
pub struct RangeCatalog {
    indexes: RefCell<Arc<EmbedIndexes>>,
}

impl RangeCatalog {
    /// Its ranges see `indexes` from now on.
    pub fn set(&self, indexes: Arc<EmbedIndexes>) {
        let same = *self.indexes.borrow() == indexes;
        if !same {
            *self.indexes.borrow_mut() = indexes;
        }
    }
}

impl EmbedCatalog for RangeCatalog {
    fn shape(&self, index: u64) -> Option<IndexShape> {
        let indexes = self.indexes.borrow();
        let e = indexes.get(index)?;
        Some(IndexShape { definition: e.definition, dims: e.dims })
    }

    fn embeds(&self, key: &[u8], _value_type: u8, _value: &[u8], out: &mut Vec<u64>) {
        self.indexes_of(key, out);
    }

    fn indexes_of(&self, key: &[u8], out: &mut Vec<u64>) {
        out.extend_from_slice(self.indexes.borrow().of_document(key));
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::rc::Rc;

    use teseladb_bson::{Document, Value};
    use teseladb_meta::indexes::{SearchIndexKind, SearchIndexStatus, SearchModelPin};
    use teseladb_range::sm::EmbedCatalog;

    use super::*;

    fn entry(models: Vec<SearchModelPin>, dims: Option<i32>) -> SearchIndexEntry {
        let mut field = Document::new()
            .with("type", Value::String("autoEmbed".into()))
            .with("path", Value::String("body".into()))
            .with("model", Value::String("gen-4".into()))
            .with("modality", Value::String("text".into()));
        if let Some(d) = dims {
            field = field.with("numDimensions", Value::Int32(d));
        }
        let def = Document::new().with("fields", Value::Array(vec![Value::Document(field)]));
        SearchIndexEntry {
            id: [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 9],
            collection: 5,
            name: "v".into(),
            kind: SearchIndexKind::VectorSearch,
            definition: def.to_bytes().expect("a definition"),
            status: SearchIndexStatus::Ready,
            version: 2,
            defined_ms: 0,
            models,
        }
    }

    /// The key of a document of collection `collection` of `tenant`.
    fn document(tenant: u32, collection: u32) -> Vec<u8> {
        let mut k = vec![teseladb_keys::space::DATA];
        k.extend_from_slice(&tenant.to_be_bytes());
        k.extend_from_slice(&collection.to_be_bytes());
        k.extend_from_slice(&teseladb_keys::DOCUMENTS.to_be_bytes());
        k.extend_from_slice(&[1, 2]);
        k
    }

    /// A provider's index of a collection answers for that collection's documents only, with its definition and
    /// dimensions; one of the cluster's models derives nothing.
    #[test]
    fn a_providers_index_answers_for_its_collections_documents() {
        let index = index_of(
            &entry(vec![SearchModelPin::provider("gen-4", 1)], Some(8)),
            3,
            &EmbeddingModels::default(),
        )
        .expect("a provider's index");
        assert_eq!((index.dims, index.definition, index.model.as_str()), (8, 2, "gen-4"));
        let id = entry(vec![], None).derived_index();
        assert_eq!(id, 9);
        let mut indexes = EmbedIndexes::default();
        indexes.by_collection.insert((3, 5), vec![id]);
        indexes.indexes.insert(id, index);
        let catalog = Rc::new(RangeCatalog::default());
        let mut out = Vec::new();
        let doc = document(3, 5);
        catalog.indexes_of(&doc, &mut out);
        assert!(out.is_empty(), "nothing before the view comes");
        catalog.set(Arc::new(indexes));
        catalog.indexes_of(&doc, &mut out);
        assert_eq!(out, [id]);
        assert_eq!(catalog.shape(id), Some(IndexShape { definition: 2, dims: 8 }));
        out.clear();
        let other = document(3, 6);
        catalog.indexes_of(&other, &mut out);
        assert!(out.is_empty(), "another collection's document");
        let defaults = index_of(
            &entry(vec![SearchModelPin::provider("gen-4", 1)], None),
            3,
            &EmbeddingModels::default(),
        );
        assert_eq!(defaults.map(|i| i.dims), usize::try_from(PROVIDER_DEFAULT_DIMENSIONS).ok());
        assert!(!entry(vec![], Some(8)).derives(), "no pinned model");
    }

    /// 026 T317 (FR-084): an index of a model of level 2 derives its vectors with the pin of its model, in the model's
    /// dimensions when its field names none.
    #[test]
    fn an_index_of_level_two_derives_in_the_dimensions_of_its_model() {
        use teseladb_meta::embedding_models::{
            ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
        };
        let pin = SearchModelPin {
            name: "acme/graph".into(),
            version: 1,
            sha256: [7; 32],
            tokenizer_version: 1,
            chunker_version: 1,
        };
        let mut models = EmbeddingModels::default();
        let key = ModelKey { name: pin.name.clone(), version: 1 };
        let model = ModelEntry {
            name: pin.name.clone(),
            version: 1,
            level: ModelLevel::Encoder,
            sha256: pin.sha256,
            dimensions: 4,
            kind: ModelKind::Embedding,
            executor: "graph".into(),
            architecture: Vec::new(),
            matryoshka_dimensions: Vec::new(),
            tokenizer: 0,
            tokenizer_version: 1,
            max_tokens: 64,
            pooling: 1,
            normalize: true,
            query_prefix: String::new(),
            document_prefix: String::new(),
            license: "MIT".into(),
            origin: "origin@1".into(),
            source: ModelSource::Custom,
            state: ModelState::Ready,
            pinned_by: std::collections::BTreeMap::new(),
            memory_bytes: 0,
            operator_set: 0,
        };
        models.models.insert(key, model);
        let e = entry(vec![pin.clone()], None);
        assert!(e.derives_in(&models));
        let index = index_of(&e, 3, &models).expect("an index of level 2");
        assert_eq!((index.dims, index.encoder), (4, Some(pin)));
    }
}
