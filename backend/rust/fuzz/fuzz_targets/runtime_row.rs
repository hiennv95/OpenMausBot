#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::runtime_record::read_row;

// A row that is read is the row that is written back: reading it again changes nothing.
fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    if let Ok(row) = read_row(text, "id") {
        let again = read_row(&serde_json::to_string(&row).unwrap(), "id").unwrap();
        assert_eq!(row, again);
    }
});
