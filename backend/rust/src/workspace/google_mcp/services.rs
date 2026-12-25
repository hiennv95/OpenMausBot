//! Google's own hosted MCP servers, one per service, as pinned Node lists them (shared/google-mcp.ts, "Configure the
//! Google MCP servers", checked 2026-12-12). This backend never contacts them: each address is compared with saved entries.

pub(super) struct Service {
    pub id: &'static str,
    /// Google's own name for it, never translated.
    pub label: &'static str,
    pub url: &'static str,
    scopes: &'static [&'static str],
}

impl Service {
    pub fn name(&self) -> String {
        format!("google-{}", self.id)
    }

    pub fn scopes(&self) -> Vec<String> {
        self.scopes
            .iter()
            .map(|scope| format!("{SCOPE_PREFIX}{scope}"))
            .collect()
    }
}

const SCOPE_PREFIX: &str = "https://www.googleapis.com/auth/";

/// Where the one Google sign-in is kept in the sign-in store, and the address it is bound to.
pub(super) const ACCOUNT_KEY: &str = "google:account";
pub(super) const ACCOUNT_URL: &str = "https://accounts.google.com/";

const DRIVE: [&str; 2] = ["drive.readonly", "drive.file"];

pub(super) const SERVICES: [Service; 9] = [
    Service {
        id: "gmail",
        label: "Gmail",
        url: "https://gmailmcp.googleapis.com/mcp/v1",
        scopes: &["gmail.readonly", "gmail.compose", "gmail.modify"],
    },
    Service {
        id: "calendar",
        label: "Calendar",
        url: "https://calendarmcp.googleapis.com/mcp/v1",
        scopes: &[
            "calendar.calendarlist.readonly",
            "calendar.events.freebusy",
            "calendar.events.readonly",
            "calendar.events",
        ],
    },
    Service {
        id: "drive",
        label: "Drive",
        url: "https://drivemcp.googleapis.com/mcp/v1",
        scopes: &DRIVE,
    },
    Service {
        id: "docs",
        label: "Docs",
        url: "https://docsmcp.googleapis.com/mcp/v1",
        scopes: &[DRIVE[0], DRIVE[1], "documents.readonly", "documents"],
    },
    Service {
        id: "sheets",
        label: "Sheets",
        url: "https://sheetsmcp.googleapis.com/mcp/v1",
        scopes: &[DRIVE[0], DRIVE[1], "spreadsheets.readonly", "spreadsheets"],
    },
    Service {
        id: "slides",
        label: "Slides",
        url: "https://slidesmcp.googleapis.com/mcp/v1",
        scopes: &[
            DRIVE[0],
            DRIVE[1],
            "presentations.readonly",
            "presentations",
        ],
    },
    Service {
        id: "tasks",
        label: "Tasks",
        url: "https://tasksmcp.googleapis.com/mcp/v1",
        scopes: &["tasks.readonly", "tasks"],
    },
    Service {
        id: "chat",
        label: "Chat",
        url: "https://chatmcp.googleapis.com/mcp/v1",
        scopes: &[
            "chat.spaces.readonly",
            "chat.memberships.readonly",
            "chat.messages.readonly",
            "chat.messages.create",
            "chat.users.readstate",
            "chat.users.spacesettings",
        ],
    },
    Service {
        id: "contacts",
        label: "Contacts",
        url: "https://people.googleapis.com/mcp/v1",
        scopes: &[
            "directory.readonly",
            "userinfo.profile",
            "contacts.readonly",
        ],
    },
];

/// `mcpOAuthRedirectUri(GOOGLE_ACCOUNT_URL)`: the loopback port is FNV-1a of the address, so the return address a person
/// registers on their own Google app never changes.
pub(super) fn redirect_uri() -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in ACCOUNT_URL.bytes() {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!(
        "http://127.0.0.1:{}/mcp-oauth/callback",
        20_000 + hash % 20_000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_scopes_are_nodes() {
        assert_eq!(SERVICES[0].name(), "google-gmail");
        assert_eq!(
            SERVICES[3].scopes()[0],
            "https://www.googleapis.com/auth/drive.readonly"
        );
        assert!(redirect_uri().starts_with("http://127.0.0.1:"));
    }
}
