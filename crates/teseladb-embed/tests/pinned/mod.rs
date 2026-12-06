//! The originals of the closed list that `scripts/fetch-pinned.sh scripts/embed-weights.sha256` brought to
//! `.tools/embed/`, read by the tests (the crate's own sources read no file, principle II): the default model's table
//! against the compatibility tool (026 T058), the static models of the list (T060) and its level-2 models (T304).

mod closed_list;
mod closed_list_graphs;
mod default_table;

use teseladb_embed::listed::{ListedModel, folder_in_list, hex};

/// The repository, from the crate's folder.
pub const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The pinned list of the originals.
pub const WEIGHTS_LIST: &str = "scripts/embed-weights.sha256";
/// Where `scripts/fetch-pinned.sh` leaves them, under the repository.
pub const WEIGHTS_DIR: &str = ".tools/embed";

/// The text of the pinned list.
#[must_use]
pub fn list() -> String {
    std::fs::read_to_string(format!("{REPOSITORY}/{WEIGHTS_LIST}")).expect("the pinned list")
}

/// The bytes of the pinned file at `path` under `.tools/embed/`.
#[must_use]
pub fn read(path: &str) -> Vec<u8> {
    let full = format!("{REPOSITORY}/{WEIGHTS_DIR}/{path}");
    std::fs::read(&full).unwrap_or_else(|e| {
        panic!("cannot open {full} ({e}); fetch it with scripts/fetch-pinned.sh {WEIGHTS_LIST}")
    })
}

/// A reader of the files of `row`'s folder under `.tools/embed/`.
pub fn reader(row: &ListedModel) -> impl FnMut(&str) -> Result<Vec<u8>, String> {
    let folder = folder_in_list(&list(), row).unwrap_or_else(|| {
        panic!("{}: its original {} is not in {WEIGHTS_LIST}", row.name, hex(&row.original_sha256))
    });
    move |path: &str| {
        let full = format!("{REPOSITORY}/{WEIGHTS_DIR}/{folder}/{path}");
        std::fs::read(&full).map_err(|e| {
            format!("{full}: {e}; fetch it with scripts/fetch-pinned.sh {WEIGHTS_LIST}")
        })
    }
}

/// `read`, with the last byte of `changed` flipped: another original.
pub fn with_flipped_byte<'r>(
    mut read: impl FnMut(&str) -> Result<Vec<u8>, String> + 'r,
    changed: &'r str,
) -> impl FnMut(&str) -> Result<Vec<u8>, String> + 'r {
    move |path: &str| {
        let mut bytes = read(path)?;
        if path == changed {
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
        }
        Ok(bytes)
    }
}
