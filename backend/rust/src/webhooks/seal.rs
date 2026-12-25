//! AES-256-GCM with a 96-bit nonce and no associated data, as Node's `createCipheriv("aes-256-gcm")` seals a webhook's
//! kept secret: nonce, ciphertext and tag, in base64.

use aes::Aes256;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher, generic_array::GenericArray};
use base64::Engine;
use ctr::Ctr32BE;
use ghash::{GHash, universal_hash::UniversalHash};
use subtle::ConstantTimeEq;

fn tag(key: &[u8; 32], nonce: &[u8; 12], text: &[u8]) -> [u8; 16] {
    let aes = Aes256::new(GenericArray::from_slice(key));
    let mut h = GenericArray::from([0u8; 16]);
    aes.encrypt_block(&mut h);
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(nonce);
    j0[15] = 1;
    let mut mask = GenericArray::from(j0);
    aes.encrypt_block(&mut mask);
    let mut hash = GHash::new(&h);
    hash.update_padded(text);
    let mut lengths = [0u8; 16];
    lengths[8..].copy_from_slice(&((text.len() as u64) * 8).to_be_bytes());
    hash.update(&[GenericArray::from(lengths)]);
    let mut out: [u8; 16] = hash.finalize().into();
    for (byte, m) in out.iter_mut().zip(mask.iter()) {
        *byte ^= m;
    }
    out
}

fn apply(key: &[u8; 32], nonce: &[u8; 12], text: &mut [u8]) {
    let mut counter = [0u8; 16];
    counter[..12].copy_from_slice(nonce);
    counter[15] = 2;
    let mut ctr = Ctr32BE::<Aes256>::new(
        GenericArray::from_slice(key),
        GenericArray::from_slice(&counter),
    );
    ctr.apply_keystream(text);
}

pub fn seal(key: &[u8; 32], nonce: &[u8; 12], secret: &str) -> String {
    let mut body = secret.as_bytes().to_vec();
    apply(key, nonce, &mut body);
    let mut out = nonce.to_vec();
    out.extend_from_slice(&body);
    out.extend_from_slice(&tag(key, nonce, &body));
    base64::engine::general_purpose::STANDARD.encode(out)
}

pub fn unseal(key: &[u8; 32], sealed: &str) -> Option<String> {
    let data = base64::engine::general_purpose::STANDARD
        .decode(sealed.trim())
        .ok()?;
    String::from_utf8(open(key, &data)?).ok()
}

/// Nonce, ciphertext and tag as raw bytes, as Node's `encryptBrowserState` writes the Vault.
pub fn open(key: &[u8; 32], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 28 {
        return None;
    }
    let nonce: [u8; 12] = data[..12].try_into().ok()?;
    let (body, seen) = data[12..].split_at(data.len() - 28);
    if !bool::from(tag(key, &nonce, body).ct_eq(seen)) {
        return None;
    }
    let mut plain = body.to_vec();
    apply(key, &nonce, &mut plain);
    Some(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sealed_secret_opens_with_its_key_only() {
        let key = [7u8; 32];
        let sealed = seal(&key, &[1u8; 12], "whsec_abc");
        assert_eq!(unseal(&key, &sealed).as_deref(), Some("whsec_abc"));
        assert_eq!(unseal(&[8u8; 32], &sealed), None);
        // NIST SP 800-38D test case 13: an empty text under the zero key and nonce.
        let empty = seal(&[0u8; 32], &[0u8; 12], "");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(empty)
            .unwrap();
        assert_eq!(
            bytes[12..]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "530f8afbc74536b9a963b4f1c4cb738b"
        );
    }
}
