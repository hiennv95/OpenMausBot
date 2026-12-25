#[cfg(feature = "companion-direct")]
pub mod direct;
pub mod yamux;

pub const MESSAGE_BODY_LIMIT: usize = 8192;
pub const DATA_MESSAGE_BODY_LIMIT: usize = MESSAGE_BODY_LIMIT + 6 * 100 * 1024 + 512;
pub const MESSAGE_BODY_ERROR: &str = "fixture requires a plain text message";

use crate::devices::{DeviceStore, PublicDevice};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use p256::{
    FieldBytes, PublicKey, SecretKey, ecdh::SharedSecret, elliptic_curve::sec1::ToSec1Point,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use snow::{
    Builder, Error, TransportState,
    params::{CipherChoice, DHChoice, HashChoice, NoiseParams},
    resolvers::{CryptoResolver, RingResolver},
    types::{Cipher, Dh, Hash, Random},
};
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Arc,
};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const PROTOCOL: &str = "Noise_NKpsk0_P256_AESGCM_SHA256";
const PUBLIC_BYTES: usize = 65;
const TAG_BYTES: usize = 16;
const MAX_HANDSHAKE_PAYLOAD: usize = 512;
const MAX_HANDSHAKE_BYTES: usize = PUBLIC_BYTES + TAG_BYTES + MAX_HANDSHAKE_PAYLOAD;
const MAX_RECORD_BYTES: usize = 65535;
const NONCE_LIMIT: u64 = 1 << 32;
const MAX_CANDIDATES: usize = 22;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Relay,
    Direct,
}

impl Transport {
    fn prologue(self) -> &'static [u8] {
        match self {
            Self::Relay => b"omb-e2e/1\x00\x01",
            Self::Direct => b"omb-e2e/1\x00\x02",
        }
    }
}

/// Security invariant: the object keys a paired phone must never receive, matched by decoded name at any depth.
pub const WITHHELD_KEYS: [&str; 4] = ["resumeCursors", "sshAlias", "vpsAlias", "vpsAliases"];

/// Removes the desktop-private fields that a paired phone must never receive.
pub fn scrub(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for key in WITHHELD_KEYS {
                fields.shift_remove(key);
            }
            fields.values_mut().for_each(scrub);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(scrub),
        _ => {}
    }
}

pub struct HostKey {
    secret: SecretKey,
    public: [u8; PUBLIC_BYTES],
    protocol: NoiseParams,
}

impl HostKey {
    pub fn load_standalone(directory: &Path) -> io::Result<Self> {
        Self::load(&directory.join("e2e-key.json"))
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        const MAX_KEY_FILE_BYTES: u64 = 4096;

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct KeyFile {
            v: f64,
            private_key: String,
        }

        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid Companion host key");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            )
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(invalid());
        }

        let mut contents = Zeroizing::new(Vec::new());
        file.take(MAX_KEY_FILE_BYTES + 1)
            .read_to_end(&mut contents)?;
        if contents.len() as u64 > MAX_KEY_FILE_BYTES {
            return Err(invalid());
        }
        let key: KeyFile = serde_json::from_slice(&contents).map_err(|_| invalid())?;
        let private_text = Zeroizing::new(key.private_key);
        if key.v != 1.0 || private_text.len() != 43 {
            return Err(invalid());
        }
        let mut private = Zeroizing::new([0; 32]);
        URL_SAFE_NO_PAD
            .decode_slice(private_text.as_bytes(), private.as_mut())
            .map_err(|_| invalid())?;
        Self::from_private(&private).ok_or_else(invalid)
    }

    pub fn from_private(private: &[u8; 32]) -> Option<Self> {
        let secret = SecretKey::from_slice(private).ok()?;
        let public = public_bytes(&secret);
        Some(Self {
            secret,
            public,
            protocol: PROTOCOL.parse().ok()?,
        })
    }

    pub fn public_key(&self) -> &[u8; PUBLIC_BYTES] {
        &self.public
    }

    pub fn accept_device<'a>(
        &self,
        store: &'a DeviceStore,
        transport: Transport,
        message: &[u8],
    ) -> Option<Accepted<&'a PublicDevice>> {
        let credentials = store.noise_credentials(transport == Transport::Direct);
        self.accept(transport, message, credentials, |builder| builder)
    }

    #[cfg(feature = "companion-direct")]
    fn accept_direct<'a>(
        &self,
        store: &'a mut DeviceStore,
        now: u64,
        message: &[u8],
    ) -> Option<Accepted<Option<&'a str>>> {
        let pairs: Vec<_> = store.pairing_hashes(now).map(|hash| (None, hash)).collect();
        let devices = store
            .noise_credentials(true)
            .map(|(device, hash)| (Some(device.id.as_str()), hash));
        self.accept(
            Transport::Direct,
            message,
            devices.chain(pairs),
            |builder| builder,
        )
    }

    fn accept<Id>(
        &self,
        transport: Transport,
        message: &[u8],
        credentials: impl Iterator<Item = (Id, [u8; 32])>,
        configure: impl for<'a> Fn(Builder<'a>) -> Builder<'a>,
    ) -> Option<Accepted<Id>> {
        if !(PUBLIC_BYTES + TAG_BYTES..=MAX_HANDSHAKE_BYTES).contains(&message.len())
            || message[0] != 4
        {
            return None;
        }
        let remote_bytes: [u8; PUBLIC_BYTES] = message[..PUBLIC_BYTES].try_into().ok()?;
        let mut credentials = credentials.peekable();
        credentials.peek()?;
        let keys = Arc::new(HandshakeKeys::new(self, remote_bytes)?);
        let key_id = Sha256::digest(keys.static_public);
        let mut matched = None;
        let mut plain = Zeroizing::new([0; MAX_HANDSHAKE_PAYLOAD]);
        for (index, (device, credential)) in credentials.enumerate() {
            if index == MAX_CANDIDATES {
                return None;
            }
            let mut mac = Hmac::<Sha256>::new_from_slice(&credential).ok()?;
            mac.update(b"omb-e2e psk v1");
            mac.update(&key_id[..16]);
            let psk = mac.finalize().into_bytes().into();
            let builder =
                Builder::with_resolver(self.protocol.clone(), Box::new(Resolver(keys.clone())))
                    .local_private_key(keys.static_private.as_ref())
                    .ok()?
                    .prologue(transport.prologue())
                    .ok()?
                    .psk(0, &psk)
                    .ok()?;
            let mut handshake = configure(builder).build_responder().ok()?;
            // Try every candidate so timing does not reveal the position of the matched device.
            if let Ok(written) = handshake.read_message(message, plain.as_mut())
                && matched.is_none()
            {
                matched = Some((device, handshake, Zeroizing::new(plain[..written].to_vec())));
            }
        }
        let (device, mut handshake, plain) = matched?;
        let conn = parse_conn(&plain)?;
        let payload = serde_json::to_vec(&Reply { v: 1, conn }).ok()?;
        let mut message = vec![0; PUBLIC_BYTES + TAG_BYTES + payload.len()];
        let written = handshake.write_message(&payload, &mut message).ok()?;
        message.truncate(written);
        Some(Accepted {
            device,
            message,
            session: Session(Some(handshake.into_transport_mode().ok()?)),
        })
    }
}

#[derive(Serialize)]
struct Reply {
    v: u8,
    conn: String,
}

fn parse_conn(payload: &[u8]) -> Option<String> {
    let payload = String::from_utf8_lossy(payload);
    let fields: BTreeMap<String, &RawValue> = serde_json::from_str(&payload).ok()?;
    if serde_json::from_str::<f64>(fields.get("v")?.get()).ok()? != 1.0 {
        return None;
    }
    if let Some(app) = fields.get("app")
        && !valid_app(app.get())
    {
        return None;
    }
    let conn: String = serde_json::from_str(fields.get("conn")?.get()).ok()?;
    (URL_SAFE_NO_PAD.decode(&conn).ok()?.len() == 16).then_some(conn)
}

fn valid_app(raw: &str) -> bool {
    let Some(raw) = raw.strip_prefix('"').and_then(|raw| raw.strip_suffix('"')) else {
        return false;
    };
    // JSON.parse counts UTF-16 units, including separately escaped surrogate halves.
    let mut count = 0;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.next() == Some('u') {
            chars.by_ref().take(4).for_each(drop);
        }
        count += ch.len_utf16();
    }
    count <= 40
}

pub struct Accepted<Device> {
    pub device: Device,
    pub message: Vec<u8>,
    pub session: Session,
}

pub struct Session(Option<TransportState>);

impl Session {
    pub fn seal(&mut self, plaintext: &[u8]) -> Option<Vec<u8>> {
        let mut state = self.0.take()?;
        if plaintext.len() > MAX_RECORD_BYTES - TAG_BYTES || state.sending_nonce() >= NONCE_LIMIT {
            return None;
        }
        let mut record = vec![0; plaintext.len() + TAG_BYTES];
        let written = state.write_message(plaintext, &mut record).ok()?;
        record.truncate(written);
        self.0 = Some(state);
        Some(record)
    }

    pub fn open(&mut self, record: &[u8]) -> Option<Vec<u8>> {
        let mut state = self.0.take()?;
        if !(TAG_BYTES..=MAX_RECORD_BYTES).contains(&record.len())
            || state.receiving_nonce() >= NONCE_LIMIT
        {
            return None;
        }
        let mut plaintext = vec![0; record.len() - TAG_BYTES];
        let written = state.read_message(record, &mut plaintext).ok()?;
        plaintext.truncate(written);
        self.0 = Some(state);
        Some(plaintext)
    }
}

struct HandshakeKeys {
    static_shared: SharedSecret,
    static_private: Zeroizing<FieldBytes>,
    static_public: [u8; PUBLIC_BYTES],
    remote: PublicKey,
    remote_bytes: [u8; PUBLIC_BYTES],
}

impl HandshakeKeys {
    fn new(host: &HostKey, remote_bytes: [u8; PUBLIC_BYTES]) -> Option<Self> {
        let remote = PublicKey::from_sec1_bytes(&remote_bytes).ok()?;
        Some(Self {
            static_shared: agree(&host.secret, &remote),
            static_private: Zeroizing::new(host.secret.to_bytes()),
            static_public: host.public,
            remote,
            remote_bytes,
        })
    }
}

struct Resolver(Arc<HandshakeKeys>);

impl CryptoResolver for Resolver {
    fn resolve_rng(&self) -> Option<Box<dyn Random>> {
        RingResolver.resolve_rng()
    }

    fn resolve_dh(&self, choice: &DHChoice) -> Option<Box<dyn Dh>> {
        matches!(choice, DHChoice::P256).then(|| {
            Box::new(P256Dh {
                keys: self.0.clone(),
                local: None,
            }) as Box<dyn Dh>
        })
    }

    fn resolve_hash(&self, choice: &HashChoice) -> Option<Box<dyn Hash>> {
        RingResolver.resolve_hash(choice)
    }

    fn resolve_cipher(&self, choice: &CipherChoice) -> Option<Box<dyn Cipher>> {
        RingResolver.resolve_cipher(choice)
    }
}

struct P256Dh {
    keys: Arc<HandshakeKeys>,
    local: Option<LocalKey>,
}

enum LocalKey {
    Static,
    Ephemeral {
        private: Zeroizing<[u8; 32]>,
        public: [u8; PUBLIC_BYTES],
    },
}

impl Dh for P256Dh {
    fn name(&self) -> &'static str {
        "P256"
    }

    fn pub_len(&self) -> usize {
        PUBLIC_BYTES
    }

    fn priv_len(&self) -> usize {
        32
    }

    fn dh_len(&self) -> usize {
        32
    }

    fn set(&mut self, private: &[u8]) {
        self.local = Some(
            if bool::from(private.ct_eq(self.keys.static_private.as_ref())) {
                LocalKey::Static
            } else {
                let secret = SecretKey::from_slice(private).expect("validated P-256 scalar");
                LocalKey::Ephemeral {
                    private: Zeroizing::new(
                        private.try_into().expect("validated P-256 scalar size"),
                    ),
                    public: public_bytes(&secret),
                }
            },
        );
    }

    fn generate(&mut self, rng: &mut dyn Random) -> Result<(), Error> {
        let mut bytes = Zeroizing::new([0; 32]);
        loop {
            rng.try_fill_bytes(bytes.as_mut())?;
            if let Ok(secret) = SecretKey::from_slice(bytes.as_ref()) {
                self.local = Some(LocalKey::Ephemeral {
                    private: bytes,
                    public: public_bytes(&secret),
                });
                return Ok(());
            }
        }
    }

    fn pubkey(&self) -> &[u8] {
        match self.local.as_ref().expect("initialized P-256 key") {
            LocalKey::Static => &self.keys.static_public,
            LocalKey::Ephemeral { public, .. } => public,
        }
    }

    fn privkey(&self) -> &[u8] {
        match self.local.as_ref().expect("initialized P-256 key") {
            LocalKey::Static => self.keys.static_private.as_ref(),
            LocalKey::Ephemeral { private, .. } => private.as_ref(),
        }
    }

    fn dh(&self, public: &[u8], out: &mut [u8]) -> Result<(), Error> {
        if public != self.keys.remote_bytes {
            return Err(Error::Dh);
        }
        let out = &mut out[..self.dh_len()];
        match self.local.as_ref().ok_or(Error::Dh)? {
            LocalKey::Static => out.copy_from_slice(self.keys.static_shared.raw_secret_bytes()),
            LocalKey::Ephemeral { private, .. } => {
                let secret = SecretKey::from_slice(private.as_ref()).map_err(|_| Error::Dh)?;
                out.copy_from_slice(agree(&secret, &self.keys.remote).raw_secret_bytes());
            }
        }
        Ok(())
    }
}

fn agree(private: &SecretKey, public: &PublicKey) -> SharedSecret {
    p256::ecdh::diffie_hellman(private.to_nonzero_scalar(), public.as_affine())
}

fn public_bytes(secret: &SecretKey) -> [u8; PUBLIC_BYTES] {
    let point = secret.public_key().to_sec1_point(false);
    point
        .as_bytes()
        .try_into()
        .expect("uncompressed P-256 point")
}

#[cfg(test)]
mod tests;
