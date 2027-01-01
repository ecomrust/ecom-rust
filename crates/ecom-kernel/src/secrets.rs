//! AES-256-GCM-SIV secret storage bound to the row and column that own the bytes.

use aes_gcm_siv::aead::{Aead, KeyInit, Payload};
use aes_gcm_siv::{Aes256GcmSiv, Nonce};
use rand::RngCore;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretError;

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("secret_error")
    }
}

impl std::error::Error for SecretError {}

/// Seals and opens bytes. The first key encrypts; later keys only decrypt.
#[derive(Clone)]
pub struct SecretBox {
    keys: Vec<[u8; 32]>,
}

impl SecretBox {
    pub fn new(keys: Vec<[u8; 32]>) -> Result<Self, SecretError> {
        if keys.is_empty() {
            return Err(SecretError);
        }
        Ok(Self { keys })
    }

    pub fn seal(
        &self,
        store_id: Uuid,
        table: &str,
        column: &str,
        row_id: Uuid,
        plain: &[u8],
    ) -> Result<Vec<u8>, SecretError> {
        let key = self.keys.first().ok_or(SecretError)?;
        let cipher = Aes256GcmSiv::new_from_slice(key).map_err(|_| SecretError)?;
        let mut nonce = [0u8; 12];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let aad = aad(store_id, table, column, row_id);
        let sealed = cipher
            .encrypt(
                &Nonce::try_from(&nonce[..]).map_err(|_| SecretError)?,
                Payload {
                    msg: plain,
                    aad: &aad,
                },
            )
            .map_err(|_| SecretError)?;
        let mut out = nonce.to_vec();
        out.extend(sealed);
        Ok(out)
    }

    pub fn open(
        &self,
        store_id: Uuid,
        table: &str,
        column: &str,
        row_id: Uuid,
        blob: &[u8],
    ) -> Result<Vec<u8>, SecretError> {
        if blob.len() < 12 {
            return Err(SecretError);
        }
        let nonce = Nonce::try_from(&blob[..12]).map_err(|_| SecretError)?;
        let aad = aad(store_id, table, column, row_id);
        self.keys
            .iter()
            .find_map(|key| {
                Aes256GcmSiv::new_from_slice(key)
                    .ok()?
                    .decrypt(
                        &nonce,
                        Payload {
                            msg: &blob[12..],
                            aad: &aad,
                        },
                    )
                    .ok()
            })
            .ok_or(SecretError)
    }
}

fn aad(store_id: Uuid, table: &str, column: &str, row_id: Uuid) -> Vec<u8> {
    format!("{store_id}:{table}:{column}:{row_id}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn box_with_key() -> SecretBox {
        SecretBox::new(vec![[7u8; 32]]).expect("key")
    }

    #[test]
    fn secret_box_round_trip() {
        let secrets = box_with_key();
        let store = Uuid::nil();
        let row = Uuid::from_u128(1);
        let sealed = secrets
            .seal(store, "payments", "token", row, b"token-bytes")
            .expect("seal");
        let opened = secrets
            .open(store, "payments", "token", row, &sealed)
            .expect("open");
        assert_eq!(opened, b"token-bytes");
    }

    #[test]
    fn secret_box_rejects_other_aad() {
        let secrets = box_with_key();
        let store = Uuid::nil();
        let row = Uuid::from_u128(1);
        let sealed = secrets
            .seal(store, "payments", "token", row, b"token-bytes")
            .expect("seal");
        assert!(
            secrets
                .open(store, "payments", "token", Uuid::from_u128(2), &sealed)
                .is_err()
        );
        assert!(
            secrets
                .open(store, "webhooks", "token", row, &sealed)
                .is_err()
        );
    }

    #[test]
    fn secret_box_rejects_other_column() {
        let secrets = box_with_key();
        let store = Uuid::nil();
        let row = Uuid::from_u128(1);
        let sealed = secrets
            .seal(store, "payments", "token", row, b"token-bytes")
            .expect("seal");
        assert!(
            secrets
                .open(store, "payments", "webhook_secret", row, &sealed)
                .is_err()
        );
    }
}
