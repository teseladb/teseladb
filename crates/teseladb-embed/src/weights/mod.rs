//! The model file the node maps into memory, and the reading of safetensors weights.
//!
//! - [`format`], the sizes, types and shapes the reader and the writer share.
//! - [`descriptor`], the fields of the model in the file.
//! - [`model_file`], the reader, over borrowed bytes and without copying a weight.
//! - [`model_writer`], the writer, which gives the same bytes for the same input.
//! - [`safetensors`], the reader of the published weights, for the conversion and the importer.

pub mod descriptor;
pub mod format;
pub mod model_file;
pub mod model_writer;
pub mod safetensors;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests;
