//! What can go wrong. Translated from the errors of contrib/pgcrypto/px.c of the reference (see NOTICE).

use teseladb_rel_core::{SqlError, states};

/// An error of the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Px {
    /// An error that has no message of its own.
    Unknown,
    NoHash,
    NoCipher,
    BadOption,
    BadFormat,
    KeyTooBig,
    CipherInit,
    Bug,
    Argument,
    UnknownSalt,
    BadRounds,
    DecryptFailed,
    EncryptFailed,
    CorruptData,
    CorruptArmor,
    UnsupportedCompression,
    UnsupportedCipher,
    UnsupportedHash,
    NotText,
    UnexpectedPacket,
    Math,
    SessionKeyTooBig,
    UnknownPublicAlgorithm,
    WrongKey,
    MultipleKeys,
    ExpectPublicKey,
    ExpectSecretKey,
    NotVersion4,
    CorruptKey,
    NoUsableKey,
    NeedPassword,
    BadS2kMode,
    MultipleSubkeys,
    /// The library of digests of the reference finds some that it then cannot use from here.
    NoSize,
}

/// The result of a step.
pub(super) type PxResult<T> = Result<T, Px>;

impl Px {
    pub(super) fn message(self) -> &'static str {
        match self {
            Px::Unknown => "Bad error code",
            Px::NoHash => "No such hash algorithm",
            Px::NoCipher => "No such cipher algorithm",
            Px::BadOption => "Unknown option",
            Px::BadFormat => "Badly formatted type",
            Px::KeyTooBig => "Key was too big",
            Px::CipherInit => "Cipher cannot be initialized",
            Px::Bug => "pgcrypto bug",
            Px::Argument => "Illegal argument to function",
            Px::UnknownSalt => "Unknown salt algorithm",
            Px::BadRounds => "Incorrect number of rounds",
            Px::DecryptFailed => "Decryption failed",
            Px::EncryptFailed => "Encryption failed",
            Px::CorruptData => "Wrong key or corrupt data",
            Px::CorruptArmor => "Corrupt ascii-armor",
            Px::UnsupportedCompression => "Unsupported compression algorithm",
            Px::UnsupportedCipher => "Unsupported cipher algorithm",
            Px::UnsupportedHash => "Unsupported digest algorithm",
            Px::NotText => "Not text data",
            Px::UnexpectedPacket => "Unexpected packet in key data",
            Px::Math => "Math operation failed",
            Px::SessionKeyTooBig => "Session key too big",
            Px::UnknownPublicAlgorithm => "Unknown public-key encryption algorithm",
            Px::WrongKey => "Wrong key",
            Px::MultipleKeys => "Several keys given - pgcrypto does not handle keyring",
            Px::ExpectPublicKey => "Refusing to encrypt with secret key",
            Px::ExpectSecretKey => "Cannot decrypt with public key",
            Px::NotVersion4 => "Only V4 key packets are supported",
            Px::CorruptKey => "Corrupt key packet",
            Px::NoUsableKey => "No encryption key found",
            Px::NeedPassword => "Need password for secret key",
            Px::BadS2kMode => "Bad S2K mode",
            Px::MultipleSubkeys => "Several subkeys not supported",
            Px::NoSize => "EVP_MD_CTX_size() failed",
        }
    }

    /// The error of the functions that show it as it is.
    pub(super) fn thrown(self) -> SqlError {
        SqlError::new(states::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION, self.message())
    }
}
