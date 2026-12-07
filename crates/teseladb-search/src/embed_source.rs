//! The embedding job an indexer runs when it applies a version (026 FR-028, FR-031, FR-034).
//!
//! With a model of level 1 each replica embeds by itself, on the core that applies the version,
//! as it analyzes text: the vector goes to the segment in memory and nothing goes to the log. The
//! indexer asks its [`EmbedSource`] for one [`EmbedJob`] per automatic embedding field when a
//! batch of versions has such a field, and reuses it for every document of the batch. A job reads
//! its text in steps of at most the source's token budget, keeps where it stopped, never reads the
//! text again from its start, and holds state bounded by the model, not by the text; its vector is
//! the same with any budget.
//!
//! `teseladb-embed`'s static job (026 T076) implements [`EmbedJob`]; the server's source (T093)
//! hands it out with the table of the model the index pins. An index without an automatic
//! embedding field never asks for a job (FR-047).

use teseladb_bson::{Document, Value};
use teseladb_embed::chunk::stream::ChunkProgress;
use teseladb_embed::chunk::{ChunkConfig, Chunker, Passage, Strategy, TokenCounter, chunk_array};

use crate::definition::AutoEmbedField;

/// Whether a job has more of its text to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    /// The text has more tokens: call [`EmbedJob::step`] again.
    More,
    /// The text is read: call [`EmbedJob::finish`].
    Done,
}

/// The embedding of one text at a time, in steps.
pub trait EmbedJob {
    /// Starts a new text, forgetting the last one and keeping its buffers.
    fn start(&mut self);

    /// Reads at most `budget` tokens of `text` from where the last step stopped. `text` is the
    /// same string on every step of one text.
    fn step(&mut self, text: &str, budget: u32) -> Progress;

    /// Writes the vector of the text read into `out`, which it clears first. False when the text
    /// gives no vector.
    fn finish(&mut self, out: &mut Vec<f32>) -> bool;

    /// The tokens it read of the last text, for `teseladb_embed_tokens_total` (026 FR-045). A job
    /// that does not count them reads as none.
    fn tokens(&self) -> u64 {
        0
    }

    /// Whether it cut the last text at its model's longest input, for
    /// `teseladb_embed_texts_clipped_total`.
    fn clipped(&self) -> bool {
        false
    }

    /// The tokens its model gives `text`, which `chunking` cuts passages by (026 FR-022). A job
    /// without a tokenizer of its own counts the words between spaces. It does not touch the text
    /// being embedded: the indexer counts between embeddings.
    fn count_tokens(&mut self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// A passage of an automatic embedding field with its vector (026 FR-023): its ordinal, its byte
/// offsets in the field's value (in the array's element, for `array`) and the vector of its text.
#[derive(Clone, Debug, PartialEq)]
pub struct PassageVector {
    /// Its place among the field's passages in the document; for `array`, the element's index.
    pub ordinal: u32,
    /// First byte.
    pub start: u32,
    /// Byte after the last.
    pub end: u32,
    /// The vector of `text[start..end]`.
    pub vector: Vec<f32>,
}

/// Bytes of text a step of the chunker reads for each token of the step budget.
const CHUNK_BYTES_PER_TOKEN: usize = 4;

/// A job seen as the chunker's token counter.
struct JobCounter<'j, J>(&'j mut J);

impl<J: EmbedJob> TokenCounter for JobCounter<'_, J> {
    fn count(&mut self, text: &str) -> usize {
        self.0.count_tokens(text)
    }
}

/// The passages of `value` that `config` cuts, each embedded by `job` in steps of `budget` tokens
/// as soon as the chunker closes it (026 FR-022, FR-024, FR-028), into `out`, which it clears
/// first. A string is cut with the chunker in steps; an array, only with `array`, gives one passage
/// per string that is not empty. False when a passage gave no vector: its document counts once
/// in `documents_failed`, and the passages that did embed stay. The passages past the cap per
/// document, or past `room`, what is left of the index's `maxPassagesPerIndex`, are not embedded
/// and count in `passages_dropped` (FR-024, FR-071).
pub(crate) fn embed_passages<J: EmbedJob>(
    job: &mut J,
    value: Option<&Value>,
    (config, room): (&ChunkConfig, usize),
    (budget, dims): (u32, usize),
    tally: &mut EmbedTally,
    out: &mut Vec<PassageVector>,
) -> bool {
    out.clear();
    let mut ok = true;
    let mut dropped = 0usize;
    let mut embed_one = |job: &mut J, text: &str, p: Passage, out: &mut Vec<PassageVector>| {
        let span = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        match embed_counted(job, &text[p.start..p.end], budget, dims, tally) {
            Some(vector) => {
                let (start, end) = (span(p.start), span(p.end));
                out.push(PassageVector { ordinal: p.ordinal, start, end, vector });
            }
            None => ok = false,
        }
    };
    match (config.strategy, value) {
        (Strategy::Array, Some(Value::Array(items))) => {
            let texts: Vec<Option<&str>> = items
                .iter()
                .map(|v| match v {
                    Value::String(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect();
            let chunked = chunk_array(texts.iter().copied());
            let kept = chunked.passages.len().min(room);
            dropped = chunked.dropped + (chunked.passages.len() - kept);
            for p in chunked.passages.into_iter().take(kept) {
                let text = texts.get(p.ordinal as usize).copied().flatten().unwrap_or_default();
                embed_one(job, text, p, out);
            }
        }
        (_, Some(Value::String(text))) if !text.is_empty() => {
            let bytes = (budget.max(1) as usize).saturating_mul(CHUNK_BYTES_PER_TOKEN);
            let mut chunker = Chunker::with_cap(text, config, room);
            let mut closed = Vec::new();
            loop {
                let progress =
                    chunker.step(&mut JobCounter(&mut *job), bytes, &mut |p| closed.push(p));
                for p in closed.drain(..) {
                    embed_one(job, text, p, out);
                }
                if progress == ChunkProgress::Done {
                    break;
                }
            }
            dropped = chunker.dropped();
        }
        _ => {}
    }
    tally.passages_dropped = tally.passages_dropped.saturating_add(dropped as u64);
    ok
}

/// What the embedding of one index did since its counts were last taken (026 FR-045,
/// `contracts/options-metrics.md`): the counters of its series.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbedTally {
    /// Tokens its jobs read of the texts that gave a vector.
    pub tokens: u64,
    /// Texts that gave a vector: one passage each until `chunking` cuts a text in several.
    pub passages: u64,
    /// Texts cut at the model's longest input.
    pub texts_clipped: u64,
    /// Documents with a text of an automatic embedding field that gave no vector.
    pub documents_failed: u64,
    /// Passages not indexed because their document or their index passed its cap (026 FR-024,
    /// FR-071): `teseladb_embed_passages_dropped_total`.
    pub passages_dropped: u64,
}

impl EmbedTally {
    /// The two tallies added up, each count staying at its limit.
    #[must_use]
    pub fn plus(self, other: EmbedTally) -> EmbedTally {
        EmbedTally {
            tokens: self.tokens.saturating_add(other.tokens),
            passages: self.passages.saturating_add(other.passages),
            texts_clipped: self.texts_clipped.saturating_add(other.texts_clipped),
            documents_failed: self.documents_failed.saturating_add(other.documents_failed),
            passages_dropped: self.passages_dropped.saturating_add(other.passages_dropped),
        }
    }
}

/// Where an indexer takes its embedding jobs from.
pub trait EmbedSource {
    /// The job it hands out.
    type Job: EmbedJob;

    /// A job for `field`, with the model the field names.
    fn job(&mut self, field: &AutoEmbedField) -> Self::Job;

    /// The tokens a step reads at most.
    fn step_tokens(&self) -> u32;

    /// The most passages an index holds, the tenant's `maxPassagesPerIndex` (026 FR-071); `None`
    /// for no limit.
    fn passage_cap(&self) -> Option<u64> {
        None
    }

    /// The tokens one batch may embed, a second of the tenant's `embedTokensPerSecond` (026 FR-071); `None` for no
    /// limit. A batch embeds documents until it has read them; the documents after wait, as those the passage cap
    /// leaves out do, and a later batch embeds them.
    fn token_room(&self) -> Option<u64> {
        None
    }

    /// The tokens one batch of versions embedded, which the tenant's `embedTokensPerSecond` counts
    /// (026 FR-071).
    fn spent(&mut self, _tokens: u64) {}
}

/// What one batch of an indexer may embed (026 FR-071): steps of `budget` tokens, up to `cap` passages in the index,
/// and documents until the index's count of tokens read reaches `tokens_until`. A pass over the documents that wait
/// (`retry`) stops there: the rest keep waiting as they are, without being applied again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) budget: u32,
    pub(crate) cap: Option<u64>,
    pub(crate) tokens_until: Option<u64>,
    pub(crate) retry: bool,
}

impl Limits {
    /// Steps of `budget` tokens, without caps.
    pub(crate) fn steps(budget: u32) -> Limits {
        Limits { budget, cap: None, tokens_until: None, retry: false }
    }

    /// The same limits for the pass over the documents that wait.
    pub(crate) fn retrying(self) -> Limits {
        Limits { retry: true, ..self }
    }

    /// Whether a batch whose index has read `tokens` tokens in all embeds one more document.
    pub(crate) fn has_tokens(&self, tokens: u64) -> bool {
        self.tokens_until.is_none_or(|until| tokens < until)
    }

    /// Whether a pass stops before its next document, its index having read `tokens` tokens in all.
    pub(crate) fn stops(&self, tokens: u64) -> bool {
        self.retry && !self.has_tokens(tokens)
    }
}

/// The job of an index without automatic embedding fields: there is none, so applying a version
/// through it runs no embedding code (FR-047).
#[derive(Debug)]
pub(crate) enum NoJob {}

impl EmbedJob for NoJob {
    fn start(&mut self) {
        match *self {}
    }

    fn step(&mut self, _: &str, _: u32) -> Progress {
        match *self {}
    }

    fn finish(&mut self, _: &mut Vec<f32>) -> bool {
        match *self {}
    }
}

/// The text the automatic embedding field at `path` takes from `doc` ([`text_of`]): what an
/// embedding leader sends for it (026 FR-065).
#[must_use]
pub fn field_text<'a>(doc: &'a Document, path: &str) -> Option<&'a str> {
    text_of(crate::query::search::value_at(doc, path))
}

/// The texts of the automatic embedding field at `path` of `doc`, each with the bytes of its passages, as the
/// field's `chunking` cuts them with the tokens `counter` gives (`contracts/chunking.md` of 026): one text without
/// cuts for a field without `chunking`, whose passage is the whole text; the text with its cuts for a string with
/// `chunking`; and with `array`, one text per element, an element that is not a string as an empty one. A field
/// without text gives one empty text.
pub fn field_parts<'d>(
    doc: &'d Document,
    path: &str,
    chunking: Option<&crate::definition::Chunking>,
    counter: &mut impl TokenCounter,
) -> Vec<(&'d str, Vec<(u32, u32)>)> {
    parts_of(doc, path, chunking, counter, text_of)
}

/// [`field_parts`] of a field of a provider's model: without `chunking`, an array gives its first
/// element that is a text and not empty, the text the reference search server 1.79.1 embeds for
/// it (026 FR-034, measured in T202).
pub fn provider_field_parts<'d>(
    doc: &'d Document,
    path: &str,
    chunking: Option<&crate::definition::Chunking>,
    counter: &mut impl TokenCounter,
) -> Vec<(&'d str, Vec<(u32, u32)>)> {
    let first_of_array = |value: Option<&'d Value>| match value {
        Some(Value::Array(items)) => items.iter().find_map(|item| text_of(Some(item))),
        other => text_of(other),
    };
    parts_of(doc, path, chunking, counter, first_of_array)
}

fn parts_of<'d>(
    doc: &'d Document,
    path: &str,
    chunking: Option<&crate::definition::Chunking>,
    counter: &mut impl TokenCounter,
    whole: impl Fn(Option<&'d Value>) -> Option<&'d str>,
) -> Vec<(&'d str, Vec<(u32, u32)>)> {
    let value = crate::query::search::value_at(doc, path);
    let Some(config) = chunking.and_then(crate::vector_indexer::chunk_config) else {
        return vec![(whole(value).unwrap_or_default(), Vec::new())];
    };
    let span = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    match (config.strategy, value) {
        (Strategy::Array, Some(Value::Array(items))) => items
            .iter()
            .map(|v| match v {
                Value::String(s) => (s.as_str(), Vec::new()),
                _ => ("", Vec::new()),
            })
            .collect(),
        (_, value) => {
            let text = text_of(value).unwrap_or_default();
            let chunked = teseladb_embed::chunk::stream::chunk_text(text, &config, counter);
            let cuts = chunked.passages.iter().map(|p| (span(p.start), span(p.end))).collect();
            vec![(text, cuts)]
        }
    }
}

/// The text an automatic embedding field takes from `value`: a string that is not empty. Another
/// type, a missing field, an empty string and an array give none (FR-034; an array is embedded
/// only with `chunking` of strategy `array`, which these fields do not have).
pub(crate) fn text_of(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// The vector of `text` that `job` gives, read in steps of `budget` tokens, when it has `dims`
/// finite components. A job that keeps asking for steps after more steps than `text` has bytes
/// gives none.
pub(crate) fn embed<J: EmbedJob>(
    job: &mut J,
    text: &str,
    budget: u32,
    dims: usize,
) -> Option<Vec<f32>> {
    job.start();
    let budget = budget.max(1);
    let mut steps = 0usize;
    while job.step(text, budget) == Progress::More {
        steps += 1;
        if steps > text.len() {
            return None;
        }
    }
    let mut out = Vec::with_capacity(dims);
    let fits = job.finish(&mut out) && out.len() == dims && out.iter().all(|x| x.is_finite());
    fits.then_some(out)
}

/// [`embed`], counting in `tally` the passage, the tokens and the cut of a text that gives its
/// vector. The caller counts the document of a text that gives none.
pub(crate) fn embed_counted<J: EmbedJob>(
    job: &mut J,
    text: &str,
    budget: u32,
    dims: usize,
    tally: &mut EmbedTally,
) -> Option<Vec<f32>> {
    let v = embed(job, text, budget, dims)?;
    tally.passages = tally.passages.saturating_add(1);
    tally.tokens = tally.tokens.saturating_add(job.tokens());
    tally.texts_clipped = tally.texts_clipped.saturating_add(u64::from(job.clipped()));
    Some(v)
}

/// A deterministic embedder for the tests: a token is a word between spaces, and the vector is
/// the mean of a fixed integer row per word, so that it does not depend on the steps.
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod testing {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::{AutoEmbedField, EmbedJob, EmbedSource, Progress};

    /// The row component `dim` of `word`.
    fn row(word: &str, dim: usize) -> i64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in word.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        // The finalizer of SplitMix64, so that words that differ in one byte differ in every
        // component.
        let mut x = h ^ (dim as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^= x >> 31;
        i64::from((x & 0xff) as u8) - 128
    }

    /// A job of [`FakeSource`].
    pub(crate) struct FakeJob {
        dims: usize,
        at: usize,
        sums: Vec<i64>,
        words: i64,
        steps: Rc<Cell<u64>>,
    }

    impl FakeJob {
        pub(crate) fn new(dims: usize, steps: Rc<Cell<u64>>) -> FakeJob {
            FakeJob { dims, at: 0, sums: vec![0; dims], words: 0, steps }
        }
    }

    impl EmbedJob for FakeJob {
        fn start(&mut self) {
            self.at = 0;
            self.sums.iter_mut().for_each(|s| *s = 0);
            self.words = 0;
        }

        fn step(&mut self, text: &str, budget: u32) -> Progress {
            self.steps.set(self.steps.get() + 1);
            let mut taken = 0;
            while taken < budget {
                let rest = &text[self.at..];
                let Some(start) = rest.find(|c: char| !c.is_whitespace()) else { break };
                let word = &rest[start..];
                let len = word.find(char::is_whitespace).unwrap_or(word.len());
                for (d, s) in self.sums.iter_mut().enumerate() {
                    *s += row(&word[..len], d);
                }
                self.words += 1;
                self.at += start + len;
                taken += 1;
            }
            match text[self.at..].trim_start().is_empty() {
                true => Progress::Done,
                false => Progress::More,
            }
        }

        fn finish(&mut self, out: &mut Vec<f32>) -> bool {
            out.clear();
            if self.words == 0 {
                return false;
            }
            out.extend(self.sums.iter().map(|s| *s as f32 / self.words as f32));
            out.len() == self.dims
        }

        fn tokens(&self) -> u64 {
            self.words.unsigned_abs()
        }
    }

    /// Hands out [`FakeJob`]s and counts the jobs, the steps and the tokens it heard were spent.
    pub(crate) struct FakeSource {
        budget: u32,
        jobs: usize,
        steps: Rc<Cell<u64>>,
        cap: Option<u64>,
        room: Option<u64>,
        spent: u64,
    }

    impl FakeSource {
        pub(crate) fn new(budget: u32) -> FakeSource {
            let steps = Rc::new(Cell::new(0));
            FakeSource { budget, jobs: 0, steps, cap: None, room: None, spent: 0 }
        }

        /// The same source with the tenant's `maxPassagesPerIndex` of `cap`.
        pub(crate) fn with_passage_cap(self, cap: u64) -> FakeSource {
            FakeSource { cap: Some(cap), ..self }
        }

        /// The same source letting each batch embed `tokens` tokens.
        pub(crate) fn with_token_room(self, tokens: u64) -> FakeSource {
            FakeSource { room: Some(tokens), ..self }
        }

        /// The tokens the indexer said it spent.
        pub(crate) fn spent(&self) -> u64 {
            self.spent
        }

        /// Jobs handed out.
        pub(crate) fn jobs(&self) -> usize {
            self.jobs
        }

        /// Steps taken by all its jobs.
        pub(crate) fn steps(&self) -> u64 {
            self.steps.get()
        }
    }

    impl EmbedSource for FakeSource {
        type Job = FakeJob;

        fn job(&mut self, field: &AutoEmbedField) -> FakeJob {
            self.jobs += 1;
            let dims = field.dimensions.and_then(|d| usize::try_from(d).ok()).unwrap_or(0);
            FakeJob::new(dims, Rc::clone(&self.steps))
        }

        fn step_tokens(&self) -> u32 {
            self.budget
        }

        fn passage_cap(&self) -> Option<u64> {
            self.cap
        }

        fn token_room(&self) -> Option<u64> {
            self.room
        }

        fn spent(&mut self, tokens: u64) {
            self.spent += tokens;
        }
    }

    /// The vector [`FakeSource`]'s job gives `text` with `dims` dimensions.
    pub(crate) fn fake_vector(text: &str, dims: usize) -> Vec<f32> {
        let mut job = FakeJob::new(dims, Rc::new(Cell::new(0)));
        super::embed(&mut job, text, u32::MAX, dims).unwrap_or_default()
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::testing::{FakeJob, fake_vector};
    use super::*;

    /// A token per three bytes, as a provider's client counts them.
    struct ThirdOfBytes;

    impl TokenCounter for ThirdOfBytes {
        fn count(&mut self, text: &str) -> usize {
            text.len().div_ceil(3)
        }
    }

    fn chunking(strategy: Strategy, max_tokens: i64) -> crate::definition::Chunking {
        crate::definition::Chunking {
            strategy,
            max_tokens: Some(max_tokens),
            overlap_tokens: Some(0),
            format: None,
            version: None,
        }
    }

    /// A field without `chunking` is one passage; with it, its text is cut by the counter's tokens into passages
    /// that cover it in order; with `array`, each element is a text of its own.
    #[test]
    fn a_fields_parts_follow_its_chunking() {
        let long = "uno dos tres cuatro cinco seis siete ocho nueve diez once doce trece catorce quince \
                    dieciseis diecisiete dieciocho diecinueve veinte";
        let doc = Document::new()
            .with("body", long)
            .with("tags", Value::Array(vec!["gato".into(), Value::Int32(3), "perro".into()]));
        let mut counter = ThirdOfBytes;
        let whole = field_parts(&doc, "body", None, &mut counter);
        assert_eq!(whole, vec![(long, Vec::new())]);
        let fixed = chunking(Strategy::Fixed, 16);
        let cut = field_parts(&doc, "body", Some(&fixed), &mut counter);
        let [(text, cuts)] = cut.as_slice() else { panic!("one text: {cut:?}") };
        assert_eq!(*text, long);
        assert!(cuts.len() > 1, "{cuts:?}");
        assert_eq!(cuts.first().map(|c| c.0), Some(0));
        assert_eq!(cuts.last().map(|c| c.1), u32::try_from(long.len()).ok());
        assert!(cuts.iter().all(|(s, e)| s < e && (e - s) as usize <= 16 * 3), "{cuts:?}");
        let array = chunking(Strategy::Array, 16);
        let parts = field_parts(&doc, "tags", Some(&array), &mut counter);
        assert_eq!(parts, vec![("gato", Vec::new()), ("", Vec::new()), ("perro", Vec::new())]);
        assert_eq!(
            field_parts(&doc, "missing", Some(&fixed), &mut counter),
            vec![("", Vec::new())]
        );
    }

    /// 026 FR-034 (T202): a field of a provider's model without `chunking` takes, from an array, its first element
    /// that is a text and not empty, as the reference search server 1.79.1 embeds it; the other values as any field
    /// does.
    #[test]
    fn a_provider_field_takes_the_first_text_of_an_array() {
        let doc = Document::new()
            .with("tags", Value::Array(vec!["gato".into(), "perro".into()]))
            .with("numbers", Value::Array(vec![Value::Int32(3), "perro".into()]))
            .with("blank", Value::Array(vec!["".into(), "perro".into()]))
            .with("empty", Value::Array(Vec::new()))
            .with("body", "pez")
            .with("n", 5);
        let mut counter = ThirdOfBytes;
        let parts = |path: &str, counter: &mut ThirdOfBytes| {
            provider_field_parts(&doc, path, None, counter)
        };
        assert_eq!(parts("tags", &mut counter), vec![("gato", Vec::new())]);
        assert_eq!(parts("numbers", &mut counter), vec![("perro", Vec::new())]);
        assert_eq!(parts("blank", &mut counter), vec![("perro", Vec::new())]);
        assert_eq!(parts("body", &mut counter), vec![("pez", Vec::new())]);
        for path in ["empty", "n", "missing"] {
            assert_eq!(parts(path, &mut counter), vec![("", Vec::new())], "{path}");
        }
        // With `chunking` of strategy `array` each element is a text, as with any model.
        let array = chunking(Strategy::Array, 16);
        assert_eq!(
            provider_field_parts(&doc, "tags", Some(&array), &mut counter),
            vec![("gato", Vec::new()), ("perro", Vec::new())]
        );
        // A model of TeselaDB's catalog embeds no array without `chunking`.
        assert_eq!(field_parts(&doc, "tags", None, &mut counter), vec![("", Vec::new())]);
    }

    #[test]
    fn only_strings_that_are_not_empty_are_text() {
        assert_eq!(text_of(Some(&Value::String("gato".into()))), Some("gato"));
        assert_eq!(text_of(Some(&Value::String(String::new()))), None);
        assert_eq!(text_of(Some(&Value::Int32(5))), None);
        assert_eq!(text_of(Some(&Value::Array(vec!["gato".into()]))), None);
        assert_eq!(text_of(None), None);
    }

    #[test]
    fn a_job_reads_in_steps_and_gives_the_same_vector_with_any_budget() {
        let text = "  uno dos   tres cuatro cinco  ";
        let steps = Rc::new(Cell::new(0));
        let mut job = FakeJob::new(4, Rc::clone(&steps));
        let whole = embed(&mut job, text, 1000, 4).expect("a vector");
        assert_eq!(steps.get(), 1);
        for budget in [0, 1, 2, 3] {
            steps.set(0);
            assert_eq!(embed(&mut job, text, budget, 4).as_ref(), Some(&whole), "{budget}");
            assert_eq!(steps.get(), 5u64.div_ceil(u64::from(budget.max(1))), "{budget}");
        }
        assert_eq!(fake_vector(text, 4), whole);
    }

    #[test]
    fn a_text_without_tokens_or_of_other_dimensions_gives_no_vector() {
        let mut job = FakeJob::new(4, Rc::new(Cell::new(0)));
        assert_eq!(embed(&mut job, "   ", 8, 4), None);
        assert_eq!(embed(&mut job, "gato", 8, 3), None);
    }

    /// A job that never ends.
    struct Endless;

    impl EmbedJob for Endless {
        fn start(&mut self) {}
        fn step(&mut self, _: &str, _: u32) -> Progress {
            Progress::More
        }
        fn finish(&mut self, out: &mut Vec<f32>) -> bool {
            out.clear();
            out.push(f32::NAN);
            true
        }
    }

    /// A job that gives a component that is not finite.
    struct NotFinite;

    impl EmbedJob for NotFinite {
        fn start(&mut self) {}
        fn step(&mut self, _: &str, _: u32) -> Progress {
            Progress::Done
        }
        fn finish(&mut self, out: &mut Vec<f32>) -> bool {
            out.clear();
            out.push(f32::INFINITY);
            true
        }
    }

    #[test]
    fn a_job_that_never_ends_or_gives_no_finite_vector_gives_none() {
        assert_eq!(embed(&mut Endless, "gato", 1, 1), None);
        assert_eq!(embed(&mut NotFinite, "gato", 1, 1), None);
    }

    /// A job that reads 7 tokens of any text and cuts it there.
    struct Clipping;

    impl EmbedJob for Clipping {
        fn start(&mut self) {}
        fn step(&mut self, _: &str, _: u32) -> Progress {
            Progress::Done
        }
        fn finish(&mut self, out: &mut Vec<f32>) -> bool {
            out.clear();
            out.push(1.0);
            true
        }
        fn tokens(&self) -> u64 {
            7
        }
        fn clipped(&self) -> bool {
            true
        }
    }

    /// 026 FR-045: a text that gives its vector counts one passage, the tokens its job read and whether the job cut
    /// it; a text that gives none counts nothing here (its document counts as failed where it is indexed).
    #[test]
    fn each_embedded_text_counts_its_passage_tokens_and_cut() {
        let mut tally = EmbedTally::default();
        let mut job = FakeJob::new(4, Rc::new(Cell::new(0)));
        assert!(embed_counted(&mut job, "uno dos tres", 1, 4, &mut tally).is_some());
        assert_eq!(tally, EmbedTally { tokens: 3, passages: 1, ..EmbedTally::default() });
        assert!(embed_counted(&mut Clipping, "largo", 8, 1, &mut tally).is_some());
        assert_eq!(
            tally,
            EmbedTally { tokens: 10, passages: 2, texts_clipped: 1, ..EmbedTally::default() }
        );
        assert_eq!(embed_counted(&mut job, "   ", 8, 4, &mut tally), None);
        assert_eq!(embed_counted(&mut NotFinite, "gato", 1, 1, &mut tally), None);
        assert_eq!(tally.passages, 2, "{tally:?}");
        // A job that does not count its tokens reads as none.
        assert!(embed_counted(&mut NotCounting, "gato", 1, 1, &mut tally).is_some());
        assert_eq!((tally.tokens, tally.passages, tally.texts_clipped), (10, 3, 1));
    }

    /// A job that keeps the trait's defaults for its counts.
    struct NotCounting;

    impl EmbedJob for NotCounting {
        fn start(&mut self) {}
        fn step(&mut self, _: &str, _: u32) -> Progress {
            Progress::Done
        }
        fn finish(&mut self, out: &mut Vec<f32>) -> bool {
            out.clear();
            out.push(0.5);
            true
        }
    }

    #[test]
    fn tallies_add_up_and_stay_at_their_limit() {
        let a = EmbedTally {
            tokens: u64::MAX,
            passages: 1,
            texts_clipped: 2,
            documents_failed: 3,
            passages_dropped: 4,
        };
        let b = EmbedTally {
            tokens: 5,
            passages: 1,
            texts_clipped: 1,
            documents_failed: 1,
            passages_dropped: u64::MAX,
        };
        assert_eq!(
            a.plus(b),
            EmbedTally {
                tokens: u64::MAX,
                passages: 2,
                texts_clipped: 3,
                documents_failed: 4,
                passages_dropped: u64::MAX,
            }
        );
    }
}
