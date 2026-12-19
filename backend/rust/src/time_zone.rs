use std::path::Path;

mod icu_zones;

const ZONEINFO: &str = "/usr/share/zoneinfo";

fn zone_exists(name: &str) -> bool {
    name == "UTC" || Path::new(ZONEINFO).join(name).is_file()
}

fn known_with(value: &str, exists: &impl Fn(&str) -> bool) -> Option<String> {
    if value.len() > 64 {
        return None;
    }
    if value == "UTC" {
        return Some(value.to_owned());
    }
    let mut segments = value.split('/');
    let first = segments.next()?;
    if !first.chars().next()?.is_ascii_alphabetic()
        || !first
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '-'))
    {
        return None;
    }
    let rest: Vec<&str> = segments.collect();
    if rest.is_empty() || rest.len() > 2 {
        return None;
    }
    if !rest.iter().all(|segment| {
        !segment.is_empty()
            && segment
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '+' | '-'))
    }) {
        return None;
    }
    exists(value).then(|| value.to_owned())
}

#[cfg(test)]
pub(crate) fn known_time_zone(value: &str) -> Option<String> {
    known_with(value, &zone_exists)
}

fn resolve_current(
    env_zone: Option<&str>,
    localtime_target: Option<&str>,
    exists: &impl Fn(&str) -> bool,
) -> String {
    if let Some(zone) = env_zone.and_then(|value| known_with(value, exists)) {
        return zone;
    }
    if let Some(zone) = localtime_target
        .and_then(|target| target.split_once("zoneinfo/").map(|(_, name)| name))
        .and_then(|name| known_with(name, exists))
    {
        return zone;
    }
    "UTC".to_owned()
}

pub(crate) fn current_time_zone() -> String {
    let env_zone = std::env::var("TZ").ok();
    let localtime_target = localtime_target();
    resolve_current(
        env_zone.as_deref(),
        localtime_target.as_deref(),
        &zone_exists,
    )
}

fn localtime_target() -> Option<String> {
    std::fs::read_link("/etc/localtime")
        .map(|target| target.to_string_lossy().into_owned())
        .ok()
}

fn icu_zone(name: &str) -> Option<(&'static str, Option<&'static str>)> {
    let canonical = match icu_zones::ALIASES.binary_search_by_key(&name, |(alias, _)| alias) {
        Ok(found) => icu_zones::ALIASES[found].1,
        Err(_) => name,
    };
    icu_zones::ZONES
        .binary_search_by_key(&canonical, |(zone, _)| zone)
        .ok()
        .map(|found| icu_zones::ZONES[found])
}

/// ICU names the host zone from `TZ` when it is set, else from the `/etc/localtime` link, and in its own canonical
/// id ("Asia/Saigon" for Asia/Ho_Chi_Minh); Node falls back to UTC for a zone ICU does not know.
fn host_zone(
    env_zone: Option<&str>,
    localtime_target: Option<&str>,
) -> (&'static str, Option<&'static str>) {
    const UTC: (&str, Option<&str>) = ("UTC", None);
    match env_zone {
        Some(zone) => icu_zone(zone).unwrap_or(UTC),
        None => localtime_target
            .and_then(|target| target.split_once("zoneinfo/").map(|(_, name)| name))
            .and_then(icu_zone)
            .unwrap_or(UTC),
    }
}

fn turn_clock_at(
    unix_ms: i64,
    (zone, generic_name): (&str, Option<&str>),
) -> omb_backend::engine::prompt::TurnClock {
    let (zone, generic_name, offset) = match jiff::tz::TimeZone::get(zone) {
        Ok(found) => {
            let at =
                jiff::Timestamp::from_millisecond(unix_ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
            (zone, generic_name, found.to_offset(at).seconds())
        }
        Err(_) => ("UTC", None, 0),
    };
    omb_backend::engine::prompt::TurnClock {
        unix_ms,
        zone: zone.to_owned(),
        utc_offset_minutes: offset / 60,
        generic_name: generic_name.map(str::to_owned),
    }
}

pub(crate) fn turn_clock() -> omb_backend::engine::prompt::TurnClock {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        });
    let env_zone = std::env::var("TZ").ok();
    turn_clock_at(
        now,
        host_zone(env_zone.as_deref(), localtime_target().as_deref()),
    )
}

#[cfg(test)]
mod tests {
    use super::{known_with, resolve_current};

    #[test]
    fn turn_clock_resolves_node_icu_aliases_and_offsets() {
        let clock = super::turn_clock_at(
            1_797_236_146_772,
            super::host_zone(Some("Asia/Ho_Chi_Minh"), None),
        );
        assert_eq!(clock.zone, "Asia/Saigon");
        assert_eq!(clock.utc_offset_minutes, 420);
        assert_eq!(clock.generic_name.as_deref(), Some("Vietnam time"));
        assert_eq!(super::host_zone(Some("bad-zone"), None), ("UTC", None));
    }

    fn exists(name: &str) -> bool {
        matches!(
            name,
            "Asia/Kolkata"
                | "Europe/London"
                | "America/Argentina/Buenos_Aires"
                | "Etc/GMT+5"
                | "America/New_York"
        )
    }

    #[test]
    fn known_zones_match_the_node_oracle() {
        for zone in [
            "UTC",
            "Asia/Kolkata",
            "Europe/London",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+5",
        ] {
            assert_eq!(known_with(zone, &exists).as_deref(), Some(zone), "{zone}");
        }
        for bad in [
            "+05:30",
            "IST",
            "Mars/Olympus_Mons",
            "../etc/passwd",
            "Asia/Kolkata\n",
            "",
        ] {
            assert_eq!(known_with(bad, &exists), None, "{bad:?}");
        }
        assert_eq!(known_with(&"A".repeat(70), &exists), None);
    }

    #[test]
    fn pattern_rejects_unknown_and_malformed_names() {
        assert_eq!(known_with("Asia/Kolkata", &|_| false), None);
        assert_eq!(known_with("Asia", &exists), None);
        assert_eq!(known_with("Asia/Kolkata/Extra/Deep", &exists), None);
        assert_eq!(known_with("1Asia/Kolkata", &exists), None);
        assert_eq!(known_with("Asia//Kolkata", &exists), None);
        assert_eq!(known_with("Asia/Kol kata", &exists), None);
    }

    #[test]
    fn properties_reject_unsafe_or_shapeless_names_for_any_input() {
        let mut state = 0x2545_F491u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        const PIECES: &[&str] = &[
            "Asia", "Kolkata", "..", ".", "/", "\n", " ", "UTC", "IST", "+05:30", "-", "_", "A",
        ];
        for _ in 0..500 {
            let count = 1 + (next() % 5) as usize;
            let value: String = (0..count)
                .map(|_| PIECES[(next() % PIECES.len() as u64) as usize])
                .collect();
            if value.contains(['\n', ' ']) || value.split('/').any(|part| part == "..") {
                assert_eq!(known_with(&value, &exists), None, "{value:?}");
            }
            if let Some(zone) = known_with(&value, &exists) {
                assert_eq!(known_with(&zone, &exists).as_deref(), Some(zone.as_str()));
                assert!(zone.len() <= 64);
            }
        }
    }

    #[test]
    fn current_zone_prefers_a_known_env_zone_then_the_computer_zone() {
        assert_eq!(
            resolve_current(Some("Asia/Kolkata"), None, &exists),
            "Asia/Kolkata"
        );
        assert_eq!(
            resolve_current(
                Some("IST"),
                Some("/usr/share/zoneinfo/America/New_York"),
                &exists
            ),
            "America/New_York"
        );
        assert_eq!(
            resolve_current(None, Some("/etc/localtime"), &exists),
            "UTC"
        );
        assert_eq!(resolve_current(None, None, &exists), "UTC");
    }
}
