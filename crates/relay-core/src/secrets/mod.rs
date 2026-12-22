pub mod redact;

use std::fmt;

use aes_gcm::aead::{Aead, Generate, KeyInit};
use aes_gcm::aes::cipher::consts::U12;
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use rand::RngCore;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const SEALED_VERSION: u8 = 0x01;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const KEYRING_SERVICE: &str = "relay-desktop";
const KEYRING_USER: &str = "master-key-v1";

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("cryptography failure")]
    Crypto,
    #[error("invalid sealed secret")]
    InvalidSealed,
    #[error("keyring error: {0}")]
    Keyring(String),
}

/// Abstraction over the platform credential store for the 32-byte master key.
pub trait SecretBox: Send + Sync {
    fn get_or_create_master_key(&self) -> Result<[u8; 32], SecretError>;
}

/// Production secret box backed by the OS credential store via keyring.
pub struct KeyringSecretBox {
    service: String,
    user: String,
}

impl KeyringSecretBox {
    pub fn new() -> Self {
        Self {
            service: KEYRING_SERVICE.to_string(),
            user: KEYRING_USER.to_string(),
        }
    }
}

impl Default for KeyringSecretBox {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretBox for KeyringSecretBox {
    fn get_or_create_master_key(&self) -> Result<[u8; 32], SecretError> {
        let entry = keyring::Entry::new(&self.service, &self.user)
            .map_err(|err| SecretError::Keyring(err.to_string()))?;
        match entry.get_password() {
            Ok(encoded) => decode_master_key(&encoded),
            Err(keyring::Error::NoEntry) => {
                let mut key = [0u8; 32];
                rand::rng().fill_bytes(&mut key);
                let encoded = STANDARD.encode(key);
                entry
                    .set_password(&encoded)
                    .map_err(|err| SecretError::Keyring(err.to_string()))?;
                Ok(key)
            }
            Err(err) => Err(SecretError::Keyring(err.to_string())),
        }
    }
}

/// In-memory secret box for tests and headless CI.
pub struct MemorySecretBox {
    key: [u8; 32],
}

impl MemorySecretBox {
    pub fn new() -> Self {
        let mut key = [0u8; 32];
        rand::rng().fill_bytes(&mut key);
        Self { key }
    }

    pub fn with_key(key: [u8; 32]) -> Self {
        Self { key }
    }
}

impl Default for MemorySecretBox {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemorySecretBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemorySecretBox([REDACTED])")
    }
}

impl SecretBox for MemorySecretBox {
    fn get_or_create_master_key(&self) -> Result<[u8; 32], SecretError> {
        Ok(self.key)
    }
}

fn decode_master_key(encoded: &str) -> Result<[u8; 32], SecretError> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|err| SecretError::Keyring(format!("invalid stored master key: {err}")))?;
    bytes
        .try_into()
        .map_err(|_| SecretError::Keyring("stored master key has wrong length".to_string()))
}

/// Lowercase hex SHA-256 digest of the input bytes.
pub fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    let digest = Sha256::digest(data.as_ref());
    hex::encode(digest)
}

/// Seal plaintext as: 0x01 || 12-byte random nonce || AES-256-GCM ciphertext+tag.
pub fn seal(master_key: &[u8; 32], plaintext: &[u8]) -> Result<Vec<u8>, SecretError> {
    let cipher = Aes256Gcm::new_from_slice(master_key).map_err(|_| SecretError::Crypto)?;
    let nonce = Nonce::<U12>::generate();
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|_| SecretError::Crypto)?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    out.push(SEALED_VERSION);
    out.extend_from_slice(nonce.as_slice());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Reverse seal. Returns an error if the version, length, or tag is invalid.
pub fn unseal(master_key: &[u8; 32], sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SecretError> {
    if sealed.len() < 1 + NONCE_LEN + TAG_LEN || sealed[0] != SEALED_VERSION {
        return Err(SecretError::InvalidSealed);
    }
    let nonce_bytes: [u8; NONCE_LEN] = sealed[1..1 + NONCE_LEN]
        .try_into()
        .map_err(|_| SecretError::InvalidSealed)?;
    let nonce = Nonce::<U12>::from(nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(master_key).map_err(|_| SecretError::Crypto)?;
    let plaintext = cipher
        .decrypt(&nonce, &sealed[1 + NONCE_LEN..])
        .map_err(|_| SecretError::InvalidSealed)?;
    Ok(Zeroizing::new(plaintext))
}
