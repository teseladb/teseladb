//! The oracle of the `embed` workload (026 FR-110, SC-003, SC-007): it embeds document by document
//! with the scalar path of the static model and checks what every replica keeps and what every
//! search answers.
//!
//! - A replica keeps, for each version of a document of an index of levels 2 and 3, the passages
//!   its derived writes gave: they must be the oracle's, offsets and vector bits, on every replica;
//!   and every version at or below the replica's embedding mark has them (a version another one
//!   replaced included, 026 FR-068).
//! - A search with text at a mark answers the exact top-k over the newest committed version of
//!   each document at or below the mark, scored by the cosine of the oracle's vectors.
//!
//! The model is a static model (level 1's executor, 026 FR-025) whose table comes from a seed over
//! a fixed list of words: the leader of the simulated cluster runs it with the kernel the CPU has
//! (`RowSums::detect`), the oracle with the scalar one, and level 1 gives the same bits on both.
//! The index of the graph model of level 2 and the `$rerank` of its searches have their oracle in
//! [`graph`] (026 T330).

pub mod graph;
pub mod sparse;

use std::collections::BTreeMap;

use teseladb_embed::derived::Passage;
use teseladb_embed::distance::cosine;
use teseladb_embed::static_model::kernels::RowSums;
use teseladb_embed::static_model::{StaticTableView, embed};
use teseladb_hlc::Hlc;
use teseladb_search::vector::Similarity;

use crate::checkers::Violation;

/// Name of the checker in its violations.
pub const NAME: &str = "embed";

/// The words of the documents and queries: the model's vocabulary, one token each.
pub const WORDS: [&str; 12] = [
    "rio", "monte", "valle", "costa", "isla", "lago", "selva", "llano", "cueva", "playa", "bosque",
    "desierto",
];

/// Results of a search.
pub const LIMIT: usize = 3;

/// The scale of the model's table: its output is normalized, so it only has to be valid.
const SCALE: f32 = 1.0 / 127.0;

/// A static model over [`WORDS`] whose rows and weights come from its version and dimensions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    version: u32,
    dims: usize,
    rows: Vec<i8>,
    weights: Vec<u8>,
    /// The phrase whose texts the model's provider rejects (level 3): their versions keep no
    /// passage.
    rejects: Option<&'static str>,
    /// The graph model of level 2 ([`graph`]) instead of a static table.
    graph: bool,
}

/// A step of a 64-bit generator (SplitMix64): the model's table is the same on every run.
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

impl Model {
    /// The model of `version` with vectors of `dims` dimensions.
    pub fn new(version: u32, dims: usize) -> Model {
        let mut state = (u64::from(version) << 32) | dims as u64;
        let rows = (0..WORDS.len() * dims).map(|_| (next(&mut state) % 255) as i64 - 127);
        let rows = rows.map(|v| v as i8).collect();
        let weights = (0..WORDS.len()).map(|_| 1 + (next(&mut state) % 255) as u8).collect();
        Model { version, dims, rows, weights, rejects: None, graph: false }
    }

    /// The model of `version` behind a provider of level 3 that rejects the texts with `phrase`.
    pub fn behind_provider(version: u32, dims: usize, phrase: &'static str) -> Model {
        Model { rejects: Some(phrase), ..Model::new(version, dims) }
    }

    /// The graph model of level 2 ([`graph`]), whose vectors the oracle computes token by token.
    pub fn graph(version: u32) -> Model {
        Model { graph: true, ..Model::new(version, graph::WIDTH) }
    }

    /// Whether its provider rejects `text`.
    pub fn rejects(&self, text: &str) -> bool {
        self.rejects.is_some_and(|p| text.contains(p))
    }

    /// Its version.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The dimensions of its vectors.
    pub fn dims(&self) -> usize {
        self.dims
    }

    /// The vector of `text` with `kernel`; `None` when it has no token of [`WORDS`] or its sum
    /// has norm zero. A graph model's is the oracle's ([`graph::oracle_vector`]): the workload
    /// runs the code's encoder on its inference threads instead.
    pub fn embed(&self, text: &str, kernel: RowSums) -> Option<Vec<f32>> {
        if self.graph {
            return graph::oracle_vector(text);
        }
        let table = StaticTableView::new(&self.rows, &self.weights, self.dims, SCALE, true)
            .expect("the table has one row per word");
        embed(&table, &tokens(text), kernel).expect("every token is a row")
    }

    /// The oracle's vector of `text`: the scalar path.
    pub fn oracle(&self, text: &str) -> Option<Vec<f32>> {
        self.embed(text, RowSums::scalar())
    }
}

/// The tokens of `text`: each word of [`WORDS`] it has, by its position; other words have none.
pub fn tokens(text: &str) -> Vec<u32> {
    let id = |w: &str| WORDS.iter().position(|x| *x == w).map(|i| i as u32);
    text.split(' ').filter_map(id).collect()
}

/// Tokens of a passage of the indexes' `fixed` chunking (026 FR-022): the fewest a definition
/// admits, so documents of a few dozen words give several passages.
pub const MAX_TOKENS: usize = 16;
/// Tokens a passage shares with the one before.
pub const OVERLAP_TOKENS: usize = 4;

/// The oracle's own `fixed` chunking of `text` (026 FR-022, `contracts/chunking.md`), written
/// apart from the chunker of the code: every word of the documents is one token of the model's
/// tokenizer (a word of [`WORDS`] or the unknown token), a word takes the spaces after it, and the
/// windows of [`MAX_TOKENS`] words advance by `MAX_TOKENS - OVERLAP_TOKENS`. The byte offsets of
/// each window, which tile the text.
pub fn oracle_windows(text: &str) -> Vec<(u32, u32)> {
    let mut starts = Vec::new();
    let mut prev_space = true;
    for (at, c) in text.char_indices() {
        if c != ' ' && prev_space {
            starts.push(at);
        }
        prev_space = c == ' ';
    }
    // A text that starts with spaces gives them to its first word.
    if let Some(first) = starts.first_mut() {
        *first = 0;
    }
    let n = starts.len();
    let end_of = |i: usize| if i + 1 < n { starts[i + 1] } else { text.len() };
    let mut out = Vec::new();
    let mut a = 0;
    while a < n {
        let b = (a + MAX_TOKENS).min(n) - 1;
        out.push((starts[a] as u32, end_of(b) as u32));
        if b + 1 == n {
            break;
        }
        a = b + 1 - OVERLAP_TOKENS;
    }
    out
}

/// The passages the oracle gives a version whose embedded field holds `text` (`None`: a
/// deletion, or no text): one per window of [`oracle_windows`], with the vector of its text;
/// none without text, or when a window has no vector (the leader proposes «no vector» then).
pub fn expected_passages(model: &Model, text: Option<&str>) -> Vec<Passage> {
    let Some(text) = text.filter(|t| !t.is_empty() && !model.rejects(t)) else {
        return Vec::new();
    };
    let windows = oracle_windows(text);
    let passages: Option<Vec<Passage>> = windows
        .iter()
        .enumerate()
        .map(|(i, (start, end))| {
            let vector = model.oracle(&text[*start as usize..*end as usize])?;
            Some(Passage { ordinal: i as u32, start: *start, end: *end, vector })
        })
        .collect();
    passages.unwrap_or_default()
}

/// Whether two lists of passages are the same, vector bits included; a zero of either sign is the
/// same, since its sign is the order in which a graph's kernel adds (026 T330).
fn same_passages(a: &[Passage], b: &[Passage]) -> bool {
    let bit = |x: &f32| if *x == 0.0 { 0 } else { x.to_bits() };
    let bits =
        |p: &Passage| (p.ordinal, p.start, p.end, p.vector.iter().map(bit).collect::<Vec<_>>());
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| bits(x) == bits(y))
}

/// A short readable form of passages: ordinal, bytes and the first bits of the vector.
fn show(p: &[Passage]) -> String {
    let one = |p: &Passage| {
        let head = p.vector.first().map_or(0, |x| x.to_bits());
        format!("#{} [{}, {}) {head:08x}", p.ordinal, p.start, p.end)
    };
    format!("[{}]", p.iter().map(one).collect::<Vec<_>>().join(", "))
}

/// A version a replica holds and what its derived writes gave it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    /// The document's key.
    pub document: Vec<u8>,
    /// The version: its commit mark.
    pub version: Hlc,
    /// The embedded field's text at that version; `None` for a deletion.
    pub text: Option<String>,
    /// The passages its derived writes gave; `None` when the replica stores none for it.
    pub passages: Option<Vec<Passage>>,
}

/// What one replica of a range holds of one index.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplicaView {
    /// The node.
    pub node: u32,
    /// The range.
    pub range: u64,
    /// The index.
    pub index: u64,
    /// The replica's embedding mark of the index.
    pub mark: Hlc,
    /// The versions it holds above its GC threshold.
    pub stored: Vec<Stored>,
}

/// Checks one replica against the oracle.
pub fn check_replica(model: &Model, view: &ReplicaView) -> Result<(), Violation> {
    let at = |s: &Stored| {
        format!(
            "node {} range {} index {}: document {:x?} version {:?}",
            view.node, view.range, view.index, s.document, s.version
        )
    };
    for s in &view.stored {
        let want = expected_passages(model, s.text.as_deref());
        match &s.passages {
            Some(got) if !same_passages(got, &want) => {
                let detail = format!(
                    "{} stores passages {} where the oracle gives {}",
                    at(s),
                    show(got),
                    show(&want)
                );
                return Err(Violation::safety(NAME, detail));
            }
            None if s.version <= view.mark => {
                let detail = format!(
                    "{} has no derived write although the embedding mark {:?} passed it",
                    at(s),
                    view.mark
                );
                return Err(Violation::safety(NAME, detail));
            }
            _ => {}
        }
    }
    Ok(())
}

/// A committed version of a document: its key, mark and text (`None`: a deletion).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    /// The document's key.
    pub key: Vec<u8>,
    /// The commit mark.
    pub ts: Hlc,
    /// The embedded field's text; `None` for a deletion.
    pub text: Option<String>,
}

/// A search a client answered: its index, its mark, its text and the documents with the bits of
/// their scores, best first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchLog {
    /// The index.
    pub index: u64,
    /// The mark it read at.
    pub mark: Hlc,
    /// Its text.
    pub query: String,
    /// What it answered.
    pub found: Vec<(Vec<u8>, u32)>,
    /// The graph that answered it with a second pass over the whole vectors (026 T351): the name
    /// of its shape; `None` for the exact search by the embedding's cosine.
    pub second_pass: Option<&'static str>,
}

/// The exact top-[`LIMIT`] of `query`'s vector over the passages of `docs`: a document scores the
/// best cosine of its passages; ties go by key. Documents without passages are not found.
pub fn exact_search<'a>(
    query: &[f32],
    docs: impl IntoIterator<Item = (&'a [u8], &'a [Passage])>,
) -> Vec<(Vec<u8>, u32)> {
    let best = |p: &[Passage]| p.iter().map(|x| cosine(query, &x.vector)).reduce(f32::max);
    let mut scored: Vec<(Vec<u8>, f32)> = docs
        .into_iter()
        .filter_map(|(key, passages)| best(passages).map(|s| (key.to_vec(), s)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.into_iter().take(LIMIT).map(|(k, s)| (k, s.to_bits())).collect()
}

/// The exact top-[`LIMIT`] of `query` over the passages of `docs` with the search index's score
/// of the cosine similarity, which the second pass of a quantized or Matryoshka graph gives each
/// candidate from its whole vector (026 FR-092, FR-093): a document scores its best passage; ties
/// go by key.
pub fn exact_rescored<'a>(
    query: &[f32],
    docs: impl IntoIterator<Item = (&'a [u8], &'a [Passage])>,
) -> Vec<(Vec<u8>, u32)> {
    let score = |p: &Passage| Similarity::Cosine.score(&p.vector, query);
    let best = |p: &[Passage]| p.iter().map(score).reduce(f32::max);
    let mut scored: Vec<(Vec<u8>, f32)> = docs
        .into_iter()
        .filter_map(|(key, passages)| best(passages).map(|s| (key.to_vec(), s)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.into_iter().take(LIMIT).map(|(k, s)| (k, s.to_bits())).collect()
}

/// The newest version of each document at or below `mark` among `writes`, deletions left out.
pub fn visible_at(writes: &[Write], mark: Hlc) -> BTreeMap<&[u8], &str> {
    let mut newest: BTreeMap<&[u8], &Write> = BTreeMap::new();
    for w in writes.iter().filter(|w| w.ts <= mark) {
        let slot = newest.entry(w.key.as_slice()).or_insert(w);
        if w.ts > slot.ts {
            *slot = w;
        }
    }
    newest.into_iter().filter_map(|(k, w)| w.text.as_deref().map(|t| (k, t))).collect()
}

/// Checks each search against the oracle over the committed `writes`.
pub fn check_searches(
    models: &BTreeMap<u64, Model>,
    writes: &[Write],
    logs: &[SearchLog],
) -> Result<(), Violation> {
    if logs.is_empty() {
        return Err(Violation::liveness(NAME, "no search answered"));
    }
    for log in logs {
        let Some(model) = models.get(&log.index) else {
            return Err(Violation::safety(
                NAME,
                format!("a search of unknown index {}", log.index),
            ));
        };
        let Some(query) = model.oracle(&log.query) else { continue };
        let held: Vec<(&[u8], Vec<Passage>)> = visible_at(writes, log.mark)
            .into_iter()
            .map(|(k, t)| (k, expected_passages(model, Some(t))))
            .collect();
        let docs = held.iter().map(|(k, p)| (*k, p.as_slice()));
        let want = match log.second_pass {
            None => exact_search(&query, docs),
            Some(_) => exact_rescored(&query, docs),
        };
        if want != log.found {
            let pass = log.second_pass.map_or(String::new(), |s| format!(" through the {s} graph"));
            let detail = format!(
                "a search of index {}{pass} for {:?} at {:?} answered {:x?}; the committed \
                 documents at that mark give {:x?}",
                log.index, log.query, log.mark, log.found, want
            );
            return Err(Violation::safety(NAME, detail));
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn at(p: u64) -> Hlc {
        Hlc { physical: p, logical: 0 }
    }

    fn stored(model: &Model, doc: &[u8], v: u64, text: Option<&str>) -> Stored {
        let passages = Some(expected_passages(model, text));
        Stored { document: doc.to_vec(), version: at(v), text: text.map(str::to_owned), passages }
    }

    fn view(stored: Vec<Stored>, mark: u64) -> ReplicaView {
        ReplicaView { node: 1, range: 2, index: 3, mark: at(mark), stored }
    }

    #[test]
    fn the_model_gives_the_same_bits_with_every_kernel_and_none_without_words() {
        let m = Model::new(1, 8);
        let scalar = m.oracle("rio monte rio").expect("a vector");
        assert_eq!(scalar.len(), 8);
        for k in RowSums::available() {
            let v = m.embed("rio monte rio", k).expect("a vector");
            let bits = |x: &[f32]| x.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&v), bits(&scalar), "kernel {}", k.name());
        }
        assert_eq!(m.oracle("w7 nada"), None);
        assert_ne!(Model::new(2, 8).oracle("rio monte rio"), Some(scalar));
    }

    #[test]
    fn the_oracle_gives_one_passage_with_the_whole_text_and_none_without_text() {
        let m = Model::new(1, 4);
        let p = expected_passages(&m, Some("w3 lago isla"));
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].ordinal, p[0].start, p[0].end), (0, 0, 12));
        assert_eq!(Some(p[0].vector.clone()), m.oracle("w3 lago isla"));
        assert!(expected_passages(&m, None).is_empty());
        assert!(expected_passages(&m, Some("w3")).is_empty());
    }

    #[test]
    fn the_oracle_cuts_windows_of_sixteen_words_that_share_four() {
        let words: Vec<String> = (0..20).map(|i| WORDS[i % WORDS.len()].to_owned()).collect();
        let text = words.join(" ");
        let start = |i: usize| words[..i].iter().map(|w| w.len() + 1).sum::<usize>() as u32;
        let windows = oracle_windows(&text);
        assert_eq!(windows, vec![(0, start(16)), (start(12), text.len() as u32)]);
        assert_eq!(oracle_windows("w1 rio"), vec![(0, 6)]);
        assert_eq!(oracle_windows("  rio  lago"), vec![(0, 11)]);
        let m = Model::new(1, 4);
        let p = expected_passages(&m, Some(&text));
        assert_eq!(p.len(), 2);
        assert_eq!(Some(p[1].vector.clone()), m.oracle(&text[start(12) as usize..]));
    }

    #[test]
    fn a_replica_with_the_oracles_passages_passes() {
        let m = Model::new(1, 4);
        let all = vec![stored(&m, b"a", 5, Some("w1 rio")), stored(&m, b"a", 9, None)];
        assert_eq!(check_replica(&m, &view(all, 10)), Ok(()));
        // A version above the mark may still wait for its derived write.
        let waiting = Stored { passages: None, ..stored(&m, b"b", 12, Some("w2 isla")) };
        assert_eq!(check_replica(&m, &view(vec![waiting], 10)), Ok(()));
    }

    #[test]
    fn a_replica_with_other_vectors_offsets_or_a_lost_version_is_reported() {
        let m = Model::new(1, 4);
        let other = Model::new(2, 4);
        // Another model's vector.
        let wrong = Stored {
            passages: Some(expected_passages(&other, Some("w1 rio"))),
            ..stored(&m, b"a", 5, Some("w1 rio"))
        };
        let v = check_replica(&m, &view(vec![wrong], 10)).expect_err("another vector");
        assert_eq!(v.checker, NAME);
        assert!(v.detail.contains("node 1") && v.detail.contains("range 2"), "{}", v.detail);
        // Other offsets.
        let mut cut = stored(&m, b"a", 5, Some("w1 rio"));
        cut.passages.as_mut().expect("passages")[0].end = 3;
        assert!(check_replica(&m, &view(vec![cut], 10)).is_err());
        // A passage twice.
        let mut twice = stored(&m, b"a", 5, Some("w1 rio"));
        let p = twice.passages.as_ref().expect("passages")[0].clone();
        twice.passages.as_mut().expect("passages").push(p);
        assert!(check_replica(&m, &view(vec![twice], 10)).is_err());
        // A version at or below the mark without its derived write.
        let lost = Stored { passages: None, ..stored(&m, b"a", 5, Some("w1 rio")) };
        let v = check_replica(&m, &view(vec![lost], 5)).expect_err("lost");
        assert!(v.detail.contains("no derived write"), "{}", v.detail);
    }

    #[test]
    fn the_exact_search_ranks_by_the_best_passage_and_ties_by_key() {
        let m = Model::new(1, 4);
        let q = m.oracle("rio").expect("a vector");
        let a = expected_passages(&m, Some("w1 rio"));
        let b = expected_passages(&m, Some("w2 rio"));
        let c = expected_passages(&m, Some("w3 cueva"));
        let docs: Vec<(&[u8], &[Passage])> =
            vec![(b"c", &c), (b"b", &b), (b"a", &a), (b"d", &[][..])];
        let found = exact_search(&q, docs);
        assert_eq!(found.len(), 3);
        assert_eq!((found[0].0.as_slice(), found[1].0.as_slice()), (&b"a"[..], &b"b"[..]));
        assert_eq!(found[0].1, found[1].1, "the same text, the same score");
        assert_eq!(found[2].0, b"c".to_vec());
    }

    #[test]
    fn a_search_that_misses_a_committed_version_or_sees_a_later_one_is_reported() {
        let m = Model::new(1, 4);
        let models = BTreeMap::from([(3, m.clone())]);
        let writes = vec![
            Write { key: b"a".to_vec(), ts: at(5), text: Some("w1 rio".into()) },
            Write { key: b"b".to_vec(), ts: at(6), text: Some("w2 lago".into()) },
            Write { key: b"a".to_vec(), ts: at(8), text: None },
        ];
        let q = m.oracle("rio").expect("a vector");
        let docs_at = |pairs: Vec<(&'static [u8], Option<&str>)>| {
            let held: Vec<(&[u8], Vec<Passage>)> =
                pairs.into_iter().map(|(k, t)| (k, expected_passages(&m, t))).collect();
            exact_search(&q, held.iter().map(|(k, p)| (*k, p.as_slice())))
        };
        let good = SearchLog {
            index: 3,
            mark: at(7),
            query: "rio".into(),
            found: docs_at(vec![(b"a", Some("w1 rio")), (b"b", Some("w2 lago"))]),
            second_pass: None,
        };
        assert_eq!(check_searches(&models, &writes, std::slice::from_ref(&good)), Ok(()));
        // At 8 the first document is gone.
        let after = SearchLog {
            mark: at(8),
            found: docs_at(vec![(b"b", Some("w2 lago"))]),
            ..good.clone()
        };
        assert_eq!(check_searches(&models, &writes, &[after]), Ok(()));
        // A search at 7 that misses the second document's version.
        let missing = SearchLog { found: docs_at(vec![(b"a", Some("w1 rio"))]), ..good.clone() };
        let v = check_searches(&models, &writes, &[missing]).expect_err("missed");
        assert_eq!(v.checker, NAME);
        // No search at all.
        let v = check_searches(&models, &writes, &[]).expect_err("nothing");
        assert!(v.liveness);
    }

    #[test]
    fn a_second_pass_answer_is_checked_against_the_whole_vectors_scores() {
        let m = Model::new(1, 4);
        let models = BTreeMap::from([(3, m.clone())]);
        let writes = vec![
            Write { key: b"a".to_vec(), ts: at(5), text: Some("w1 rio monte".into()) },
            Write { key: b"b".to_vec(), ts: at(6), text: Some("w2 lago".into()) },
        ];
        let q = m.oracle("rio").expect("a vector");
        let pa = expected_passages(&m, Some("w1 rio monte"));
        let pb = expected_passages(&m, Some("w2 lago"));
        let whole = exact_rescored(&q, [(&b"a"[..], pa.as_slice()), (&b"b"[..], pb.as_slice())]);
        let log = SearchLog {
            index: 3,
            mark: at(7),
            query: "rio".into(),
            found: whole.clone(),
            second_pass: Some("binary"),
        };
        assert_eq!(check_searches(&models, &writes, std::slice::from_ref(&log)), Ok(()));
        // Scores of the quantized vectors, with no second pass, are not the whole vectors'.
        let mut first_pass = whole;
        first_pass[0].1 ^= 1;
        let wrong = SearchLog { found: first_pass, ..log };
        let v = check_searches(&models, &writes, &[wrong]).expect_err("not rescored");
        assert!(v.detail.contains("through the binary graph"), "{}", v.detail);
    }
}
