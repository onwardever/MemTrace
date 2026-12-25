use std::io::{Read, Write};
use std::str::FromStr;

use crate::{MResult, StoreError};

fn to_pass(s: &str) -> age::secrecy::SecretString {
    age::secrecy::SecretString::new(s.to_string())
}

pub fn age_encrypt_passphrase(plaintext: &[u8], passphrase: &str) -> MResult<Vec<u8>> {
    if passphrase.is_empty() {
        return Err(StoreError::invalid_params("encryption passphrase must not be empty"));
    }
    let enc = age::Encryptor::with_user_passphrase(to_pass(passphrase));
    let mut writer = enc.wrap_output(Vec::new()).map_err(|e| StoreError::internal(format!("age encrypt init: {e}")))?;
    writer.write_all(plaintext).map_err(|e| StoreError::internal(format!("age write: {e}")))?;
    writer.finish().map_err(|e| StoreError::internal(format!("age finish: {e}")))
}

pub fn age_decrypt_passphrase(ciphertext: &[u8], passphrase: &str) -> MResult<Vec<u8>> {
    let dec = age::Decryptor::new(std::io::Cursor::new(ciphertext.to_vec()))
        .map_err(|e| StoreError::business("MTX-DECRYPT-FAILED", format!("age header parse: {e}")))?;
    match dec {
        age::Decryptor::Passphrase(p) => {
            let mut reader = p.decrypt(&to_pass(passphrase), None)
                .map_err(|e| StoreError::business("MTX-DECRYPT-FAILED", format!("age passphrase decrypt: {e}")))?;
            let mut out = Vec::new();
            reader.read_to_end(&mut out).map_err(|e| StoreError::business("MTX-DECRYPT-FAILED", e.to_string()))?;
            Ok(out)
        }
        age::Decryptor::Recipients(_) => Err(StoreError::business("MTX-DECRYPT-FAILED", "package requires age recipient identity, passphrase given")),
    }
}

pub fn age_encrypt_recipients(plaintext: &[u8], recipient_public_keys: &[String]) -> MResult<Vec<u8>> {
    if recipient_public_keys.is_empty() {
        return Err(StoreError::invalid_params("at least one recipient public key is required for age recipient encryption"));
    }
    let mut recipients: Vec<Box<dyn age::Recipient + Send>> = Vec::new();
    for k in recipient_public_keys {
        let r = age::x25519::Recipient::from_str(k.trim())
            .map_err(|e| StoreError::invalid_params(format!("invalid age x25519 recipient key: {e}")))?;
        recipients.push(Box::new(r));
    }
    let enc = age::Encryptor::with_recipients(recipients)
        .ok_or_else(|| StoreError::internal("failed to construct age recipient encryptor"))?;
    let mut writer = enc.wrap_output(Vec::new()).map_err(|e| StoreError::internal(format!("age encrypt init: {e}")))?;
    writer.write_all(plaintext).map_err(|e| StoreError::internal(format!("age write: {e}")))?;
    writer.finish().map_err(|e| StoreError::internal(format!("age finish: {e}")))
}

pub fn age_decrypt_identities(ciphertext: &[u8], identity_secrets: &[String]) -> MResult<Vec<u8>> {
    let dec = age::Decryptor::new(std::io::Cursor::new(ciphertext.to_vec()))
        .map_err(|e| StoreError::business("MTX-DECRYPT-FAILED", format!("age header parse: {e}")))?;
    match dec {
        age::Decryptor::Recipients(d) => {
            let mut ids: Vec<Box<dyn age::Identity + Send>> = Vec::new();
            for s in identity_secrets {
                let id = age::x25519::Identity::from_str(s.trim())
                    .map_err(|e| StoreError::invalid_params(format!("invalid age identity key: {e}")))?;
                ids.push(Box::new(id));
            }
            let mut reader = d.decrypt(ids.iter().map(|b| b.as_ref() as &dyn age::Identity))
                .map_err(|e| StoreError::business("MTX-DECRYPT-FAILED", format!("age identity decrypt: {e}")))?;
            let mut out = Vec::new();
            reader.read_to_end(&mut out).map_err(|e| StoreError::business("MTX-DECRYPT-FAILED", e.to_string()))?;
            Ok(out)
        }
        age::Decryptor::Passphrase(_) => Err(StoreError::business("MTX-DECRYPT-FAILED", "package is passphrase encrypted, identity given")),
    }
}
