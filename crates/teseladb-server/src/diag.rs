//! What a node keeps of the way it was started.

use std::path::PathBuf;

/// The command line of the process and where its data lives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessConfig {
    /// The command line.
    pub argv: Vec<String>,
    /// Its options as a document, with the names of the configuration file.
    pub parsed: Vec<u8>,
    /// The data directory.
    pub dbpath: Option<PathBuf>,
}
