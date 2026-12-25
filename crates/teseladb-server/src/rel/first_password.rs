//! The password a secure first node makes for the first role when it has none: its credentials file was lost before the
//! databases were made, and a cluster made without a password would let nobody in.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use teseladb_rel_core::{SqlError, SqlResult, states};
use teseladb_x509::pem::base64_encode;

use crate::cli::Password;
use crate::log::{Level, Pending, defer_at, json_string};
use crate::pki::{FIRST_ROLE, ROOT_CREDENTIALS, root_password};

/// The random bytes of a password, as the first start of a node has them.
const BYTES: usize = 24;
/// Only the owner of the node reads it.
const MODE: u32 = 0o600;
/// What the file is called until it is whole.
const UNFINISHED: &str = "root-credentials.txt.new";

/// The password of the credentials file of `dir`; without the file, a new one, which is on disk before it is given.
///
/// # Errors
///
/// The file cannot be read or written.
pub(super) fn kept_or_new(dir: &Path) -> SqlResult<Password> {
    let failed = |e: &dyn std::fmt::Display| {
        let path = dir.join(ROOT_CREDENTIALS);
        let message = format!("the first password is not in {}: {e}", path.display());
        SqlError::new(states::IO_ERROR, message)
    };
    if let Some(password) = root_password(dir).map_err(|e| failed(&e))? {
        return Ok(password);
    }
    let text = base64_encode(&super::random::<BYTES>()).replace('+', "-").replace('/', "_");
    write(dir, &text).map_err(|e| failed(&e))?;
    let mut attr = String::from("{\"path\":");
    json_string(&mut attr, &dir.join(ROOT_CREDENTIALS).display().to_string());
    attr.push('}');
    let msg = "The credentials file was missing: the first role gets a new password".to_owned();
    defer_at(Level::Warn, Pending { id: 0, msg, attr });
    Ok(Password(text))
}

/// Writes the credentials file. It has its name only once it is whole.
fn write(dir: &Path, password: &str) -> std::io::Result<()> {
    let unfinished = dir.join(UNFINISHED);
    match std::fs::remove_file(&unfinished) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(MODE).open(&unfinished)?;
    file.write_all(format!("user={FIRST_ROLE}\npassword={password}\n").as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&unfinished, dir.join(ROOT_CREDENTIALS))?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt as _;
    use std::path::PathBuf;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rel-first-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_new_password_is_kept_for_the_next_time() {
        let dir = folder("new");
        std::fs::write(dir.join(UNFINISHED), "user=").unwrap();
        let first = kept_or_new(&dir).unwrap();
        assert_eq!(std::fs::metadata(dir.join(ROOT_CREDENTIALS)).unwrap().mode() & 0o777, MODE);
        assert!(!dir.join(UNFINISHED).exists());
        assert!(kept_or_new(&dir).unwrap() == first);
        std::fs::remove_file(dir.join(ROOT_CREDENTIALS)).unwrap();
        assert!(kept_or_new(&dir).unwrap() != first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_password_that_cannot_be_written_is_not_given() {
        let dir = folder("unwritable");
        std::fs::create_dir(dir.join(UNFINISHED)).unwrap();
        let error = kept_or_new(&dir).err().unwrap();
        assert_eq!(error.code, states::IO_ERROR);
        assert!(!dir.join(ROOT_CREDENTIALS).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
