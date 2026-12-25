#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::pages::netlify::{API, parse_record};
use std::path::Path;

fuzz_target!(|data: &[u8]| {
    for base in [API, "http://127.0.0.1:4000/api/v1"] {
        if let Some(site) = parse_record(data, Path::new("/w/.netlify-site.json"), 1.5, base) {
            assert!(!site.site_id.is_empty() && site.site_id.len() <= 80);
            assert!(site.included || !site.url.is_empty());
            assert!(site.manage_url.is_none() || !site.included);
        }
    }
});
