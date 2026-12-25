#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::pages::store::PageFile;
use omb_backend::pages::vault_token;

fuzz_target!(|data: &[u8]| {
    let file = PageFile::parse(Some(data));
    let again = PageFile::parse(Some(file.text().as_bytes()));
    assert_eq!(again, file, "saved page records change on every reload");
    let _ = vault_token::secrets(data);
});
