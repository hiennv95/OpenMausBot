#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::vault::store::{Vault, VaultFiles};
use omb_backend::vault::{LOGINS_FILE, LOGINS_KEY_FILE, seal};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Memory(RefCell<BTreeMap<String, Vec<u8>>>);

impl VaultFiles for Memory {
    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.0.borrow().get(name).cloned())
    }
    fn exists(&self, name: &str) -> bool {
        self.0.borrow().contains_key(name)
    }
    fn write(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        self.0.borrow_mut().insert(name.to_owned(), bytes.to_vec());
        Ok(())
    }
}

// The input is sealed under a known key, so every case reaches the schema checks.
fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut files = BTreeMap::new();
    files.insert(LOGINS_KEY_FILE.to_owned(), KEY.as_bytes().to_vec());
    files.insert(LOGINS_FILE.to_owned(), seal::seal_with(&text, KEY, [0; 12]).unwrap());
    let memory = Memory(RefCell::new(files));
    let vault = Vault::open(&memory);
    if vault.unreadable().is_some() {
        assert!(vault.save(&memory).is_err());
        assert_eq!(
            memory.read(LOGINS_FILE).unwrap().unwrap(),
            seal::seal_with(&text, KEY, [0; 12]).unwrap()
        );
    } else {
        vault.save(&memory).unwrap();
        assert!(Vault::open(&memory).unreadable().is_none());
    }
});
