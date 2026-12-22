#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::workspace_backup::check_tar;

fuzz_target!(|data: &[u8]| {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("in.tar");
    std::fs::write(&file, data).unwrap();
    let _ = check_tar(&file);
});
