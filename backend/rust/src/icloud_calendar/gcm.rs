//! Streaming AES-256-GCM with a 96-bit IV (NIST SP 800-38D): CTR from J0+1, GHASH over the
//! padded AAD, the padded ciphertext and the lengths, tag = GHASH xor E(K, J0).
use aes::Aes256;
use aes::cipher::{BlockEncrypt, KeyInit, KeyIvInit, StreamCipher, generic_array::GenericArray};
use ctr::Ctr32BE;
use ghash::{GHash, universal_hash::UniversalHash};
use subtle::ConstantTimeEq;

pub const TAG_BYTES: usize = 16;
/// 2^36 - 32 bytes: past it the 32-bit block counter would reach J0 again.
const MAX_BYTES: u64 = (1 << 36) - 32;

#[derive(Debug, PartialEq, Eq)]
pub struct TooLong;

pub struct Gcm {
    ctr: Ctr32BE<Aes256>,
    hash: GHash,
    mask: [u8; 16],
    partial: [u8; 16],
    partial_len: usize,
    aad_len: u64,
    text_len: u64,
}

impl Gcm {
    pub fn new(key: &[u8; 32], iv: &[u8; 12], aad: &[u8]) -> Self {
        let aes = Aes256::new(GenericArray::from_slice(key));
        let mut h = GenericArray::from([0u8; 16]);
        aes.encrypt_block(&mut h);
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(iv);
        j0[15] = 1;
        let mut mask = GenericArray::from(j0);
        aes.encrypt_block(&mut mask);
        j0[15] = 2;
        let mut hash = GHash::new(&h);
        hash.update_padded(aad);
        Self {
            ctr: Ctr32BE::<Aes256>::new(
                GenericArray::from_slice(key),
                GenericArray::from_slice(&j0),
            ),
            hash,
            mask: mask.into(),
            partial: [0; 16],
            partial_len: 0,
            aad_len: aad.len() as u64,
            text_len: 0,
        }
    }

    fn absorb(&mut self, mut ciphertext: &[u8]) {
        if self.partial_len > 0 {
            let take = (16 - self.partial_len).min(ciphertext.len());
            self.partial[self.partial_len..self.partial_len + take]
                .copy_from_slice(&ciphertext[..take]);
            self.partial_len += take;
            ciphertext = &ciphertext[take..];
            if self.partial_len < 16 {
                return;
            }
            self.hash.update(&[GenericArray::from(self.partial)]);
            self.partial_len = 0;
        }
        let whole = ciphertext.len() / 16 * 16;
        self.hash.update_padded(&ciphertext[..whole]);
        let rest = &ciphertext[whole..];
        self.partial[..rest.len()].copy_from_slice(rest);
        self.partial_len = rest.len();
    }

    fn count(&mut self, len: usize) -> Result<(), TooLong> {
        self.text_len += len as u64;
        if self.text_len > MAX_BYTES {
            Err(TooLong)
        } else {
            Ok(())
        }
    }

    pub fn encrypt(&mut self, data: &mut [u8]) -> Result<(), TooLong> {
        self.count(data.len())?;
        self.ctr.apply_keystream(data);
        self.absorb(data);
        Ok(())
    }

    /// Reads ciphertext for its tag only, so nothing is decrypted before the tag is known.
    pub fn authenticate(&mut self, ciphertext: &[u8]) -> Result<(), TooLong> {
        self.count(ciphertext.len())?;
        self.absorb(ciphertext);
        Ok(())
    }

    /// The bytes it returns are unauthenticated until `verify` accepts the tag.
    pub fn decrypt(&mut self, data: &mut [u8]) -> Result<(), TooLong> {
        self.count(data.len())?;
        self.absorb(data);
        self.ctr.apply_keystream(data);
        Ok(())
    }

    fn tag(mut self) -> [u8; 16] {
        if self.partial_len > 0 {
            self.hash.update_padded(&self.partial[..self.partial_len]);
        }
        let mut lengths = [0u8; 16];
        lengths[..8].copy_from_slice(&(self.aad_len * 8).to_be_bytes());
        lengths[8..].copy_from_slice(&(self.text_len * 8).to_be_bytes());
        self.hash.update(&[GenericArray::from(lengths)]);
        let mut tag: [u8; 16] = self.hash.finalize().into();
        for (byte, mask) in tag.iter_mut().zip(self.mask) {
            *byte ^= mask;
        }
        tag
    }

    pub fn seal(self) -> [u8; TAG_BYTES] {
        self.tag()
    }

    pub fn verify(self, tag: &[u8; TAG_BYTES]) -> bool {
        self.tag().ct_eq(tag).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    fn seal(key: &str, iv: &str, aad: &str, plain: &str, chunk: usize) -> (Vec<u8>, [u8; 16]) {
        let mut gcm = Gcm::new(
            &hex(key).try_into().unwrap(),
            &hex(iv).try_into().unwrap(),
            &hex(aad),
        );
        let mut data = hex(plain);
        for part in data.chunks_mut(chunk) {
            gcm.encrypt(part).unwrap();
        }
        (data, gcm.seal())
    }

    const KEY: &str = "feffe9928665731c6d6a8f9467308308feffe9928665731c6d6a8f9467308308";
    const IV: &str = "cafebabefacedbaddecaf888";
    const PLAIN: &str = "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b391aafd255";
    const PART: &str = "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39";

    #[test]
    fn mcgrew_viega_test_13_empty() {
        let (text, tag) = seal(&"00".repeat(32), &"00".repeat(12), "", "", 1);
        assert!(text.is_empty());
        assert_eq!(tag.to_vec(), hex("530f8afbc74536b9a963b4f1c4cb738b"));
    }

    #[test]
    fn mcgrew_viega_test_14_one_zero_block() {
        let (text, tag) = seal(&"00".repeat(32), &"00".repeat(12), "", &"00".repeat(16), 16);
        assert_eq!(text, hex("cea7403d4d606b6e074ec5d3baf39d18"));
        assert_eq!(tag.to_vec(), hex("d0d1c8a799996bf0265b98b5d48ab919"));
    }

    #[test]
    fn mcgrew_viega_test_15_four_blocks() {
        let (text, tag) = seal(KEY, IV, "", PLAIN, 64);
        assert_eq!(
            text,
            hex(
                "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662898015ad"
            )
        );
        assert_eq!(tag.to_vec(), hex("b094dac5d93471bdec1a502270e3cc6c"));
    }

    #[test]
    fn mcgrew_viega_test_16_partial_block_with_aad_in_every_chunking() {
        let aad = "feedfacedeadbeeffeedfacedeadbeefabaddad2";
        for chunk in [1, 3, 15, 16, 17, 64] {
            let (text, tag) = seal(KEY, IV, aad, PART, chunk);
            assert_eq!(
                text,
                hex(
                    "522dc1f099567d07f47f37a32a84427d643a8cdcbfe5c0c97598a2bd2555d1aa8cb08e48590dbb3da7b08b1056828838c5f61e6393ba7a0abcc9f662"
                ),
                "chunk {chunk}"
            );
            assert_eq!(
                tag.to_vec(),
                hex("76fc6ece0f4e1768cddf8853bb2d551b"),
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn decrypt_verifies_and_a_flipped_bit_does_not() {
        let aad = "feedfacedeadbeeffeedfacedeadbeefabaddad2";
        let (text, tag) = seal(KEY, IV, aad, PART, 7);
        let open = |text: &[u8], tag: &[u8; 16], aad: &str| {
            let mut gcm = Gcm::new(
                &hex(KEY).try_into().unwrap(),
                &hex(IV).try_into().unwrap(),
                &hex(aad),
            );
            let mut data = text.to_vec();
            for part in data.chunks_mut(5) {
                gcm.decrypt(part).unwrap();
            }
            (data, gcm.verify(tag))
        };
        assert_eq!(open(&text, &tag, aad), (hex(PART), true));
        let mut bad = text.clone();
        bad[3] ^= 1;
        assert!(!open(&bad, &tag, aad).1);
        let mut bad_tag = tag;
        bad_tag[15] ^= 1;
        assert!(!open(&text, &bad_tag, aad).1);
        assert!(!open(&text, &tag, "feedfacedeadbeeffeedfacedeadbeefabaddad3").1);
    }

    #[test]
    fn refuses_past_the_gcm_length_limit() {
        let mut gcm = Gcm::new(&[0; 32], &[0; 12], b"");
        gcm.text_len = MAX_BYTES - 1;
        assert_eq!(gcm.encrypt(&mut [0, 0]), Err(TooLong));
    }
}
