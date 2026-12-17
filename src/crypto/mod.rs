use std::fs;
use std::path::Path;

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rand::RngCore;
use tracing::{debug, warn};
use zeroize::Zeroizing;

use crate::domain::AuthMethod;
use crate::error::{GitDriveError, Result};

const KEYRING_SERVICE: &str = "gitdrive-desktop";
const KEYRING_ACCOUNT: &str = "vault-master-key-v1";
const CIPHERTEXT_VERSION: u8 = 1;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// Encrypts and decrypts user credentials at rest using AES-256-GCM.
#[derive(Clone)]
pub struct SecretVault {
    master_key: Zeroizing<[u8; KEY_LEN]>,
}

impl SecretVault {
    /// Creates a vault from an explicit 256-bit key (useful for deterministic tests).
    pub fn from_raw_key(key: [u8; KEY_LEN]) -> Self {
        Self {
            master_key: Zeroizing::new(key),
        }
    }

    /// Loads the 256-bit master key from the OS keyring, creating one if absent.
    /// Falls back to a restrictive user-only keyfile if the OS keyring is unavailable
    /// (for example in headless Linux sessions).
    pub fn load_or_create(fallback_dir: &Path) -> Result<Self> {
        match Self::load_or_create_from_keyring() {
            Ok(key) => {
                debug!("master encryption key loaded from OS keyring");
                Ok(Self::from_raw_key(*key))
            }
            Err(keyring_err) => {
                warn!(
                    reason = %keyring_err,
                    "OS keyring unavailable, falling back to local user-restricted keyfile"
                );
                let key = Self::load_or_create_keyfile(fallback_dir)?;
                Ok(Self::from_raw_key(*key))
            }
        }
    }

    fn load_or_create_from_keyring() -> std::result::Result<Zeroizing<[u8; KEY_LEN]>, String> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
            .map_err(|e| format!("keyring init: {e}"))?;

        match entry.get_password() {
            Ok(encoded) => decode_key(&encoded).map_err(|e| format!("decode keyring key: {e}")),
            Err(keyring::Error::NoEntry) => {
                let key = generate_random_key();
                let encoded = Zeroizing::new(BASE64.encode(*key));
                entry
                    .set_password(&encoded)
                    .map_err(|e| format!("keyring save: {e}"))?;
                Ok(key)
            }
            Err(err) => Err(format!("keyring read: {err}")),
        }
    }

    fn load_or_create_keyfile(fallback_dir: &Path) -> Result<Zeroizing<[u8; KEY_LEN]>> {
        fs::create_dir_all(fallback_dir)?;
        let key_path = fallback_dir.join("vault.key");

        if key_path.exists() {
            let encoded = Zeroizing::new(fs::read_to_string(&key_path)?);
            return decode_key(encoded.trim());
        }

        let key = generate_random_key();
        let encoded = Zeroizing::new(BASE64.encode(*key));
        fs::write(&key_path, encoded.as_bytes())?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&key_path, perms)?;
        }

        Ok(key)
    }

    /// Encrypts raw bytes with AES-256-GCM using a fresh 96-bit random nonce.
    /// Wire format (base64): `[version(1) || nonce(12) || ciphertext+tag]`.
    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String> {
        let key = Key::<Aes256Gcm>::from_slice(self.master_key.as_slice());
        let cipher = Aes256Gcm::new(key);
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);

        let ciphertext = cipher
            .encrypt(&nonce, plaintext)
            .map_err(|_| GitDriveError::Crypto("falló el cifrado AES-256-GCM".to_string()))?;

        let mut payload = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
        payload.push(CIPHERTEXT_VERSION);
        payload.extend_from_slice(nonce.as_slice());
        payload.extend_from_slice(&ciphertext);

        Ok(BASE64.encode(payload))
    }

    /// Decrypts a base64 AES-256-GCM payload and returns zeroizing plaintext bytes.
    pub fn decrypt(&self, encoded: &str) -> Result<Zeroizing<Vec<u8>>> {
        let payload = BASE64
            .decode(encoded.trim())
            .map_err(|_| GitDriveError::Crypto("formato cifrado corrupto".to_string()))?;

        if payload.len() < 1 + NONCE_LEN + 16 {
            return Err(GitDriveError::Crypto(
                "datos cifrados incompletos".to_string(),
            ));
        }

        if payload[0] != CIPHERTEXT_VERSION {
            return Err(GitDriveError::Crypto(
                "versión de cifrado no soportada".to_string(),
            ));
        }

        let nonce = Nonce::from_slice(&payload[1..1 + NONCE_LEN]);
        let ciphertext = &payload[1 + NONCE_LEN..];

        let key = Key::<Aes256Gcm>::from_slice(self.master_key.as_slice());
        let cipher = Aes256Gcm::new(key);

        let plaintext = cipher.decrypt(nonce, ciphertext).map_err(|_| {
            GitDriveError::Crypto(
                "no se pudo verificar la integridad o la clave de cifrado no coincide".to_string(),
            )
        })?;

        Ok(Zeroizing::new(plaintext))
    }

    /// Encrypts an `AuthMethod` into a base64 AES-256-GCM string.
    pub fn encrypt_auth(&self, auth: &AuthMethod) -> Result<String> {
        let serialized = Zeroizing::new(
            serde_json::to_string(auth)
                .map_err(|e| GitDriveError::Crypto(format!("serialización: {e}")))?,
        );
        self.encrypt(serialized.as_bytes())
    }

    /// Decrypts a base64 AES-256-GCM string back into an `AuthMethod`.
    pub fn decrypt_auth(&self, encoded: &str) -> Result<AuthMethod> {
        let bytes = self.decrypt(encoded)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| GitDriveError::Crypto(format!("deserialización: {e}")))
    }
}

fn generate_random_key() -> Zeroizing<[u8; KEY_LEN]> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    OsRng.fill_bytes(key.as_mut());
    key
}

fn decode_key(encoded: &str) -> Result<Zeroizing<[u8; KEY_LEN]>> {
    let raw = Zeroizing::new(
        BASE64
            .decode(encoded)
            .map_err(|_| GitDriveError::Crypto("clave maestra con formato inválido".to_string()))?,
    );
    if raw.len() != KEY_LEN {
        return Err(GitDriveError::Crypto(
            "longitud de clave maestra inválida".to_string(),
        ));
    }
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&raw);
    Ok(key)
}
