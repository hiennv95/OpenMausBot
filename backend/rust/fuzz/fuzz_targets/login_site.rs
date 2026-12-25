#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::login_site::{get_domain, login_site, plain_host};

fuzz_target!(|data: &[u8]| {
    let Ok(host) = std::str::from_utf8(data) else {
        return;
    };
    let site = login_site(host);
    if let Some(domain) = get_domain(&plain_host(host)) {
        assert_eq!(site, domain);
    }
});
