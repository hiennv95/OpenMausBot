//! scrypt (RFC 7914) on the `pbkdf2` crate: ROMix, BlockMix and Salsa20/8 only.
use pbkdf2::pbkdf2_hmac;
use sha2::Sha256;
use std::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, PartialEq, Eq)]
pub struct BadParameters;

/// scrypt holds N*128*r bytes while it runs (128 MiB for the backup's N=2^17, r=8):
/// one derivation at a time, and callers run it off the async threads.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn salsa8(block: &mut [u32; 16]) {
    let mut x = *block;
    for _ in 0..4 {
        macro_rules! q {
            ($d:expr, $a:expr, $b:expr, $n:expr) => {
                x[$d] ^= x[$a].wrapping_add(x[$b]).rotate_left($n)
            };
        }
        q!(4, 0, 12, 7);
        q!(8, 4, 0, 9);
        q!(12, 8, 4, 13);
        q!(0, 12, 8, 18);
        q!(9, 5, 1, 7);
        q!(13, 9, 5, 9);
        q!(1, 13, 9, 13);
        q!(5, 1, 13, 18);
        q!(14, 10, 6, 7);
        q!(2, 14, 10, 9);
        q!(6, 2, 14, 13);
        q!(10, 6, 2, 18);
        q!(3, 15, 11, 7);
        q!(7, 3, 15, 9);
        q!(11, 7, 3, 13);
        q!(15, 11, 7, 18);
        q!(1, 0, 3, 7);
        q!(2, 1, 0, 9);
        q!(3, 2, 1, 13);
        q!(0, 3, 2, 18);
        q!(6, 5, 4, 7);
        q!(7, 6, 5, 9);
        q!(4, 7, 6, 13);
        q!(5, 4, 7, 18);
        q!(11, 10, 9, 7);
        q!(8, 11, 10, 9);
        q!(9, 8, 11, 13);
        q!(10, 9, 8, 18);
        q!(12, 15, 14, 7);
        q!(13, 12, 15, 9);
        q!(14, 13, 12, 13);
        q!(15, 14, 13, 18);
    }
    for (word, mixed) in block.iter_mut().zip(x) {
        *word = word.wrapping_add(mixed);
    }
    x.zeroize();
}

fn block_mix(input: &[u32], output: &mut [u32], r: usize) {
    let mut x = [0u32; 16];
    x.copy_from_slice(&input[(2 * r - 1) * 16..2 * r * 16]);
    for i in 0..2 * r {
        for (word, from) in x.iter_mut().zip(&input[i * 16..i * 16 + 16]) {
            *word ^= from;
        }
        salsa8(&mut x);
        let at = if i % 2 == 0 { i / 2 } else { r + i / 2 } * 16;
        output[at..at + 16].copy_from_slice(&x);
    }
    x.zeroize();
}

fn ro_mix(block: &mut [u32], n: usize, r: usize) {
    let words = 32 * r;
    let mut table = Zeroizing::new(vec![0u32; n * words]);
    let mut scratch = Zeroizing::new(vec![0u32; words]);
    for i in 0..n {
        table[i * words..(i + 1) * words].copy_from_slice(block);
        block_mix(block, &mut scratch, r);
        block.copy_from_slice(&scratch);
    }
    for _ in 0..n {
        let j = block[(2 * r - 1) * 16] as usize & (n - 1);
        for (word, from) in block.iter_mut().zip(&table[j * words..(j + 1) * words]) {
            *word ^= from;
        }
        block_mix(block, &mut scratch, r);
        block.copy_from_slice(&scratch);
    }
}

/// `out.len()` is dkLen. `n` must be a power of two above 1 and at most 2^32, and `r * p` below 2^30.
pub fn scrypt(
    password: &[u8],
    salt: &[u8],
    n: u32,
    r: u32,
    p: u32,
    out: &mut [u8],
) -> Result<(), BadParameters> {
    if n < 2 || !n.is_power_of_two() || r == 0 || p == 0 || u64::from(r) * u64::from(p) >= 1 << 30 {
        return Err(BadParameters);
    }
    let (n, r, p) = (n as usize, r as usize, p as usize);
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut bytes = Zeroizing::new(vec![0u8; p * 128 * r]);
    pbkdf2_hmac::<Sha256>(password, salt, 1, &mut bytes);
    let mut words = Zeroizing::new(vec![0u32; p * 32 * r]);
    for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(4)) {
        *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for block in words.chunks_exact_mut(32 * r) {
        ro_mix(block, n, r);
    }
    for (chunk, word) in bytes.chunks_exact_mut(4).zip(words.iter()) {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    pbkdf2_hmac::<Sha256>(password, &bytes, 1, out);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn derive(password: &str, salt: &str, n: u32, r: u32, p: u32) -> String {
        let mut out = [0u8; 64];
        scrypt(password.as_bytes(), salt.as_bytes(), n, r, p, &mut out).unwrap();
        out.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn rfc_7914_empty() {
        assert_eq!(
            derive("", "", 16, 1, 1),
            "77d6576238657b203b19ca42c18a0497f16b4844e3074ae8dfdffa3fede21442fcd0069ded0948f8326a753a0fc81f17e8d3e0fb2e0d3628cf35e20c38d18906"
        );
    }

    #[test]
    fn rfc_7914_password_nacl() {
        assert_eq!(
            derive("password", "NaCl", 1024, 8, 16),
            "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b3731622eaf30d92e22a3886ff109279d9830dac727afb94a83ee6d8360cbdfa2cc0640"
        );
    }

    #[test]
    fn rfc_7914_pleaseletmein() {
        assert_eq!(
            derive("pleaseletmein", "SodiumChloride", 16384, 8, 1),
            "7023bdcb3afd7348461c06cd81fd38ebfda8fbba904f8e3ea9b543f6545da1f2d5432955613f0fcf62d49705242a9af9e61e85dc0d651e40dfcf017b45575887"
        );
    }

    #[test]
    fn refuses_what_scrypt_does_not_define() {
        let mut out = [0u8; 8];
        for (n, r, p) in [(0, 1, 1), (1, 1, 1), (3, 1, 1), (16, 0, 1), (16, 1, 0)] {
            assert_eq!(scrypt(b"a", b"b", n, r, p, &mut out), Err(BadParameters));
        }
    }
}
