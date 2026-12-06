//! The originals of the closed list that `scripts/fetch-pinned.sh scripts/embed-weights.sha256` brought to
//! `.tools/embed/`, read by the tests (the crate's own sources read no file, principle II): the default model's table
//! against the compatibility tool (026 T058), the static models of the list (T060) and its level-2 models (T304).

mod closed_list;
mod closed_list_graphs;
mod default_table;

use teseladb_embed::listed::{
    ListedModel, ListedSource, folder_in_list, hex, sparse_originals_in_list,
};

/// The repository, from the crate's folder.
pub const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The pinned list of the originals.
pub const WEIGHTS_LIST: &str = "scripts/embed-weights.sha256";
/// Where `scripts/fetch-pinned.sh` leaves them, under the repository.
pub const WEIGHTS_DIR: &str = ".tools/embed";
/// The pinned list of the exported graphs of the sparse models.
pub const EXPORTED_LIST: &str = "scripts/embed-exported.sha256";
/// Where `scripts/fetch-pinned.sh` leaves them, under the repository.
pub const EXPORTED_DIR: &str = ".tools/embed-exported";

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

/// A reader of the files of `row`'s folder under `.tools/embed/`; the exported graph of a sparse row comes from its
/// folder under `.tools/embed-exported/`.
pub fn reader(row: &ListedModel) -> impl FnMut(&str) -> Result<Vec<u8>, String> {
    let missing = |list: &str| -> String {
        panic!("{}: its original {} is not in {list}", row.name, hex(&row.original_sha256))
    };
    let (folder, exported) = match row.source {
        ListedSource::Sparse { graph, .. } => {
            let exported_list = std::fs::read_to_string(format!("{REPOSITORY}/{EXPORTED_LIST}"))
                .expect("the pinned list of the exported graphs");
            let graph_folder =
                folder_in_list(&exported_list, row).unwrap_or_else(|| missing(EXPORTED_LIST));
            let folder =
                sparse_originals_in_list(&list(), row).unwrap_or_else(|| missing(WEIGHTS_LIST));
            (folder, Some((graph, format!("{EXPORTED_DIR}/{graph_folder}/{graph}"))))
        }
        ListedSource::Static { .. } | ListedSource::Onnx { .. } => {
            (folder_in_list(&list(), row).unwrap_or_else(|| missing(WEIGHTS_LIST)), None)
        }
    };
    move |path: &str| {
        let full = match &exported {
            Some((graph, at)) if path == *graph => format!("{REPOSITORY}/{at}"),
            _ => format!("{REPOSITORY}/{WEIGHTS_DIR}/{folder}/{path}"),
        };
        std::fs::read(&full).map_err(|e| {
            format!("{full}: {e}; fetch it with scripts/fetch-pinned.sh {WEIGHTS_LIST} and {EXPORTED_LIST}")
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
