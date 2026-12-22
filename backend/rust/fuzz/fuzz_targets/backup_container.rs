#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::workspace_backup::open;

// A short password stops `open` before the key is derived, so every input exercises the header,
// size and magic checks without 128 MiB of scrypt.
fuzz_target!(|data: &[u8]| {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("in.ombbackup");
    let staging = directory.path().join("plain.tar");
    std::fs::write(&file, data).unwrap();
    assert!(open(&file, "short", &staging).is_err());
    assert!(!staging.exists());
});
