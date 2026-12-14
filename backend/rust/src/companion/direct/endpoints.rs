use super::State;
use crate::devices::{DeviceRoute, PairingWindow};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use serde_json::{Value, json};
use std::net::SocketAddrV4;

pub struct Endpoints {
    host: String,
    name: String,
    candidates: [Candidate; 1],
    version: Option<String>,
}

#[derive(Serialize)]
struct Candidate {
    url: String,
    kind: &'static str,
    priority: u16,
}

#[derive(Serialize)]
pub(super) struct EndpointList<'a> {
    #[serde(rename = "serverName")]
    name: &'a str,
    endpoints: &'a [Candidate],
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<&'a str>,
    e2e: Descriptor,
}

#[derive(Serialize)]
pub(super) struct PairingEndpoint<'a> {
    #[serde(rename = "serverName")]
    name: &'a str,
    hosts: [&'a str; 1],
    endpoints: &'a [Candidate],
    e2e: Descriptor,
}

#[derive(Serialize)]
struct Descriptor {
    v: u8,
    k: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    routes: Option<DeviceRoute>,
}

impl Endpoints {
    pub fn new(address: SocketAddrV4, name: Option<&str>, version: Option<&str>) -> Self {
        let name = name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or("OpenMausBot");
        let version = version.filter(|version| {
            regex::Regex::new(r"^[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}(?:-[0-9A-Za-z.-]{1,64})?(?:\+[0-9A-Za-z.-]{1,64})?$")
                .expect("valid release version pattern")
                .is_match(version)
        });
        let host = address.ip().to_string();
        let url = if address.port() == 80 {
            format!("http://{host}")
        } else {
            format!("http://{address}")
        };
        Self {
            host,
            name: name.chars().take(200).collect(),
            candidates: [Candidate {
                url,
                kind: "lan",
                priority: 200,
            }],
            version: version.map(str::to_owned),
        }
    }
}

impl State {
    pub(super) fn endpoint_list(&self, route: DeviceRoute) -> EndpointList<'_> {
        EndpointList {
            name: &self.endpoints.name,
            endpoints: &self.endpoints.candidates,
            version: self.endpoints.version.as_deref(),
            e2e: self.descriptor(route),
        }
    }

    pub(super) fn pairing_endpoint(&self, route: DeviceRoute) -> PairingEndpoint<'_> {
        PairingEndpoint {
            name: &self.endpoints.name,
            hosts: [&self.endpoints.host],
            endpoints: &self.endpoints.candidates,
            e2e: self.descriptor(route),
        }
    }

    pub(super) fn invitation(&self, window: &PairingWindow) -> Value {
        json!({
            "code": window.code(),
            "token": window.token(),
            "pairing": { "code": window.code(), "token": window.token(), "expiresAt": window.expires_at },
            "hosts": [self.endpoints.host],
            "endpoints": self.endpoints.candidates,
            "e2e": { "descriptor": self.descriptor(DeviceRoute::Any) }
        })
    }

    fn descriptor(&self, route: DeviceRoute) -> Descriptor {
        Descriptor {
            v: 1,
            k: URL_SAFE_NO_PAD.encode(self.key.public_key()),
            routes: (route == DeviceRoute::Local).then_some(route),
        }
    }
}
