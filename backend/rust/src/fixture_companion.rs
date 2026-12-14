use crate::{desktop::Desktop, protocol};
use axum::{
    Json, Router,
    extract::Path,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::IntoResponse,
    routing::{delete, post},
    serve::Listener,
};
use omb_backend::{
    companion::{HostKey, direct},
    devices::DeviceStore,
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, sync::watch};

const LAN_ENV: &str = "OMB_CONTRACT_COMPANION_LAN";

pub(super) async fn attach(
    origin: Router,
    desktop: Option<Arc<Desktop>>,
    local: SocketAddr,
    stopping: watch::Receiver<()>,
) -> io::Result<(Router, Option<LanServer>)> {
    let configured = std::env::var_os(LAN_ENV);
    let Some(directory) = std::env::var_os("OMB_CONTRACT_COMPANION_DIR") else {
        if configured.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Companion LAN requires a fixture directory",
            ));
        }
        return Ok((origin, None));
    };
    let (public, listener) = match configured {
        Some(value) => {
            if desktop.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Companion LAN requires desktop authorization",
                ));
            }
            let address = value.to_str().and_then(|value| value.parse::<SocketAddrV4>().ok())
                .filter(|address| private_lan(*address.ip()))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput,
                    "OMB_CONTRACT_COMPANION_LAN requires a private or link-local IPv4 address and port"))?;
            let listener = LanListener(TcpListener::bind(address).await?);
            (listener.local_addr()?, Some(listener))
        }
        None => (local, None),
    };
    let SocketAddr::V4(endpoint) = public else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Companion endpoint requires IPv4",
        ));
    };

    let directory = PathBuf::from(directory);
    let key = HostKey::load_standalone(&directory)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let devices = DeviceStore::open(
        &directory,
        u64::try_from(now.as_millis()).map_err(io::Error::other)?,
    )?;
    let endpoints = direct::Endpoints::new(
        endpoint,
        std::env::var("OMB_COMPANION_NAME").ok().as_deref(),
        std::env::var("OMB_APP_VERSION").ok().as_deref(),
    );
    let app = origin.clone();
    let shutdown = stopping.clone();
    let (transport, control) = direct::router(key, devices, endpoints, move |session| {
        direct::origin::serve(session, app.clone(), shutdown.clone())
    });
    let origin = origin.merge(transport.clone());
    let origin = match desktop {
        Some(desktop) => origin.merge(owner_routes(desktop, control)),
        None => origin,
    };
    let lan = listener.map(|listener| LanServer {
        listener,
        transport,
        stopping,
    });
    Ok((origin, lan))
}

fn owner_routes(desktop: Arc<Desktop>, control: direct::Control) -> Router {
    let pairing_owner = desktop.clone();
    let pairing = control.clone();
    Router::new()
        .route(
            "/__contract/companion/pairing",
            post(move |headers: HeaderMap| async move {
                if let Err(refusal) = pairing_owner.authorize_fixture_write(&headers) {
                    return protocol::refusal_response(refusal);
                }
                let mut response = match pairing.open_pairing() {
                    Ok(invitation) => (StatusCode::CREATED, Json(invitation)).into_response(),
                    Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                };
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("private, no-store"),
                );
                response
            }),
        )
        .route(
            "/__contract/companion/devices/{id}",
            delete(
                move |Path(id): Path<String>, headers: HeaderMap| async move {
                    if let Err(refusal) = desktop.authorize_fixture_write(&headers) {
                        return protocol::refusal_response(refusal);
                    }
                    match control.revoke(&id) {
                        Ok(true) => StatusCode::NO_CONTENT,
                        Ok(false) => StatusCode::NOT_FOUND,
                        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
                    }
                    .into_response()
                },
            ),
        )
}

pub(super) struct LanServer {
    listener: LanListener,
    transport: Router,
    stopping: watch::Receiver<()>,
}

impl LanServer {
    pub(super) async fn serve(mut self) -> io::Result<()> {
        axum::serve(
            omb_backend::write_deadline::DeadlineListener(self.listener),
            self.transport,
        )
        .with_graceful_shutdown(async move {
            let _ = self.stopping.changed().await;
        })
        .await
    }
}

struct LanListener(TcpListener);

fn private_lan(address: Ipv4Addr) -> bool {
    address.is_private() || address.is_link_local()
}

impl Listener for LanListener {
    type Io = tokio::net::TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (io, address) = Listener::accept(&mut self.0).await;
            if matches!(address, SocketAddr::V4(peer) if private_lan(*peer.ip())) {
                return (io, address);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_admission_uses_only_pinned_ipv4_ranges() {
        for value in [
            "10.0.0.7",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.2",
            "169.254.12.4",
        ] {
            assert!(private_lan(value.parse().unwrap()), "{value}");
        }
        for value in [
            "0.0.0.0",
            "127.0.0.1",
            "100.64.0.5",
            "172.32.0.1",
            "169.253.2.1",
            "8.8.8.8",
        ] {
            assert!(!private_lan(value.parse().unwrap()), "{value}");
        }
    }
}
