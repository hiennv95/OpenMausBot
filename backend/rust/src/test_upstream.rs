use std::path::PathBuf;

pub(crate) fn root() -> PathBuf {
    std::env::var_os("OMB_VERIFY_UPSTREAM_SOURCE")
        .expect("run Cargo tests through node verification/with-upstream.mjs")
        .into()
}
