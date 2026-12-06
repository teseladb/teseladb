//! The client of an external embedding provider (level 3, 026 FR-064, `contracts/provider.md`), as a state machine.
//!
//! The client opens no connection and reads no clock: the server hands it the time of each event in milliseconds of
//! its own monotonic clock, sends the requests it asks for and gives it back each answer, each timeout and each
//! failed connection. The keys never come here: a [`Request`] says which of the provider's two keys it takes
//! ([`KeyChoice`]), and the server adds it to the request's headers only while it sends it.
//!
//! - [`shapes`], the two forms of the API, the modes of query and of document, and the body of a request.
//! - [`batch`], the batches by number of texts and by estimated tokens, under the lesser of the configured limits and
//!   the ones the provider announces.
//! - [`retry`], the growing wait between attempts and the wait a provider asks for.
//! - [`response`], the reading and the checks of an answer: dimensions, finite numbers, one vector per text placed by
//!   its index, and the detail of an error.
//! - [`client`], the job that embeds a list of texts: it splits a batch a provider rejects until it isolates the text
//!   at fault, retries what retrying can mend and stops at an error of the whole index.

pub mod batch;
pub mod client;
pub mod rerank;
pub mod response;
pub mod retry;
pub mod shapes;

pub use batch::{BatchLimits, estimate_tokens};
pub use client::{ClientConfig, IndexError, Job, Outcome, Reply, Request, Step, TextResult};
pub use response::{Embeddings, MAX_DETAIL_BYTES, MAX_RESPONSE_BYTES, ResponseError};
pub use retry::Backoff;
pub use shapes::{ApiShape, KeyChoice, Mode};

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
