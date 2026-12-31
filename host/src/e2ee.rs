use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::Mutex;

const E2EE_SALT: &[u8] = b"pclink-e2ee-payload-salt-v1";
const E2EE_INFO: &[u8] = b"pclink-aes-256-gcm";
const MAX_KEY_CACHE: usize = 128;

pub struct E2eeCipher {
    key_cache: Mutex<HashMap<String, [u8; 32]>>,
}

impl E2eeCipher {
    pub fn new() -> Self {
        Self {
            key_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn derive_key(&self, api_key: &str) -> Result<[u8; 32], &'static str> {
        if let Ok(guard) = self.key_cache.lock() {
            if let Some(k) = guard.get(api_key) {
                return Ok(*k);
            }
        }

        let hk = Hkdf::<Sha256>::new(Some(E2EE_SALT), api_key.as_bytes());
        let mut okm = [0u8; 32];
        hk.expand(E2EE_INFO, &mut okm)
            .map_err(|_| "HKDF expansion failed")?;

        if let Ok(mut guard) = self.key_cache.lock() {
            if guard.len() >= MAX_KEY_CACHE {
                guard.clear();
            }
            guard.insert(api_key.to_string(), okm);
        }

        Ok(okm)
    }

    pub fn encrypt(&self, plaintext: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, &'static str> {
        let mut iv = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut iv);

        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "Invalid AES key")?;
        let nonce = Nonce::from_slice(&iv);
        let ciphertext = cipher
            .encrypt(nonce, plaintext)
            .map_err(|_| "AES-GCM encryption failed")?;

        let mut out = Vec::with_capacity(12 + ciphertext.len());
        out.extend_from_slice(&iv);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt(&self, encrypted: &[u8], key: &[u8; 32]) -> Result<Vec<u8>, &'static str> {
        if encrypted.len() < 28 {
            return Err("Payload too short to be valid AES-GCM ciphertext");
        }
        let (iv, ciphertext) = encrypted.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "Invalid AES key")?;
        let nonce = Nonce::from_slice(iv);
        cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| "AES-GCM decryption failed")
    }
}
