//! Encryption at rest of a node (013 FR-015, D-030): `--enableEncryption` seals the log, the
//! snapshots, the SST files and their manifests with data keys wrapped by a master key. The master
//! key is the one in `--encryptionKeyFile` (32 bytes in Base64, readable only by its owner, as
//! the reference server's keyfile) or, without it, one derived with HKDF-SHA-256 from the cluster's
//! master key of the PKI, the same on every node, so that files copied between nodes open
//! everywhere. `--encryptionCipherMode` chooses AES256-CBC (the default) or AES256-GCM for new
//! files; a file keeps the mode it was written with.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;

use teseladb_crypto::at_rest::{CipherMode, Encryption, KeyRing};
use teseladb_crypto::{Sha256, hkdf};
use teseladb_x509::pem::base64_decode;

/// Bytes of the master key.
pub const KEY_LEN: usize = 32;
/// What the at-rest master key is derived for from the cluster's master key.
const DERIVE_INFO: &[u8] = b"teseladb encryption at rest v1";
/// Permission bits a key file may have besides its owner's.
const GROUP_OTHER: u32 = 0o077;

/// The options of encryption at rest.
#[derive(Clone, PartialEq, Eq)]
pub struct AtRestOpts {
    /// `--enableEncryption`.
    pub enable: bool,
    /// `--encryptionKeyFile`.
    pub key_file: Option<PathBuf>,
    /// `--encryptionCipherMode`.
    pub mode: CipherMode,
    /// The KMIP server of the master key (013 FR-028).
    pub kmip: Option<crate::kmip::KmipOpts>,
}

impl Default for AtRestOpts {
    fn default() -> AtRestOpts {
        AtRestOpts { enable: false, key_file: None, mode: CipherMode::Cbc, kmip: None }
    }
}

impl std::fmt::Debug for AtRestOpts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AtRestOpts")
            .field("enable", &self.enable)
            .field("key_file", &self.key_file)
            .field("mode", &self.mode)
            .field("kmip", &self.kmip)
            .finish()
    }
}

/// The domain of the at-rest labels: the one the files written before the move to `teseladb-crypto`
/// carry, so that they still open.
pub const AT_REST_DOMAIN: &str = "teseladb";

/// The ring of master key `key` making keys of `mode`, seeded from the operating system.
pub fn ring(key: &[u8; KEY_LEN], mode: CipherMode) -> Encryption {
    Encryption(Arc::new(KeyRing::new(key, mode, teseladb_sys::fill_random, AT_REST_DOMAIN)))
}

/// The object `plain` of the cold tier sealed with the node's ring under its name `name` (025
/// FR-066, `teseladb_parquet::crypt`): chunks of 1 MiB, each authenticated with its number, so a
/// changed, moved, dropped or cut chunk, or an object stored under another name, does not open.
///
/// # Errors
///
/// The ring cannot make a data key.
pub fn seal_object(ring: &Encryption, name: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
    seal_object_keyed(ring, 0, name, plain)
}

/// [`seal_object`] with the ring of the cluster's archive key `key_id`, which the object's
/// header names (`crate::archive_keys`).
///
/// # Errors
///
/// The ring cannot make a data key.
pub fn seal_object_keyed(
    ring: &Encryption,
    key_id: u16,
    name: &str,
    plain: &[u8],
) -> Result<Vec<u8>, String> {
    let err = |e: teseladb_parquet::format::errors::ParquetError| e.to_string();
    let mut sealer =
        teseladb_parquet::crypt::Sealer::keyed(&ring.0, key_id, name.as_bytes()).map_err(err)?;
    let mut out = sealer.push(plain).map_err(err)?;
    out.extend(sealer.finish().map_err(err)?);
    Ok(out)
}

/// Why an archived object did not open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenError {
    /// It names an archive key this node has not taken (yet): a later read may open it.
    NoKey(u16),
    /// It does not open with its key, or it was changed.
    Damaged(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::NoKey(id) => write!(f, "this node has not taken archive key {id}"),
            OpenError::Damaged(why) => f.write_str(why),
        }
    }
}

/// The plain bytes of the archived object `stored` under `name`: itself when it is not sealed
/// (a Parquet file), else opened with the ring of the archive key its header names, or with the
/// node's own ring `own` for an object sealed before the cluster had keys (id 0).
///
/// # Errors
///
/// [`OpenError`].
pub fn open_archived(
    keys: &crate::archive_keys::KeyCell,
    own: Option<&Encryption>,
    name: &str,
    stored: &[u8],
) -> Result<Vec<u8>, OpenError> {
    let header = stored.get(..teseladb_parquet::crypt::HEADER_LEN).unwrap_or(&[]);
    let Ok(id) = teseladb_parquet::crypt::key_id(header) else {
        return Ok(stored.to_vec());
    };
    let ring = match id {
        0 => own.cloned(),
        id => keys.ring(id),
    };
    let ring = ring.ok_or(OpenError::NoKey(id))?;
    open_object(&ring, name, stored).map_err(OpenError::Damaged)
}

/// The plain bytes of the sealed object `sealed` stored under `name`, whole.
///
/// # Errors
///
/// It was not sealed by this cluster's ring under that name, or it was changed.
pub fn open_object(ring: &Encryption, name: &str, sealed: &[u8]) -> Result<Vec<u8>, String> {
    use teseladb_parquet::crypt::{Opened, edges};

    let err = |e: teseladb_parquet::format::errors::ParquetError| e.to_string();
    let len = sealed.len() as u64;
    let (head, tail) = edges(len).map_err(err)?;
    let part = |r: std::ops::Range<u64>| {
        sealed.get(
            usize::try_from(r.start).unwrap_or(usize::MAX)
                ..usize::try_from(r.end).unwrap_or(usize::MAX),
        )
    };
    let (Some(h), Some(t)) = (part(head), part(tail)) else {
        return Err("a sealed object shorter than its header and tail".to_owned());
    };
    let opened = Opened::new(&ring.0, name.as_bytes(), len, h, t).map_err(err)?;
    let all = 0..opened.plain_len();
    let range = opened.encrypted_range(all.clone());
    let bytes = part(range.clone()).ok_or("a sealed object shorter than its chunks")?;
    Ok(opened.read(all, range.start, bytes).map_err(err)?.to_vec())
}

/// The at-rest master key derived from the cluster's master key.
fn derived(cluster: &[u8; KEY_LEN]) -> [u8; KEY_LEN] {
    let prk = hkdf::extract::<Sha256>(b"", cluster);
    let mut out = [0u8; KEY_LEN];
    // 32 bytes of SHA-256 output are always available.
    let _ = hkdf::expand::<Sha256>(prk.as_ref(), DERIVE_INFO, &mut out);
    out
}

fn read_key_file(path: &std::path::Path) -> Result<[u8; KEY_LEN], String> {
    let name = path.display();
    let meta = std::fs::metadata(path).map_err(|e| format!("--encryptionKeyFile {name}: {e}"))?;
    if meta.permissions().mode() & GROUP_OTHER != 0 {
        return Err(format!("--encryptionKeyFile {name}: permissions are too open (use 0600)"));
    }
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("--encryptionKeyFile {name}: {e}"))?;
    let mut bytes = base64_decode(text.trim().as_bytes())
        .map_err(|_| format!("--encryptionKeyFile {name}: not Base64"))?;
    let key: Result<[u8; KEY_LEN], _> = bytes.as_slice().try_into();
    bytes.fill(0);
    key.map_err(|_| format!("--encryptionKeyFile {name}: the key must have 32 bytes"))
}

/// The encryption of a node with options `o`, the key `kmip` got from the KMIP server and, on a
/// node with a PKI, the cluster's master key `cluster`; `None` when encryption is off.
pub fn from_opts(
    o: &AtRestOpts,
    kmip: Option<&[u8; KEY_LEN]>,
    cluster: Option<&[u8; KEY_LEN]>,
) -> Result<Option<Encryption>, String> {
    if !o.enable {
        return Ok(None);
    }
    let mut key = match (&o.key_file, kmip, cluster) {
        (Some(path), _, _) => read_key_file(path)?,
        (None, Some(k), _) => *k,
        (None, None, Some(c)) => derived(c),
        (None, None, None) => {
            return Err("--enableEncryption without a PKI (--insecure) needs --encryptionKeyFile"
                .to_owned());
        }
    };
    let r = ring(&key, o.mode);
    key.fill(0);
    Ok(Some(r))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn an_archive_object_opens_only_under_its_name_and_unchanged() {
        for mode in [CipherMode::Cbc, CipherMode::Gcm] {
            let r = ring(&[7; KEY_LEN], mode);
            let plain: Vec<u8> = (0..(3 << 20) + 17).map(|i| (i % 251) as u8).collect();
            let sealed = seal_object(&r, "c/7/3-1.0-0.parquet", &plain).unwrap();
            assert_ne!(&sealed[..plain.len().min(64)], &plain[..64], "sealed, not plain");
            assert_eq!(open_object(&r, "c/7/3-1.0-0.parquet", &sealed).unwrap(), plain);
            assert!(open_object(&r, "c/7/3-1.0-1.parquet", &sealed).is_err(), "another name");
            let mut changed = sealed.clone();
            changed[(1 << 20) + 100] ^= 1;
            assert!(open_object(&r, "c/7/3-1.0-0.parquet", &changed).is_err(), "a changed byte");
            let cut = &sealed[..sealed.len() - 1];
            assert!(open_object(&r, "c/7/3-1.0-0.parquet", cut).is_err(), "a cut object");
            let other = ring(&[8; KEY_LEN], mode);
            assert!(open_object(&other, "c/7/3-1.0-0.parquet", &sealed).is_err(), "another key");
        }
    }

    #[test]
    fn an_empty_archive_object_seals_and_opens() {
        let r = ring(&[1; KEY_LEN], CipherMode::Gcm);
        let sealed = seal_object(&r, "x", &[]).unwrap();
        assert!(open_object(&r, "x", &sealed).unwrap().is_empty());
    }
}
