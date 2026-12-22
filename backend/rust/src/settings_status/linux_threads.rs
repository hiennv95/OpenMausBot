//! Pinned Node's default `threads.maxConcurrentPerBot` on Linux: `defaultBotThreads` over `boxMemory()`, where
//! `process.constrainedMemory()` and `os.totalmem()` are libuv 1.52.1's `uv_get_constrained_memory` and
//! `uv_get_total_memory`, and `gateHost(env, "linux")` decides whether the memory gate replaces it.

use crate::js_data::trim;

pub(super) type Read<'a> = &'a dyn Fn(&[u8]) -> Option<Vec<u8>>;

pub(super) struct Host<'a> {
    pub read: Read<'a>,
    /// Soft `RLIMIT_AS` and `RLIMIT_DATA`, `None` for `RLIM_INFINITY`.
    pub rlimits: [Option<u64>; 2],
    /// `sysinfo` `totalram * mem_unit`.
    pub sysinfo_total: Option<u64>,
    pub page_size: u64,
}

/// `None` where pinned Node turns its memory gate on: Rust has no gate to report.
pub(super) fn default_threads(
    env: &impl Fn(&str) -> Option<String>,
    limited: impl FnOnce() -> bool,
    box_bytes: impl FnOnce() -> u64,
) -> Option<u32> {
    if matches!(env("OMB_CLOUD_ROLE").as_deref(), Some("home" | "team")) {
        return None;
    }
    if env("OMB_DESKTOP_PARENT").as_deref() != Some("1") {
        let raw = env("OMB_TURNS_MAX_RUNNING");
        let setting = raw.as_deref().map(trim).unwrap_or("");
        let off = setting.eq_ignore_ascii_case("off") || setting == "0";
        let digits = !setting.is_empty() && setting.bytes().all(|byte| byte.is_ascii_digit());
        if !off && (digits || setting.eq_ignore_ascii_case("auto") || limited()) {
            return None;
        }
    }
    const GIB: u64 = 1024 * 1024 * 1024;
    Some((box_bytes().saturating_add(GIB) / (2 * GIB)).clamp(3, 16) as u32)
}

/// `containerLimited` in server/process-limits.ts.
pub(super) fn container_limited(read: Read) -> bool {
    let count = |path: &[u8]| -> Option<f64> {
        let text = String::from_utf8_lossy(&read(path)?).into_owned();
        let value = trim(&text);
        (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| value.parse().unwrap_or(f64::INFINITY))
    };
    count(b"/sys/fs/cgroup/pids.max").is_some()
        || count(b"/sys/fs/cgroup/memory.max").is_some()
        || count(b"/sys/fs/cgroup/pids/pids.max").is_some()
        || count(b"/sys/fs/cgroup/memory/memory.limit_in_bytes")
            .is_some_and(|v1| v1 < 2f64.powi(60))
}

/// `boxMemoryFrom(process.constrainedMemory(), os.totalmem()).bytes`.
pub(super) fn box_bytes(host: &Host) -> u64 {
    let total = total_memory(host);
    let constrained = constrained_memory(host);
    if constrained > 0 && constrained < total {
        constrained
    } else {
        total
    }
}

/// `uv__slurp`: one read of at most `len - 1` bytes, as a C string.
fn slurp(host: &Host, path: &[u8], len: usize) -> Option<Vec<u8>> {
    let mut bytes = (host.read)(path)?;
    bytes.truncate(len - 1);
    if let Some(end) = bytes.iter().position(|&byte| byte == 0) {
        bytes.truncate(end);
    }
    Some(bytes)
}

/// glibc `sscanf(text, "%" SCNu64)`: `None` where no digits follow the optional space and sign.
fn scan_u64(text: &[u8]) -> Option<u64> {
    let mut rest = text;
    while let [b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r', tail @ ..] = rest {
        rest = tail;
    }
    let negative = matches!(rest.first(), Some(b'-'));
    if matches!(rest.first(), Some(b'-' | b'+')) {
        rest = &rest[1..];
    }
    let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let value = rest[..digits].iter().try_fold(0u64, |value, &byte| {
        value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))
    });
    Some(match value {
        None => u64::MAX,
        Some(value) if negative => value.wrapping_neg(),
        Some(value) => value,
    })
}

/// `uv__read_uint64`.
fn read_u64(host: &Host, path: &[u8]) -> u64 {
    let Some(text) = slurp(host, path, 32) else {
        return 0;
    };
    match scan_u64(&text) {
        Some(value) => value,
        None if text == b"max\n" => u64::MAX,
        None => 0,
    }
}

/// `uv_get_total_memory`.
fn total_memory(host: &Host) -> u64 {
    let from_meminfo = slurp(host, b"/proc/meminfo", 4096).and_then(|text| {
        let at = text.windows(9).position(|window| window == b"MemTotal:")?;
        Some(scan_u64(&text[at + 9..]).unwrap_or(0).wrapping_mul(1024))
    });
    match from_meminfo {
        Some(bytes) if bytes != 0 => bytes,
        _ => host.sysinfo_total.unwrap_or(0),
    }
}

/// `uv_get_constrained_memory`.
fn constrained_memory(host: &Host) -> u64 {
    let cgroup = slurp(host, b"/proc/self/cgroup", 1024)
        .map(|text| cgroup_memory(host, &text))
        .unwrap_or(0);
    let [address_space, data] = host.rlimits;
    let mut rlimit = address_space.unwrap_or(0);
    if let Some(data) = data
        && (rlimit == 0 || data < rlimit)
    {
        rlimit = data;
    }
    match (cgroup, rlimit) {
        (0, rlimit) => rlimit,
        (cgroup, 0) => cgroup,
        (cgroup, rlimit) => cgroup.min(rlimit),
    }
}

/// `uv__get_cgroup_constrained_memory`.
fn cgroup_memory(host: &Host, text: &[u8]) -> u64 {
    let line = |at: usize| {
        let rest = text.get(at..).unwrap_or_default();
        &rest[..rest
            .iter()
            .position(|&byte| byte == b'\n')
            .unwrap_or(rest.len())]
    };
    let (high, max) = if text.starts_with(b"0::/") {
        let path = line(4);
        (
            read_u64(host, &[b"/sys/fs/cgroup/", path, b"/memory.high"].concat()),
            read_u64(host, &[b"/sys/fs/cgroup/", path, b"/memory.max"].concat()),
        )
    } else {
        let own = cgroup1_memory_controller(text).map(|at| {
            let path = line(at);
            (
                read_u64(
                    host,
                    &[
                        b"/sys/fs/cgroup/memory/",
                        path,
                        b"/memory.soft_limit_in_bytes",
                    ]
                    .concat(),
                ),
                read_u64(
                    host,
                    &[b"/sys/fs/cgroup/memory/", path, b"/memory.limit_in_bytes"].concat(),
                ),
            )
        });
        let (high, max) = match own {
            Some((high, max)) if high != 0 && max != 0 => (high, max),
            _ => (
                read_u64(host, b"/sys/fs/cgroup/memory/memory.soft_limit_in_bytes"),
                read_u64(host, b"/sys/fs/cgroup/memory/memory.limit_in_bytes"),
            ),
        };
        let cgroup1_max = i64::MAX as u64 & !(host.page_size - 1);
        let unlimited = |value: u64| {
            if value == cgroup1_max {
                u64::MAX
            } else {
                value
            }
        };
        (unlimited(high), unlimited(max))
    };
    if high == 0 || max == 0 {
        0
    } else {
        high.min(max)
    }
}

/// `uv__cgroup1_find_memory_controller`: the offset of the path after the first line whose first colon starts
/// `:memory:`.
fn cgroup1_memory_controller(text: &[u8]) -> Option<usize> {
    let colon = |from: usize| {
        text[from..]
            .iter()
            .position(|&byte| byte == b':')
            .map(|at| from + at)
    };
    let mut at = colon(0);
    while let Some(found) = at {
        if text[found..].starts_with(b":memory:") {
            return Some(found + ":memory:/".len());
        }
        at = text[found..]
            .iter()
            .position(|&byte| byte == b'\n')
            .and_then(|newline| colon(found + newline));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const GIB: u64 = 1024 * 1024 * 1024;
    const V1_MAX_4K: u64 = 9_223_372_036_854_771_712;

    fn host<'a>(
        files: &'a HashMap<&str, &[u8]>,
        rlimits: [Option<u64>; 2],
        sysinfo: Option<u64>,
    ) -> Host<'a> {
        let read = Box::leak(Box::new(move |path: &[u8]| {
            files
                .get(std::str::from_utf8(path).ok()?)
                .map(|bytes| bytes.to_vec())
        }));
        Host {
            read,
            rlimits,
            sysinfo_total: sysinfo,
            page_size: 4096,
        }
    }

    fn files(entries: &[(&'static str, &'static [u8])]) -> HashMap<&'static str, &'static [u8]> {
        entries.iter().copied().collect()
    }

    const MEMINFO_16G: (&str, &[u8]) = (
        "/proc/meminfo",
        b"MemTotal:       16473340 kB\nMemFree: 1 kB\n",
    );

    #[test]
    fn this_machines_v1_cgroup_reads_like_node_and_libuv() {
        let files = files(&[
            MEMINFO_16G,
            ("/proc/self/cgroup", b"9:name=systemd:/\n8:pids:/process_api\n4:memory:/process_api/x/bash\n1:cpu:/\n0::/\n"),
            ("/sys/fs/cgroup/memory/process_api/x/bash/memory.soft_limit_in_bytes", b"9223372036854771712\n"),
            ("/sys/fs/cgroup/memory/process_api/x/bash/memory.limit_in_bytes", b"14338392064\n"),
        ]);
        let host = host(&files, [None, None], None);
        assert_eq!(total_memory(&host), 16_868_700_160);
        assert_eq!(constrained_memory(&host), 14_338_392_064);
        assert_eq!(box_bytes(&host), 14_338_392_064);
        assert_eq!(
            default_threads(&|_| None, || false, || box_bytes(&host)),
            Some(7)
        );
    }

    #[test]
    fn a_cgroup1_path_without_both_limits_falls_back_to_the_global_controller() {
        let files = files(&[
            MEMINFO_16G,
            ("/proc/self/cgroup", b"4:memory:/a\n"),
            (
                "/sys/fs/cgroup/memory/a/memory.limit_in_bytes",
                b"1073741824\n",
            ),
            (
                "/sys/fs/cgroup/memory/memory.soft_limit_in_bytes",
                b"9223372036854771712\n",
            ),
            (
                "/sys/fs/cgroup/memory/memory.limit_in_bytes",
                b"5368709120\n",
            ),
        ]);
        assert_eq!(
            constrained_memory(&host(&files, [None, None], None)),
            5 * GIB
        );
    }

    #[test]
    fn cgroup1_reads_only_a_line_whose_first_colon_starts_memory() {
        assert_eq!(
            cgroup1_memory_controller(b"4:cpu,memory:/a\n3:memory:/b\n"),
            Some(b"4:cpu,memory:/a\n3:memory:/".len())
        );
        assert_eq!(cgroup1_memory_controller(b"4:cpu,memory:/a\n"), None);
        assert_eq!(
            cgroup1_memory_controller(b"no colon\n2:memory:/c"),
            Some(b"no colon\n2:memory:/".len())
        );
        assert_eq!(cgroup1_memory_controller(b""), None);
    }

    #[test]
    fn the_v1_page_rounded_maximum_counts_as_no_limit() {
        let files = files(&[
            MEMINFO_16G,
            ("/proc/self/cgroup", b"4:memory:/a\n"),
            (
                "/sys/fs/cgroup/memory/a/memory.soft_limit_in_bytes",
                b"9223372036854771712\n",
            ),
            (
                "/sys/fs/cgroup/memory/a/memory.limit_in_bytes",
                b"9223372036854771712\n",
            ),
        ]);
        assert_eq!(
            constrained_memory(&host(&files, [None, None], None)),
            u64::MAX
        );
        assert_eq!(V1_MAX_4K, i64::MAX as u64 & !4095);
        let host_64k = Host {
            page_size: 65536,
            ..host(&files, [None, None], None)
        };
        assert_eq!(constrained_memory(&host_64k), V1_MAX_4K);
    }

    #[test]
    fn cgroup2_reads_its_own_path_and_takes_the_lower_of_high_and_max() {
        let files = files(&[
            MEMINFO_16G,
            ("/proc/self/cgroup", b"0::/user.slice/app\n"),
            ("/sys/fs/cgroup/user.slice/app/memory.max", b"max\n"),
            ("/sys/fs/cgroup/user.slice/app/memory.high", b"3221225472\n"),
        ]);
        assert_eq!(
            constrained_memory(&host(&files, [None, None], None)),
            3 * GIB
        );
        let files = files_with_v2_max(b"max\n", b"max\n");
        assert_eq!(
            constrained_memory(&host(&files, [None, None], None)),
            u64::MAX
        );
        let files = files_with_v2_max(b"max", b"2147483648\n");
        assert_eq!(constrained_memory(&host(&files, [None, None], None)), 0);
    }

    fn files_with_v2_max(
        max: &'static [u8],
        high: &'static [u8],
    ) -> HashMap<&'static str, &'static [u8]> {
        files(&[
            ("/proc/self/cgroup", b"0::/\n"),
            ("/sys/fs/cgroup//memory.max", max),
            ("/sys/fs/cgroup//memory.high", high),
        ])
    }

    #[test]
    fn rlimits_bound_the_constrained_memory() {
        let none = files(&[]);
        assert_eq!(
            constrained_memory(&host(&none, [Some(4 * GIB), Some(6 * GIB)], None)),
            4 * GIB
        );
        assert_eq!(
            constrained_memory(&host(&none, [None, Some(6 * GIB)], None)),
            6 * GIB
        );
        assert_eq!(constrained_memory(&host(&none, [None, None], None)), 0);
        assert_eq!(
            constrained_memory(&host(&none, [Some(0), Some(6 * GIB)], None)),
            6 * GIB
        );
        assert_eq!(
            constrained_memory(&host(&none, [Some(6 * GIB), Some(0)], None)),
            0
        );
        let files = files(&[
            ("/proc/self/cgroup", b"4:memory:/a\n"),
            (
                "/sys/fs/cgroup/memory/a/memory.soft_limit_in_bytes",
                b"8589934592\n",
            ),
            (
                "/sys/fs/cgroup/memory/a/memory.limit_in_bytes",
                b"8589934592\n",
            ),
        ]);
        assert_eq!(
            constrained_memory(&host(&files, [Some(9 * GIB), None], None)),
            8 * GIB
        );
        assert_eq!(
            constrained_memory(&host(&files, [Some(2 * GIB), None], None)),
            2 * GIB
        );
    }

    #[test]
    fn total_memory_falls_back_to_sysinfo_and_box_memory_keeps_a_limit_below_it() {
        let none = files(&[]);
        assert_eq!(
            total_memory(&host(&none, [None, None], Some(8 * GIB))),
            8 * GIB
        );
        assert_eq!(total_memory(&host(&none, [None, None], None)), 0);
        let zero = files(&[("/proc/meminfo", b"MemTotal: 0 kB\n")]);
        assert_eq!(
            total_memory(&host(&zero, [None, None], Some(8 * GIB))),
            8 * GIB
        );
        let later = files(&[("/proc/meminfo", b"MemFree:  5 kB\nMemTotal:   16 kB\n")]);
        assert_eq!(total_memory(&host(&later, [None, None], None)), 16 * 1024);
        let meminfo = files(&[MEMINFO_16G]);
        assert_eq!(
            box_bytes(&host(&meminfo, [None, None], None)),
            16_868_700_160
        );
        assert_eq!(
            box_bytes(&host(&meminfo, [Some(16_868_700_159), None], None)),
            16_868_700_159
        );
        assert_eq!(
            box_bytes(&host(&meminfo, [Some(16_868_700_160), None], None)),
            16_868_700_160
        );
        assert_eq!(
            box_bytes(&host(&meminfo, [Some(32 * GIB), None], None)),
            16_868_700_160
        );
        assert_eq!(box_bytes(&host(&none, [Some(GIB), None], None)), 0);
    }

    #[test]
    fn values_read_like_glibc_scanf_and_libuv_slurp() {
        assert_eq!(scan_u64(b" \t\n12abc"), Some(12));
        assert_eq!(scan_u64(b"+7"), Some(7));
        assert_eq!(scan_u64(b"-1"), Some(u64::MAX));
        assert_eq!(scan_u64(b"-18446744073709551615"), Some(1));
        assert_eq!(scan_u64(b"-99999999999999999999"), Some(u64::MAX));
        assert_eq!(scan_u64(b"99999999999999999999"), Some(u64::MAX));
        assert_eq!(scan_u64(b"18446744073709551615"), Some(u64::MAX));
        assert_eq!(scan_u64(b"max\n"), None);
        assert_eq!(scan_u64(b"-"), None);
        let files = files(&[
            ("/a", b"max\n"),
            ("/b", b"max"),
            ("/c", b"1234567890123456789012345678901234567890"),
            ("/d", b"5\0junk"),
            ("/e", b"max\n\0"),
        ]);
        let host = host(&files, [None, None], None);
        assert_eq!(read_u64(&host, b"/a"), u64::MAX);
        assert_eq!(read_u64(&host, b"/b"), 0);
        assert_eq!(read_u64(&host, b"/c"), u64::MAX);
        assert_eq!(read_u64(&host, b"/d"), 5);
        assert_eq!(read_u64(&host, b"/e"), u64::MAX);
        assert_eq!(read_u64(&host, b"/missing"), 0);
        assert_eq!(slurp(&host, b"/c", 32).unwrap().len(), 31);
    }

    #[test]
    fn a_container_limit_reads_like_container_limited() {
        let limited = |entries: &[(&'static str, &'static [u8])]| {
            let files = files(entries);
            container_limited(&move |path: &[u8]| {
                files
                    .get(std::str::from_utf8(path).ok()?)
                    .map(|bytes| bytes.to_vec())
            })
        };
        assert!(!limited(&[]));
        assert!(limited(&[("/sys/fs/cgroup/pids.max", b" 100\n")]));
        assert!(!limited(&[("/sys/fs/cgroup/pids.max", b"max\n")]));
        assert!(limited(&[("/sys/fs/cgroup/memory.max", b"1073741824\n")]));
        assert!(!limited(&[("/sys/fs/cgroup/memory.max", b"-1\n")]));
        assert!(limited(&[("/sys/fs/cgroup/pids/pids.max", b"4096\n")]));
        assert!(!limited(&[("/sys/fs/cgroup/pids/pids.max", b"\n")]));
        assert!(!limited(&[(
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            b"9223372036854771712\n"
        )]));
        assert!(!limited(&[(
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            b"1152921504606846976\n"
        )]));
        assert!(!limited(&[(
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            b"1152921504606846912\n"
        )]));
        assert!(limited(&[(
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            b"1152921504606846911\n"
        )]));
        assert!(limited(&[(
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            b"1152921504606846847\n"
        )]));
        assert!(!limited(&[(
            "/sys/fs/cgroup/memory/memory.limit_in_bytes",
            b"max\n"
        )]));
    }

    #[test]
    fn the_gate_and_rounding_follow_gate_host_and_default_bot_threads() {
        let threads = |pairs: &[(&str, &str)], limited: bool, bytes: u64| {
            let env = |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            };
            default_threads(&env, || limited, || bytes)
        };
        assert_eq!(threads(&[], false, 14_338_392_064), Some(7));
        assert_eq!(threads(&[], false, 0), Some(3));
        assert_eq!(threads(&[], false, 7 * GIB - 1), Some(3));
        assert_eq!(threads(&[], false, 7 * GIB), Some(4));
        assert_eq!(threads(&[], false, 64 * GIB), Some(16));
        assert_eq!(threads(&[], false, u64::MAX), Some(16));
        assert_eq!(threads(&[], true, 8 * GIB), None);
        assert_eq!(
            threads(&[("OMB_DESKTOP_PARENT", "1")], true, 8 * GIB),
            Some(4)
        );
        assert_eq!(
            threads(
                &[("OMB_CLOUD_ROLE", "home"), ("OMB_DESKTOP_PARENT", "1")],
                false,
                8 * GIB
            ),
            None
        );
        assert_eq!(threads(&[("OMB_CLOUD_ROLE", "team")], false, 8 * GIB), None);
        assert_eq!(
            threads(&[("OMB_CLOUD_ROLE", " home")], false, 8 * GIB),
            Some(4)
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", " OFF ")], true, 8 * GIB),
            Some(4)
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", "0")], true, 8 * GIB),
            Some(4)
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", "00")], false, 8 * GIB),
            None
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", "4")], false, 8 * GIB),
            None
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", " Auto ")], false, 8 * GIB),
            None
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", "invalid")], false, 8 * GIB),
            Some(4)
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", "invalid")], true, 8 * GIB),
            None
        );
        assert_eq!(
            threads(&[("OMB_TURNS_MAX_RUNNING", "")], false, 8 * GIB),
            Some(4)
        );
        assert_eq!(
            threads(
                &[
                    ("OMB_DESKTOP_PARENT", "1"),
                    ("OMB_TURNS_MAX_RUNNING", "auto")
                ],
                false,
                8 * GIB
            ),
            Some(4)
        );
        assert_eq!(
            threads(&[("OMB_DESKTOP_PARENT", " 1")], true, 8 * GIB),
            None
        );
    }
}
