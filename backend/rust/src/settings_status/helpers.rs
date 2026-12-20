use crate::js_data::trim;
use crate::settings_credentials::{credential_configured, setting};
use serde_json::{Value, json};
use url::{Host, Url};

const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1";

pub(super) fn status(config: &Value, env: &impl Fn(&str) -> Option<String>) -> (Value, Value) {
    let decider = &config["decider"];
    let text = |name: &str| decider[name].as_str().map(trim).unwrap_or_default();
    let key = |name, var| setting(decider, name, var, env);
    let has = |section: &str, name: &str, var: &str| {
        credential_configured(setting(&config[section], name, var, env).as_deref())
    };
    let own_jev = key("key", "OMB_JEV_API_KEY");
    let own_jev = own_jev.as_deref().map(trim).filter(|key| !key.is_empty());
    let own_workers =
        credential_configured(key("workersAiToken", "OMB_WORKERS_AI_TOKEN").as_deref());
    let own_router =
        credential_configured(key("openrouterKey", "OMB_OPENROUTER_DECIDER_KEY").as_deref());
    let workers_account = text("workersAiAccountId");
    let workers = own_workers
        && workers_account.len() == 32
        && workers_account.bytes().all(|byte| byte.is_ascii_hexdigit());
    let router_url = text("openrouterBaseUrl");
    let shared_router = (router_url.is_empty() || router_url == OPENROUTER_URL)
        && has("openrouter", "key", "OMB_OPENROUTER_API_KEY");
    let router = own_router || shared_router;
    let gemini = has("tts", "geminiKey", "OMB_GEMINI_API_KEY")
        || has("imageGen", "geminiKey", "OMB_GEMINI_IMAGE_KEY");
    let included_key = env("OMB_CLOUD_DECIDER_TOKEN");
    let included_jev = included_key
        .as_deref()
        .map(trim)
        .filter(|key| !key.is_empty())
        .filter(|_| {
            env("OMB_CLOUD_DECIDER_URL")
                .is_some_and(|url| !trim(&url).trim_end_matches('/').is_empty())
        });

    let custom_url = text("customBaseUrl");
    let parsed_custom = Url::parse(custom_url)
        .ok()
        .filter(|url| url.username().is_empty() && url.password().is_none());
    let custom = credential_configured(key("customKey", "OMB_CUSTOM_DECIDER_KEY").as_deref())
        && parsed_custom
            .as_ref()
            .is_some_and(|url| match url.scheme() {
                "https" => true,
                "http" => match url.host() {
                    Some(Host::Domain("localhost")) => true,
                    Some(Host::Ipv4(address)) => address.is_loopback(),
                    Some(Host::Ipv6(address)) => address.is_loopback(),
                    _ => false,
                },
                _ => false,
            });

    let chosen = text("provider");
    let openrouter = router.then_some(("openrouter", false));
    let workers = workers.then_some(("workersai", false));
    let relay = included_jev.map(|_| ("jev", true));
    let fallback = openrouter.or(gemini.then_some(("gemini", false)));
    let decision = if chosen == "custom" {
        custom.then_some(("custom", false))
    } else {
        own_jev
            .map(|own| ("jev", Some(own) == included_jev))
            .or(workers)
            .or(relay)
            .or(fallback)
    };
    let extraction = workers.or(relay).or(openrouter);
    let enabled = |account: Option<(&str, bool)>| {
        chosen != "off"
            && account.is_some_and(|(_, included)| {
                if included {
                    decider["enabled"] != false
                } else {
                    decider["enabled"] == true
                }
            })
    };
    let timeout = |name: &str, account: Option<(&str, bool)>| {
        super::bounded_int(&decider["timeouts"][name], 50, 30_000).unwrap_or(
            if account.is_some_and(|(provider, _)| provider == "workersai") {
                5_000
            } else {
                1_500
            },
        )
    };
    let turn_effort = if chosen == "custom" {
        decision
    } else {
        decision
            .filter(|(_, included)| !included)
            .or(workers)
            .or(fallback)
    };
    let provider = decision.map_or(
        if matches!(chosen, "openrouter" | "custom") {
            chosen
        } else {
            "jev"
        },
        |(provider, _)| provider,
    );
    let mut state = json!({
        "provider": provider,
        "configured": decision.is_some(),
        "enabled": enabled(decision),
        "jobs": {"roomRouting": decider["jobs"]["roomRouting"] != false},
        "timeouts": {
            "roomRoutingMs": timeout("roomRoutingMs", decision),
            "turnEffortMs": timeout("turnEffortMs", turn_effort),
        },
    });
    if decider["jobs"]["turnEffort"] == true {
        state["jobs"]["turnEffort"] = json!(true);
    }
    if decision.is_some_and(|(_, included)| included) {
        state["included"] = json!(true);
    }
    if provider == "openrouter" {
        let model = text("openrouterModel");
        state["model"] = json!(if model.is_empty() {
            "typesafe/jev-1.13"
        } else {
            model
        });
        state["api"] = json!(
            if model.is_empty() || text("openrouterApi") == "decisions" {
                "decisions"
            } else {
                "chat"
            }
        );
        if router {
            state["keySource"] = json!(if own_router { "own" } else { "shared" });
        }
        if shared_router {
            state["sharedKey"] = json!(true);
        }
        if chosen == "jev" && !own_router && shared_router {
            state["chosen"] = json!("jev");
        }
    } else if provider == "custom" {
        let api = text("customApi");
        state["model"] = json!(text("customModel"));
        state["api"] = json!(if matches!(api, "decisions" | "chat") {
            api
        } else {
            "systemone"
        });
        state["baseUrl"] = json!(parsed_custom.map_or("", |_| custom_url));
    } else if provider == "gemini" && chosen == "openrouter" {
        state["chosen"] = json!("openrouter");
    }

    let mut helpers = json!({
        "own": {"jev": own_jev.is_some(), "workersAi": own_workers, "openrouter": own_router},
        "extraction": {"ready": enabled(extraction)},
    });
    if let Some((provider, included)) = extraction {
        helpers["extraction"]["provider"] = json!(provider);
        if included {
            helpers["extraction"]["included"] = json!(true);
        }
    }
    if shared_router {
        helpers["sharedKey"] = json!(true);
    }
    if !workers_account.is_empty() {
        helpers["workersAiAccountId"] = json!(workers_account);
    }
    (state, helpers)
}
