//! Who this server publishes pages as (pinned Node server/pages/access.ts and client.ts). This backend holds no MausBot
//! pages access: it neither reads the desktop's `openmausbot:included-pages` message nor is a Cloud home, so every call
//! that would mint a pages token ends where Node's ends with no access.

pub const SIGN_IN_MESSAGE: &str = "Publishing a page needs a MausBot account. Sign in to MausBot in the app's Settings, then ask again.";
pub const SELF_HOSTED_MESSAGE: &str =
    "Publishing pages isn't available on self-hosted servers yet.";

/// `mint` with no access: a desktop's own server is told to sign in (403); a server no desktop app started is
/// self-hosted (503).
pub fn no_access(desktop_parent: bool) -> (u16, &'static str) {
    if desktop_parent {
        (403, SIGN_IN_MESSAGE)
    } else {
        (503, SELF_HOSTED_MESSAGE)
    }
}

pub fn desktop_parent() -> bool {
    std::env::var("OMB_DESKTOP_PARENT").as_deref() == Ok("1")
}
