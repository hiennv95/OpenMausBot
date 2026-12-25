//! What an engine process inherits.

use super::Host;
use super::spec::Spec;
use crate::engine::claude_invocation::{Entries, strip_credentials};
use crate::engine::droid_catalog;

/// Security: the server's environment with the instance's over it, less every workspace and provider credential the
/// engine does not sign in with.
pub(super) fn child_env(host: &Host, spec: &Spec) -> Entries<String> {
    let mut env = host.env.clone();
    for (key, value) in host.instance_env.iter() {
        env.set(key, value.clone());
    }
    env.set("PATH", host.augmented_path.clone());
    let kept: Vec<(&str, String)> = spec
        .keep
        .iter()
        .filter_map(|name| Some((*name, env.get(name)?.clone())))
        .collect();
    strip_credentials(&mut env);
    for (name, value) in kept {
        env.set(name, value);
    }
    droid_catalog::child_env(&env, None, host.usage_data)
}
