//! The embedding job of level 2 (026 FR-049, FR-069, FR-080, FR-122, `contracts/encoder.md` and
//! `contracts/graph-runtime.md`, «Ejecución»): the texts of one job, on one inference thread.
//!
//! 1. The native input tokenizes each text with the prefix of its role and cuts it to `maxTokens`
//!    ([`super::input`]); the texts are sorted by tokens and split into batches ([`super::batch`]).
//! 2. Each batch writes its token tensors into the memory of the thread and runs the prepared graph with the job's
//!    budget: the executor asks it between two nodes, so a cancelled job, a deadline that passed or the nodes of the
//!    budget spent stop the job there, with everything it reserved given back. A batch whose plan of memory does not
//!    fit in the thread fails without running a node: its texts are left without a vector, with that reason, and the
//!    job goes on with the next batch.
//! 3. The native output pools, cuts and normalizes each text's vector, or gives the weights of its terms
//!    ([`super::pooling`], [`super::output`]), and the batch's tensors go back to the thread.
//!
//! An output with a value that is not a finite number fails the text it belongs to (FR-069): the executor refuses the
//! whole batch, so each of its texts runs again alone, and only those whose own output has one are left without a
//! vector, with the executor's reason. The thread's memory ([`ThreadMemory`]) is its share of
//! `--inference-memory-bytes` and the plans of memory of the model's shapes, kept from job to job; a job leaves it
//! idle.

use std::fmt;

use teseladb_infer::exec::{
    Arena, Budget, BudgetExceeded, Job, Parallel, RunError, SequentialExecutor,
};
use teseladb_infer::plan::memory_plan::PlanCache;
use teseladb_infer::tensor::Tensor;

use super::batch::{Batch, plan_batches};
use super::graph_model::GraphModel;
use super::input::{Role, TextTokenizer, batch_tensors, encode_text};
use super::output::{finish_dense, sparse_terms};
use super::pooling::{TokenVectors, pool};
use crate::tokenizer::stream::Scratch;
use crate::weights::descriptor::{Kind, Pooling};

/// The memory of one inference thread for a model: the bytes of the thread and the plans of memory of the shapes it
/// ran.
pub struct ThreadMemory {
    arena: Arena,
    plans: PlanCache,
}

impl fmt::Debug for ThreadMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThreadMemory")
            .field("arena", &self.arena.stats())
            .field("plans", &self.plans.len())
            .finish()
    }
}

impl ThreadMemory {
    /// The memory of a thread of `bytes`.
    #[must_use]
    pub fn new(bytes: usize) -> ThreadMemory {
        ThreadMemory { arena: Arena::new(bytes), plans: PlanCache::new() }
    }

    /// The bytes of the thread.
    #[must_use]
    pub fn arena(&self) -> &Arena {
        &self.arena
    }

    /// The plans of memory kept.
    #[must_use]
    pub fn plans(&self) -> &PlanCache {
        &self.plans
    }
}

/// The texts of a job and what is asked of them.
#[derive(Clone, Copy, Debug)]
pub struct EmbedRequest<'r> {
    /// The texts.
    pub texts: &'r [&'r str],
    /// Whether they are queries or documents.
    pub role: Role,
    /// The dimensions of the vectors: the model's or one of its Matryoshka dimensions; `None` takes the model's.
    pub dimensions: Option<u32>,
}

/// What a model gives for a text.
#[derive(Clone, Debug, PartialEq)]
pub enum Embedding {
    /// A dense vector.
    Dense(Vec<f32>),
    /// The terms with their weight above 0, by id.
    Sparse(Vec<(u32, f32)>),
    /// The score of a pair of a cross encoder, after its activation.
    Score(f32),
}

/// The pairs of a score job: one query and the texts it is scored against.
#[derive(Clone, Copy, Debug)]
pub struct ScoreRequest<'r> {
    /// The query.
    pub query: &'r str,
    /// The texts.
    pub texts: &'r [&'r str],
}

/// The result of one text of a job.
#[derive(Clone, Debug, PartialEq)]
pub struct TextOutput {
    /// Its vector, or why it has none.
    pub result: Result<Embedding, String>,
    /// Its tokens, the special ones included.
    pub tokens: usize,
    /// Whether it was cut to the model's maximum length.
    pub truncated: bool,
}

/// Why a whole job stops.
#[derive(Clone, Debug, PartialEq)]
pub enum JobError {
    /// The budget stopped it between two nodes of the graph: cancelled, past its deadline or out of nodes.
    Budget(BudgetExceeded),
    /// Dimensions that are neither the model's nor one of its Matryoshka dimensions.
    Dimensions {
        /// Those asked for.
        requested: u32,
    },
    /// A kind of model the embedding job does not run.
    Kind(Kind),
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobError::Budget(e) => write!(f, "{e}"),
            JobError::Dimensions { requested } => write!(
                f,
                "{requested} dimensions are neither the model's nor one of its Matryoshka dimensions"
            ),
            JobError::Kind(kind) => {
                write!(f, "the embedding job does not run a model of kind {kind:?}")
            }
        }
    }
}

impl std::error::Error for JobError {}

/// The encoder of one model on one inference thread: the model, its executor and its tokenizer.
pub struct Encoder<'a, 'w> {
    model: &'a GraphModel<'w>,
    executor: SequentialExecutor<'a, 'w>,
    tokenizer: &'a dyn TextTokenizer,
    parallel: &'a dyn Parallel,
    l2_cache_size: usize,
}

/// One batch's texts as the job runs them.
struct BatchRun<'b> {
    texts: Vec<usize>,
    ids: Vec<&'b [u32]>,
    tokens: usize,
}

impl<'a, 'w> Encoder<'a, 'w> {
    /// The encoder of `model` with `tokenizer`, its kernels splitting their work through `parallel`, with a
    /// second-level cache of `l2_cache_size` bytes (0 when the node read none).
    #[must_use]
    pub fn new(
        model: &'a GraphModel<'w>,
        tokenizer: &'a dyn TextTokenizer,
        parallel: &'a dyn Parallel,
        l2_cache_size: usize,
    ) -> Encoder<'a, 'w> {
        Encoder { model, executor: model.executor(), tokenizer, parallel, l2_cache_size }
    }

    /// The dimensions of the vectors of `request`.
    fn dimensions(&self, request: &EmbedRequest<'_>) -> Result<usize, JobError> {
        let model = self.model;
        match (model.kind(), request.dimensions) {
            (Kind::CrossEncoder, _) => Err(JobError::Kind(Kind::CrossEncoder)),
            (_, None) => Ok(model.dimensions() as usize),
            (Kind::Embedding, Some(d))
                if d == model.dimensions() || model.matryoshka_dimensions().contains(&d) =>
            {
                Ok(d as usize)
            }
            (_, Some(requested)) => Err(JobError::Dimensions { requested }),
        }
    }

    /// Runs the job of `request` on the thread whose memory is `thread`, within `budget`.
    ///
    /// # Errors
    ///
    /// [`JobError::Budget`] when the budget stops it, with the thread's memory given back; [`JobError::Dimensions`]
    /// and [`JobError::Kind`] before any text is read.
    pub fn run(
        &self,
        thread: &mut ThreadMemory,
        request: &EmbedRequest<'_>,
        budget: &mut Budget<'_>,
    ) -> Result<Vec<TextOutput>, JobError> {
        let dimensions = self.dimensions(request)?;
        let prefix = self.model.prefixes().of(request.role);
        let max_tokens = self.model.max_tokens() as usize;
        let mut scratch = Scratch::new();
        let mut ids: Vec<Vec<u32>> = Vec::with_capacity(request.texts.len());
        let mut outputs: Vec<TextOutput> = Vec::with_capacity(request.texts.len());
        for text in request.texts {
            let mut out = Vec::new();
            let truncated =
                encode_text(self.tokenizer, prefix, text, max_tokens, &mut scratch, &mut out);
            outputs.push(TextOutput { result: Err(String::new()), tokens: out.len(), truncated });
            ids.push(out);
        }
        let lengths: Vec<usize> = ids.iter().map(Vec::len).collect();
        for Batch { texts, tokens } in plan_batches(&lengths) {
            let run =
                BatchRun { ids: texts.iter().map(|&t| ids[t].as_slice()).collect(), texts, tokens };
            self.run_batch(thread, &run, dimensions, budget, &mut outputs)?;
        }
        Ok(outputs)
    }

    /// Scores the pairs of `request` (stub).
    ///
    /// # Errors
    ///
    /// [`JobError`].
    pub fn score(
        &self,
        _thread: &mut ThreadMemory,
        _request: &ScoreRequest<'_>,
        _budget: &mut Budget<'_>,
    ) -> Result<Vec<TextOutput>, JobError> {
        Err(JobError::Kind(self.model.kind()))
    }

    /// Runs one batch and writes the result of each of its texts; a batch refused for a value that is not a finite
    /// number runs again text by text.
    fn run_batch(
        &self,
        thread: &mut ThreadMemory,
        batch: &BatchRun<'_>,
        dimensions: usize,
        budget: &mut Budget<'_>,
        outputs: &mut [TextOutput],
    ) -> Result<(), JobError> {
        let fail = |outputs: &mut [TextOutput], reason: String| {
            for &t in &batch.texts {
                outputs[t].result = Err(reason.clone());
            }
        };
        let inputs = match batch_tensors(
            self.model.inputs(),
            &batch.ids,
            batch.tokens,
            self.model.padding_token(),
            thread.arena.memory(),
        ) {
            Ok(inputs) => inputs,
            Err(e) => {
                fail(outputs, e.to_string());
                return Ok(());
            }
        };
        let ran = self.executor.execute(Job {
            inputs: &inputs,
            arena: &mut thread.arena,
            plans: &mut thread.plans,
            budget,
            parallel: self.parallel,
            l2_cache_size: self.l2_cache_size,
        });
        let release = |tensors: Vec<Tensor<'static>>, arena: &mut Arena| {
            for t in tensors {
                t.release(arena.memory());
            }
        };
        match ran {
            Ok(graph_outputs) => {
                let read = graph_outputs
                    .get(self.model.output())
                    .map(|o| self.read(o, batch, dimensions, outputs));
                release(graph_outputs, &mut thread.arena);
                release(inputs, &mut thread.arena);
                if let Some(Err(reason)) = read {
                    fail(outputs, reason);
                } else if read.is_none() {
                    fail(outputs, "the graph gives no output to read".to_string());
                }
                Ok(())
            }
            Err(RunError::Budget(e)) => {
                release(inputs, &mut thread.arena);
                Err(JobError::Budget(e))
            }
            Err(RunError::NonFinite { .. }) if batch.texts.len() > 1 => {
                release(inputs, &mut thread.arena);
                for (i, &t) in batch.texts.iter().enumerate() {
                    let alone = BatchRun {
                        texts: vec![t],
                        ids: vec![batch.ids[i]],
                        tokens: super::batch::padded_tokens(batch.ids[i].len()),
                    };
                    self.run_batch(thread, &alone, dimensions, budget, outputs)?;
                }
                Ok(())
            }
            Err(e) => {
                release(inputs, &mut thread.arena);
                fail(outputs, e.to_string());
                Ok(())
            }
        }
    }

    /// The native output of each text of `batch` from the graph's output `output`.
    fn read(
        &self,
        output: &Tensor<'_>,
        batch: &BatchRun<'_>,
        dimensions: usize,
        outputs: &mut [TextOutput],
    ) -> Result<(), String> {
        let values = output.as_slice::<f32>().map_err(|e| e.to_string())?;
        let dims = output.shape().dims();
        let width = dims.last().copied().unwrap_or(0);
        let tokens = if dims.len() == 3 { dims[1] } else { 1 };
        if dims.first() != Some(&batch.texts.len())
            || values.len() != batch.texts.len() * tokens * width
        {
            return Err(format!(
                "an output of shape {dims:?} for a batch of {} texts",
                batch.texts.len()
            ));
        }
        let vectors = TokenVectors { values, tokens, width };
        for (row, &t) in batch.texts.iter().enumerate() {
            let length = batch.ids[row].len();
            let embedding = match self.model.kind() {
                Kind::Sparse => {
                    let mut terms = Vec::new();
                    sparse_terms(&vectors, row, length, &mut terms);
                    Embedding::Sparse(terms)
                }
                Kind::Embedding | Kind::CrossEncoder => {
                    let pooling = if tokens == 1 { Pooling::None } else { self.model.pooling() };
                    let mut v = Vec::with_capacity(width);
                    pool(pooling, &vectors, row, length, &mut v);
                    finish_dense(&mut v, dimensions, self.model.normalize());
                    Embedding::Dense(v)
                }
            };
            outputs[t].result = finite(embedding);
        }
        Ok(())
    }
}

/// The embedding, or the reason of a value that is not a finite number in it.
fn finite(embedding: Embedding) -> Result<Embedding, String> {
    let bad = match &embedding {
        Embedding::Dense(v) => v.iter().position(|x| !x.is_finite()),
        Embedding::Sparse(terms) => terms.iter().position(|t| !t.1.is_finite()),
        Embedding::Score(s) => (!s.is_finite()).then_some(0),
    };
    match bad {
        None => Ok(embedding),
        Some(i) => Err(format!("element {i} of the vector is not a finite number")),
    }
}

#[cfg(test)]
mod tests;
