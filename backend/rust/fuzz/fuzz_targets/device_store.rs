#![no_main]

use libfuzzer_sys::fuzz_target;
use omb_backend::devices::DeviceStore;

const NOW: u64 = 1_750_000_000_000;

fn listed(store: &DeviceStore) -> String {
    let devices: Vec<_> = store.list().collect();
    serde_json::to_string(&devices).expect("listed devices serialize")
}

fuzz_target!(|data: &[u8]| {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join("devices.json"), data).unwrap();
    let Ok(mut store) = DeviceStore::open(directory.path(), NOW) else {
        return;
    };
    let before = listed(&store);
    let _ = store.authenticate("fuzz-device-token");
    let Some(first) = store
        .list()
        .next()
        .map(|device| (device.id.clone(), device.routes))
    else {
        return;
    };
    assert!(store.set_route(&first.0, first.1).unwrap());
    assert_eq!(listed(&store), before);
    drop(store);

    let mut reopened = DeviceStore::open(directory.path(), NOW + 1).unwrap();
    let loaded = listed(&reopened);
    assert!(reopened.set_route(&first.0, first.1).unwrap());
    drop(reopened);
    let again = DeviceStore::open(directory.path(), NOW + 2).unwrap();
    assert_eq!(
        listed(&again),
        loaded,
        "saved devices change on every reload"
    );
});
