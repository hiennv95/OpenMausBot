//! Pinned Node's `encryptBrowserState`: AES-256-GCM under SHA-256 of the key file's text, a 12-byte nonce, no
//! associated data; the file is nonce, ciphertext and tag.
use crate::workspace_backup::gcm::{Gcm, TAG_BYTES};
use sha2::{Digest, Sha256};
use std::io;

const NONCE_BYTES: usize = 12;

fn state_key(key: &str) -> [u8; 32] {
    Sha256::digest(key.as_bytes()).into()
}

/// A key file's text is used only when it is 64 lower-case hex digits, as Node checks it.
pub fn key_of(text: &str) -> Option<&str> {
    let key = text.trim();
    (key.len() == 64 && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(key)
}

pub fn seal_with(text: &str, key: &str, nonce: [u8; NONCE_BYTES]) -> io::Result<Vec<u8>> {
    let mut gcm = Gcm::new(&state_key(key), &nonce, &[]);
    let mut body = text.as_bytes().to_vec();
    gcm.encrypt(&mut body)
        .map_err(|_| io::Error::from(io::ErrorKind::FileTooLarge))?;
    let mut out = Vec::with_capacity(NONCE_BYTES + body.len() + TAG_BYTES);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    out.extend_from_slice(&gcm.seal());
    Ok(out)
}

pub fn seal(text: &str, key: &str) -> io::Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    seal_with(text, key, nonce)
}

/// Nothing is decrypted before the tag checks. Node refuses anything shorter than 29 bytes.
pub fn open(data: &[u8], key: &str) -> Option<String> {
    if data.len() < NONCE_BYTES + TAG_BYTES + 1 {
        return None;
    }
    let nonce: [u8; NONCE_BYTES] = data[..NONCE_BYTES].try_into().ok()?;
    let (body, tag) = data[NONCE_BYTES..].split_at(data.len() - NONCE_BYTES - TAG_BYTES);
    let tag: [u8; TAG_BYTES] = tag.try_into().ok()?;
    let key = state_key(key);
    let mut check = Gcm::new(&key, &nonce, &[]);
    check.authenticate(body).ok()?;
    if !check.verify(&tag) {
        return None;
    }
    let mut plain = body.to_vec();
    let mut gcm = Gcm::new(&key, &nonce, &[]);
    gcm.decrypt(&mut plain).ok()?;
    Some(String::from_utf8_lossy(&plain).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn round_trips_and_refuses_tampering() {
        let sealed = seal("{\"version\":1,\"logins\":[]}", KEY).unwrap();
        assert_eq!(
            open(&sealed, KEY).as_deref(),
            Some("{\"version\":1,\"logins\":[]}")
        );
        let mut tampered = sealed.clone();
        let last = tampered.len() - 20;
        tampered[last] ^= 1;
        assert_eq!(open(&tampered, KEY), None);
        let other = "f".repeat(64);
        assert_eq!(open(&sealed, &other), None);
        assert_eq!(open(&sealed[..28], KEY), None);
    }

    #[test]
    fn layout_is_nonce_body_tag() {
        let sealed = seal_with("abc", KEY, [7; 12]).unwrap();
        assert_eq!(sealed.len(), 12 + 3 + 16);
        assert_eq!(&sealed[..12], &[7; 12]);
        assert_ne!(&sealed[12..15], b"abc");
    }

    #[test]
    fn key_text_must_be_hex() {
        assert_eq!(key_of(&format!("{KEY}\n")), Some(KEY));
        assert_eq!(key_of(&KEY.to_uppercase()), None);
        assert_eq!(key_of("abc"), None);
    }
}
