//! The model files `teseladb admin model` makes on the machine of whoever runs it, never on a node (026 FR-014,
//! FR-089, FR-090; `contracts/model-catalog.md`, «Carga», and `contracts/onnx-import.md`).
//!
//! - [`convert_listed`]: `model load <name> --from <dir>` converts the originals of a model of the closed list from a
//!   folder and checks that the SHA-256 of the result is the one of the list the binary carries ([`CLOSED_LIST`]).
//!   Nothing is downloaded.
//!
//! Every file is read with [`read_regular`]: a link, a folder or another file that is not regular is refused, and the
//! file opened is checked to be the one looked at, so a link put in its place between the two is refused too.

use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use teseladb_embed::import::{ImportOptions, Imported, StaticSources, import_static};
use teseladb_embed::weights::descriptor::Kind;
use teseladb_wire::commands::embedding_models::hex;

/// The table of a static model in its folder.
pub const MODEL_SAFETENSORS: &str = "model.safetensors";
/// The tokenizer of a model in its folder.
pub const TOKENIZER_JSON: &str = "tokenizer.json";
/// The configuration of a static model in its folder, when it has one.
pub const CONFIG_JSON: &str = "config.json";
/// Most bytes of a file read: the length of a model file (`contracts/model-catalog.md`, «Límites»).
const MAX_FILE: u64 = teseladb_embed::weights::format::MAX_FILE_LEN;

/// A row of the closed list with what its conversion needs: the options its originals do not give and the SHA-256 of
/// the model file the conversion has to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedRow {
    /// Name, with the prefix `teseladb/`.
    pub name: &'static str,
    /// Version.
    pub version: u32,
    /// Licence read on the model's card.
    pub license: &'static str,
    /// Maximum length in tokens.
    pub max_tokens: u32,
    /// Whether the output is normalized, when the originals have no `config.json` that says.
    pub normalize: bool,
    /// Prefix of a query.
    pub query_prefix: &'static str,
    /// Prefix of a document.
    pub document_prefix: &'static str,
    /// Matryoshka dimensions.
    pub matryoshka_dimensions: &'static [u32],
    /// SHA-256 of the model file.
    pub sha256: [u8; 32],
}

impl ListedRow {
    /// The options of its conversion.
    #[must_use]
    pub fn options(&self) -> ImportOptions {
        ImportOptions {
            version: self.version,
            max_tokens: self.max_tokens,
            normalize: self.normalize,
            query_prefix: self.query_prefix.to_owned(),
            document_prefix: self.document_prefix.to_owned(),
            matryoshka_dimensions: self.matryoshka_dimensions.to_vec(),
            ..ImportOptions::new(self.name, self.license, Kind::Embedding)
        }
    }
}

/// The rows of the closed list the binary converts from their originals. Its static models come with their SHA-256
/// from `tools/teseladb-embedgen` (026 T060, `builtin_list.rs`), which fixes them from the measures of T038 and T040.
pub const CLOSED_LIST: &[ListedRow] = &[];

/// The bytes of the regular file at `path`, not followed if it is a link.
///
/// # Errors
///
/// The path and why it is not read: missing, a link, a folder or another file that is not regular, changed between
/// the look and the opening, or longer than a model file.
pub fn read_regular(path: &Path) -> Result<Vec<u8>, String> {
    let fail = |why: &str| format!("{}: {why}", path.display());
    let seen = std::fs::symlink_metadata(path).map_err(|e| fail(&e.to_string()))?;
    if !seen.file_type().is_file() {
        return Err(fail("not a regular file"));
    }
    let file = std::fs::File::open(path).map_err(|e| fail(&e.to_string()))?;
    let opened = file.metadata().map_err(|e| fail(&e.to_string()))?;
    if (opened.dev(), opened.ino()) != (seen.dev(), seen.ino()) || !opened.is_file() {
        return Err(fail("not a regular file: it changed while it was opened"));
    }
    if opened.len() > MAX_FILE {
        return Err(fail(&format!("longer than {MAX_FILE} bytes")));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(opened.len()).unwrap_or(0));
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|e| fail(&e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(fail(&format!("longer than {MAX_FILE} bytes")));
    }
    Ok(bytes)
}

/// [`read_regular`], with `None` for a file that is not there.
fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => read_regular(path).map(Some),
    }
}

/// Imports the static model of the folder `dir`: its table, its tokenizer (`tokenizer`, or the folder's) and its
/// `config.json` when it has one.
///
/// # Errors
///
/// A file that is not read, or the importer's refusal.
pub fn import_static_dir(
    dir: &Path,
    tokenizer: Option<&Path>,
    options: &ImportOptions,
) -> Result<Imported, String> {
    let weights = read_regular(&dir.join(MODEL_SAFETENSORS))?;
    let tokenizer =
        read_regular(&tokenizer.map_or_else(|| dir.join(TOKENIZER_JSON), Path::to_path_buf))?;
    let config = read_optional(&dir.join(CONFIG_JSON))?;
    let sources =
        StaticSources { weights: &weights, config: config.as_deref(), tokenizer: &tokenizer };
    import_static(&sources, options)
        .map_err(|e| format!("the import of {} is refused: {e}", dir.display()))
}

/// Converts the originals of the model `name` of `rows` in the folder `dir`.
///
/// # Errors
///
/// A name that is not a row, an original that is not read or not converted, and a result whose SHA-256 is not the
/// row's.
pub fn convert_listed(name: &str, dir: &Path, rows: &[ListedRow]) -> Result<Imported, String> {
    let row = rows.iter().find(|r| r.name == name).ok_or_else(|| {
        format!("{name} is not a model of the closed list this binary converts from its originals")
    })?;
    let imported = import_static_dir(dir, None, &row.options())?;
    if imported.sha256 != row.sha256 {
        return Err(format!(
            "the originals of {} give a model file of SHA-256 {}, and the closed list gives {name} {}: they are not \
             the pinned originals",
            dir.display(),
            hex(&imported.sha256),
            hex(&row.sha256)
        ));
    }
    Ok(imported)
}
