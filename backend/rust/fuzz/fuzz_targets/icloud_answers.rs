#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::icloud_calendar::caldav::{ORIGIN, Results, trusted};
use omb_backend::icloud_calendar::{account_text, open, parse_account};
use url::Url;

const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fuzz_target!(|data: &[u8]| {
    let start = Url::parse(ORIGIN).unwrap();
    if let Ok(results) = Results::parse(&String::from_utf8_lossy(data)) {
        for href in [results.principal(), results.home()].into_iter().flatten() {
            if let Ok(next) = start.join(href) {
                assert!(!trusted(&next) || next.scheme() == "https");
            }
        }
        let _ = results.calendar_names(&start);
    }
    if let Some(account) = parse_account(data) {
        let again =
            parse_account(account_text(&account).as_bytes()).expect("a written account reads");
        assert_eq!(again.apple_id, account.apple_id);
    }
    assert!(open(data, KEY).is_none());
});
