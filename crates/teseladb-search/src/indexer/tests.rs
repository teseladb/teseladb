//! The segments of an index give what one index with all the documents gives: the same scores
//! bit for bit (the statistics of the whole index), the same order and the same count, through
//! splits, merges, replacements and deletions.

use teseladb_bson::{Document, Value};

use super::*;
use crate::embed_source::testing::{FakeSource, fake_vector};

const TEXTS: [&str; 8] = [
    "gato",
    "gato perro",
    "gato gato perro raton",
    "perro perro perro",
    "raton queso queso queso queso queso queso",
    "el gato y el perro y el raton y el queso y la casa y el jardin y la calle",
    "gato gato gato gato gato gato gato gato gato gato",
    "casa",
];

fn definition() -> Definition {
    let def = Document::new().with("mappings", Document::new().with("dynamic", true));
    Definition::parse(&def).expect("valid")
}

fn doc(i: usize) -> Document {
    Document::new().with("_id", i as i32).with("t", TEXTS[i])
}

fn changes() -> Vec<(Vec<u8>, Option<Document>)> {
    (0..TEXTS.len()).map(|i| (vec![i as u8], Some(doc(i)))).collect()
}

fn bounds(cuts: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut edges: Vec<Vec<u8>> = vec![Vec::new()];
    edges.extend(cuts.iter().map(|c| vec![*c]));
    edges.push(Vec::new());
    edges.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect()
}

fn text(q: &str) -> Document {
    Document::new().with("text", Document::new().with("query", q).with("path", "t"))
}

fn phrase(q: &str) -> Document {
    Document::new().with("phrase", Document::new().with("query", q).with("path", "t"))
}

fn scores(found: &[Found]) -> Vec<(u8, u32)> {
    found.iter().map(|f| (f.key[0], f.score.to_bits())).collect()
}

fn whole() -> MemIndex {
    let mut one = MemIndex::new(definition());
    for (k, d) in changes() {
        one.put(&k, &d.expect("doc")).expect("indexed");
    }
    one
}

fn reference(spec: &Document) -> Vec<(u8, u32)> {
    let hits = crate::query::search::run(&whole(), spec).expect("ran");
    hits.iter().map(|h| (h.key[0], h.score.to_bits())).collect()
}

#[test]
fn segments_score_as_one_index() {
    let mut ix = Indexer::new(definition());
    ix.reshape(&bounds(&[2, 5])).expect("reshaped");
    ix.apply(changes()).expect("applied");
    assert_eq!(ix.segments(), 3);
    assert_eq!(ix.len(), TEXTS.len());
    for spec in [text("gato"), text("perro queso"), phrase("gato perro")] {
        assert_eq!(scores(&ix.search(&spec).expect("ran")), reference(&spec), "{spec:?}");
    }
}

#[test]
fn one_segment_scores_with_its_own_statistics() {
    let mut ix = Indexer::new(definition());
    ix.apply(changes()).expect("applied");
    assert_eq!(ix.segments(), 1);
    assert_eq!(scores(&ix.search(&text("gato")).expect("ran")), reference(&text("gato")));
}

#[test]
fn a_split_and_a_merge_keep_the_documents_and_the_scores() {
    let mut ix = Indexer::new(definition());
    ix.apply(changes()).expect("applied");
    ix.reshape(&bounds(&[1, 4, 6])).expect("split");
    assert_eq!(ix.segments(), 4);
    assert_eq!(ix.len(), TEXTS.len());
    assert_eq!(scores(&ix.search(&text("raton")).expect("ran")), reference(&text("raton")));
    ix.reshape(&bounds(&[4])).expect("merged");
    assert_eq!(ix.segments(), 2);
    assert_eq!(scores(&ix.search(&text("raton")).expect("ran")), reference(&text("raton")));
    ix.reshape(&[]).expect("no ranges");
    assert_eq!(ix.segments(), 1);
    assert_eq!(ix.len(), TEXTS.len());
}

#[test]
fn replacements_and_deletions_change_the_results() {
    let mut ix = Indexer::new(definition());
    ix.reshape(&bounds(&[4])).expect("reshaped");
    ix.apply(changes()).expect("applied");
    let replaced = Document::new().with("_id", 0).with("t", "queso");
    ix.apply(vec![(vec![0], Some(replaced.clone())), (vec![6], None)]).expect("applied");
    assert_eq!(ix.len(), TEXTS.len() - 1);
    let found = ix.search(&text("gato")).expect("ran");
    assert!(found.iter().all(|f| f.key != vec![0] && f.key != vec![6]), "{found:?}");
    let queso = ix.search(&text("queso")).expect("ran");
    assert_eq!(queso.iter().find(|f| f.key == vec![0]).map(|f| &f.doc), Some(&replaced));
    // Deleting what is not there changes nothing.
    ix.apply(vec![(vec![99], None)]).expect("applied");
    assert_eq!(ix.len(), TEXTS.len() - 1);
}

#[test]
fn meta_counts_across_segments() {
    let mut ix = Indexer::new(definition());
    ix.reshape(&bounds(&[3])).expect("reshaped");
    ix.apply(changes()).expect("applied");
    let gato = ix.meta(&text("gato")).expect("counted");
    assert_eq!(gato.get("count"), Some(&Value::Document(Document::new().with("lowerBound", 5i64))));
    let total = text("perro").with("count", Document::new().with("type", "total"));
    let perro = ix.meta(&total).expect("counted");
    assert_eq!(perro.get("count"), Some(&Value::Document(Document::new().with("total", 4i64))));
    assert!(ix.meta(&text("x").with("count", 5)).is_err());
}

#[test]
fn errors_of_the_query_come_back_with_no_documents() {
    let mut ix = Indexer::new(definition());
    ix.reshape(&bounds(&[3])).expect("reshaped");
    let bad = Document::new().with("text", Document::new().with("query", "a"));
    assert!(ix.search(&bad).is_err());
    assert!(ix.meta(&bad).is_err());
    assert!(ix.is_empty());
}

#[test]
fn a_document_that_cannot_be_analyzed_is_an_error() {
    let definition = Definition {
        analyzer: Some(format!("{}nothing", teseladb_names::ANALYZER_PREFIX)),
        ..definition()
    };
    let mut ix = Indexer::new(definition);
    assert!(ix.apply(changes()).is_err());
    ix.reshape(&bounds(&[3])).expect("empty segments reshape");
}

#[test]
fn keys_fall_in_their_range() {
    assert!(in_range(b"b", b"a", b"c"));
    assert!(!in_range(b"c", b"a", b"c"));
    assert!(in_range(b"z", b"a", b""));
    assert!(!in_range(b"0", b"a", b""));
}

/// Three replicas analyze the same log each on its own, with other batches and with the split
/// at another moment, and end with the same segments (FR-011).
#[test]
fn three_replicas_build_the_same_segments() {
    let all = changes();
    let mut log = all.clone();
    log.push((vec![2], Some(doc(5))));
    log.push((vec![6], None));
    log.push((vec![9], Some(doc(1))));
    let mut replicas = vec![Indexer::new(definition()); 3];
    // One batch, then the split.
    replicas[0].apply(log.clone()).expect("applied");
    replicas[0].reshape(&bounds(&[4])).expect("split");
    // The split first, then one change at a time.
    replicas[1].reshape(&bounds(&[4])).expect("split");
    for c in log.clone() {
        replicas[1].apply([c]).expect("applied");
    }
    // Two batches around the split.
    let (a, b) = log.split_at(5);
    replicas[2].apply(a.to_vec()).expect("applied");
    replicas[2].reshape(&bounds(&[4])).expect("split");
    replicas[2].apply(b.to_vec()).expect("applied");
    let first = replicas[0].contents();
    assert_eq!(first.len(), 2);
    for r in &replicas {
        assert_eq!(r.analyzers_version(), crate::analysis::ANALYZERS_VERSION);
        assert_eq!(r.contents(), first);
        assert_eq!(
            scores(&r.search(&text("gato perro")).expect("ran")),
            scores(&replicas[0].search(&text("gato perro")).expect("ran"))
        );
    }
}

#[test]
fn merges_and_memory_are_counted() {
    let mut ix = Indexer::new(definition());
    assert_eq!((ix.merges(), ix.memory_bytes()), (0, 0));
    ix.apply(changes()).expect("applied");
    let one = ix.memory_bytes();
    assert!(one > 0);
    // Splitting the one range rebuilds its segment; keeping the ranges rebuilds nothing.
    ix.reshape(&bounds(&[4])).expect("reshaped");
    assert_eq!(ix.merges(), 1);
    ix.reshape(&bounds(&[4])).expect("reshaped");
    assert_eq!(ix.merges(), 1);
    ix.reshape(&bounds(&[])).expect("reshaped");
    assert_eq!(ix.merges(), 3);
    assert_eq!(ix.memory_bytes(), one);
}

/// A segment whose range stays is kept as it is, a key outside every segment is left out, and
/// files that do not chain their ranges do not load.
#[test]
fn kept_segments_stray_keys_and_unchained_files() {
    let mut ix = Indexer::new(definition());
    assert_eq!(ix.definition().search_analyzer, None);
    ix.apply(changes()).expect("applied");
    ix.reshape(&bounds(&[3])).expect("split");
    ix.reshape(&bounds(&[3, 5])).expect("the first range stays");
    assert_eq!((ix.segments(), ix.len()), (3, TEXTS.len()));
    ix.reshape(&[(vec![2], Vec::new())]).expect("narrowed");
    ix.apply([(vec![0], Some(doc(0)))]).expect("a stray key is left out");
    assert_eq!(ix.len(), TEXTS.len() - 2);
    ix.reshape(&bounds(&[5])).expect("split again");
    let mark = Hlc { physical: 7, logical: 0 };
    let mut files = ix.dump(mark);
    files.reverse();
    assert!(Indexer::load(definition(), &files).is_err());
}

/// Every segment gets the synonym documents, read again only when they change.
#[test]
fn synonyms_reach_every_segment() {
    let def = teseladb_bson::extjson::parse(&format!(
        r#"{{"mappings":{{"dynamic":true}},"synonyms":[{{"name":"sy","analyzer":"{}","source":{{"collection":"syn"}}}}]}}"#,
        teseladb_names::ANALYZER_STANDARD
    ))
    .expect("JSON");
    let mut ix = Indexer::new(Definition::parse(&def).expect("valid"));
    ix.apply(changes()).expect("applied");
    ix.reshape(&bounds(&[4])).expect("split");
    let minino = Document::new().with(
        "text",
        Document::new().with("query", "minino").with("path", "t").with("synonyms", "sy"),
    );
    let gato = Document::new()
        .with("mappingType", "equivalent")
        .with("synonyms", Value::Array(vec!["gato".into(), "minino".into()]));
    ix.set_synonyms("sy", std::slice::from_ref(&gato)).expect("set");
    let found = ix.search(&minino).expect("search").len();
    assert_eq!(found, 5);
    ix.set_synonyms("sy", std::slice::from_ref(&gato)).expect("unchanged");
    assert_eq!(ix.search(&minino).expect("search").len(), found);
    ix.set_synonyms("sy", &[]).expect("emptied");
    assert!(ix.search(&minino).expect("search").is_empty());
}

/// Dimensions of the automatic embedding fields of [`auto_definition`].
const AUTO_DIMS: usize = 4;

/// A `search` index with an `autoEmbed` field `t` beside a `string` one, and an `autoEmbedVector`
/// field `e` over `s`, checked against a catalog with the static model.
fn auto_definition() -> Definition {
    use crate::definition::{
        CatalogModel, EmbedContext, MODALITY_TEXT, ModelKind, ModelLevel, ModelState,
        TYPE_AUTO_EMBED, TYPE_AUTO_EMBED_VECTOR,
    };
    let model = teseladb_names::MODEL_STATIC_MULTILINGUAL_1;
    let t = Document::new()
        .with("type", TYPE_AUTO_EMBED)
        .with("model", model)
        .with("modality", MODALITY_TEXT);
    let string = Document::new().with("type", "string");
    let e = Document::new()
        .with("type", TYPE_AUTO_EMBED_VECTOR)
        .with("model", model)
        .with("modality", MODALITY_TEXT)
        .with("sourceField", "s");
    let fields = Document::new()
        .with("t", Value::Array(vec![Value::Document(t), Value::Document(string)]))
        .with("e", e);
    let def = Document::new()
        .with("mappings", Document::new().with("dynamic", false).with("fields", fields));
    let models = [CatalogModel {
        name: model.to_owned(),
        level: ModelLevel::Static,
        kind: ModelKind::Embedding,
        state: ModelState::Ready,
        dimensions: AUTO_DIMS as i64,
        matryoshka_dimensions: Vec::new(),
        max_tokens: None,
        normalized: true,
    }];
    let ctx = EmbedContext { models: &models, ..EmbedContext::NONE };
    Definition::parse_with(&def, &ctx).expect("valid")
}

fn texts(id: u8, t: impl Into<Value>, s: impl Into<Value>) -> (Vec<u8>, Option<Document>) {
    let doc = Document::new().with("_id", i32::from(id)).with("t", t).with("s", s);
    (vec![id], Some(doc))
}

fn want(text: &str) -> Vec<f32> {
    fake_vector(text, AUTO_DIMS)
}

/// 026 FR-031 (T091): a version with text gives the vector of each automatic embedding field to
/// its segment: `autoEmbed` embeds its own path and `autoEmbedVector` its `sourceField`. The
/// string field beside it is indexed as before.
#[test]
fn a_version_with_text_gives_its_vectors_to_the_segment() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([texts(1, "gato negro", "perro blanco")], &mut source).expect("applied");
    assert_eq!(ix.embedded_vector(&[1], "t"), Some(&want("gato negro")[..]));
    assert_eq!(ix.embedded_vector(&[1], "e"), Some(&want("perro blanco")[..]));
    assert_eq!(ix.embedded_vector(&[1], "s"), None);
    assert_eq!(ix.search(&text("gato")).expect("ran").len(), 1);
    // One job a field.
    assert_eq!(source.jobs(), 2);
}

/// 026 FR-034 (T091): only strings are embedded. A value of another type, a missing field, an
/// empty string and an array (no `chunking`) give no vector, and the write does not fail.
#[test]
fn values_that_are_not_text_give_no_vector() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let array = || Value::Array(vec!["gato".into(), "perro".into()]);
    let missing = (vec![3], Some(Document::new().with("_id", 3)));
    let changes = vec![
        texts(1, 5, Value::Null),
        texts(2, "", Document::new().with("x", "gato")),
        missing,
        texts(4, array(), array()),
    ];
    ix.apply_with(changes, &mut source).expect("applied");
    assert_eq!(ix.len(), 4);
    for k in 1..=4u8 {
        assert_eq!((ix.embedded_vector(&[k], "t"), ix.embedded_vector(&[k], "e")), (None, None));
    }
    assert_eq!(source.steps(), 0);
}

/// 026 FR-031 (T091): a new version retires the vectors of the one before, and a deletion
/// retires all of them.
#[test]
fn new_versions_and_deletions_retire_the_vectors() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    ix.apply_with([texts(1, "gato", "raton")], &mut source).expect("applied");
    ix.apply_with([texts(1, "perro", 9)], &mut source).expect("applied");
    assert_eq!(ix.embedded_vector(&[1], "t"), Some(&want("perro")[..]));
    assert_eq!(ix.embedded_vector(&[1], "e"), None);
    ix.apply_with([(vec![1], None)], &mut source).expect("applied");
    assert_eq!((ix.embedded_vector(&[1], "t"), ix.embedded_vector(&[1], "e")), (None, None));
    assert!(ix.is_empty());
}

/// 026 FR-035 (T091): a split or a merge of ranges hands the vectors to the new segments without
/// embedding again.
#[test]
fn reshaping_keeps_the_vectors_without_embedding_again() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let all: Vec<_> =
        (0..8u8).map(|i| texts(i, format!("gato {i}"), format!("perro {i}"))).collect();
    ix.apply_with(all, &mut source).expect("applied");
    let steps = source.steps();
    ix.reshape(&bounds(&[3, 6])).expect("split");
    ix.reshape(&bounds(&[])).expect("merged");
    assert_eq!(source.steps(), steps);
    for i in 0..8u8 {
        assert_eq!(ix.embedded_vector(&[i], "t"), Some(&want(&format!("gato {i}"))[..]));
        assert_eq!(ix.embedded_vector(&[i], "e"), Some(&want(&format!("perro {i}"))[..]));
    }
}

/// 026 FR-035 (T098): the vectors of the automatic embedding fields go to the dumped segments, a passage per embedded
/// value in the `passages` section of version 2, and come back when the segments are loaded, also after a split and a
/// merge, without embedding again.
#[test]
fn dumped_segments_keep_the_embedded_vectors() {
    use crate::segment::data::Passage;
    use crate::segment::file::{Segment as File, VERSION};
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let all: Vec<_> =
        (0..8u8).map(|i| texts(i, format!("gato {i}"), format!("perro {i}"))).collect();
    ix.apply_with(all, &mut source).expect("applied");
    ix.apply_with([texts(8, 5, "raton")], &mut source).expect("applied");
    let steps = source.steps();
    let mark = Hlc { physical: 9, logical: 0 };
    for cuts in [&[][..], &[3, 6][..], &[][..]] {
        ix.reshape(&bounds(cuts)).expect("reshaped");
        let files = ix.dump(mark);
        let mut loaded = Indexer::load(auto_definition(), &files).expect("loaded");
        for i in 0..8u8 {
            assert_eq!(loaded.embedded_vector(&[i], "t"), Some(&want(&format!("gato {i}"))[..]));
            assert_eq!(loaded.embedded_vector(&[i], "e"), Some(&want(&format!("perro {i}"))[..]));
        }
        assert_eq!(loaded.embedded_vector(&[8], "t"), None);
        assert_eq!(loaded.embedded_vector(&[8], "e"), Some(&want("raton")[..]));
        assert_eq!(loaded.passages_indexed(), ix.passages_indexed());
        loaded.reshape(&bounds(&[])).expect("merged");
        assert_eq!(loaded.embedded_vector(&[2], "t"), Some(&want("gato 2")[..]));
        // One passage per embedded value: its document, ordinal 0 and the bytes of the whole text.
        let first = File::open(&files[0].bytes).expect("a segment");
        assert_eq!(first.version, VERSION);
        let rows = first.passages("t").expect("passages of t");
        assert_eq!(rows[0], Passage { doc: 0, ordinal: 0, start: 0, end: 6 });
        assert!(rows.iter().all(|p| p.ordinal == 0), "{rows:?}");
        assert_eq!(first.vectors("t").map(|g| g.vectors().len()), Some(rows.len()));
    }
    assert_eq!(source.steps(), steps);
}

/// 026 FR-028, FR-035: a `search` index scores its dense embedded fields with the vectors it keeps, not with a graph,
/// so its dump writes their vectors as a flat section, with no node linked: linking a graph over every passage held the
/// core for seconds at each write of the file of a large index, and nobody read the graph.
#[test]
fn a_dump_links_no_graph_over_the_embedded_vectors() {
    use crate::segment::file::Segment as File;
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let all: Vec<_> =
        (0..64u8).map(|i| texts(i, format!("gato {i}"), format!("perro {i}"))).collect();
    ix.apply_with(all, &mut source).expect("applied");
    let files = ix.dump(Hlc { physical: 9, logical: 0 });
    let file = File::open(&files[0].bytes).expect("a segment");
    for path in ["t", "e"] {
        let graph = file.vectors(path).expect("the field's vectors");
        assert_eq!(graph.vectors().len(), 64, "{path}");
        assert!(graph.params().flat, "{path}: {:?}", graph.params());
        assert_eq!(graph.widest_node(), 0, "{path}");
    }
    let loaded = Indexer::load(auto_definition(), &files).expect("loaded");
    assert_eq!(loaded.embedded_vector(&[7], "t"), Some(&want("gato 7")[..]));
}

/// 026 FR-045, FR-071: the index knows the passages it holds now, one per embedded field value until `chunking`: a new
/// version or a deletion takes its document's away, and splitting and merging ranges keep the count.
#[test]
fn the_index_knows_the_passages_it_holds() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64);
    let all: Vec<_> =
        (0..8u8).map(|i| texts(i, format!("gato {i}"), format!("perro {i}"))).collect();
    ix.apply_with(all, &mut source).expect("applied");
    ix.apply_with([texts(8, " ", 3)], &mut source).expect("applied");
    assert_eq!(ix.passages_indexed(), 16);
    ix.apply_with([texts(0, "gato", 9), (vec![1], None)], &mut source).expect("applied");
    assert_eq!(ix.passages_indexed(), 13);
    ix.reshape(&bounds(&[3, 6])).expect("split");
    assert_eq!(ix.passages_indexed(), 13);
    ix.reshape(&bounds(&[])).expect("merged");
    assert_eq!(ix.passages_indexed(), 13);
    assert_eq!(Indexer::new(definition()).passages_indexed(), 0);
}

/// 026 FR-045: the index counts what it embedded, for the metrics of its index: the tokens its jobs read, a passage
/// per field value with its vector, and once a document with a text of a field that gave no vector. Taking the counts
/// leaves them at zero.
#[test]
fn the_index_counts_what_it_embedded_until_the_counts_are_taken() {
    use crate::embed_source::EmbedTally;
    let mut ix = Indexer::new(auto_definition());
    assert_eq!(ix.embed_models(), [teseladb_names::MODEL_STATIC_MULTILINGUAL_1]);
    let mut source = FakeSource::new(64);
    let changes = [texts(1, "gato negro", "perro"), texts(2, "  ", " "), texts(3, 4, "raton")];
    ix.apply_with(changes, &mut source).expect("applied");
    let want = EmbedTally { tokens: 4, passages: 3, documents_failed: 1, ..EmbedTally::default() };
    assert_eq!(ix.take_tally(), want);
    assert_eq!(ix.take_tally(), EmbedTally::default());
    assert!(Indexer::new(definition()).embed_models().is_empty());
}

/// 026 FR-071: with the tenant's `maxPassagesPerIndex` a `search` index embeds at most that many field values; the
/// rest count as dropped, a deleted document makes room, and the source hears the tokens embedded.
#[test]
fn the_index_holds_at_most_the_tenant_cap_of_passages() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64).with_passage_cap(3);
    let changes = [texts(1, "gato negro", "perro"), texts(2, "raton", "pez")];
    ix.apply_with(changes, &mut source).expect("applied");
    assert_eq!(ix.passages_indexed(), 3);
    let tally = ix.take_tally();
    assert_eq!((tally.passages, tally.passages_dropped), (3, 1), "{tally:?}");
    assert_eq!(source.spent(), 4);
    ix.apply_with([(vec![1], None), texts(3, "gato", "perro")], &mut source).expect("applied");
    assert_eq!(ix.passages_indexed(), 3);
    assert_eq!(ix.take_tally().passages_dropped, 0);
}

/// 026 FR-071: the field values the tenant's cap left out of a `search` index are embedded at the next batch once the
/// cap leaves room, with no new version of their documents; a dump and a load keep which documents wait, and a batch
/// without room embeds nothing again.
#[test]
fn values_left_out_for_the_tenant_cap_are_embedded_once_it_leaves_room() {
    let mut ix = Indexer::new(auto_definition());
    let mut capped = FakeSource::new(64).with_passage_cap(3);
    let changes = [texts(1, "gato negro", "perro"), texts(2, "raton", "pez")];
    ix.apply_with(changes, &mut capped).expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (3, 1));
    let steps = capped.steps();
    ix.apply_with([], &mut capped).expect("applied");
    assert_eq!(capped.steps(), steps, "no room: nothing is embedded again");
    let mark = teseladb_keys::Hlc { physical: 9, logical: 0 };
    let mut ix = Indexer::load(auto_definition(), &ix.dump(mark)).expect("loads");
    assert_eq!(ix.held_documents(), 1, "the dump keeps the document that waits");
    ix.apply_with([], &mut FakeSource::new(64)).expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (4, 0));
    assert_eq!(ix.embedded_vector(&[2], "e"), Some(&want("pez")[..]));
    // A new version of a document that waits takes its place.
    let mut ix = Indexer::new(auto_definition());
    ix.apply_with([texts(1, "gato", "perro")], &mut FakeSource::new(64).with_passage_cap(1))
        .expect("applied");
    assert_eq!(ix.held_documents(), 1);
    ix.apply_with([texts(1, "gato", 4)], &mut FakeSource::new(64).with_passage_cap(1))
        .expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (1, 0));
}

/// 026 FR-071: a batch of a `search` index embeds documents until it read the tokens the tenant's
/// `embedTokensPerSecond` leaves it; the documents after are indexed by their text and wait, and the next batches
/// embed them with no new version, so that a long load embeds at the tenant's pace and the index runs behind.
#[test]
fn a_batch_embeds_at_most_the_tokens_the_tenant_leaves_it() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64).with_token_room(2);
    let changes = [texts(1, "gato", "perro"), texts(2, "raton", "pez"), texts(3, "oso", "lobo")];
    ix.apply_with(changes, &mut source).expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (2, 2));
    assert_eq!(source.spent(), 2);
    assert_eq!(ix.embedded_vector(&[2], "e"), None);
    ix.apply_with([], &mut source).expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (4, 1));
    ix.apply_with([], &mut source).expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (6, 0));
    assert_eq!(ix.embedded_vector(&[3], "e"), Some(&want("lobo")[..]));
    assert_eq!(source.spent(), 6);
}

/// 026 FR-071: the documents of a `search` index that wait for the tenant's tokens are embedded before a later write,
/// so that a tenant writing at its rate or faster does not leave them without vectors for good.
#[test]
fn the_documents_that_wait_for_tokens_go_before_a_later_write() {
    let mut ix = Indexer::new(auto_definition());
    let mut source = FakeSource::new(64).with_token_room(2);
    let changes = [texts(1, "gato", "perro"), texts(2, "raton", "pez")];
    ix.apply_with(changes, &mut source).expect("applied");
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (2, 1));
    ix.apply_with([texts(3, "oso", "lobo")], &mut source).expect("applied");
    assert_eq!(ix.embedded_vector(&[2], "e"), Some(&want("pez")[..]));
    assert_eq!(ix.embedded_vector(&[3], "e"), None);
    assert_eq!((ix.passages_indexed(), ix.held_documents()), (4, 1));
    ix.apply_with([], &mut source).expect("applied");
    assert_eq!(ix.embedded_vector(&[3], "e"), Some(&want("lobo")[..]));
    assert_eq!(source.spent(), 6);
}

/// 026 FR-047 (T091): an index without an automatic embedding field creates no job and takes no
/// step, and its segments score as before.
#[test]
fn an_index_without_auto_embed_runs_no_embedding_code() {
    let mut source = FakeSource::new(64);
    let mut ix = Indexer::new(definition());
    ix.apply_with(changes(), &mut source).expect("applied");
    assert_eq!((source.jobs(), source.steps()), (0, 0));
    assert_eq!(
        scores(&ix.search(&text("gato perro")).expect("ran")),
        reference(&text("gato perro"))
    );
}
