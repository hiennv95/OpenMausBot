//! The relay connection key and the relay phone list, for the differential test that gives pinned Node the same folders.
//! `key <dir>`: the key's public half (base64url), creating it as `phoneRelayKey` does; exits 1 when the file is not a key.
//! `phones <dir>`: the phone ids read back, as JSON. `write-phones <dir> <ids as JSON>`: writes the list.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use omb_backend::phone_relay::{RelayPhones, relay_key};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let directory = Path::new(&args[1]);
    match args[0].as_str() {
        "key" => match relay_key(directory) {
            Ok(key) => println!("{}", URL_SAFE_NO_PAD.encode(key.public_key())),
            Err(_) => std::process::exit(1),
        },
        "phones" => println!("{}", serde_json::json!(RelayPhones::read(directory).ids())),
        "write-phones" => {
            let ids: Vec<String> = serde_json::from_str(&args[2]).expect("ids");
            let mut phones = RelayPhones::default();
            for id in ids {
                phones.add(id);
            }
            phones.write(directory).expect("write");
        }
        other => panic!("unknown command {other}"),
    }
}
