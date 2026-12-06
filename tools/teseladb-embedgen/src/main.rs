//! `teseladb-embedgen [--check]`: writes or checks `crates/teseladb-embed/src/builtin_list.rs` and
//! `crates/teseladb-embed-default/data/default.tmodel` from the originals `scripts/fetch-pinned.sh` brought to
//! `.tools/embed/` (026 T060, FR-002, FR-013, FR-014).
#![forbid(unsafe_code)]

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    match teseladb_embedgen::run(&args, root) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("teseladb-embedgen: {message}");
            ExitCode::FAILURE
        }
    }
}
