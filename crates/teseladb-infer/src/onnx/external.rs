// Origin: 8023438e49879a13e24e1e4c39061212437bf54f199711e3b422934035edee0f
// Origin: c970ae2e686ea3026859e9288a89ce38fb9973403d47b70b70d076c2a86cc347
//! External data of a tensor (026 FR-090, FR-130), from the original's external data info.
//!
//! A tensor of the format may keep its elements in another file: its `external_data` entries name the file
//! (`location`), where its bytes start (`offset`, 0 by default) and how many they are (`length`, to the end of the file
//! by default); `checksum` may be written too, and the reader does not compute it (the importer hashes the model it
//! writes). The reader opens no file: the caller hands each file by its name through [`ExternalFiles`] and is the one
//! who refuses a link or a file that is not regular. The original takes a relative path inside the model's directory
//! and resolves it; here a location is a plain file name, and a name with a path separator, an absolute path, `.`,
//! `..` or a control character is refused before the caller is asked. The span is checked against the file before any
//! byte is read, and the bytes stay borrowed.

use std::fmt;

use super::OnnxError;

/// Why the caller does not hand a file of external data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalRefusal {
    /// There is no file of that name beside the model.
    Missing,
    /// The name is a link, a directory or another file that is not regular.
    NotARegularFile,
}

impl fmt::Display for ExternalRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExternalRefusal::Missing => f.write_str("no such file beside the model"),
            ExternalRefusal::NotARegularFile => f.write_str("not a regular file"),
        }
    }
}

/// The files of external data of a model, which the caller opens and hands by name.
pub trait ExternalFiles<'a> {
    /// The bytes of the file `name`, a plain file name already checked.
    ///
    /// # Errors
    ///
    /// [`ExternalRefusal`] when there is no such regular file.
    fn file(&self, name: &str) -> Result<&'a [u8], ExternalRefusal>;
}

/// No external files: a model whose tensors are all inside its file.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoExternalFiles;

impl<'a> ExternalFiles<'a> for NoExternalFiles {
    fn file(&self, _name: &str) -> Result<&'a [u8], ExternalRefusal> {
        Err(ExternalRefusal::Missing)
    }
}

/// Longest location, in bytes.
const MAX_LOCATION_LEN: usize = 255;

/// Checks that a location is a plain file name, and says why it is not.
///
/// # Errors
///
/// The reason: `"empty location"`, `"absolute path"`, `"path separator"`, `"directory"`, `"control character"` or
/// `"too long"`.
pub fn validate_location(location: &str) -> Result<(), &'static str> {
    let bytes = location.as_bytes();
    if location.is_empty() {
        return Err("empty location");
    }
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if location.starts_with('/') || location.starts_with('\\') || drive {
        return Err("absolute path");
    }
    if location.contains(['/', '\\']) {
        return Err("path separator");
    }
    if location == "." || location == ".." {
        return Err("directory");
    }
    if location.chars().any(char::is_control) {
        return Err("control character");
    }
    if location.len() > MAX_LOCATION_LEN {
        return Err("too long");
    }
    Ok(())
}

/// The external data of a tensor, as its entries give it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExternalInfo<'a> {
    pub(crate) location: &'a str,
    pub(crate) offset: u64,
    pub(crate) length: Option<u64>,
}

/// A decimal number of the entries: digits only, which fit in 64 bits.
fn parse_number(tensor: &str, key: &str, text: &str) -> Result<u64, OnnxError> {
    let fail = || OnnxError::ExternalEntry {
        tensor: tensor.to_string(),
        reason: format!("failed to parse value of '{key}'"),
    };
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(fail());
    }
    text.parse::<u64>().map_err(|_| fail())
}

impl<'a> ExternalInfo<'a> {
    /// The external data of a tensor from its entries, key and value.
    ///
    /// # Errors
    ///
    /// [`OnnxError::ExternalEntry`] for a key the format does not have, a number that does not parse or no location.
    pub(crate) fn from_entries(
        tensor: &str,
        entries: &[(&'a str, &'a str)],
    ) -> Result<ExternalInfo<'a>, OnnxError> {
        let mut info = ExternalInfo { location: "", offset: 0, length: None };
        for &(key, value) in entries {
            match key {
                "location" => info.location = value,
                "offset" if !value.is_empty() => info.offset = parse_number(tensor, key, value)?,
                "length" if !value.is_empty() => {
                    info.length = Some(parse_number(tensor, key, value)?)
                }
                "offset" | "length" | "checksum" => {}
                _ => {
                    return Err(OnnxError::ExternalEntry {
                        tensor: tensor.to_string(),
                        reason: format!("unknown key '{key}'"),
                    });
                }
            }
        }
        if info.location.is_empty() {
            return Err(OnnxError::ExternalEntry {
                tensor: tensor.to_string(),
                reason: "missing 'location'".into(),
            });
        }
        Ok(info)
    }

    /// The bytes of the tensor in its file, which the caller hands.
    ///
    /// # Errors
    ///
    /// [`OnnxError::ExternalLocation`], [`OnnxError::ExternalRefused`] and [`OnnxError::ExternalOutOfBounds`].
    pub(crate) fn resolve(
        &self,
        tensor: &str,
        files: &dyn ExternalFiles<'a>,
    ) -> Result<&'a [u8], OnnxError> {
        validate_location(self.location).map_err(|reason| OnnxError::ExternalLocation {
            tensor: tensor.to_string(),
            location: self.location.to_string(),
            reason,
        })?;
        let file = files.file(self.location).map_err(|refusal| OnnxError::ExternalRefused {
            tensor: tensor.to_string(),
            location: self.location.to_string(),
            refusal,
        })?;
        let out_of_bounds = || OnnxError::ExternalOutOfBounds {
            tensor: tensor.to_string(),
            location: self.location.to_string(),
            offset: self.offset,
            length: self.length.unwrap_or(0),
            file_len: file.len(),
        };
        // Both ends within the file, counted in the file's own sizes: a number that does not fit is past its end.
        let start = usize::try_from(self.offset)
            .ok()
            .filter(|&s| s <= file.len())
            .ok_or_else(out_of_bounds)?;
        let end = match self.length {
            Some(length) => usize::try_from(length)
                .ok()
                .and_then(|l| start.checked_add(l))
                .filter(|&e| e <= file.len())
                .ok_or_else(out_of_bounds)?,
            None => file.len(),
        };
        Ok(&file[start..end])
    }
}
