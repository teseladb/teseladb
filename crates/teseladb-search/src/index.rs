//! The documents of a search index in memory (011 FR-009, FR-016): each string field analyzed
//! by its mapping, its postings and its lengths, and the `text` operator scored as the reference search server
//! 1.70.6 scores it. Measured on a 9.0.4 replica set (01-11-2026): a term scores
//! `w − w / (1 + freq · n)` in 32-bit floats, with `w = boost · idf` and
//! `n = 1 / (k1 · (1 − b + b · dl / avgdl))`, `dl` the field's length through its norm byte and
//! `avgdl` the exact mean length as a 32-bit float; the terms and paths of a query add up in their
//! order.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_bson::{Document, Value};

use crate::analysis::analyzer::{Analyzer, TermBuffer};
use crate::analysis::jregex::RegexError;
use crate::definition::{DEFAULT_ANALYZER, Definition, Dynamic, FieldMapping, Mapping};
use crate::embed_source::PassageVector;
use crate::query::bm25::{Bm25, idf};
use crate::query::fuzzy::Levenshtein;
use crate::segment::norms;
use table::{Postings, TermTable};

/// A string field of the index: the postings of each term (document number to positions), the
/// length of the field in each document and its number of tokens. As the reference search library's BM25 does with
/// overlaps discounted (measured on the reference search server with stacked edge grams), the length that scores a
/// document counts the tokens that start a position, while the mean length comes from every
/// token.
#[derive(Clone, Debug, Default)]
struct TextField {
    /// The terms and their posting lists (FR-032).
    postings: TermTable,
    /// The (term, position) pairs of the document being added, which [`TermTable::add_doc`]
    /// takes once its texts are analyzed.
    pending: Vec<(u32, u32)>,
    lengths: BTreeMap<u32, u32>,
    /// Tokens of each document, overlaps included.
    tokens: BTreeMap<u32, u32>,
    /// Position after the last token of each document, where its next value starts.
    ends: BTreeMap<u32, u32>,
    /// Query analyzer.
    search_analyzer: String,
    /// How a matching term scores.
    similarity: Similarity,
}

/// The `similarity` of a `string` or `autocomplete` field (measured on the reference search server 1.70.6 with
/// `scoreDetails`, `query/search/similarity_tests.rs`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Similarity {
    /// The reference search library's BM25 over the index's statistics.
    #[default]
    Bm25,
    /// Each matching term scores its boost.
    Boolean,
    /// BM25's saturation with a rarity from the term's length and the document's.
    StableTfl,
}

impl Similarity {
    fn named(name: Option<&str>) -> Similarity {
        match name {
            Some("boolean") => Similarity::Boolean,
            Some("stableTfl") => Similarity::StableTfl,
            _ => Similarity::Bm25,
        }
    }
}

/// `stableTfl`'s multiplicative constant of the mismatch probability and decay per character.
const STABLE_M: f32 = 0.00781;
const STABLE_C: f32 = 0.917;
/// Smoothing of `stableTfl`'s rarity.
const STABLE_SMOOTHING: f64 = 0.05;

/// `stableTfl`'s rarity of a term of `chars` characters in a document of `len` tokens:
/// `log(1 + (1 - p + 0.05) / (p + 0.05))` with `p = 1 - (1 - m·2^(-c·tl))^dl`, `p` kept as a
/// 32-bit float (measured bit for bit).
fn rarity(chars: u32, len: u32) -> f32 {
    rarity_of(mismatch(chars, len))
}

/// `stableTfl`'s `p`, the probability that a term of `chars` characters appears in a document of
/// `len` tokens.
fn mismatch(chars: u32, len: u32) -> f32 {
    let decay = f64::from(-STABLE_C * chars as f32);
    (1.0 - (1.0 - f64::from(STABLE_M) * decay.exp2()).powf(f64::from(len))) as f32
}

/// `stableTfl`'s rarity of a term whose `p` is `p`.
fn rarity_of(p: f32) -> f32 {
    let p = f64::from(p);
    (1.0 + (1.0 - p + STABLE_SMOOTHING) / (p + STABLE_SMOOTHING)).ln() as f32
}

/// Why a document or a query cannot be analyzed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexError {
    /// An analyzer the definition names and this engine cannot build.
    Analyzer(String),
    /// An analyzer failed on a text, with the message the reference search server gives: a component that cannot be
    /// built, a replacement that names a group the pattern lacks, a match out of steps.
    Analysis(String),
}

/// The longest term, in UTF-8 bytes, that an index keeps (measured on the reference search server 1.70.6).
pub const MAX_TERM_BYTES: usize = 32766;

/// The analyzer called `name` in `definition`: one the definition defines, or a built-in one.
fn analyzer_of<'a>(
    definition: &'a Definition,
    name: &str,
) -> Result<Cow<'a, Analyzer>, IndexError> {
    if let Some(custom) = definition.custom_analyzer(name) {
        return match &custom.built {
            Ok(a) => Ok(Cow::Borrowed(a)),
            Err(message) => Err(IndexError::Analysis(message.clone())),
        };
    }
    Analyzer::builtin(name).map(Cow::Owned).ok_or_else(|| IndexError::Analyzer(name.to_owned()))
}

/// The documents of one search index.
#[derive(Clone, Debug)]
pub struct MemIndex {
    definition: Definition,
    keys: Vec<Option<Vec<u8>>>,
    /// Each document as the index holds it, shared with the hits a query took of it: a hit keeps the version it
    /// matched after the index applies a newer one (011 FR-031, F009 and F010 of the probador).
    docs: Vec<Option<Arc<Document>>>,
    /// The bytes of the documents written as BSON, kept as they come and go: [`MemIndex::memory_bytes`] serialized
    /// every document of the index each time, which held a core 0.2 s for a large index (F012).
    doc_bytes: usize,
    by_key: BTreeMap<Vec<u8>, u32>,
    fields: BTreeMap<String, TextField>,
    /// The statistics of the whole index when this one is a segment of it: its scores then use
    /// them instead of its own (FR-015, FR-016).
    global: Option<Stats>,
    /// The statistics of the elements of each `embeddedDocuments` path over the whole index
    /// when this one is a segment of it, by path: the indexes of elements a query builds score
    /// with them (FR-015, FR-016).
    element_global: BTreeMap<String, Stats>,
    /// The synonym mappings loaded from their collections, by name.
    synonyms: BTreeMap<String, synonyms::SynonymMap>,
    /// The passages of the automatic embedding fields with their vectors (026 FR-031, FR-041), by
    /// mapped path and document: one over the whole text without `chunking`.
    embedded: BTreeMap<String, BTreeMap<u32, Vec<PassageVector>>>,
    /// The terms of the `autoEmbedSparse` fields with their impacts (026 FR-095), by mapped path.
    sparse: BTreeMap<String, sparse::SparseField>,
}

/// What the scores of a string field depend on: its number of documents, the sum of their
/// lengths and the number of documents with each term.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldStats {
    /// Documents with the field.
    pub docs: u64,
    /// Sum of their lengths.
    pub length: u64,
    /// Documents with each term.
    pub df: BTreeMap<String, u64>,
}

/// The statistics of the string fields of an index, by path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// By path.
    pub fields: BTreeMap<String, FieldStats>,
}

impl Stats {
    /// The statistics of `self` and `other` together (segments with no document in common).
    pub fn plus(&self, other: &Stats) -> Stats {
        let mut out = self.clone();
        for (path, f) in &other.fields {
            let into = out.fields.entry(path.clone()).or_default();
            into.docs += f.docs;
            into.length += f.length;
            for (term, n) in &f.df {
                *into.df.entry(term.clone()).or_insert(0) += n;
            }
        }
        out
    }
}

/// One string field of [`MemIndex::contents`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldContents {
    /// Each term's positions by document key.
    pub terms: BTreeMap<String, BTreeMap<Vec<u8>, Vec<u32>>>,
    /// Each document's scoring length and number of tokens, by key.
    pub lengths: BTreeMap<Vec<u8>, (u32, u32)>,
}

/// [`MemIndex::contents`]: the fields by path.
pub type Contents = BTreeMap<String, FieldContents>;

/// A document the index found, with its score.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    /// Key of the document.
    pub key: Vec<u8>,
    /// Score, a 32-bit float as the reference search server gives it.
    pub score: f32,
}

/// The statistics of a field no segment has.
static EMPTY_FIELD: FieldStats = FieldStats { docs: 0, length: 0, df: BTreeMap::new() };

/// The error of an analyzer that fails on a text.
fn analysis(e: RegexError) -> IndexError {
    IndexError::Analysis(match e {
        RegexError::Replacement(m) | RegexError::Engine(m) => m,
        RegexError::Syntax(_) | RegexError::Limit => "analysis ran out of steps".to_owned(),
    })
}

impl MemIndex {
    /// An empty index of `definition`.
    pub fn new(definition: Definition) -> MemIndex {
        MemIndex {
            definition,
            keys: Vec::new(),
            docs: Vec::new(),
            doc_bytes: 0,
            by_key: BTreeMap::new(),
            fields: BTreeMap::new(),
            global: None,
            element_global: BTreeMap::new(),
            synonyms: BTreeMap::new(),
            embedded: BTreeMap::new(),
            sparse: BTreeMap::new(),
        }
    }

    /// Gives the document of `key` the terms `terms` of its `autoEmbedSparse` field at `path`, in place of those it
    /// had; a key the index does not hold takes none.
    pub(crate) fn put_terms(&mut self, key: &[u8], path: &str, terms: Vec<(String, f32)>) {
        let Some(&id) = self.by_key.get(key) else { return };
        self.sparse.entry(path.to_owned()).or_default().put(id, terms);
    }

    /// The terms of the `autoEmbedSparse` field at `path` of the document of `key`.
    pub fn terms_of(&self, key: &[u8], path: &str) -> Option<&[(String, f32)]> {
        let id = self.by_key.get(key)?;
        self.sparse.get(path)?.terms(*id)
    }

    /// The terms of the `autoEmbedSparse` field at `path`.
    pub(crate) fn sparse_field(&self, path: &str) -> Option<&sparse::SparseField> {
        self.sparse.get(path)
    }

    /// Gives the document of `key` the passages of its automatic embedding field at `path`, with
    /// their vectors; a key the index does not hold, or no passage, takes none.
    pub(crate) fn put_embedded(&mut self, key: &[u8], path: &str, passages: Vec<PassageVector>) {
        let Some(&id) = self.by_key.get(key) else { return };
        if passages.is_empty() {
            return;
        }
        self.embedded.entry(path.to_owned()).or_default().insert(id, passages);
    }

    /// The embedded passages it holds, of every automatic embedding field.
    pub(crate) fn embedded_count(&self) -> u64 {
        let per_doc = |by_doc: &BTreeMap<u32, Vec<PassageVector>>| {
            by_doc.values().map(|p| p.len() as u64).sum::<u64>()
        };
        self.embedded.values().map(per_doc).sum()
    }

    /// The embedded passages it holds of the document of `key`, of every automatic embedding field: what a change of
    /// that document adds or takes away, counted without walking the other documents (026 FR-028).
    pub(crate) fn embedded_count_of(&self, key: &[u8]) -> u64 {
        let Some(id) = self.by_key.get(key) else { return 0 };
        self.embedded.values().filter_map(|by_doc| by_doc.get(id)).map(|p| p.len() as u64).sum()
    }

    /// The vector of the first passage of the automatic embedding field at `path` of the document
    /// of `key`: the vector of the whole text without `chunking`.
    pub fn embedded_vector(&self, key: &[u8], path: &str) -> Option<&[f32]> {
        self.embedded_passages(key, path)?.first().map(|p| p.vector.as_slice())
    }

    /// The passages of the automatic embedding field at `path` of the document of `key`.
    pub fn embedded_passages(&self, key: &[u8], path: &str) -> Option<&[PassageVector]> {
        let id = self.by_key.get(key)?;
        self.embedded.get(path)?.get(id).map(Vec::as_slice)
    }

    /// [`MemIndex::embedded_passages`] of document number `doc`.
    pub(crate) fn embedded_of(&self, doc: u32, path: &str) -> Option<&[PassageVector]> {
        self.embedded.get(path)?.get(&doc).map(Vec::as_slice)
    }

    /// The statistics of this index's own documents.
    pub fn stats(&self) -> Stats {
        let fields = self
            .fields
            .iter()
            .map(|(path, f)| {
                let df = f.postings.iter().map(|(t, d)| (t.to_owned(), d.len() as u64)).collect();
                let length = f.tokens.values().map(|&l| u64::from(l)).sum();
                (path.clone(), FieldStats { docs: f.lengths.len() as u64, length, df })
            })
            .collect();
        Stats { fields }
    }

    /// Scores with `stats`, those of the whole index this one is a segment of, or with its own
    /// statistics when `None`.
    pub fn set_global(&mut self, stats: Option<Stats>) {
        self.global = stats;
    }

    /// Scores the elements of each `embeddedDocuments` path with `stats`, those of the elements
    /// of the whole index this one is a segment of (none: with their own statistics).
    pub fn set_element_global(&mut self, stats: BTreeMap<String, Stats>) {
        self.element_global = stats;
    }

    /// The statistics the elements of `embeddedDocuments` path `path` score with, when they are
    /// not their own.
    pub(crate) fn element_global(&self, path: &str) -> Option<&Stats> {
        self.element_global.get(path)
    }

    /// The statistics a field of path `path` scores with, when they are not its own.
    fn global_of(&self, path: &str) -> Option<&FieldStats> {
        self.global.as_ref().map(|g| g.fields.get(path).unwrap_or(&EMPTY_FIELD))
    }

    /// The analyzer called `name`: one the definition defines, or a built-in one.
    fn analyzer(&self, name: &str) -> Result<Cow<'_, Analyzer>, IndexError> {
        analyzer_of(&self.definition, name)
    }

    /// The index analyzer of the fields without their own.
    fn index_analyzer(&self) -> &str {
        self.definition.analyzer.as_deref().unwrap_or(DEFAULT_ANALYZER)
    }

    /// Adds or replaces the document of `key`.
    pub fn put(&mut self, key: &[u8], doc: &Document) -> Result<(), IndexError> {
        self.delete(key);
        let id = u32::try_from(self.keys.len()).unwrap_or(u32::MAX);
        self.keys.push(Some(key.to_vec()));
        self.doc_bytes += doc.encoded_len();
        self.docs.push(Some(Arc::new(doc.clone())));
        self.by_key.insert(key.to_vec(), id);
        let mut texts: Vec<Collected> = Vec::new();
        let mapping = self.definition.mappings.clone();
        self.collect(&mapping, "", doc, &mut texts);
        let indexed = self.index_texts(id, texts);
        // The lists take the document's terms also when a text failed, as they took the terms
        // of its earlier texts.
        for field in self.fields.values_mut() {
            field.postings.add_doc(id, &mut field.pending);
        }
        indexed
    }

    /// Analyzes the texts of document `id` into the pending terms of their fields.
    fn index_texts(&mut self, id: u32, texts: Vec<Collected>) -> Result<(), IndexError> {
        let mut buffer = TermBuffer::default();
        let mut starts: Vec<u32> = Vec::new();
        for Collected { path, analyzer: analyzer_name, search: search_name, text, grams } in texts {
            if let Some(g) = grams {
                self.put_grams(id, &path, &analyzer_name, &g, &text)?;
                continue;
            }
            let similarity = self.similarity_of(&path);
            let analyzer = analyzer_of(&self.definition, &analyzer_name)?;
            let existed = self.fields.contains_key(&path);
            let field = self.fields.entry(path.clone()).or_insert_with(|| TextField {
                search_analyzer: search_name.clone(),
                similarity,
                ..TextField::default()
            });
            let base = field.ends.get(&id).copied().unwrap_or(0);
            starts.clear();
            let (mut count, mut end) = (0u32, 0u32);
            // The terms come without tokens (FR-028); a term is copied only the first time the
            // field holds it.
            analyzer
                .for_each_term(&text, &mut buffer, |t| {
                    // A term over 32 766 bytes is not indexed, and the document keeps its other
                    // terms (measured: a value of 40 000 characters under the built-in `keyword` analyzer is found by
                    // `exists` and by no query of its text).
                    if t.text.len() > MAX_TERM_BYTES {
                        return;
                    }
                    let term = field.postings.intern(t.text);
                    field.pending.push((term, base + t.position));
                    count += 1;
                    end = end.max(t.position + 1);
                    starts.push(t.position);
                })
                .map_err(analysis)?;
            // A value without tokens (an empty string) leaves no length: the document does not
            // count among those of the field (measured: `t: ""` changes no score).
            if count == 0 {
                if !existed {
                    self.fields.remove(&path);
                }
                continue;
            }
            starts.sort_unstable();
            starts.dedup();
            *field.ends.entry(id).or_insert(0) += end;
            *field.lengths.entry(id).or_insert(0) += starts.len() as u32;
            *field.tokens.entry(id).or_insert(0) += count;
        }
        Ok(())
    }

    /// The string values of `doc` that `mapping` indexes, as (path, index analyzer, query
    /// analyzer, text).
    fn collect(&self, mapping: &Mapping, prefix: &str, doc: &Document, out: &mut Vec<Collected>) {
        for (name, value) in doc.iter() {
            let path = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}.{name}") };
            match mapping.fields.iter().find(|(n, _)| n == name) {
                Some((_, types)) => {
                    for t in types {
                        self.collect_typed(t, &path, value, out);
                    }
                }
                None if mapping.dynamic == Dynamic::On => self.collect_dynamic(&path, value, out),
                None => {}
            }
        }
    }

    /// The similarity of the field `key` (an `autocomplete` field's grams under
    /// [`autocomplete_key`]): its mapping's, or BM25 for a field the mapping does not name.
    pub(crate) fn similarity_of(&self, key: &str) -> Similarity {
        let (path, grams) = match key.strip_prefix(AUTOCOMPLETE_PREFIX) {
            Some(p) => (p, true),
            None => (key, false),
        };
        let mut mapping = &self.definition.mappings;
        let mut parts = path.split('.').peekable();
        while let Some(part) = parts.next() {
            let Some((_, types)) = mapping.fields.iter().find(|(n, _)| n == part) else { break };
            if parts.peek().is_none() {
                let named = types.iter().find_map(|t| match t {
                    FieldMapping::String(f) if !grams => Some(f.similarity.as_deref()),
                    FieldMapping::Autocomplete { similarity, .. } if grams => {
                        Some(similarity.as_deref())
                    }
                    _ => None,
                });
                return Similarity::named(named.flatten());
            }
            let inner = types.iter().find_map(|t| match t {
                FieldMapping::Document(m) | FieldMapping::EmbeddedDocuments(m) => Some(m),
                _ => None,
            });
            let Some(inner) = inner else { break };
            mapping = inner;
        }
        Similarity::Bm25
    }

    fn collect_dynamic(&self, path: &str, value: &Value, out: &mut Vec<Collected>) {
        let a = self.index_analyzer().to_owned();
        let s = self.definition.search_analyzer.clone().unwrap_or_else(|| a.clone());
        match value {
            Value::String(text) => out.push(Collected::text(path, a, s, text)),
            Value::Array(items) => items.iter().for_each(|v| self.collect_dynamic(path, v, out)),
            Value::Document(d) => {
                let dynamic = Mapping {
                    dynamic: Dynamic::On,
                    fields: Vec::new(),
                    stored_source: crate::definition::StoredSource::None,
                };
                self.collect(&dynamic, path, d, out);
            }
            _ => {}
        }
    }

    fn collect_typed(&self, t: &FieldMapping, path: &str, value: &Value, out: &mut Vec<Collected>) {
        match (t, value) {
            (FieldMapping::String(f), Value::String(text)) => {
                let a = f.analyzer.clone().unwrap_or_else(|| self.index_analyzer().to_owned());
                let s = f
                    .search_analyzer
                    .clone()
                    .or_else(|| f.analyzer.clone())
                    .or_else(|| self.definition.search_analyzer.clone())
                    .unwrap_or_else(|| a.clone());
                out.push(Collected::text(path, a, s, text));
            }
            (
                FieldMapping::Autocomplete {
                    min_grams,
                    max_grams,
                    fold_diacritics,
                    tokenization,
                    analyzer,
                    ..
                },
                Value::String(text),
            ) => {
                let a = analyzer.clone().unwrap_or_else(|| self.index_analyzer().to_owned());
                let grams = Grams::new(*min_grams, *max_grams, *fold_diacritics, tokenization);
                out.push(Collected {
                    path: autocomplete_key(path),
                    analyzer: a.clone(),
                    search: a,
                    text: text.clone(),
                    grams: Some(grams),
                });
            }
            (FieldMapping::Autocomplete { .. }, Value::Array(items)) => {
                items.iter().for_each(|v| self.collect_typed(t, path, v, out));
            }
            (FieldMapping::String(_) | FieldMapping::Document(_), Value::Array(items)) => {
                items.iter().for_each(|v| self.collect_typed(t, path, v, out));
            }
            (FieldMapping::Document(m), Value::Document(d)) => self.collect(m, path, d, out),
            _ => {}
        }
    }

    /// Adds the grams of `text` to the `autocomplete` field `key` for document `id`: those of
    /// each word and of each run of two or three words (measured on the reference search server: `gato montes`
    /// holds `gat` twice, `el gatopardo salvaje` holds `el` three times); its length is its
    /// number of words.
    fn put_grams(
        &mut self,
        id: u32,
        key: &str,
        analyzer: &str,
        g: &Grams,
        text: &str,
    ) -> Result<(), IndexError> {
        let words: Vec<String> = self
            .analyzer(analyzer)?
            .analyze(text)
            .map_err(analysis)?
            .into_iter()
            .map(|t| g.normalized(&t.text))
            .collect();
        if words.is_empty() {
            return Ok(());
        }
        let terms: Vec<String> = Grams::shingles(&words).iter().flat_map(|w| g.of(w)).collect();
        let similarity = self.similarity_of(key);
        let field = self.fields.entry(key.to_owned()).or_insert_with(|| TextField {
            search_analyzer: analyzer.to_owned(),
            similarity,
            ..TextField::default()
        });
        let base = field.ends.get(&id).copied().unwrap_or(0);
        for (i, t) in terms.iter().enumerate() {
            let at = base + i as u32;
            let term = field.postings.intern(t);
            field.pending.push((term, at));
        }
        *field.ends.entry(id).or_insert(0) += terms.len() as u32;
        *field.lengths.entry(id).or_insert(0) += words.len() as u32;
        *field.tokens.entry(id).or_insert(0) += terms.len() as u32;
        Ok(())
    }

    /// The scores of `terms` on field `key` (a sum in doubles, as the reference search library adds the clauses of a
    /// disjunction, each a term query), with weight `boost`.
    pub(crate) fn terms_scores(
        &self,
        key: &str,
        terms: &[String],
        boost: f32,
    ) -> BTreeMap<u32, f64> {
        let mut out: BTreeMap<u32, f64> = BTreeMap::new();
        let Some(field) = self.fields.get(key) else { return out };
        let g = self.global_of(key);
        for t in terms {
            for (doc, s) in field.term_scores(t, boost, g) {
                *out.entry(doc).or_insert(0.0) += f64::from(s);
            }
        }
        out
    }

    /// Removes the document of `key`, if the index has it.
    pub fn delete(&mut self, key: &[u8]) {
        let Some(id) = self.by_key.remove(key) else { return };
        // `by_key` only holds ids of `keys` and `docs`.
        self.keys[id as usize] = None;
        if let Some(gone) = self.docs[id as usize].take() {
            self.doc_bytes = self.doc_bytes.saturating_sub(gone.encoded_len());
        }
        for field in self.fields.values_mut() {
            field.lengths.remove(&id);
            field.tokens.remove(&id);
            field.ends.remove(&id);
            field.postings.delete(id);
        }
        for by_doc in self.embedded.values_mut() {
            by_doc.remove(&id);
        }
        for field in self.sparse.values_mut() {
            field.remove(id);
        }
    }

    /// The keys of the documents indexed, in their order.
    pub fn keys(&self) -> impl Iterator<Item = &[u8]> {
        self.by_key.keys().map(Vec::as_slice)
    }

    /// Number of documents indexed.
    pub fn len(&self) -> usize {
        self.by_key.len()
    }

    /// Whether the index has no documents.
    pub fn is_empty(&self) -> bool {
        self.by_key.is_empty()
    }

    /// The indexed string paths that `pattern` names, where `*` stands for any run of
    /// characters, dots included: `*` names all of them, `t*` the ones that start with `t`.
    pub fn paths(&self, pattern: &str) -> Vec<String> {
        // The grams of `autocomplete` fields are not a string path.
        self.fields
            .keys()
            .filter(|k| !k.starts_with("$type:") && path_fits(pattern, k))
            .cloned()
            .collect()
    }

    /// The documents with a term of `query` in one of `paths`, each with the sum of its term
    /// scores (`boost` multiplies each term's weight).
    pub fn text(
        &self,
        query: &[String],
        paths: &[String],
        boost: f32,
    ) -> Result<Vec<Hit>, IndexError> {
        Ok(self.hits(self.text_scores(query, paths, boost)?))
    }

    /// [`MemIndex::text`] by document number.
    pub(crate) fn text_scores(
        &self,
        query: &[String],
        paths: &[String],
        boost: f32,
    ) -> Result<BTreeMap<u32, f32>, IndexError> {
        // The terms' scores add up in doubles, as the reference search library's disjunctions do (measured: 1 024
        // terms of one document give the reference search server's 269.5703125, and 269.56622 added in 32 bits).
        let mut scores: BTreeMap<u32, f64> = BTreeMap::new();
        for clause in self.text_clauses(query, paths, boost)? {
            for (doc, score) in clause {
                *scores.entry(doc).or_insert(0.0) += f64::from(score);
            }
        }
        Ok(scores.into_iter().map(|(doc, s)| (doc, s as f32)).collect())
    }

    /// The clauses [`MemIndex::text_scores`] adds, in its order (by path, query string and
    /// segment of its tokens): the documents of each with their scores, by document number.
    pub(crate) fn text_clauses(
        &self,
        query: &[String],
        paths: &[String],
        boost: f32,
    ) -> Result<Vec<Vec<(u32, f32)>>, IndexError> {
        let mut out = Vec::new();
        for path in paths {
            let Some(field) = self.fields.get(path) else { continue };
            let a = self.analyzer(&field.search_analyzer)?;
            for q in query {
                let tokens = a.analyze(q).map_err(analysis)?;
                for segment in segments(&tokens)? {
                    let g = self.global_of(path);
                    let mut clause = field.segment_scores(&segment, boost, g);
                    clause.sort_by_key(|&(doc, _)| doc);
                    out.push(clause);
                }
            }
        }
        Ok(out)
    }

    /// The query analyzer of the field at `path`: its own, or the definition's when no document
    /// has it.
    pub(crate) fn query_analyzer(&self, path: &str) -> &str {
        match self.fields.get(path) {
            Some(f) => &f.search_analyzer,
            None => {
                self.definition.search_analyzer.as_deref().unwrap_or_else(|| self.index_analyzer())
            }
        }
    }

    /// The documents with a term of the field at `path` that `matches`.
    pub(crate) fn matching_terms(&self, path: &str, matches: impl Fn(&str) -> bool) -> Vec<u32> {
        let Some(field) = self.fields.get(path) else { return Vec::new() };
        let mut docs: Vec<u32> = field
            .postings
            .iter()
            .filter(|(term, _)| matches(term))
            .flat_map(|(_, d)| d.docs())
            .collect();
        docs.sort_unstable();
        docs.dedup();
        docs
    }

    /// The documents where a phrase of `queries` appears in one of `paths` with at most `slop`
    /// positions between its terms, scored as the reference search server scores a phrase (measured): the weight
    /// is `boost` times the sum of the terms' idf and the frequency counts each match as
    /// `1 / (1 + length)`, its length being how far the terms are from their places.
    pub(crate) fn phrase_scores(
        &self,
        queries: &[String],
        paths: &[String],
        slop: u32,
        boost: f32,
    ) -> Result<BTreeMap<u32, f32>, IndexError> {
        let mut scores: BTreeMap<u32, f32> = BTreeMap::new();
        for path in paths {
            let Some(field) = self.fields.get(path) else { continue };
            let a = self.analyzer(&field.search_analyzer)?;
            for q in queries {
                let terms = a.analyze(q).map_err(analysis)?;
                let g = self.global_of(path);
                for (doc, score) in field.phrase_scores(&terms, slop, boost, g) {
                    *scores.entry(doc).or_insert(0.0) += score;
                }
            }
        }
        Ok(scores)
    }

    /// The documents with a term of one of `paths` within `fuzzy.max_edits` edits of a token of
    /// `queries`, scored as the reference search library's `FuzzyQuery` with its top-terms blended rewrite (measured
    /// on the reference search server): the `max_expansions` closest terms, each weighted `1 - edits / shortest
    /// length` with the largest document count among them, their scores added.
    pub(crate) fn fuzzy_scores(
        &self,
        queries: &[String],
        paths: &[String],
        fuzzy: &Fuzzy,
        boost: f32,
    ) -> Result<BTreeMap<u32, f32>, IndexError> {
        // In doubles, as [`MemIndex::text_scores`] adds.
        let mut scores: BTreeMap<u32, f64> = BTreeMap::new();
        for path in paths {
            let Some(field) = self.fields.get(path) else { continue };
            let a = self.analyzer(&field.search_analyzer)?;
            for q in queries {
                for t in a.analyze(q).map_err(analysis)? {
                    let g = self.global_of(path);
                    for (doc, score) in field.fuzzy_scores(&t.text, fuzzy, boost, g) {
                        *scores.entry(doc).or_insert(0.0) += f64::from(score);
                    }
                }
            }
        }
        Ok(scores.into_iter().map(|(doc, s)| (doc, s as f32)).collect())
    }

    /// The terms of `path` the fuzzy query `fuzzy` rewrites token `token` to, as
    /// [`MemIndex::fuzzy_scores`] picks them: among those of the whole index when this one is a
    /// segment of it, and nothing on a path no segment has.
    pub(crate) fn fuzzy_expansions(&self, path: &str, token: &str, fuzzy: &Fuzzy) -> Vec<String> {
        self.fuzzy_terms(path, token, fuzzy).into_iter().map(|(t, _)| t).collect()
    }

    /// The tokens, with their offsets, analyzer `name` makes of `text`.
    pub(crate) fn analyze_tokens(
        &self,
        name: &str,
        text: &str,
    ) -> Result<Vec<crate::analysis::tokenizers::Token>, IndexError> {
        self.analyzer(name)?.analyze(text).map_err(analysis)
    }

    /// The tokens analyzer `name` makes of `text`.
    pub(crate) fn analyze(&self, name: &str, text: &str) -> Result<Vec<String>, IndexError> {
        let tokens = self.analyzer(name)?.analyze(text).map_err(analysis)?;
        Ok(tokens.into_iter().map(|t| t.text).collect())
    }

    /// An estimate of the bytes the index takes: its documents (as BSON), the place of each one, which
    /// stays when it is removed, per field each term and its positions, and the embedded vectors.
    pub fn memory_bytes(&self) -> u64 {
        let place = size_of::<Option<Vec<u8>>>() + size_of::<Option<Arc<Document>>>();
        let docs = self.doc_bytes + place * self.keys.len();
        let postings: usize = self
            .fields
            .iter()
            .map(|(name, f)| name.len() + f.postings.memory_bytes() + 12 * f.lengths.len())
            .sum();
        let vectors: usize = self
            .embedded
            .iter()
            .map(|(name, by_doc)| {
                let passages = by_doc.values().flatten();
                name.len() + passages.map(|p| 16 + 4 * p.vector.len()).sum::<usize>()
            })
            .sum();
        let terms: usize = self.sparse.iter().map(|(name, f)| name.len() + f.memory_bytes()).sum();
        (docs + postings + vectors + terms) as u64
    }

    /// The number of the document of `key`.
    pub(crate) fn id_of(&self, key: &[u8]) -> Option<u32> {
        self.by_key.get(key).copied()
    }

    /// The key of document number `id`.
    pub(crate) fn key_of(&self, id: u32) -> Option<&[u8]> {
        self.keys.get(id as usize)?.as_deref()
    }

    /// Whether some document has analyzed text at `path`.
    pub(crate) fn has_text(&self, path: &str) -> bool {
        self.fields.contains_key(path)
    }

    /// The positions of `term` in the field at `path`, by document.
    pub(crate) fn positions(&self, path: &str, term: &str) -> Option<Postings<'_>> {
        self.fields.get(path)?.postings.get(term)
    }

    /// The query analyzer's tokens of `text` for the field at `path`.
    pub(crate) fn query_terms(&self, path: &str, text: &str) -> Result<Vec<String>, IndexError> {
        let a = self.analyzer(self.query_analyzer(path))?;
        Ok(a.analyze(text).map_err(analysis)?.into_iter().map(|t| t.text).collect())
    }

    /// The numbers of the documents indexed.
    pub(crate) fn live(&self) -> impl Iterator<Item = u32> + '_ {
        self.by_key.values().copied()
    }

    /// The definition the index follows.
    pub fn definition(&self) -> &Definition {
        &self.definition
    }

    /// The document of number `id`.
    pub fn document(&self, id: u32) -> Option<&Document> {
        self.docs.get(id as usize)?.as_deref()
    }

    /// The keys and documents indexed, in key order.
    /// What the index holds with its document numbers replaced by keys, so two indexes built
    /// from the same documents in another order compare equal (FR-011): for each path, each
    /// term's positions by key, and each key's length and number of tokens.
    pub fn contents(&self) -> Contents {
        let key = |id: &u32| self.keys.get(*id as usize).cloned().flatten().unwrap_or_default();
        self.fields
            .iter()
            .map(|(path, f)| {
                let terms = f
                    .postings
                    .iter()
                    .map(|(t, docs)| {
                        (t.to_owned(), docs.iter().map(|(d, ps)| (key(&d), ps.collect())).collect())
                    })
                    .collect();
                let lengths = f
                    .lengths
                    .iter()
                    .map(|(d, &l)| (key(d), (l, f.tokens.get(d).copied().unwrap_or(0))))
                    .collect();
                (path.clone(), FieldContents { terms, lengths })
            })
            .collect()
    }

    /// The documents and their keys.
    pub fn entries(&self) -> impl Iterator<Item = (&[u8], &Document)> + '_ {
        self.by_key.iter().filter_map(|(k, &id)| Some((k.as_slice(), self.document(id)?)))
    }

    /// The document of `key`.
    pub fn document_of(&self, key: &[u8]) -> Option<&Document> {
        self.document(*self.by_key.get(key)?)
    }

    /// The document of `key` as the index holds it now, shared: it stays that version whatever the index applies
    /// after (011 FR-031).
    pub fn held_document_of(&self, key: &[u8]) -> Option<Arc<Document>> {
        self.docs.get(*self.by_key.get(key)? as usize)?.clone()
    }

    /// The scored documents, best first (equal scores by key).
    pub(crate) fn hits(&self, scores: BTreeMap<u32, f32>) -> Vec<Hit> {
        let mut hits: Vec<Hit> = scores
            .into_iter()
            .filter_map(|(doc, score)| {
                let key = self.keys.get(doc as usize)?.clone()?;
                Some(Hit { key, score })
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
        hits
    }
}

impl TextField {
    /// The number of documents with `term`: `local` in this segment, or the whole index's.
    fn df(&self, term: &str, local: usize, g: Option<&FieldStats>) -> u64 {
        g.map_or(local as u64, |g| g.df.get(term).copied().unwrap_or(local as u64))
    }

    /// The score of a match frequency for `doc` under the field's similarity, for a query of
    /// `terms` with weight `boost` and BM25 idf `idf`.
    fn scorer<'t>(
        &'t self,
        boost: f32,
        idf: f32,
        terms: &[&str],
        g: Option<&FieldStats>,
    ) -> impl Fn(u32, f32) -> f32 + 't {
        let (n, total) = match g {
            Some(g) => (g.docs, g.length),
            None => (self.lengths.len() as u64, self.tokens.values().map(|&l| u64::from(l)).sum()),
        };
        // A field without documents scores none: the average only has to be finite.
        let avg = (total as f64 / n.max(1) as f64) as f32;
        let Bm25 { k1, b } = Bm25::DEFAULT;
        let (k1, b) = (k1 as f32, b as f32);
        let chars: Vec<u32> = terms.iter().map(|t| t.chars().count() as u32).collect();
        let similarity = self.similarity;
        move |doc, freq| {
            let len = self.lengths.get(&doc).copied().unwrap_or(0);
            let (weight, inverse) = match similarity {
                Similarity::Boolean => return boost,
                Similarity::Bm25 => {
                    let dl = norms::decode(norms::encode(len)) as f32;
                    (boost * idf, 1.0 / (k1 * ((1.0 - b) + b * dl / avg)))
                }
                Similarity::StableTfl => {
                    let rarity = match chars.as_slice() {
                        [one] => rarity(*one, len),
                        many => many.iter().map(|&c| f64::from(rarity(c, len))).sum::<f64>() as f32,
                    };
                    (boost * rarity, 1.0 / k1)
                }
            };
            weight - weight / (1.0 + freq * inverse)
        }
    }

    /// The phrase frequency of each document with all of `terms` and its score.
    fn phrase_scores(
        &self,
        terms: &[crate::analysis::tokenizers::Token],
        slop: u32,
        boost: f32,
        g: Option<&FieldStats>,
    ) -> Vec<(u32, f32)> {
        let Some((dfs, freqs)) = self.phrase_freqs(terms, slop, g) else { return Vec::new() };
        let n = g.map_or(self.lengths.len() as u64, |g| g.docs);
        let idf_sum = idf_sum(n, dfs.iter().copied());
        let names: Vec<&str> = terms.iter().map(|t| t.text.as_str()).collect();
        let score = self.scorer(boost, idf_sum, &names, g);
        freqs.into_iter().map(|(doc, f)| (doc, score(doc, f))).collect()
    }

    /// The document counts of `terms` and the phrase frequency of each document with all of
    /// them, `None` when a term is missing.
    fn phrase_freqs(
        &self,
        terms: &[crate::analysis::tokenizers::Token],
        slop: u32,
        g: Option<&FieldStats>,
    ) -> Option<(Vec<u64>, Vec<(u32, f32)>)> {
        let first = terms.first()?;
        let mut lists = Vec::with_capacity(terms.len());
        let mut dfs = Vec::with_capacity(terms.len());
        for t in terms {
            let docs = self.postings.get(&t.text)?;
            dfs.push(self.df(&t.text, docs.len(), g));
            lists.push((docs, i64::from(t.position) - i64::from(first.position)));
        }
        let (shortest, _) =
            lists.iter().min_by_key(|(d, _)| d.len()).copied().unwrap_or((lists[0].0, 0));
        let mut cursors: Vec<_> = lists.iter().map(|(d, _)| d.cursor()).collect();
        let freqs = shortest
            .docs()
            .filter_map(|doc| {
                let places: Option<Vec<Vec<i64>>> = lists
                    .iter()
                    .zip(&mut cursors)
                    .map(|((_, offset), c)| {
                        c.at(doc).map(|ps| ps.map(|p| i64::from(p) - offset).collect())
                    })
                    .collect();
                let freq = phrase_freq(&places?, i64::from(slop));
                (freq > 0.0).then_some((doc, freq))
            })
            .collect();
        Some((dfs, freqs))
    }

    /// The score of each document that `segment` matches.
    fn segment_scores(
        &self,
        segment: &Segment<'_>,
        boost: f32,
        g: Option<&FieldStats>,
    ) -> Vec<(u32, f32)> {
        match segment {
            Segment::Position(terms) => self.synonym_scores(terms, boost, g),
            Segment::Paths(paths) => {
                let mut sums: BTreeMap<u32, f64> = BTreeMap::new();
                for path in paths {
                    for (doc, score) in self.path_scores(path, boost, g) {
                        *sums.entry(doc).or_insert(0.0) += f64::from(score);
                    }
                }
                sums.into_iter().map(|(doc, s)| (doc, s as f32)).collect()
            }
        }
    }

    /// The documents with every term of `path`, each with the sum of the terms' scores (a
    /// reference search library conjunction, summed in double precision).
    fn path_scores(&self, path: &[&str], boost: f32, g: Option<&FieldStats>) -> Vec<(u32, f32)> {
        let mut sums: Option<BTreeMap<u32, f64>> = None;
        for term in path {
            let scores: BTreeMap<u32, f32> = self.term_scores(term, boost, g).into_iter().collect();
            sums = Some(match sums {
                None => scores.into_iter().map(|(d, s)| (d, f64::from(s))).collect(),
                Some(before) => before
                    .into_iter()
                    .filter_map(|(d, s)| scores.get(&d).map(|&t| (d, s + f64::from(t))))
                    .collect(),
            });
        }
        sums.unwrap_or_default().into_iter().map(|(d, s)| (d, s as f32)).collect()
    }

    /// The score of each document with one of `terms`, which sit at one position: one term
    /// scores alone; several score as the reference search library's `SynonymQuery`, with the sum of their
    /// frequencies and the largest of their document counts.
    fn synonym_scores(
        &self,
        terms: &[&str],
        boost: f32,
        g: Option<&FieldStats>,
    ) -> Vec<(u32, f32)> {
        if let [term] = terms {
            return self.term_scores(term, boost, g);
        }
        let mut freqs: BTreeMap<u32, f32> = BTreeMap::new();
        let mut df = 0;
        for term in terms {
            let Some(docs) = self.postings.get(term) else { continue };
            df = df.max(self.df(term, docs.len(), g));
            for (doc, positions) in docs {
                *freqs.entry(doc).or_insert(0.0) += positions.len() as f32;
            }
        }
        if freqs.is_empty() {
            return Vec::new();
        }
        let n = g.map_or(self.lengths.len() as u64, |g| g.docs);
        let score = self.scorer(boost, idf(n, df) as f32, &terms[..1], g);
        freqs.into_iter().map(|(doc, freq)| (doc, score(doc, freq))).collect()
    }

    /// The terms within `fuzzy` of `term`, in term order, each with its weight
    /// `1 - edits / shortest length` (the reference search library's top-terms blended rewrite): the closest among
    /// those of the whole index when `g` has them, as the reference search server rewrites the query once for all
    /// its segments (measured in `m80.js`).
    fn fuzzy_terms(&self, term: &str, fuzzy: &Fuzzy, g: Option<&FieldStats>) -> Vec<(String, f32)> {
        match g {
            Some(g) => closest_terms(g.df.keys().map(String::as_str), term, fuzzy),
            None => closest_terms(self.postings.iter().map(|(t, _)| t), term, fuzzy),
        }
    }

    /// The largest document count among `kept`, which every kept term's idf uses.
    fn blended_df(&self, kept: &[(String, f32)], g: Option<&FieldStats>) -> u64 {
        kept.iter()
            .map(|(t, _)| self.df(t, self.postings.get(t).map_or(0, |d| d.len()), g))
            .max()
            .unwrap_or(0)
    }

    /// [`MemIndex::fuzzy_scores`] for one query term.
    fn fuzzy_scores(
        &self,
        term: &str,
        fuzzy: &Fuzzy,
        boost: f32,
        g: Option<&FieldStats>,
    ) -> Vec<(u32, f32)> {
        let kept = self.fuzzy_terms(term, fuzzy, g);
        let n = g.map_or(self.lengths.len() as u64, |g| g.docs);
        let idf = idf(n, self.blended_df(&kept, g)) as f32;
        // The terms' scores add up in doubles, as the reference search library's disjunctions do (measured: 50 terms
        // of one document give the reference search server's 8.862827, and 8.862825 added in 32 bits).
        let mut sums: BTreeMap<u32, f64> = BTreeMap::new();
        for (t, weight) in &kept {
            let score = self.scorer(boost * weight, idf, &[t.as_str()], g);
            let Some(docs) = self.postings.get(t) else { continue };
            for (doc, positions) in docs {
                *sums.entry(doc).or_insert(0.0) += f64::from(score(doc, positions.len() as f32));
            }
        }
        sums.into_iter().map(|(doc, s)| (doc, s as f32)).collect()
    }

    /// The score of each document with `term`.
    fn term_scores(&self, term: &str, boost: f32, g: Option<&FieldStats>) -> Vec<(u32, f32)> {
        let Some(docs) = self.postings.get(term) else { return Vec::new() };
        let n = g.map_or(self.lengths.len() as u64, |g| g.docs);
        let idf = idf(n, self.df(term, docs.len(), g)) as f32;
        let score = self.scorer(boost, idf, &[term], g);
        docs.iter().map(|(doc, positions)| (doc, score(doc, positions.len() as f32))).collect()
    }
}

/// A string value of a document the index analyzes: its path (the key of its field), index and
/// query analyzers, text, and how an `autocomplete` field makes grams of it.
struct Collected {
    path: String,
    analyzer: String,
    search: String,
    text: String,
    grams: Option<Grams>,
}

impl Collected {
    fn text(path: &str, analyzer: String, search: String, text: &str) -> Collected {
        Collected { path: path.to_owned(), analyzer, search, text: text.to_owned(), grams: None }
    }
}

/// How an `autocomplete` field makes grams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Grams {
    /// Shortest gram.
    pub min: usize,
    /// Longest gram.
    pub max: usize,
    /// Whether diacritics are folded.
    pub fold: bool,
    /// `edgeGram` or `rightEdgeGram` (grams from one end); otherwise every gram.
    pub edge: bool,
    /// `rightEdgeGram`: the grams are taken from the reversed text.
    pub reverse: bool,
}

/// The most words the reference search server joins into one string of an `autocomplete` field (measured
/// 02-11-2026, `scratchpad/lane3k/m13.js`: `a1 b2 c3 d4 …` holds `a1 b2 c3` but no longer run).
const SHINGLE_WORDS: usize = 3;

impl Grams {
    /// The grams of an `autocomplete` field of `tokenization` (`edgeGram`, `rightEdgeGram` or
    /// `nGram`).
    pub(crate) fn new(min: i64, max: i64, fold: bool, tokenization: &str) -> Grams {
        Grams {
            min: usize::try_from(min).unwrap_or(0),
            max: usize::try_from(max).unwrap_or(0),
            fold,
            edge: tokenization != "nGram",
            reverse: tokenization == "rightEdgeGram",
        }
    }

    /// `text` lower-cased, and folded when the field folds.
    pub(crate) fn normalized(&self, text: &str) -> String {
        let lower: String = text.chars().flat_map(char::to_lowercase).collect();
        if self.fold { crate::analysis::tokenfilters::fold_ascii(&lower) } else { lower }
    }

    /// The characters grams are taken from: `word`'s, reversed for `rightEdgeGram`.
    fn chars(&self, word: &str) -> Vec<char> {
        if self.reverse { word.chars().rev().collect() } else { word.chars().collect() }
    }

    /// The grams of `word`: its prefixes (or every slice) of `min` to `max` characters, its
    /// first `max` characters once more when it is longer, and the word itself when it is shorter
    /// than `min` (the reference search library's gram filter keeping the original; measured on the reference search server, with
    /// `rightEdgeGram` on the reversed word: two words `a` add two to `avgdl`'s sum).
    pub(crate) fn of(&self, word: &str) -> Vec<String> {
        let chars = self.chars(word);
        if chars.len() < self.min {
            return vec![chars.iter().collect()];
        }
        let mut out = Vec::new();
        let starts = if self.edge { 0..1 } else { 0..chars.len() };
        for start in starts {
            for n in self.min..=self.max {
                if start + n <= chars.len() {
                    out.push(chars[start..start + n].iter().collect());
                }
            }
        }
        if chars.len() > self.max {
            out.push(chars[..self.max].iter().collect());
        }
        out
    }

    /// The strings of a field value whose grams are indexed: its words and the runs of up to
    /// three of them, joined by a space, in the order of their first word.
    pub(crate) fn shingles(words: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for start in 0..words.len() {
            for end in start + 1..=words.len().min(start + SHINGLE_WORDS) {
                out.push(words[start..end].join(" "));
            }
        }
        out
    }

    /// The query term of `word`: its first `max` characters (its last ones, reversed, for
    /// `rightEdgeGram`), `None` under `min`.
    pub(crate) fn term(&self, word: &str) -> Option<String> {
        let chars = self.chars(word);
        (chars.len() >= self.min).then(|| chars[..chars.len().min(self.max)].iter().collect())
    }
}

/// The key of the grams of the `autocomplete` field at `path`, apart from its text.
/// The prefix of an `autocomplete` field's key.
const AUTOCOMPLETE_PREFIX: &str = "$type:autocomplete/";

pub(crate) fn autocomplete_key(path: &str) -> String {
    format!("{AUTOCOMPLETE_PREFIX}{path}")
}

/// The `fuzzy` option of `text` and `term`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fuzzy {
    /// Most edits from the query term (1 or 2).
    pub max_edits: u8,
    /// Characters at the start that must match exactly.
    pub prefix_length: usize,
    /// Most terms a query term expands to.
    pub max_expansions: usize,
}

/// The most paths a query graph may expand to, the reference search library's `maxClauseCount`.
const MAX_CLAUSES: usize = 1024;

/// A part of a query's token graph between two positions every path goes through.
enum Segment<'a> {
    /// One position: its terms, scored as one term or a synonym query.
    Position(Vec<&'a str>),
    /// Tokens spanning several positions: every path through them, each a conjunction.
    Paths(Vec<Vec<&'a str>>),
}

/// The query of `tokens` as the reference search library's `QueryBuilder` builds it for a token graph (measured on
/// the reference search server with shingles and `wordDelimiterGraph`): the graph is cut at the positions no token
/// spans; a part of one position gives its terms, and a part with longer tokens gives each of its
/// paths.
fn segments(tokens: &[crate::analysis::tokenizers::Token]) -> Result<Vec<Segment<'_>>, IndexError> {
    // A graph filter gives the tokens of one word out of position order.
    let mut sorted: Vec<&crate::analysis::tokenizers::Token> = tokens.iter().collect();
    sorted.sort_by_key(|t| t.position);
    let tokens = sorted;
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let start = tokens[i].position;
        let mut end = start + tokens[i].length.max(1);
        let mut j = i;
        while j < tokens.len() && tokens[j].position < end {
            end = end.max(tokens[j].position + tokens[j].length.max(1));
            j += 1;
        }
        let part = &tokens[i..j];
        if part.iter().all(|t| t.length <= 1) && part.iter().all(|t| t.position == start) {
            let mut texts: Vec<&str> = Vec::new();
            for t in part {
                if !texts.contains(&t.text.as_str()) {
                    texts.push(&t.text);
                }
            }
            out.push(Segment::Position(texts));
        } else {
            let mut paths = Vec::new();
            walk(part, start, end, &mut Vec::new(), &mut paths)?;
            out.push(Segment::Paths(paths));
        }
        i = j;
    }
    Ok(out)
}

/// Every path of `part` from position `at` to `end`, after `prefix`.
fn walk<'a>(
    part: &[&'a crate::analysis::tokenizers::Token],
    at: u32,
    end: u32,
    prefix: &mut Vec<&'a str>,
    paths: &mut Vec<Vec<&'a str>>,
) -> Result<(), IndexError> {
    if at >= end {
        if paths.len() == MAX_CLAUSES {
            return Err(IndexError::Analysis(format!("maxClauseCount is set to {MAX_CLAUSES}")));
        }
        paths.push(prefix.clone());
        return Ok(());
    }
    for t in part.iter().filter(|t| t.position == at) {
        prefix.push(&t.text);
        walk(part, at + t.length.max(1), end, prefix, paths)?;
        prefix.pop();
    }
    Ok(())
}

/// The weight of several terms: their idfs, each a 32-bit float, added in double precision as
/// the reference search library's `BM25Similarity.idfExplain` adds them.
/// Whether `path` fits `pattern`, where `*` stands for any run of characters, an empty one too.
fn path_fits(pattern: &str, path: &str) -> bool {
    let mut pieces = pattern.split('*');
    let first = pieces.next().unwrap_or_default();
    let Some(mut rest) = path.strip_prefix(first) else { return false };
    let pieces: Vec<&str> = pieces.collect();
    let Some((last, middle)) = pieces.split_last() else { return rest.is_empty() };
    // The leftmost place of each middle piece leaves the most room for the ones after it.
    for piece in middle {
        let Some(at) = rest.find(piece) else { return false };
        rest = &rest[at + piece.len()..];
    }
    rest.ends_with(last)
}

pub(crate) fn idf_sum(n: u64, dfs: impl IntoIterator<Item = u64>) -> f32 {
    dfs.into_iter().map(|df| f64::from(idf(n, df) as f32)).sum::<f64>() as f32
}

/// The matches of a phrase whose terms sit at `places` (each term's positions minus its offset in
/// the phrase), each worth `1 / (1 + span)`: the term at the lowest place moves on while it stays
/// at or below the next lowest, which keeps the shortest span of the group, and the group counts
/// once if that span is at most `slop`.
fn phrase_freq(places: &[Vec<i64>], slop: i64) -> f32 {
    let mut at = vec![0usize; places.len()];
    let mut freq = 0.0f32;
    loop {
        let current: Option<Vec<i64>> =
            places.iter().zip(&at).map(|(p, &i)| p.get(i).copied()).collect();
        let Some(current) = current else { return freq };
        let Some((low, &lo)) = current.iter().enumerate().min_by_key(|&(_, v)| *v) else {
            return freq;
        };
        let hi = current.iter().copied().max().unwrap_or(lo);
        let second = current
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != low)
            .map(|(_, &v)| v)
            .min()
            .unwrap_or(lo);
        let mut span = hi - lo;
        while let Some(&next) = places[low].get(at[low] + 1).filter(|&&v| v <= second) {
            at[low] += 1;
            span = span.min(hi - next);
        }
        if span <= slop {
            freq += 1.0 / (1.0 + span as f32);
        }
        at[low] += 1;
    }
}

mod dump;
mod explain;
mod phrases;
pub(crate) mod sparse;
mod synonyms;
mod table;
pub(crate) use dump::mark_name;
pub use dump::{DumpError, applied_of};
pub use explain::Explanation;
pub(crate) use explain::{java_double, java_float};
pub(crate) use phrases::{MultiPhrase, PhraseAt};
pub(crate) use synonyms::Segment as SynonymSegment;
pub use synonyms::{EQUIVALENT, EXPLICIT};

/// The `fuzzy.max_expansions` terms of `terms` closest to `term` within `fuzzy`, in term order,
/// each with its weight (see [`TextField::fuzzy_terms`]).
fn closest_terms<'t>(
    terms: impl Iterator<Item = &'t str>,
    term: &str,
    fuzzy: &Fuzzy,
) -> Vec<(String, f32)> {
    let lev = Levenshtein::new(term, fuzzy.max_edits, fuzzy.prefix_length);
    let len = term.chars().count();
    let mut found: Vec<(&str, f32)> = terms
        .filter_map(|t| {
            let edits = lev.distance(t)?;
            let shortest = len.min(t.chars().count()).max(1);
            Some((t, 1.0 - f32::from(edits) / shortest as f32))
        })
        .collect();
    found.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut kept: Vec<(String, f32)> =
        found.into_iter().take(fuzzy.max_expansions).map(|(t, w)| (t.to_owned(), w)).collect();
    // The rewritten query lists its terms in term order (measured with `scoreDetails`).
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    kept
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
