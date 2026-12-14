use super::{DeviceRoute, DeviceStore, PublicDevice, StoredDevice, clean_name, timestamp};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::io;
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

const TTL_MS: u64 = 120_000;
const ATTEMPTS: u8 = 5;
const MAX_DEVICES: usize = 20;
const CODE_RANGE: u32 = 1_000_000;

#[derive(Default)]
pub(super) struct Pairing {
    windows: Vec<PairingWindow>,
    replay: Option<Replay>,
}

pub struct PairingWindow {
    code: Zeroizing<String>,
    token: Zeroizing<String>,
    pub expires_at: u64,
    pub attempts_left: u8,
}

impl PairingWindow {
    pub fn code(&self) -> &str {
        &self.code
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

struct Replay {
    request_id: String,
    credential_hash: [u8; 32],
    expires_at: u64,
    receipt: PairingReceipt,
}

#[derive(Clone)]
pub struct PairingReceipt {
    pub device: PublicDevice,
    token: Zeroizing<String>,
}

impl PairingReceipt {
    pub fn token(&self) -> &str {
        &self.token
    }
}

pub struct PairingRedemption {
    pub receipt: PairingReceipt,
    pub registration: PairingRegistration,
}

pub enum PairingRegistration {
    Created { replaced_device: Option<String> },
    Replay,
}

#[derive(Debug)]
pub enum PairingError {
    NotOpen,
    TooMany,
    WrongCredential,
    DeviceLimit,
    Failed(io::Error),
}

impl PairingError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotOpen => "pairing_not_open",
            Self::TooMany => "pairing_too_many",
            Self::WrongCredential => "pairing_code_wrong",
            Self::DeviceLimit => "pairing_device_limit",
            Self::Failed(_) => "pairing_failed",
        }
    }
}

impl Pairing {
    fn expire(&mut self, now: u64) {
        self.windows.retain(|window| window.expires_at > now);
        if self
            .replay
            .as_ref()
            .is_some_and(|entry| entry.expires_at <= now)
        {
            self.replay = None;
        }
    }
}

impl DeviceStore {
    #[cfg(feature = "companion-direct")]
    pub(crate) fn pairing_hashes(&mut self, now: u64) -> impl Iterator<Item = [u8; 32]> + '_ {
        self.pairing.expire(now);
        self.pairing
            .windows
            .iter()
            .map(|window| Sha256::digest(window.token.as_bytes()).into())
    }

    pub fn pairing(&mut self, now: u64) -> Option<&PairingWindow> {
        self.pairing.expire(now);
        self.pairing.windows.first()
    }

    pub fn open_pairing(&mut self, now: u64) -> io::Result<&PairingWindow> {
        let window = new_window(now)?;
        self.pairing.windows.clear();
        self.pairing.replay = None;
        self.pairing.windows.push(window);
        Ok(&self.pairing.windows[0])
    }

    pub fn renew_pairing(&mut self, now: u64) -> io::Result<&PairingWindow> {
        let window = new_window(now)?;
        self.pairing.expire(now);
        self.pairing.windows.truncate(1);
        self.pairing.windows.insert(0, window);
        Ok(&self.pairing.windows[0])
    }

    pub fn close_pairing(&mut self, expected_token: Option<&str>, now: u64) -> bool {
        self.pairing.expire(now);
        if let Some(token) = expected_token {
            let matching = self
                .pairing
                .windows
                .iter()
                .position(|window| bool::from(window.token.as_bytes().ct_eq(token.as_bytes())));
            match matching {
                Some(0) => {}
                Some(index) => {
                    self.pairing.windows.remove(index);
                    return true;
                }
                None => return false,
            }
        }
        self.pairing.windows.clear();
        self.pairing.replay = None;
        true
    }

    pub fn redeem_pairing(
        &mut self,
        credential: &str,
        name: &str,
        request_id: Option<&str>,
        replaces_token: Option<&str>,
        now: u64,
    ) -> Result<PairingRedemption, PairingError> {
        self.redeem(credential, name, request_id, replaces_token, now, false)
    }

    #[cfg(feature = "companion-direct")]
    pub(crate) fn redeem_encrypted_pairing(
        &mut self,
        credential: &str,
        name: &str,
        request_id: Option<&str>,
        replaces_token: Option<&str>,
        now: u64,
    ) -> Result<PairingRedemption, PairingError> {
        self.redeem(credential, name, request_id, replaces_token, now, true)
    }

    fn redeem(
        &mut self,
        credential: &str,
        name: &str,
        request_id: Option<&str>,
        replaces_token: Option<&str>,
        now: u64,
        encrypted: bool,
    ) -> Result<PairingRedemption, PairingError> {
        self.pairing.expire(now);
        let request_id = request_id.filter(|id| {
            (16..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        });
        let credential_hash: [u8; 32] = Sha256::digest(credential.as_bytes()).into();
        if let (Some(id), Some(replay)) = (request_id, &self.pairing.replay) {
            let matches = replay.request_id.as_bytes().ct_eq(id.as_bytes())
                & replay.credential_hash.ct_eq(&credential_hash);
            if bool::from(matches) {
                let receipt = replay.receipt.clone();
                if encrypted
                    && !self
                        .mark_encrypted(&receipt.device.id, now)
                        .map_err(PairingError::Failed)?
                {
                    return Err(PairingError::NotOpen);
                }
                return Ok(PairingRedemption {
                    receipt,
                    registration: PairingRegistration::Replay,
                });
            }
        }
        if self.pairing.windows.is_empty() {
            return Err(PairingError::NotOpen);
        }
        let expires_at = self.pairing.windows.iter().find_map(|window| {
            let presented = credential.as_bytes();
            let matches =
                window.code.as_bytes().ct_eq(presented) | window.token.as_bytes().ct_eq(presented);
            bool::from(matches).then_some(window.expires_at)
        });
        let Some(expires_at) = expires_at else {
            for window in &mut self.pairing.windows {
                window.attempts_left -= 1;
            }
            if self
                .pairing
                .windows
                .iter()
                .any(|window| window.attempts_left == 0)
            {
                self.close_pairing(None, now);
                return Err(PairingError::TooMany);
            }
            return Err(PairingError::WrongCredential);
        };

        let replaced = replaces_token.and_then(|token| self.authenticate(token));
        if self.devices.len() - usize::from(replaced.is_some()) >= MAX_DEVICES {
            return Err(PairingError::DeviceLimit);
        }
        let routes = replaced.map_or(DeviceRoute::Any, |device| device.routes);
        let replaced_device = replaced.map(|device| device.id.clone());
        self.pairing.windows.clear();

        let time = timestamp(now).map_err(PairingError::Failed)?;
        let token = new_token("omb_").map_err(PairingError::Failed)?;
        let device = PublicDevice {
            id: Uuid::new_v4().to_string(),
            name: clean_name(name),
            created_at: time.clone(),
            last_seen_at: time,
            cloud_desktop_access: false,
            browser_control_access: false,
            routes,
            e2e_at: None,
        };
        let mut next = self.devices.clone();
        if let Some(id) = &replaced_device {
            next.retain(|row| &row.public.id != id);
        }
        let mut persisted = device.clone();
        if encrypted {
            persisted.e2e_at = Some(persisted.created_at.clone());
        }
        next.push(StoredDevice {
            public: persisted,
            token_hash: format!("{:x}", Sha256::digest(token.as_bytes())),
        });
        self.commit(next).map_err(PairingError::Failed)?;

        let receipt = PairingReceipt { device, token };
        if let Some(id) = request_id {
            self.pairing.replay = Some(Replay {
                request_id: id.to_owned(),
                credential_hash,
                expires_at,
                receipt: receipt.clone(),
            });
        }
        Ok(PairingRedemption {
            receipt,
            registration: PairingRegistration::Created { replaced_device },
        })
    }
}

fn new_window(now: u64) -> io::Result<PairingWindow> {
    let expires_at = now
        .checked_add(TTL_MS)
        .ok_or_else(|| io::Error::other("pairing expiry overflow"))?;
    let code = loop {
        let mut random = [0; 4];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let random = u32::from_ne_bytes(random);
        if random < u32::MAX - u32::MAX % CODE_RANGE {
            break Zeroizing::new(format!("{:06}", random % CODE_RANGE));
        }
    };
    Ok(PairingWindow {
        code,
        token: new_token("omb_pair_")?,
        expires_at,
        attempts_left: ATTEMPTS,
    })
}

fn new_token(prefix: &str) -> io::Result<Zeroizing<String>> {
    let mut random = Zeroizing::new([0; 32]);
    getrandom::fill(random.as_mut()).map_err(io::Error::other)?;
    let mut token = Zeroizing::new(String::with_capacity(prefix.len() + 43));
    token.push_str(prefix);
    URL_SAFE_NO_PAD.encode_string(random.as_ref(), &mut token);
    Ok(token)
}
