//! The model file the node maps into memory, and the reading of safetensors weights.
//!
//! - [`format`], the sizes, types and shapes the reader and the writer share.
//! - [`descriptor`], the fields of the model in the file.
//! - [`model_file`], the reader, over borrowed bytes and without copying a weight.
//! - [`safetensors`], the reader of the published weights, for the conversion and the importer.

pub mod descriptor;
pub mod format;
pub mod model_file;
pub mod safetensors;

#[cfg(test)]
mod tests;
