//! One driver per instance for the life of the process, so a conversation's sent history stays with it.
use super::provider::Provider;
use super::{Config, Driver, Engine, Host, run};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

/// Security: a driver is rebuilt, its kept history with it, as soon as anything that says where a request goes, with
/// which key or under which settings changes. Nothing kept for one address can reach another.
#[derive(Default)]
pub struct Drivers(Mutex<HashMap<String, ([u8; 32], Arc<Driver>)>>);

fn fingerprint(host: &Host, engine: Engine, config: &Config) -> [u8; 32] {
    let (address, key) = Provider::resolve(host, engine, config)
        .map(|provider| (provider.url, provider.key))
        .unwrap_or_default();
    let env: Vec<_> = host.env.iter().collect();
    let instance_env: Vec<_> = host.instance_env.iter().collect();
    let settings = json!([
        engine.kind(),
        config.0,
        env,
        instance_env,
        host.home,
        host.augmented_path,
        host.max_turn_tool_calls,
        address,
        key,
    ]);
    Sha256::digest(settings.to_string().as_bytes()).into()
}

impl Drivers {
    pub fn driver(&self, host: Host, engine: Engine, config: Config) -> Arc<Driver> {
        let fingerprint = fingerprint(&host, engine, &config);
        let mut kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((built, driver)) = kept.get(&host.instance_id)
            && *built == fingerprint
        {
            return driver.clone();
        }
        let instance = host.instance_id.clone();
        let driver = Arc::new(Driver {
            shared: Arc::new(run::Shared::new(host, engine, config)),
        });
        kept.insert(instance, (fingerprint, driver.clone()));
        driver
    }

    /// Drops what these deleted conversations sent their models.
    pub fn forget(&self, threads: &[String]) {
        let kept = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, driver) in kept.values() {
            driver.shared.forget(threads);
        }
    }
}
