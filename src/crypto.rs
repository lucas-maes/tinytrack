use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    XChaCha20Poly1305, XNonce,
};
use rand::RngCore;
use std::{fs, io, path::Path};

pub const MAGIC: [u8; 4] = *b"TRK1";
pub const FLAG_ENCRYPTED: u8 = 0x01;
pub const HEADER_LEN: usize = 4 + 1 + 24; // magic + flags + salt

#[derive(Clone)]
pub struct MasterKey(pub [u8; 32]);

impl MasterKey {
    /// Load 32-byte key from explicit file, TINYTRACK_KEY_FILE, or TINYTRACK_KEY env var.
    pub fn from_env_or_file(key_file: Option<&Path>) -> io::Result<Option<Self>> {
        if let Some(p) = key_file {
            return Self::from_file(p).map(Some);
        }
        if let Ok(p) = std::env::var("TINYTRACK_KEY_FILE") {
            if !p.trim().is_empty() {
                return Self::from_file(Path::new(p.trim())).map(Some);
            }
        }
        if let Ok(hex) = std::env::var("TINYTRACK_KEY") {
            let trimmed = hex.trim();
            if !trimmed.is_empty() {
                return Self::from_hex(trimmed).map(Some);
            }
        }
        Ok(None)
    }

    pub fn from_file(path: &Path) -> io::Result<Self> {
        let raw = fs::read(path)?;
        if raw.len() == 32 {
            let mut k = [0u8; 32];
            k.copy_from_slice(&raw);
            return Ok(Self(k));
        }
        let s = std::str::from_utf8(&raw)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid key file"))?;
        Self::from_hex(s.trim())
    }

    pub fn from_hex(hex: &str) -> io::Result<Self> {
        let bytes = hex.as_bytes();
        if bytes.len() != 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "key must be 64 hex chars (32 bytes)",
            ));
        }
        let mut out = [0u8; 32];
        for i in 0..32 {
            let hi = hex_nibble(bytes[2 * i])?;
            let lo = hex_nibble(bytes[2 * i + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Ok(Self(out))
    }

    pub fn random() -> Self {
        let mut k = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut k);
        Self(k)
    }

    /// Derive an opaque, deterministic directory name for (project, run_id).
    pub fn hash_run_dir(&self, project: &str, run_id: &str) -> String {
        let input = format!("{project}/{run_id}");
        let hash = blake3::keyed_hash(&self.0, input.as_bytes());
        hex_encode(&hash.as_bytes()[..16])
    }

    /// Derive a per-file 32-byte subkey from the master key and 24-byte file salt.
    pub fn derive_file_key(&self, salt: &[u8; 24]) -> [u8; 32] {
        *blake3::keyed_hash(&self.0, salt).as_bytes()
    }
}

pub fn random_salt() -> [u8; 24] {
    let mut salt = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut salt);
    salt
}

fn make_nonce(salt: &[u8; 24], seq: u64) -> XNonce {
    let mut n = [0u8; 24];
    n[..16].copy_from_slice(&salt[..16]);
    n[16..24].copy_from_slice(&seq.to_le_bytes());
    *XNonce::from_slice(&n)
}

fn make_aad(salt: &[u8; 24], seq: u64, ct_len: u32) -> [u8; 36] {
    let mut aad = [0u8; 36];
    aad[..24].copy_from_slice(salt);
    aad[24..32].copy_from_slice(&seq.to_le_bytes());
    aad[32..36].copy_from_slice(&ct_len.to_le_bytes());
    aad
}

pub fn encrypt_frame(file_key: &[u8; 32], salt: &[u8; 24], seq: u64, plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(file_key.into());
    let nonce = make_nonce(salt, seq);
    let ct_len = (plaintext.len() + 16) as u32;
    let aad = make_aad(salt, seq, ct_len);
    let ct = cipher
        .encrypt(&nonce, Payload { msg: plaintext, aad: &aad })
        .map_err(|_| io::Error::new(io::ErrorKind::Other, "aead encrypt failed"))?;
    let mut frame = Vec::with_capacity(4 + ct.len());
    frame.extend_from_slice(&(ct.len() as u32).to_le_bytes());
    frame.extend_from_slice(&ct);
    Ok(frame)
}

pub fn decrypt_frame(file_key: &[u8; 32], salt: &[u8; 24], seq: u64, ct: &[u8]) -> io::Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(file_key.into());
    let nonce = make_nonce(salt, seq);
    let aad = make_aad(salt, seq, ct.len() as u32);
    cipher
        .decrypt(&nonce, Payload { msg: ct, aad: &aad })
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "aead auth failed"))
}

/// Encrypt a standalone blob (meta.enc, summary.enc, media/*.enc) with a fresh random salt.
pub fn seal_blob(key: Option<&MasterKey>, plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let salt = random_salt();
    let mut out = Vec::with_capacity(HEADER_LEN + 4 + plaintext.len() + 16);
    out.extend_from_slice(&MAGIC);
    match key {
        Some(k) => {
            out.push(FLAG_ENCRYPTED);
            out.extend_from_slice(&salt);
            let fk = k.derive_file_key(&salt);
            let frame = encrypt_frame(&fk, &salt, 0, plaintext)?;
            out.extend_from_slice(&frame);
        }
        None => {
            out.push(0);
            out.extend_from_slice(&salt);
            out.extend_from_slice(&(plaintext.len() as u32).to_le_bytes());
            out.extend_from_slice(&crc32(plaintext).to_le_bytes());
            out.extend_from_slice(plaintext);
        }
    }
    Ok(out)
}

/// Decrypt or verify a standalone blob written by `seal_blob`.
pub fn open_blob(key: Option<&MasterKey>, data: &[u8]) -> io::Result<Vec<u8>> {
    if data.len() < HEADER_LEN || data[..4] != MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad blob header"));
    }
    let flags = data[4];
    let mut salt = [0u8; 24];
    salt.copy_from_slice(&data[5..HEADER_LEN]);
    let body = &data[HEADER_LEN..];
    if flags & FLAG_ENCRYPTED != 0 {
        let k = key.ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "encrypted blob requires key"))?;
        if body.len() < 4 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated encrypted blob"));
        }
        let ct_len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
        if body.len() < 4 + ct_len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated encrypted blob"));
        }
        let fk = k.derive_file_key(&salt);
        decrypt_frame(&fk, &salt, 0, &body[4..4 + ct_len])
    } else {
        if body.len() < 8 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated blob"));
        }
        let len = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
        let expected_crc = u32::from_le_bytes(body[4..8].try_into().unwrap());
        if body.len() < 8 + len {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated blob"));
        }
        let payload = &body[8..8 + len];
        if crc32(payload) != expected_crc {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "crc mismatch"));
        }
        Ok(payload.to_vec())
    }
}

/// Plaintext run directory name (sanitized).
pub fn plain_run_dir(project: &str, run_id: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect()
    };
    format!("{}__{}", clean(project), clean(run_id))
}

/// Simple standard IEEE CRC32 (no extra dependency).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_nibble(b: u8) -> io::Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid hex char")),
    }
}
