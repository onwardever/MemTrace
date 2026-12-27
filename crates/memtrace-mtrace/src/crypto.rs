use crate::{MResult, StoreError};

pub fn age_encrypt_passphrase(plaintext: &[u8], passphrase: &str) -> MResult<Vec<u8>> {
    memtrace_bundle::crypto::age_encrypt_passphrase(plaintext, passphrase).map_err(StoreError::from)
}

pub fn age_decrypt_passphrase(ciphertext: &[u8], passphrase: &str) -> MResult<Vec<u8>> {
    memtrace_bundle::crypto::age_decrypt_passphrase(ciphertext, passphrase).map_err(StoreError::from)
}

pub fn age_encrypt_recipients(plaintext: &[u8], recipient_public_keys: &[String]) -> MResult<Vec<u8>> {
    memtrace_bundle::crypto::age_encrypt_recipients(plaintext, recipient_public_keys).map_err(StoreError::from)
}

pub fn age_decrypt_identities(ciphertext: &[u8], identity_secrets: &[String]) -> MResult<Vec<u8>> {
    memtrace_bundle::crypto::age_decrypt_identities(ciphertext, identity_secrets).map_err(StoreError::from)
}
