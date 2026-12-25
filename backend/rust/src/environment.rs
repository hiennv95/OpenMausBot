use serde_json::{Value, json};

pub(crate) fn platform_name(os: &str) -> &'static str {
    match os {
        "macos" => "darwin",
        "windows" => "win32",
        "linux" => "linux",
        "freebsd" => "freebsd",
        "openbsd" => "openbsd",
        "netbsd" => "netbsd",
        "android" => "android",
        "ios" => "ios",
        _ => "unknown",
    }
}

pub(crate) fn label_for(
    environment_label: Option<&str>,
    server_name: Option<&str>,
    hostname: &str,
) -> String {
    for candidate in [environment_label, server_name] {
        if let Some(label) = candidate.map(str::trim).filter(|label| !label.is_empty()) {
            return label.to_owned();
        }
    }
    hostname.to_owned()
}

pub(crate) fn version_for(app_version: Option<&str>) -> String {
    app_version
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .unwrap_or("unknown")
        .to_owned()
}

/// `chrome-extension://<id>` origins of `OMB_EXTENSION_IDS`: 32 letters a-p each, anything else dropped.
pub(crate) fn extension_origins_of(ids: Option<&str>) -> std::collections::BTreeSet<String> {
    ids.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte)))
        .map(|id| format!("chrome-extension://{id}"))
        .collect()
}

pub(crate) fn extension_origins() -> std::collections::BTreeSet<String> {
    extension_origins_of(std::env::var("OMB_EXTENSION_IDS").ok().as_deref())
}

pub(crate) fn desktop_descriptor(
    environment_id: &str,
    label: String,
    platform: &str,
    version: String,
) -> Value {
    let mut descriptor = json!({
        "environmentId": environment_id,
        "label": label,
        "platform": platform,
        "version": version,
        "capabilities": {
            "remoteSessions": true,
            "moveBack": 1,
            "selfUpdate": "desktop-managed",
            "emailSignIn": false,
            "jobs": true,
        },
    });
    if !extension_origins().is_empty() {
        descriptor["capabilities"]["extension"] = json!({
            "protocol": { "min": 1, "max": 1 },
            "minExtensionVersion": "0.1.195",
            "login": true,
            "link": false,
            "emailApp": false,
            "hostedApp": false,
            "bind": true,
        });
    }
    descriptor
}

#[cfg(unix)]
pub(crate) fn hostname() -> String {
    rustix::system::uname()
        .nodename()
        .to_str()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(not(unix))]
pub(crate) fn hostname() -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_matches_the_desktop_contract() {
        let descriptor = desktop_descriptor("env-1", "My Mac".into(), "darwin", "1.2.3".into());
        assert_eq!(
            descriptor,
            json!({
                "environmentId": "env-1",
                "label": "My Mac",
                "platform": "darwin",
                "version": "1.2.3",
                "capabilities": {
                    "remoteSessions": true,
                    "moveBack": 1,
                    "selfUpdate": "desktop-managed",
                    "emailSignIn": false,
                    "jobs": true,
                },
            })
        );
    }

    #[test]
    fn label_version_and_platform_fallbacks() {
        assert_eq!(label_for(Some("  Studio "), Some("x"), "host"), "Studio");
        assert_eq!(label_for(Some(" "), Some(" Server "), "host"), "Server");
        assert_eq!(label_for(None, None, "host"), "host");
        assert_eq!(version_for(Some(" 2.0 ")), "2.0");
        assert_eq!(version_for(Some(" ")), "unknown");
        assert_eq!(version_for(None), "unknown");
        assert_eq!(platform_name("macos"), "darwin");
        assert_eq!(platform_name("windows"), "win32");
        assert_eq!(platform_name("linux"), "linux");
        assert_eq!(platform_name("plan9"), "unknown");
    }
}
