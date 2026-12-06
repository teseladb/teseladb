//! 026 T171 (FR-044, FR-065, FR-068, `contracts/derived-writes.md`): an index of levels 2 and 3
//! takes the vectors of each version from the range's derived writes, with their version, and
//! keeps the vectors of a replaced version visible until the vectors of the version that replaces
//! it arrive.

use teseladb_bson::{Document, Value};
use teseladb_keys::Hlc;

use super::{AUTO_DIMS, auto_definition, run, text_query};
use crate::embed_source::testing::fake_vector;
use crate::vector_indexer::{DerivedContent, DerivedVectors, PassageVector, VectorIndexer};

fn v(physical: u64) -> Hlc {
    Hlc { physical, logical: 0 }
}

/// Version `at` of document `id` with `body`.
fn body_at(id: u8, at: Hlc, body: impl Into<Value>) -> (Vec<u8>, Hlc, Option<Document>) {
    (vec![id], at, Some(Document::new().with("_id", i32::from(id)).with("body", body)))
}

/// The vectors of version `at` of document `id`: one passage with the vector of `text`.
fn vectors_of(id: u8, at: Hlc, text: &str) -> DerivedVectors {
    let end = text.len() as u32;
    let vector = fake_vector(text, AUTO_DIMS as usize);
    let passages = vec![PassageVector { ordinal: 0, start: 0, end, vector }];
    DerivedVectors { key: vec![id], version: at, content: DerivedContent::Passages(passages) }
}

/// Whether an exact query with the vector of `text` finds document `id` with an equal vector.
fn finds(ix: &VectorIndexer, id: i32, text: &str) -> bool {
    run(ix, &text_query(text)).iter().any(|(found, score)| *found == id && *score == 1.0)
}

#[test]
fn a_version_is_searchable_once_its_vectors_arrive() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(1, v(10), "gato")]);
    assert!(!finds(&ix, 1, "gato"), "no vector before its derived write");
    ix.apply_derived([vectors_of(1, v(10), "gato")]);
    assert!(finds(&ix, 1, "gato"));
    assert_eq!(ix.passages_indexed(), 1);
}

#[test]
fn the_oldest_version_waiting_for_vectors_bounds_what_the_index_embedded() {
    let mut ix = VectorIndexer::new(auto_definition());
    assert_eq!(ix.oldest_waiting(), None);
    ix.apply_versions([body_at(1, v(30), "gato"), body_at(2, v(10), "perro")]);
    ix.apply_versions([(vec![3], v(5), Some(Document::new().with("_id", 3)))]);
    assert_eq!(ix.oldest_waiting(), Some(v(10)), "a document without text waits for nothing");
    ix.apply_derived([vectors_of(2, v(10), "perro")]);
    assert_eq!(ix.oldest_waiting(), Some(v(30)));
    ix.apply_derived([vectors_of(1, v(30), "gato")]);
    assert_eq!(ix.oldest_waiting(), None);
}

#[test]
fn a_replaced_version_stays_visible_until_the_vectors_of_the_next_arrive() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(1, v(10), "gato")]);
    ix.apply_derived([vectors_of(1, v(10), "gato")]);
    ix.apply_versions([body_at(1, v(20), "perro")]);
    assert!(finds(&ix, 1, "gato"), "the old version's vectors stay until the new ones arrive");
    assert!(!finds(&ix, 1, "perro"));
    ix.apply_derived([vectors_of(1, v(20), "perro")]);
    assert!(finds(&ix, 1, "perro"));
    assert!(!finds(&ix, 1, "gato"));
    assert_eq!(ix.passages_indexed(), 1);
}

#[test]
fn a_copy_takes_the_vectors_of_its_origin() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(1, v(10), "gato")]);
    ix.apply_derived([vectors_of(1, v(10), "gato")]);
    ix.apply_versions([body_at(1, v(20), "gato")]);
    let copy =
        DerivedVectors { key: vec![1], version: v(20), content: DerivedContent::Copy(v(10)) };
    ix.apply_derived([copy]);
    assert!(finds(&ix, 1, "gato"));
    assert_eq!(ix.passages(&[1], "body").len(), 1);
}

#[test]
fn vectors_that_arrive_before_their_version_wait_for_it() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_derived([vectors_of(2, v(40), "raton")]);
    assert!(!finds(&ix, 2, "raton"));
    ix.apply_versions([body_at(2, v(40), "raton")]);
    assert!(finds(&ix, 2, "raton"));
}

#[test]
fn the_vectors_of_a_version_already_replaced_do_not_hide_the_newest() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(3, v(50), "uno"), body_at(3, v(60), "dos")]);
    ix.apply_derived([vectors_of(3, v(50), "uno")]);
    ix.apply_derived([vectors_of(3, v(60), "dos")]);
    assert!(finds(&ix, 3, "dos"));
    assert!(!finds(&ix, 3, "uno"));
    // An order of an older version that comes late changes nothing.
    ix.apply_derived([vectors_of(3, v(50), "uno")]);
    assert!(finds(&ix, 3, "dos"));
}

/// An index with two `autoEmbed` fields: `title`, one passage per text, and `body`, cut in
/// `fixed` passages of 16 words.
fn two_fields() -> crate::vector_indexer::VectorDefinition {
    use crate::definition::{
        CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
        TYPE_AUTO_EMBED,
    };
    let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    let auto = |path: &str| {
        Document::new()
            .with("type", TYPE_AUTO_EMBED)
            .with("path", path)
            .with("model", model)
            .with("modality", MODALITY_TEXT)
            .with("numDimensions", AUTO_DIMS)
            .with("similarity", "euclidean")
    };
    let chunking =
        Document::new().with("strategy", "fixed").with("maxTokens", 16).with("overlapTokens", 0);
    let fields = Value::Array(vec![
        Value::Document(auto("title")),
        Value::Document(auto("body").with("chunking", chunking)),
    ]);
    let models = [CatalogModel {
        name: model.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: AUTO_DIMS,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: true,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    let d = Document::new().with("fields", fields);
    crate::vector_indexer::VectorDefinition::parse_with(&d, &ctx).expect("valid")
}

/// 026 `contracts/embed-index.md`: an `autoEmbed` field of the default model that names no
/// similarity scores in [0, 1]. The static model's vectors are not normalized (their norm is
/// about a hundred), so the field takes `cosine`, the similarity its original pipeline declares,
/// and not the `dotProduct` of a provider's normalized vectors.
#[test]
fn the_default_model_without_a_similarity_scores_between_zero_and_one() {
    use crate::definition::{
        CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
        TYPE_AUTO_EMBED,
    };
    let auto = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("path", "body")
        .with("model", teseladb_names::MODEL_DEFAULT)
        .with("modality", MODALITY_TEXT);
    let models = [CatalogModel {
        name: teseladb_names::MODEL_STATIC_MULTILINGUAL_1.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: AUTO_DIMS,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: false,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    let fields = Value::Array(vec![Value::Document(auto)]);
    let def = crate::vector_indexer::VectorDefinition::parse_with(
        &Document::new().with("fields", fields),
        &ctx,
    )
    .expect("valid");
    let mut ix = VectorIndexer::new(def);
    let long = |id: u8, vector: Vec<f32>| {
        let passages = vec![PassageVector { ordinal: 0, start: 0, end: 4, vector }];
        DerivedVectors {
            key: vec![id],
            version: v(10),
            content: DerivedContent::Passages(passages),
        }
    };
    ix.apply_versions([body_at(1, v(10), "gato"), body_at(2, v(10), "perro")]);
    ix.apply_derived([long(1, vec![60.0, 80.0, 0.0, 0.0]), long(2, vec![0.0, 90.0, 120.0, 0.0])]);
    let mut q = text_query("gato");
    q.vector = vec![30.0, 40.0, 0.0, 0.0];
    let found = run(&ix, &q);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|(_, s)| (0.0..=1.0).contains(s)), "{found:?}");
    assert_eq!(found[0].0, 1, "{found:?}");
    assert!((found[0].1 - 1.0).abs() < 1e-6, "the same direction scores 1: {found:?}");
}

/// A passage of a derived write: its ordinal in the version and its bytes in its field.
fn passage(ordinal: u32, (start, end): (u32, u32), text: &str) -> PassageVector {
    PassageVector { ordinal, start, end, vector: fake_vector(text, AUTO_DIMS as usize) }
}

/// The (ordinal, start, end) of the passages of `path` of document `id`.
fn places(ix: &VectorIndexer, id: u8, path: &str) -> Vec<(u32, u32, u32)> {
    ix.passages(&[id], path).iter().map(|p| (p.ordinal, p.start, p.end)).collect()
}

/// 026 `contracts/derived-writes.md`: the ordinals of a version go field by field in the order
/// the definition names them, first the passages of `title`, then those of `body`.
#[test]
fn the_ordinals_of_a_version_go_field_by_field_in_definition_order() {
    let mut ix = VectorIndexer::new(two_fields());
    let body = super::passages::words(40);
    let doc = Document::new().with("_id", 1).with("title", "hola").with("body", body.as_str());
    ix.apply_versions([(vec![1], v(10), Some(doc))]);
    let (a, b) = (body.find("w16").unwrap() as u32, body.find("w32").unwrap() as u32);
    let len = body.len() as u32;
    let passages = vec![
        passage(0, (0, 4), "hola"),
        passage(1, (0, a - 1), "b0"),
        passage(2, (a, b - 1), "b1"),
        passage(3, (b, len), "b2"),
    ];
    let content = DerivedContent::Passages(passages);
    ix.apply_derived([DerivedVectors { key: vec![1], version: v(10), content }]);
    assert_eq!(places(&ix, 1, "title"), vec![(0, 0, 4)]);
    assert_eq!(places(&ix, 1, "body"), vec![(0, 0, a - 1), (1, a, b - 1), (2, b, len)]);
    assert_eq!(ix.passages_indexed(), 4);
    // A copy keeps each field's passages in its field.
    let doc = Document::new().with("_id", 1).with("title", "hola").with("body", body.as_str());
    ix.apply_versions([(vec![1], v(20), Some(doc))]);
    let copy = DerivedContent::Copy(v(10));
    ix.apply_derived([DerivedVectors { key: vec![1], version: v(20), content: copy }]);
    assert_eq!(places(&ix, 1, "title"), vec![(0, 0, 4)]);
    assert_eq!(places(&ix, 1, "body").len(), 3);
}

/// A field without text has no passages: the version's first ordinals are those of the next field
/// with text.
#[test]
fn a_field_without_text_takes_no_ordinal() {
    let mut ix = VectorIndexer::new(two_fields());
    let doc = Document::new().with("_id", 2).with("body", "gato negro");
    ix.apply_versions([(vec![2], v(10), Some(doc))]);
    let content = DerivedContent::Passages(vec![passage(0, (0, 10), "gato negro")]);
    ix.apply_derived([DerivedVectors { key: vec![2], version: v(10), content }]);
    assert_eq!(places(&ix, 2, "title"), Vec::new());
    assert_eq!(places(&ix, 2, "body"), vec![(0, 0, 10)]);
}

#[test]
fn no_vector_deletions_and_versions_without_text_take_no_passage() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.apply_versions([body_at(4, v(70), "z")]);
    let none = DerivedVectors { key: vec![4], version: v(70), content: DerivedContent::NoVector };
    ix.apply_derived([none]);
    assert_eq!((ix.len(), ix.passages_indexed()), (1, 0));
    // A version without text needs no derived write: it is linked at once.
    ix.apply_versions([body_at(5, v(71), 7)]);
    assert_eq!(ix.len(), 2);
    // A deletion retires the document's vectors at once.
    ix.apply_versions([body_at(6, v(72), "gato")]);
    ix.apply_derived([vectors_of(6, v(72), "gato")]);
    ix.apply_versions([(vec![6], v(73), None)]);
    assert!(!finds(&ix, 6, "gato"));
    assert_eq!(ix.len(), 2);
}

/// 026 FR-071: the tenant's `maxPassagesPerIndex` holds for the vectors of derived writes too. The
/// passages past it are not linked and count in `teseladb_embed_passages_dropped_total`, the
/// document stays marked, and once the index finds room it takes the document's passages again
/// from the vectors its derived writes gave, without another write.
#[test]
fn the_tenant_cap_holds_for_derived_vectors_and_room_takes_them_again() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.set_passage_cap(Some(1));
    ix.apply_versions([body_at(1, v(10), "uno"), body_at(2, v(11), "dos")]);
    ix.apply_derived([vectors_of(1, v(10), "uno"), vectors_of(2, v(11), "dos")]);
    assert_eq!(ix.passages_indexed(), 1);
    assert_eq!(ix.take_tally().passages_dropped, 1);
    assert_eq!(ix.held_documents(), 1);
    assert!(finds(&ix, 1, "uno"));
    assert!(!finds(&ix, 2, "dos"), "the passage past the cap is not linked");
    // Room comes back when document 1 goes: document 2 takes its passage again.
    ix.apply_versions([(vec![1], v(20), None)]);
    assert_eq!(ix.passages_indexed(), 1);
    assert_eq!(ix.held_documents(), 0);
    assert!(finds(&ix, 2, "dos"));
    assert_eq!(ix.take_tally().passages_dropped, 0);
}

/// 026 FR-071: a document the cap left passages of out stays marked across a restart, which drops
/// the passages the indexer kept; once the index has room the host reads its stored derived writes
/// back and the indexer links them, as it would have from memory.
#[test]
fn a_held_document_takes_its_stored_passages_again_after_a_restart() {
    let mut ix = VectorIndexer::new(auto_definition());
    ix.set_passage_cap(Some(1));
    ix.apply_versions([body_at(1, v(10), "uno"), body_at(2, v(11), "dos")]);
    ix.apply_derived([vectors_of(1, v(10), "uno"), vectors_of(2, v(11), "dos")]);
    assert!(ix.to_read_back().is_empty(), "no room and the passages still in memory");
    let mut ix = VectorIndexer::load(auto_definition(), &ix.dump(v(12))).expect("loads");
    ix.set_passage_cap(Some(1));
    assert_eq!(ix.held_documents(), 1);
    assert!(ix.to_read_back().is_empty(), "no room yet");
    ix.set_passage_cap(None);
    assert_eq!(ix.to_read_back(), vec![vec![2]], "room: document 2 needs its stored passages");
    let DerivedContent::Passages(stored) = vectors_of(2, v(11), "dos").content else {
        unreachable!()
    };
    ix.read_back(vec![2], v(11), stored);
    assert_eq!(ix.held_documents(), 0);
    assert_eq!(ix.passages_indexed(), 2);
    assert!(finds(&ix, 2, "dos"));
    assert!(ix.to_read_back().is_empty());
}
