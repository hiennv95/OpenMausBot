//! The backup's key derivation: the `scrypt` crate, one at a time.
use std::sync::Mutex;

#[derive(Debug, PartialEq, Eq)]
pub struct BadParameters;

/// scrypt holds N*128*r bytes while it runs (128 MiB for the backup's N=2^17, r=8):
/// one derivation at a time, and callers run it off the async threads.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

pub fn scrypt(
    password: &[u8],
    salt: &[u8],
    n: u32,
    r: u32,
    p: u32,
    out: &mut [u8],
) -> Result<(), BadParameters> {
    if n < 2 || !n.is_power_of_two() {
        return Err(BadParameters);
    }
    let params = ::scrypt::Params::new(
        n.trailing_zeros() as u8,
        r,
        p,
        ::scrypt::Params::RECOMMENDED_LEN,
    )
    .map_err(|_| BadParameters)?;
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    ::scrypt::scrypt(password, salt, &params, out).map_err(|_| BadParameters)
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
