/// When a turn was sent and the host's time zone as ICU resolves it there.
#[derive(Clone, Debug)]
pub struct TurnClock {
    pub unix_ms: i64,
    /// IANA zone id, e.g. `Asia/Ho_Chi_Minh`.
    pub zone: String,
    /// The zone's offset from UTC at `unix_ms`, in minutes.
    pub utc_offset_minutes: i32,
    /// ICU's English generic zone name with " Time" lowered to " time" (e.g. "Vietnam time"); `None` when ICU has
    /// none, which falls back to the city.
    pub generic_name: Option<String>,
}

const LEAD: &str = "Current time when this message was sent: ";
const WEEKDAYS: [&str; 7] = [
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
];

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn universal(zone: &str) -> bool {
    let lower = zone.to_ascii_lowercase();
    let bare = lower.strip_prefix("etc/").unwrap_or(&lower);
    let bare = bare
        .strip_suffix("+0")
        .or_else(|| bare.strip_suffix("-0"))
        .unwrap_or(bare);
    matches!(
        bare,
        "utc" | "uct" | "gmt" | "universal" | "zulu" | "greenwich"
    )
}

fn fixed_offset(zone: &str) -> Option<String> {
    let rest = zone.get(..7)?;
    if !rest.eq_ignore_ascii_case("etc/gmt") {
        return None;
    }
    let tail = &zone[7..];
    let (sign, hours) = tail.split_at_checked(1)?;
    let valid = matches!(sign, "+" | "-")
        && !hours.is_empty()
        && hours.bytes().all(|b| b.is_ascii_digit())
        && !hours.starts_with('0')
        && hours.parse::<u32>().is_ok_and(|n| (1..=14).contains(&n));
    valid.then(|| format!("UTC{}{hours}", if sign == "+" { "-" } else { "+" }))
}

fn spoken(clock: &TurnClock) -> String {
    let zone = super::js::trim(&clock.zone);
    if universal(zone) {
        return "UTC".to_owned();
    }
    if let Some(fixed) = fixed_offset(zone) {
        return fixed;
    }
    let said = match clock.zone.as_str() {
        "Europe/London" | "Europe/Belfast" => Some("UK time"),
        "America/Phoenix" => Some("Arizona time"),
        "Asia/Dubai" => Some("UAE time"),
        _ => None,
    };
    if let Some(said) = said {
        return said.to_owned();
    }
    if let Some(name) = &clock.generic_name {
        return name.clone();
    }
    let city = clock
        .zone
        .rsplit('/')
        .next()
        .map(|city| super::js::trim(&city.replace('_', " ")).to_owned())
        .unwrap_or_default();
    if city.is_empty() {
        clock.zone.clone()
    } else {
        format!("{city} time")
    }
}

pub(super) fn date_at(unix_ms: i64, utc_offset_minutes: i32) -> String {
    let local_ms = unix_ms + i64::from(utc_offset_minutes) * 60_000;
    let (year, month, day) = civil(local_ms.div_euclid(86_400_000));
    format!("{year:04}-{month:02}-{day:02}")
}

pub(super) fn turn_clock_line(clock: &TurnClock) -> String {
    let local_ms = clock.unix_ms + i64::from(clock.utc_offset_minutes) * 60_000;
    let days = local_ms.div_euclid(86_400_000);
    let minutes = local_ms.rem_euclid(86_400_000) / 60_000;
    let (year, month, day) = civil(days);
    let weekday = WEEKDAYS[days.rem_euclid(7) as usize];
    let offset = clock.utc_offset_minutes;
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.unsigned_abs();
    let plain = spoken(clock);
    let named = if plain == clock.zone {
        String::new()
    } else {
        format!("{plain}, ")
    };
    format!(
        "{LEAD}{weekday}, {year:04}-{month:02}-{day:02} {:02}:{:02} {} ({named}UTC{sign}{:02}:{:02}).",
        minutes / 60,
        minutes % 60,
        clock.zone,
        offset / 60,
        offset % 60
    )
}

pub(super) fn takes_turn_clock(text: &str) -> bool {
    let trimmed = super::js::trim(text);
    !trimmed.is_empty() && !trimmed.starts_with('/')
}
