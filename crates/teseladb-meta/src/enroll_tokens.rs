//! The enrollment tokens of the cluster in Group 0 (013 FR-005, contract `pki-and-enrollment.md`):
//! one use each, with an expiry. Group 0 keeps the SHA-256 of a token's secret, never the secret,
//! and judges the expiry against its own cluster time when it applies the use, so every replica
//! decides the same. Kinds 46 (`CreateEnrollToken`), 47 (`ConsumeEnrollToken`) and 62 (`EnrollNode`),
//! which keeps the key of the node that used it: an enrollment cut halfway is asked again with it.

use std::collections::BTreeMap;

use teseladb_types::{DecodeError, Decoder, Encoder};

/// Bytes of a token's id.
pub const TOKEN_ID_LEN: usize = 16;
/// Bytes of the SHA-256 of a token's secret.
pub const SECRET_HASH_LEN: usize = 32;
/// Bytes of the SHA-256 of a node's public key.
pub const KEY_HASH_LEN: usize = 32;
/// How long a used or expired token is kept, so that a late retry still learns why it failed:
/// one day.
pub const KEEP_MS: u64 = 24 * 3600 * 1000;

/// A token as Group 0 keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollToken {
    /// Its id.
    pub id: [u8; TOKEN_ID_LEN],
    /// SHA-256 of its secret.
    pub secret_hash: [u8; SECRET_HASH_LEN],
    /// It is valid before this cluster time (milliseconds).
    pub expires_ms: u64,
    /// Whether a node used it.
    pub used: bool,
}

/// Why a use was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenError {
    /// No such token, or not its secret (the two are not told apart).
    Unknown,
    /// Already used.
    Used,
    /// Past its expiry.
    Expired,
}

/// The tokens.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnrollTokens {
    /// By id.
    pub tokens: BTreeMap<[u8; TOKEN_ID_LEN], EnrollToken>,
    /// SHA-256 of the public key of the node that used each token, those used by kind 62.
    pub keys: BTreeMap<[u8; TOKEN_ID_LEN], [u8; KEY_HASH_LEN]>,
}

/// Equality that takes the same time whatever the bytes.
fn same(a: &[u8; SECRET_HASH_LEN], b: &[u8; SECRET_HASH_LEN]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl EnrollTokens {
    /// Adds `token` at cluster time `now_ms`, dropping the tokens expired more than a day ago;
    /// `false` when its id is taken.
    pub fn create(&mut self, token: &EnrollToken, now_ms: u64) -> bool {
        self.tokens.retain(|_, t| t.expires_ms.saturating_add(KEEP_MS) > now_ms);
        self.keys.retain(|id, _| self.tokens.contains_key(id));
        if self.tokens.contains_key(&token.id) {
            return false;
        }
        self.tokens.insert(token.id, token.clone());
        true
    }

    /// Uses token `id` with the hash of the secret a node gave, at cluster time `now_ms`.
    pub fn consume(
        &mut self,
        id: &[u8; TOKEN_ID_LEN],
        secret_hash: &[u8; SECRET_HASH_LEN],
        now_ms: u64,
    ) -> Result<(), TokenError> {
        let t = self.tokens.get_mut(id).ok_or(TokenError::Unknown)?;
        if !same(&t.secret_hash, secret_hash) {
            return Err(TokenError::Unknown);
        }
        if t.used {
            return Err(TokenError::Used);
        }
        if now_ms >= t.expires_ms {
            return Err(TokenError::Expired);
        }
        t.used = true;
        Ok(())
    }

    /// Uses token `id` for the node whose public key has the hash `key_hash`, or answers again to
    /// the node that used it, which may have lost the answer. The rest is as in
    /// [`EnrollTokens::consume`].
    pub fn enroll(
        &mut self,
        id: &[u8; TOKEN_ID_LEN],
        secret_hash: &[u8; SECRET_HASH_LEN],
        key_hash: &[u8; KEY_HASH_LEN],
        now_ms: u64,
    ) -> Result<(), TokenError> {
        match self.consume(id, secret_hash, now_ms) {
            Ok(()) => {
                self.keys.insert(*id, *key_hash);
                Ok(())
            }
            Err(TokenError::Used) if self.keys.get(id) == Some(key_hash) => {
                match self.tokens.get(id) {
                    Some(t) if now_ms < t.expires_ms => Ok(()),
                    _ => Err(TokenError::Expired),
                }
            }
            refused => refused,
        }
    }

    /// Writes the keys of the used tokens into Group 0's snapshot.
    pub fn encode_keys(&self, e: &mut Encoder) {
        e.var(self.keys.len() as u64);
        for (id, key) in &self.keys {
            e.raw(id).raw(key);
        }
    }

    /// Reads what [`EnrollTokens::encode_keys`] wrote.
    pub fn decode_keys(&mut self, d: &mut Decoder<'_>) -> Result<(), DecodeError> {
        for _ in 0..d.var()? {
            let id = array(d)?;
            self.keys.insert(id, array(d)?);
        }
        Ok(())
    }

    /// Writes the tokens into Group 0's snapshot.
    pub fn encode(&self, e: &mut Encoder) {
        e.var(self.tokens.len() as u64);
        for t in self.tokens.values() {
            encode_token(t, e);
        }
    }

    /// Reads what [`EnrollTokens::encode`] wrote.
    pub fn decode(d: &mut Decoder<'_>) -> Result<EnrollTokens, DecodeError> {
        let mut out = EnrollTokens::default();
        for _ in 0..d.var()? {
            let t = decode_token(d)?;
            out.tokens.insert(t.id, t);
        }
        Ok(out)
    }
}

/// Writes a token.
pub fn encode_token(t: &EnrollToken, e: &mut Encoder) {
    e.raw(&t.id).raw(&t.secret_hash).u64(t.expires_ms).bool(t.used);
}

fn array<const N: usize>(d: &mut Decoder<'_>) -> Result<[u8; N], DecodeError> {
    let mut a = [0u8; N];
    a.copy_from_slice(d.raw(N)?);
    Ok(a)
}

/// Reads what [`encode_token`] wrote.
pub fn decode_token(d: &mut Decoder<'_>) -> Result<EnrollToken, DecodeError> {
    Ok(EnrollToken { id: array(d)?, secret_hash: array(d)?, expires_ms: d.u64()?, used: d.bool()? })
}

/// Reads a token id and a secret hash (the payload of a use).
pub fn decode_use(
    d: &mut Decoder<'_>,
) -> Result<([u8; TOKEN_ID_LEN], [u8; SECRET_HASH_LEN]), DecodeError> {
    Ok((array(d)?, array(d)?))
}

/// Reads the hash of a node's public key (the end of the payload of kind 62).
pub fn decode_key(d: &mut Decoder<'_>) -> Result<[u8; KEY_HASH_LEN], DecodeError> {
    array(d)
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    fn token(id: u8, expires_ms: u64) -> EnrollToken {
        EnrollToken { id: [id; 16], secret_hash: [id; 32], expires_ms, used: false }
    }

    #[test]
    fn a_token_is_used_once_before_its_expiry() {
        let mut t = EnrollTokens::default();
        assert!(t.create(&token(1, 100), 0));
        assert!(!t.create(&token(1, 200), 0));
        assert_eq!(t.consume(&[1; 16], &[2; 32], 10), Err(TokenError::Unknown));
        assert_eq!(t.consume(&[9; 16], &[1; 32], 10), Err(TokenError::Unknown));
        assert_eq!(t.consume(&[1; 16], &[1; 32], 100), Err(TokenError::Expired));
        assert_eq!(t.consume(&[1; 16], &[1; 32], 99), Ok(()));
        assert_eq!(t.consume(&[1; 16], &[1; 32], 99), Err(TokenError::Used));
        // A day after its expiry the next creation forgets it.
        assert!(t.create(&token(2, 100), 100 + KEEP_MS - 1));
        assert_eq!(t.tokens.len(), 2);
        assert!(t.create(&token(3, u64::MAX), 100 + KEEP_MS));
        assert_eq!(t.tokens.len(), 1);
        let mut e = Encoder::new();
        t.encode(&mut e);
        let bytes = e.finish();
        assert_eq!(EnrollTokens::decode(&mut Decoder::new(&bytes)), Ok(t));
        assert!(EnrollTokens::decode(&mut Decoder::new(&bytes[..10])).is_err());
    }

    #[test]
    fn a_used_token_serves_the_same_key_until_it_expires() {
        let mut t = EnrollTokens::default();
        assert!(t.create(&token(1, 100), 0));
        assert_eq!(t.enroll(&[1; 16], &[2; 32], &[7; 32], 10), Err(TokenError::Unknown));
        assert_eq!(t.enroll(&[1; 16], &[1; 32], &[7; 32], 10), Ok(()));
        assert_eq!(t.enroll(&[1; 16], &[1; 32], &[7; 32], 99), Ok(()));
        // Neither another key nor whoever lacks the secret.
        assert_eq!(t.enroll(&[1; 16], &[1; 32], &[8; 32], 20), Err(TokenError::Used));
        assert_eq!(t.enroll(&[1; 16], &[2; 32], &[7; 32], 20), Err(TokenError::Unknown));
        assert_eq!(t.enroll(&[1; 16], &[1; 32], &[7; 32], 100), Err(TokenError::Expired));
        // One that a node of an earlier version used has no key: it serves nobody else.
        assert!(t.create(&token(2, 100), 0));
        assert_eq!(t.consume(&[2; 16], &[2; 32], 10), Ok(()));
        assert_eq!(t.enroll(&[2; 16], &[2; 32], &[7; 32], 10), Err(TokenError::Used));
        let mut e = Encoder::new();
        t.encode_keys(&mut e);
        let bytes = e.finish();
        let mut back = EnrollTokens { tokens: t.tokens.clone(), ..EnrollTokens::default() };
        back.decode_keys(&mut Decoder::new(&bytes)).unwrap();
        assert_eq!(back, t);
        assert!(back.decode_keys(&mut Decoder::new(&bytes[..10])).is_err());
        // The key goes with its token.
        assert!(t.create(&token(3, u64::MAX), 100 + KEEP_MS));
        assert!(t.keys.is_empty());
    }
}
