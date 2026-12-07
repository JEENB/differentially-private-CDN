use std::collections::HashMap;
use std::fs;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

const REQUEST_KEY_INFO: &[u8] = b"cdn-encrypted-miss-request";
const RESPONSE_KEY_INFO: &[u8] = b"cdn-encrypted-miss-response";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedMissRequest {
    pub request_id: [u8; 16],
    pub ephemeral_public_key: [u8; 32],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecryptedMissRequest {
    pub request_id: [u8; 16],
    pub item_key: String,
    pub user_public_key: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedMissResponse {
    pub request_id: [u8; 16],
    pub origin_ephemeral_public_key: [u8; 32],
    pub key_nonce: [u8; 12],
    pub body_nonce: [u8; 12],
    pub wrapped_key_bundle: Vec<u8>,
    pub body_ciphertext: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecryptedMissResponse {
    pub request_id: [u8; 16],
    pub item_key: String,
    pub item_bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginMissBatch {
    pub batch_id: u64,
    pub origin_name: String,
    pub items: Vec<(String, Vec<u8>)>,
}

#[derive(Clone, Debug, Default)]
pub struct UniqueMissBuffer {
    order: Vec<String>,
    items: HashMap<String, Vec<u8>>,
}

impl UniqueMissBuffer {
    pub fn insert_unique(&mut self, key: String, value: Vec<u8>) -> bool {
        if self.items.contains_key(&key) {
            return false;
        }
        self.order.push(key.clone());
        self.items.insert(key, value);
        true
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn drain_all(&mut self) -> Vec<(String, Vec<u8>)> {
        let order = std::mem::take(&mut self.order);
        let items = std::mem::take(&mut self.items);
        order
            .into_iter()
            .filter_map(|key| items.get(&key).cloned().map(|value| (key, value)))
            .collect()
    }
}

pub fn compute_batch_size(batch_fraction: f64, catalog_size: u64) -> Result<usize, String> {
    if !(batch_fraction > 0.0 && batch_fraction <= 1.0) {
        return Err("miss_batch_fraction must be in (0, 1]".to_string());
    }
    if catalog_size == 0 {
        return Err("catalog_size must be greater than zero".to_string());
    }
    Ok((batch_fraction * catalog_size as f64).ceil().max(1.0) as usize)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut output, "{:02x}", byte);
    }
    output
}

pub fn hex_decode(input: &str) -> Result<Vec<u8>, String> {
    if input.len() % 2 != 0 {
        return Err("hex string must have even length".to_string());
    }
    let mut output = Vec::with_capacity(input.len() / 2);
    let bytes = input.as_bytes();
    for i in (0..bytes.len()).step_by(2) {
        let hi = (bytes[i] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_string())?;
        let lo = (bytes[i + 1] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_string())?;
        output.push(((hi << 4) | lo) as u8);
    }
    Ok(output)
}

pub fn load_hex_key_file(path: &str) -> Result<[u8; 32], String> {
    let content = fs::read_to_string(path)
        .map_err(|err| format!("failed to read key file '{}': {}", path, err))?;
    let raw = hex_decode(content.trim())?;
    let key: [u8; 32] = raw
        .try_into()
        .map_err(|_| format!("key file '{}' must contain exactly 32 bytes in hex", path))?;
    Ok(key)
}

pub fn create_encrypted_miss_request(
    item_key: &str,
    origin_public_key: [u8; 32],
) -> Result<(EncryptedMissRequest, [u8; 32]), String> {
    let user_secret = StaticSecret::random_from_rng(OsRng);
    let user_public = PublicKey::from(&user_secret);
    let mut request_id = [0u8; 16];
    OsRng.fill_bytes(&mut request_id);
    let plaintext = serialize_request_plaintext(&DecryptedMissRequest {
        request_id,
        item_key: item_key.to_string(),
        user_public_key: user_public.to_bytes(),
    });
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let shared_secret = user_secret.diffie_hellman(&PublicKey::from(origin_public_key));
    let key_bytes = derive_key(shared_secret.as_bytes(), REQUEST_KEY_INFO, &request_id)?;
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &plaintext,
                aad: &request_id,
            },
        )
        .map_err(|err| format!("failed to encrypt miss request: {}", err))?;
    Ok((
        EncryptedMissRequest {
            request_id,
            ephemeral_public_key: user_public.to_bytes(),
            nonce,
            ciphertext,
        },
        user_secret.to_bytes(),
    ))
}

pub fn decrypt_encrypted_miss_request(
    request: &EncryptedMissRequest,
    origin_private_key: [u8; 32],
) -> Result<DecryptedMissRequest, String> {
    let origin_secret = StaticSecret::from(origin_private_key);
    let user_public = PublicKey::from(request.ephemeral_public_key);
    let shared_secret = origin_secret.diffie_hellman(&user_public);
    let key_bytes = derive_key(
        shared_secret.as_bytes(),
        REQUEST_KEY_INFO,
        &request.request_id,
    )?;
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&key_bytes));
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&request.nonce),
            Payload {
                msg: &request.ciphertext,
                aad: &request.request_id,
            },
        )
        .map_err(|err| format!("failed to decrypt miss request: {}", err))?;
    let decoded = deserialize_request_plaintext(&plaintext)?;
    if decoded.request_id != request.request_id {
        return Err("miss request request_id mismatch".to_string());
    }
    if decoded.user_public_key != request.ephemeral_public_key {
        return Err("miss request user public key mismatch".to_string());
    }
    Ok(decoded)
}

pub fn encrypt_miss_response(
    request_id: [u8; 16],
    item_key: &str,
    item_bytes: &[u8],
    user_public_key: [u8; 32],
) -> Result<EncryptedMissResponse, String> {
    let mut content_key = [0u8; 32];
    OsRng.fill_bytes(&mut content_key);
    let mut body_nonce = [0u8; 12];
    OsRng.fill_bytes(&mut body_nonce);
    let body_cipher = ChaCha20Poly1305::new(Key::from_slice(&content_key));
    let body_ciphertext = body_cipher
        .encrypt(
            Nonce::from_slice(&body_nonce),
            Payload {
                msg: item_bytes,
                aad: &request_id,
            },
        )
        .map_err(|err| format!("failed to encrypt miss response body: {}", err))?;

    let origin_ephemeral_secret = StaticSecret::random_from_rng(OsRng);
    let origin_ephemeral_public = PublicKey::from(&origin_ephemeral_secret);
    let shared_secret = origin_ephemeral_secret.diffie_hellman(&PublicKey::from(user_public_key));
    let wrap_key = derive_key(shared_secret.as_bytes(), RESPONSE_KEY_INFO, &request_id)?;
    let mut key_nonce = [0u8; 12];
    OsRng.fill_bytes(&mut key_nonce);
    let wrapped_plaintext = serialize_response_key_bundle(&content_key, item_key);
    let wrap_cipher = ChaCha20Poly1305::new(Key::from_slice(&wrap_key));
    let wrapped_key_bundle = wrap_cipher
        .encrypt(
            Nonce::from_slice(&key_nonce),
            Payload {
                msg: &wrapped_plaintext,
                aad: &request_id,
            },
        )
        .map_err(|err| format!("failed to encrypt miss response key bundle: {}", err))?;

    Ok(EncryptedMissResponse {
        request_id,
        origin_ephemeral_public_key: origin_ephemeral_public.to_bytes(),
        key_nonce,
        body_nonce,
        wrapped_key_bundle,
        body_ciphertext,
    })
}

pub fn decrypt_miss_response(
    response: &EncryptedMissResponse,
    user_private_key: [u8; 32],
) -> Result<DecryptedMissResponse, String> {
    let user_secret = StaticSecret::from(user_private_key);
    let origin_public = PublicKey::from(response.origin_ephemeral_public_key);
    let shared_secret = user_secret.diffie_hellman(&origin_public);
    let wrap_key = derive_key(
        shared_secret.as_bytes(),
        RESPONSE_KEY_INFO,
        &response.request_id,
    )?;
    let wrap_cipher = ChaCha20Poly1305::new(Key::from_slice(&wrap_key));
    let wrapped_plaintext = wrap_cipher
        .decrypt(
            Nonce::from_slice(&response.key_nonce),
            Payload {
                msg: &response.wrapped_key_bundle,
                aad: &response.request_id,
            },
        )
        .map_err(|err| format!("failed to decrypt miss response key bundle: {}", err))?;
    let (content_key, item_key) = deserialize_response_key_bundle(&wrapped_plaintext)?;
    let body_cipher = ChaCha20Poly1305::new(Key::from_slice(&content_key));
    let item_bytes = body_cipher
        .decrypt(
            Nonce::from_slice(&response.body_nonce),
            Payload {
                msg: &response.body_ciphertext,
                aad: &response.request_id,
            },
        )
        .map_err(|err| format!("failed to decrypt miss response body: {}", err))?;
    Ok(DecryptedMissResponse {
        request_id: response.request_id,
        item_key,
        item_bytes,
    })
}

impl EncryptedMissRequest {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.request_id);
        out.extend_from_slice(&self.ephemeral_public_key);
        out.extend_from_slice(&self.nonce);
        put_bytes(&mut out, &self.ciphertext);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = Cursor::new(bytes);
        Ok(Self {
            request_id: cursor.take_fixed::<16>()?,
            ephemeral_public_key: cursor.take_fixed::<32>()?,
            nonce: cursor.take_fixed::<12>()?,
            ciphertext: cursor.take_bytes()?,
        })
    }
}

impl EncryptedMissResponse {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.request_id);
        out.extend_from_slice(&self.origin_ephemeral_public_key);
        out.extend_from_slice(&self.key_nonce);
        out.extend_from_slice(&self.body_nonce);
        put_bytes(&mut out, &self.wrapped_key_bundle);
        put_bytes(&mut out, &self.body_ciphertext);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = Cursor::new(bytes);
        Ok(Self {
            request_id: cursor.take_fixed::<16>()?,
            origin_ephemeral_public_key: cursor.take_fixed::<32>()?,
            key_nonce: cursor.take_fixed::<12>()?,
            body_nonce: cursor.take_fixed::<12>()?,
            wrapped_key_bundle: cursor.take_bytes()?,
            body_ciphertext: cursor.take_bytes()?,
        })
    }
}

impl OriginMissBatch {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.batch_id.to_be_bytes());
        put_string(&mut out, &self.origin_name);
        put_u32(&mut out, self.items.len() as u32);
        for (key, value) in &self.items {
            put_string(&mut out, key);
            put_bytes(&mut out, value);
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = Cursor::new(bytes);
        let batch_id = cursor.take_u64()?;
        let origin_name = cursor.take_string()?;
        let item_count = cursor.take_u32()? as usize;
        let mut items = Vec::with_capacity(item_count);
        for _ in 0..item_count {
            let key = cursor.take_string()?;
            let value = cursor.take_bytes()?;
            items.push((key, value));
        }
        cursor.finish()?;
        Ok(Self {
            batch_id,
            origin_name,
            items,
        })
    }
}

fn derive_key(
    shared_secret: &[u8],
    info: &[u8],
    request_id: &[u8; 16],
) -> Result<[u8; 32], String> {
    let hk = Hkdf::<Sha256>::new(Some(request_id), shared_secret);
    let mut okm = [0u8; 32];
    hk.expand(info, &mut okm)
        .map_err(|_| "failed to derive encryption key".to_string())?;
    Ok(okm)
}

fn serialize_request_plaintext(request: &DecryptedMissRequest) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&request.request_id);
    out.extend_from_slice(&request.user_public_key);
    put_string(&mut out, &request.item_key);
    out
}

fn deserialize_request_plaintext(bytes: &[u8]) -> Result<DecryptedMissRequest, String> {
    let mut cursor = Cursor::new(bytes);
    let request_id = cursor.take_fixed::<16>()?;
    let user_public_key = cursor.take_fixed::<32>()?;
    let item_key = cursor.take_string()?;
    cursor.finish()?;
    Ok(DecryptedMissRequest {
        request_id,
        item_key,
        user_public_key,
    })
}

fn serialize_response_key_bundle(content_key: &[u8; 32], item_key: &str) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(content_key);
    put_string(&mut out, item_key);
    out
}

fn deserialize_response_key_bundle(bytes: &[u8]) -> Result<([u8; 32], String), String> {
    let mut cursor = Cursor::new(bytes);
    let content_key = cursor.take_fixed::<32>()?;
    let item_key = cursor.take_string()?;
    cursor.finish()?;
    Ok((content_key, item_key))
}

fn put_string(out: &mut Vec<u8>, value: &str) {
    put_bytes(out, value.as_bytes());
}

fn put_bytes(out: &mut Vec<u8>, value: &[u8]) {
    put_u32(out, value.len() as u32);
    out.extend_from_slice(value);
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn take_fixed<const N: usize>(&mut self) -> Result<[u8; N], String> {
        if self.pos + N > self.bytes.len() {
            return Err("unexpected end of buffer".to_string());
        }
        let slice = &self.bytes[self.pos..self.pos + N];
        self.pos += N;
        slice
            .try_into()
            .map_err(|_| "failed to decode fixed-size field".to_string())
    }

    fn take_u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take_fixed::<4>()?))
    }

    fn take_u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_be_bytes(self.take_fixed::<8>()?))
    }

    fn take_bytes(&mut self) -> Result<Vec<u8>, String> {
        let len = self.take_u32()? as usize;
        if self.pos + len > self.bytes.len() {
            return Err("unexpected end of buffer".to_string());
        }
        let value = self.bytes[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(value)
    }

    fn take_string(&mut self) -> Result<String, String> {
        String::from_utf8(self.take_bytes()?)
            .map_err(|err| format!("invalid UTF-8 string: {}", err))
    }

    fn finish(&self) -> Result<(), String> {
        if self.pos == self.bytes.len() {
            Ok(())
        } else {
            Err("trailing bytes in payload".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_request_round_trip() {
        let origin_secret = StaticSecret::random_from_rng(OsRng);
        let origin_public = PublicKey::from(&origin_secret);
        let (request, _user_private) =
            create_encrypted_miss_request("missing-key", origin_public.to_bytes()).unwrap();
        let decoded = decrypt_encrypted_miss_request(&request, origin_secret.to_bytes()).unwrap();
        assert_eq!(decoded.item_key, "missing-key");
        assert_eq!(decoded.user_public_key, request.ephemeral_public_key);
    }

    #[test]
    fn encrypted_response_round_trip() {
        let user_secret = StaticSecret::random_from_rng(OsRng);
        let user_public = PublicKey::from(&user_secret);
        let request_id = [7u8; 16];
        let response =
            encrypt_miss_response(request_id, "k1", b"payload", user_public.to_bytes()).unwrap();
        let decoded = decrypt_miss_response(&response, user_secret.to_bytes()).unwrap();
        assert_eq!(decoded.request_id, request_id);
        assert_eq!(decoded.item_key, "k1");
        assert_eq!(decoded.item_bytes, b"payload");
    }

    #[test]
    fn unique_miss_buffer_deduplicates() {
        let mut buffer = UniqueMissBuffer::default();
        assert!(buffer.insert_unique("k1".to_string(), b"a".to_vec()));
        assert!(!buffer.insert_unique("k1".to_string(), b"b".to_vec()));
        assert_eq!(buffer.len(), 1);
        assert_eq!(buffer.drain_all(), vec![("k1".to_string(), b"a".to_vec())]);
    }

    #[test]
    fn batch_size_uses_ceil() {
        assert_eq!(compute_batch_size(0.10, 11).unwrap(), 2);
    }

    #[test]
    fn origin_batch_round_trip() {
        let batch = OriginMissBatch {
            batch_id: 9,
            origin_name: "origin1".to_string(),
            items: vec![("k1".to_string(), b"value".to_vec())],
        };
        assert_eq!(
            OriginMissBatch::from_bytes(&batch.to_bytes()).unwrap(),
            batch
        );
    }
}
