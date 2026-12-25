//! Registrable-domain lookup ported from tldts 7.4.18 (MIT License,
//! Copyright (c) 2017 Thomas Parisot, 2018 Rémi Berson).
//!
//! tldts measures and indexes strings in UTF-16 code units (`charCodeAt`), so
//! every step here runs on `u16` units to keep label lengths, the 255-unit
//! hostname limit and the label hashes identical.

mod trie;

use std::cmp::Ordering;
use std::sync::OnceLock;

const TAB: u32 = 9;
const LF: u32 = 10;
const CR: u32 = 13;
const PLUS: u32 = 43;
const HASH: u32 = 35;
const HYPHEN: u32 = 45;
const DOT: u32 = 46;
const SLASH: u32 = 47;
const COLON: u32 = 58;
const QUESTION: u32 = 63;
const AT: u32 = 64;
const OPEN_BRACKET: u32 = 91;
const BACKSLASH: u32 = 92;
const CLOSE_BRACKET: u32 = 93;
const UNDERSCORE: u32 = 95;
const STAR: u16 = 42;

const ICANN: u8 = 1;
const PRIVATE: u8 = 2;
const ALLOWED_MASK: u8 = ICANN | PRIVATE;

const NO_CHAR: u32 = u32::MAX;

/// `host` lowercased with one trailing dot removed, as `plainHost` in
/// `shared/logins.ts`.
pub fn plain_host(host: &str) -> String {
    let lower = host.to_lowercase();
    match lower.strip_suffix('.') {
        Some(stripped) => stripped.to_owned(),
        None => lower,
    }
}

/// The site a saved login belongs to: the registrable domain of `host`
/// (private Public Suffix List rules included), or the plain host when there
/// is none, as `loginSite` in `shared/logins.ts`.
pub fn login_site(host: &str) -> String {
    let name = plain_host(host);
    get_domain(&name).unwrap_or(name)
}

/// tldts 7.4.18 `getDomain(host, { allowPrivateDomains: true })`: `None` for
/// IP addresses, invalid hostnames and hosts that are themselves a public
/// suffix.
pub fn get_domain(host: &str) -> Option<String> {
    let url: Vec<u16> = host.encode_utf16().collect();
    let url_is_valid = is_valid_hostname(&url);
    let (hostname, validated_inline) = extract_hostname(&url, url_is_valid, true);
    let hostname = hostname?;
    if is_ip(&hostname) {
        return None;
    }
    if !(url_is_valid && hostname == url) && !validated_inline && !is_valid_hostname(&hostname) {
        return None;
    }
    let suffix_start = public_suffix_start(&hostname);
    domain_of(&hostname, hostname.len() - suffix_start).map(String::from_utf16_lossy)
}

fn at(s: &[u16], i: usize) -> u32 {
    s.get(i).map_or(NO_CHAR, |&c| u32::from(c))
}

fn to_lower(s: &[u16]) -> Vec<u16> {
    String::from_utf16_lossy(s)
        .to_lowercase()
        .encode_utf16()
        .collect()
}

fn slice(s: &[u16], start: usize, end: usize) -> Vec<u16> {
    let end = end.min(s.len());
    if start >= end {
        Vec::new()
    } else {
        s[start..end].to_vec()
    }
}

fn index_of_colon_slash(s: &[u16], from: usize) -> Option<usize> {
    (from..s.len().saturating_sub(1)).find(|&i| at(s, i) == COLON && at(s, i + 1) == SLASH)
}

fn is_host_delimiter(code: u32) -> bool {
    code == SLASH || code == BACKSLASH || code == QUESTION || code == HASH
}

fn is_control(code: u32) -> bool {
    code == TAB || code == LF || code == CR
}

fn without_controls(s: &[u16]) -> Vec<u16> {
    s.iter()
        .copied()
        .filter(|&c| !is_control(u32::from(c)))
        .collect()
}

fn is_valid_ascii(code: u32) -> bool {
    (97..=122).contains(&code) || (48..=57).contains(&code) || code > 127
}

fn is_valid_hostname_char(code: u32) -> bool {
    (97..=122).contains(&code)
        || (48..=57).contains(&code)
        || code > 127
        || (65..=90).contains(&code)
        || code == HYPHEN
        || code == UNDERSCORE
}

fn is_valid_hostname(hostname: &[u16]) -> bool {
    let len = hostname.len();
    if len > 255 || len == 0 {
        return false;
    }
    let first = at(hostname, 0);
    if !is_valid_ascii(first) && first != DOT && first != UNDERSCORE {
        return false;
    }
    let mut last_dot: isize = -1;
    let mut last_code = NO_CHAR;
    for (i, &unit) in hostname.iter().enumerate() {
        let code = u32::from(unit);
        let i = i as isize;
        if code == DOT {
            if i - last_dot > 64 || last_code == DOT || last_code == HYPHEN {
                return false;
            }
            last_dot = i;
        } else if !(is_valid_ascii(code) || code == HYPHEN || code == UNDERSCORE)
            || (code == HYPHEN && last_code == DOT)
        {
            return false;
        }
        last_code = code;
    }
    len as isize - last_dot - 1 <= 63 && last_code != HYPHEN
}

enum Scheme {
    Other,
    Special,
    File,
}

fn scheme_is(url: &[u16], start: usize, colon: usize, word: &[u8]) -> bool {
    colon - start == word.len()
        && word
            .iter()
            .enumerate()
            .all(|(k, &b)| at(url, start + k) | 32 == u32::from(b))
}

fn special_scheme(url: &[u16], start: usize, colon: usize) -> Scheme {
    const SPECIAL: [&[u8]; 5] = [b"ws", b"wss", b"ftp", b"http", b"https"];
    if SPECIAL
        .iter()
        .any(|word| scheme_is(url, start, colon, word))
    {
        Scheme::Special
    } else if scheme_is(url, start, colon, b"file") {
        Scheme::File
    } else {
        Scheme::Other
    }
}

fn is_scheme_char(code: u32) -> bool {
    let code = code | 32;
    (97..=122).contains(&code)
        || (48..=57).contains(&code)
        || code == DOT
        || code == HYPHEN
        || code == PLUS
}

fn skip_file_slashes(url: &[u16], start: &mut usize) -> bool {
    let mut slashes = 0;
    while (at(url, *start) == SLASH || at(url, *start) == BACKSLASH) && slashes < 2 {
        *start += 1;
        slashes += 1;
    }
    slashes == 2
}

fn skip_slashes(url: &[u16], start: &mut usize) {
    while at(url, *start) == SLASH || at(url, *start) == BACKSLASH {
        *start += 1;
    }
}

/// tldts-core 7.4.18 `extractHostname`, returning the host and whether it was
/// validated inline (its `extractedHostnameValidated` flag).
fn extract_hostname(url: &[u16], url_is_valid: bool, validate: bool) -> (Option<Vec<u16>>, bool) {
    let mut start = 0usize;
    let mut end = url.len();
    let mut has_upper = false;
    let mut is_special = false;
    let mut validated = false;

    if !url_is_valid {
        if url.starts_with(&"data:".encode_utf16().collect::<Vec<u16>>()) {
            return (None, false);
        }

        while start < url.len() && at(url, start) <= 32 {
            start += 1;
        }
        while end > start + 1 && at(url, end - 1) <= 32 {
            end -= 1;
        }

        if at(url, start) == SLASH && at(url, start + 1) == SLASH {
            start += 2;
        } else if let Some(protocol) = index_of_colon_slash(url, start) {
            match special_scheme(url, start, protocol) {
                Scheme::Special => {
                    is_special = true;
                    start = protocol + 2;
                    skip_slashes(url, &mut start);
                }
                Scheme::File => {
                    is_special = true;
                    start = protocol + 1;
                    if !skip_file_slashes(url, &mut start) {
                        return (None, false);
                    }
                }
                Scheme::Other => {
                    for i in start..protocol {
                        if !is_scheme_char(at(url, i)) {
                            if is_control(at(url, i)) {
                                return extract_hostname(
                                    &without_controls(url),
                                    url_is_valid,
                                    validate,
                                );
                            }
                            return (None, false);
                        }
                    }
                    if at(url, protocol + 2) == SLASH {
                        start = protocol + 3;
                    } else {
                        return (None, false);
                    }
                }
            }
        } else if at(url, start) != OPEN_BRACKET {
            let mut colon = None;
            for i in start..end {
                let code = at(url, i);
                if is_control(code) {
                    return extract_hostname(&without_controls(url), url_is_valid, validate);
                }
                if code == COLON {
                    colon = Some(i);
                    break;
                }
                if is_host_delimiter(code) {
                    break;
                }
            }

            if let Some(colon) = colon {
                let mut has_identifier = false;
                for i in colon + 1..end {
                    let code = at(url, i);
                    if is_host_delimiter(code) {
                        break;
                    }
                    if code == AT {
                        has_identifier = true;
                        break;
                    }
                }

                if !has_identifier {
                    let mut all_digits = true;
                    let mut i = colon + 1;
                    while i < end {
                        let code = at(url, i);
                        if is_host_delimiter(code) {
                            break;
                        }
                        if !(48..=57).contains(&code) {
                            all_digits = false;
                            break;
                        }
                        i += 1;
                    }
                    if i == colon + 1 {
                        all_digits = false;
                    }

                    if !all_digits {
                        match special_scheme(url, start, colon) {
                            Scheme::Other => {
                                let mut is_bare_ipv6 = false;
                                for j in colon + 1..end {
                                    let code = at(url, j);
                                    if is_host_delimiter(code) {
                                        break;
                                    }
                                    if code == COLON {
                                        is_bare_ipv6 = true;
                                        break;
                                    }
                                }
                                if !is_bare_ipv6 {
                                    return (None, false);
                                }
                            }
                            Scheme::File => {
                                is_special = true;
                                start = colon + 1;
                                if !skip_file_slashes(url, &mut start) {
                                    return (None, false);
                                }
                            }
                            Scheme::Special => {
                                is_special = true;
                                start = colon + 1;
                                skip_slashes(url, &mut start);
                            }
                        }
                    }
                }
            }
        }

        let mut index_of_identifier: Option<usize> = None;
        let mut index_of_closing_bracket: Option<usize> = None;
        let mut index_of_port: Option<usize> = None;
        let mut index_of_first_colon: Option<usize> = None;
        let mut has_control = false;
        let mut v_valid = validate;
        let mut v_last_dot = start as isize - 1;
        let mut v_last_code = NO_CHAR;
        if validate && start < end {
            let c0 = at(url, start);
            if !(is_valid_hostname_char(c0) || c0 == DOT || c0 == UNDERSCORE) || c0 == HYPHEN {
                v_valid = false;
            }
        }
        let mut i = start;
        while i < end {
            let code = at(url, i);
            if code < 64 {
                if code == SLASH || code == HASH || code == QUESTION {
                    end = i;
                    break;
                } else if code == COLON {
                    if index_of_first_colon.is_none() {
                        index_of_first_colon = Some(i);
                    }
                    index_of_port = Some(i);
                } else if is_control(code) {
                    has_control = true;
                } else if validate {
                    if code == DOT {
                        if i as isize - v_last_dot > 64
                            || v_last_code == DOT
                            || v_last_code == HYPHEN
                        {
                            v_valid = false;
                        }
                        v_last_dot = i as isize;
                    } else if !(48..=57).contains(&code) && (code != HYPHEN || v_last_code == DOT) {
                        v_valid = false;
                    }
                }
            } else if is_special && code == BACKSLASH {
                end = i;
                break;
            } else if code == AT {
                index_of_identifier = Some(i);
                index_of_first_colon = None;
            } else if code == CLOSE_BRACKET {
                index_of_closing_bracket = Some(i);
            } else if (65..=90).contains(&code) {
                has_upper = true;
            } else if validate && !is_valid_hostname_char(code) {
                v_valid = false;
            }
            if validate {
                v_last_code = code;
            }
            i += 1;
        }

        if has_control {
            return extract_hostname(&without_controls(url), url_is_valid, validate);
        }

        if let Some(identifier) = index_of_identifier.filter(|&i| i >= start && i < end) {
            start = identifier + 1;
        }

        if at(url, start) == OPEN_BRACKET {
            return match index_of_closing_bracket {
                Some(closing) => (Some(to_lower(&slice(url, start + 1, closing))), false),
                None => (None, false),
            };
        } else if let Some(port) =
            index_of_port.filter(|&i| i > start && i < end && index_of_first_colon == Some(i))
        {
            end = port;
        }

        if start >= end {
            return (None, false);
        }

        if validate
            && v_valid
            && index_of_identifier.is_none()
            && index_of_port.is_none()
            && index_of_closing_bracket.is_none()
            && at(url, end - 1) != DOT
            && end - start <= 255
            && end as isize - v_last_dot - 1 <= 63
            && v_last_code != HYPHEN
        {
            validated = true;
        }
    }

    while end > start + 1 && at(url, end - 1) == DOT {
        end -= 1;
    }

    let hostname = slice(url, start, end);
    if has_upper {
        (Some(to_lower(&hostname)), validated)
    } else {
        (Some(hostname), validated)
    }
}

fn is_probably_ipv4(hostname: &[u16]) -> bool {
    if hostname.len() < 7 || hostname.len() > 15 {
        return false;
    }
    let mut dots = 0;
    for &unit in hostname {
        let code = u32::from(unit);
        if code == DOT {
            dots += 1;
        } else if !(48..=57).contains(&code) {
            return false;
        }
    }
    dots == 3 && at(hostname, 0) != DOT && at(hostname, hostname.len() - 1) != DOT
}

fn is_probably_ipv6(hostname: &[u16]) -> bool {
    if hostname.len() < 3 {
        return false;
    }
    let start = usize::from(at(hostname, 0) == OPEN_BRACKET);
    let mut end = hostname.len();
    if at(hostname, end - 1) == CLOSE_BRACKET {
        end -= 1;
    }
    if end as isize - start as isize > 39 {
        return false;
    }
    let mut has_colon = false;
    for i in start..end {
        let code = at(hostname, i);
        if code == COLON {
            has_colon = true;
        } else if !((48..=57).contains(&code)
            || (97..=102).contains(&code)
            || (65..=70).contains(&code))
        {
            return false;
        }
    }
    has_colon
}

fn is_ip(hostname: &[u16]) -> bool {
    is_probably_ipv6(hostname) || is_probably_ipv4(hostname)
}

struct Tables {
    label: Vec<u16>,
    edge_offset: Vec<usize>,
    edge_hash: Vec<u32>,
    wildcard_edge: Vec<Option<usize>>,
}

fn label_hash(units: impl DoubleEndedIterator<Item = u16>) -> u32 {
    units.rev().fold(5381u32, |hash, unit| {
        hash.wrapping_mul(33) ^ u32::from(unit)
    })
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let label: Vec<u16> = trie::LABEL_TEXT.encode_utf16().collect();
        let nodes = trie::NODE_FLAGS.len();
        let edges = trie::EDGE_LENGTH.len();
        let mut edge_offset = vec![0usize; edges];
        let mut edge_hash = vec![0u32; edges];
        let mut wildcard_edge = vec![None; nodes];
        let mut offset = 0usize;
        for (node, wildcard) in wildcard_edge.iter_mut().enumerate() {
            let first = usize::from(trie::EDGE_START[node]);
            let last = usize::from(trie::EDGE_START[node + 1]);
            for edge in first..last {
                edge_offset[edge] = offset;
                let end = offset + usize::from(trie::EDGE_LENGTH[edge]);
                edge_hash[edge] = label_hash(label[offset..end].iter().copied());
                if trie::EDGE_LENGTH[edge] == 1 && label[offset] == STAR {
                    *wildcard = Some(edge);
                }
                offset = end;
            }
        }
        Tables {
            label,
            edge_offset,
            edge_hash,
            wildcard_edge,
        }
    })
}

fn label_equals(t: &Tables, edge: usize, hostname: &[u16], start: usize, length: usize) -> bool {
    if usize::from(trie::EDGE_LENGTH[edge]) != length {
        return false;
    }
    let offset = t.edge_offset[edge];
    t.label[offset..offset + length] == hostname[start..start + length]
}

fn find_edge(
    t: &Tables,
    node: usize,
    hash: u32,
    hostname: &[u16],
    start: usize,
    length: usize,
) -> Option<usize> {
    let mut lo = usize::from(trie::EDGE_START[node]);
    let mut hi = usize::from(trie::EDGE_START[node + 1]);
    while lo < hi {
        let mid = (lo + hi) / 2;
        match t.edge_hash[mid].cmp(&hash) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => {
                let mut e = mid;
                while t.edge_hash[e] == hash {
                    if label_equals(t, e, hostname, start, length) {
                        return Some(e);
                    }
                    if e == lo {
                        break;
                    }
                    e -= 1;
                }
                for e in mid + 1..hi {
                    if t.edge_hash[e] != hash {
                        break;
                    }
                    if label_equals(t, e, hostname, start, length) {
                        return Some(e);
                    }
                }
                return None;
            }
        }
    }
    None
}

struct Match {
    start: usize,
    end: usize,
}

fn walk(t: &Tables, hostname: &[u16], root: usize) -> Option<Match> {
    let mut node = root;
    let mut end = hostname.len();
    let mut hash = 5381u32;
    let mut found = None;
    for i in (0..hostname.len()).rev() {
        let code = hostname[i];
        if u32::from(code) == DOT {
            let start = i + 1;
            let Some(edge) =
                find_edge(t, node, hash, hostname, start, end - start).or(t.wildcard_edge[node])
            else {
                return found;
            };
            node = usize::from(trie::EDGE_CHILD[edge]);
            if trie::NODE_FLAGS[node] & ALLOWED_MASK != 0 {
                found = Some(Match { start, end });
            }
            end = i;
            hash = 5381;
        } else {
            hash = hash.wrapping_mul(33) ^ u32::from(code);
        }
    }
    if let Some(edge) = find_edge(t, node, hash, hostname, 0, end).or(t.wildcard_edge[node]) {
        node = usize::from(trie::EDGE_CHILD[edge]);
        if trie::NODE_FLAGS[node] & ALLOWED_MASK != 0 {
            found = Some(Match { start: 0, end });
        }
    }
    found
}

fn public_suffix_start(hostname: &[u16]) -> usize {
    let t = tables();
    if let Some(m) = walk(t, hostname, trie::EXCEPTIONS_ROOT) {
        return (m.end + 1).min(hostname.len());
    }
    if let Some(m) = walk(t, hostname, trie::RULES_ROOT) {
        return m.start;
    }
    hostname
        .iter()
        .rposition(|&c| u32::from(c) == DOT)
        .map_or(0, |i| i + 1)
}

fn last_dot_at_or_before(hostname: &[u16], from: isize) -> Option<usize> {
    if hostname.is_empty() {
        return None;
    }
    let from = from.clamp(0, hostname.len() as isize - 1) as usize;
    (0..=from).rev().find(|&i| u32::from(hostname[i]) == DOT)
}

fn domain_of(hostname: &[u16], suffix_len: usize) -> Option<&[u16]> {
    let leading_dots = hostname
        .iter()
        .take_while(|&&c| u32::from(c) == DOT)
        .count();
    if suffix_len == hostname.len() - leading_dots {
        return None;
    }
    let before_suffix = hostname.len() as isize - suffix_len as isize - 2;
    match last_dot_at_or_before(hostname, before_suffix) {
        Some(dot) => Some(&hostname[dot + 1..]),
        None => Some(hostname),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values are tldts 7.4.18 output (scripts/login_site_oracle.sh):
    // (input, getDomain(plainHost(input)), loginSite(input)).
    const CASES: &[(&str, Option<&str>, &str)] = &[
        ("www.example.com", Some("example.com"), "example.com"),
        ("a.b.example.co.uk", Some("example.co.uk"), "example.co.uk"),
        ("foo.github.io", Some("foo.github.io"), "foo.github.io"),
        ("github.io", None, "github.io"),
        ("localhost", None, "localhost"),
        ("foo.localhost", Some("foo.localhost"), "foo.localhost"),
        ("127.0.0.1", None, "127.0.0.1"),
        ("[::1]", None, "[::1]"),
        ("::1", None, "::1"),
        ("www.ck", Some("www.ck"), "www.ck"),
        ("ck", None, "ck"),
        ("foo.ck", None, "foo.ck"),
        ("bar.foo.ck", Some("bar.foo.ck"), "bar.foo.ck"),
        ("example.com.", Some("example.com"), "example.com"),
        ("Example.COM", Some("example.com"), "example.com"),
        ("WWW.Example.Co.UK.", Some("example.co.uk"), "example.co.uk"),
        ("xn--fiqs8s", None, "xn--fiqs8s"),
        ("xn--55qx5d.cn", None, "xn--55qx5d.cn"),
        (
            "www.xn--55qx5d.cn",
            Some("www.xn--55qx5d.cn"),
            "www.xn--55qx5d.cn",
        ),
        ("a.b.c.xn--p1ai", Some("c.xn--p1ai"), "c.xn--p1ai"),
        (
            "abc.xn--zfr164b",
            Some("abc.xn--zfr164b"),
            "abc.xn--zfr164b",
        ),
        ("com", None, "com"),
        ("co.uk", None, "co.uk"),
        ("example.co.uk", Some("example.co.uk"), "example.co.uk"),
        ("google.com", Some("google.com"), "google.com"),
        ("accounts.google.com", Some("google.com"), "google.com"),
        ("mail.google.co.jp", Some("google.co.jp"), "google.co.jp"),
        (
            "foo.bar.blogspot.com",
            Some("bar.blogspot.com"),
            "bar.blogspot.com",
        ),
        (
            "user.s3.amazonaws.com",
            Some("user.s3.amazonaws.com"),
            "user.s3.amazonaws.com",
        ),
        (
            "bucket.s3.us-east-1.amazonaws.com",
            Some("bucket.s3.us-east-1.amazonaws.com"),
            "bucket.s3.us-east-1.amazonaws.com",
        ),
        ("x.appspot.com", Some("x.appspot.com"), "x.appspot.com"),
        (
            "foo.city.kawasaki.jp",
            Some("city.kawasaki.jp"),
            "city.kawasaki.jp",
        ),
        (
            "city.kawasaki.jp",
            Some("city.kawasaki.jp"),
            "city.kawasaki.jp",
        ),
        ("kawasaki.jp", Some("kawasaki.jp"), "kawasaki.jp"),
        (
            "a.b.kawasaki.jp",
            Some("a.b.kawasaki.jp"),
            "a.b.kawasaki.jp",
        ),
        (
            "www.city.kawasaki.jp",
            Some("city.kawasaki.jp"),
            "city.kawasaki.jp",
        ),
        ("", None, ""),
        (".", None, ""),
        ("a.", None, "a"),
        (".com", None, ".com"),
        ("..example.com", None, "..example.com"),
        ("example..com", None, "example..com"),
        ("-example.com", None, "-example.com"),
        ("example-.com", None, "example-.com"),
        ("a_b.example.com", Some("example.com"), "example.com"),
        ("_dmarc.example.com", Some("example.com"), "example.com"),
        ("exa mple.com", None, "exa mple.com"),
        ("example.com:8080", Some("example.com"), "example.com"),
        ("user@example.com", Some("example.com"), "example.com"),
        (
            "https://www.example.com/path",
            Some("example.com"),
            "example.com",
        ),
        ("http://[::1]:3000/", None, "http://[::1]:3000/"),
        ("mailto:a@b.com", Some("b.com"), "b.com"),
        ("data:text", None, "data:text"),
        ("2a01:e35::1", None, "2a01:e35::1"),
        ("1.2.3.4", None, "1.2.3.4"),
        ("1.2.3", Some("2.3"), "2.3"),
        ("256.256.256.256", None, "256.256.256.256"),
        ("01.02.03.04", None, "01.02.03.04"),
        ("abc", None, "abc"),
        ("münchen.de", Some("münchen.de"), "münchen.de"),
        ("www.MÜNCHEN.de", Some("münchen.de"), "münchen.de"),
        ("شبكة.المغرب", Some("شبكة.المغرب"), "شبكة.المغرب"),
        ("a.b.المغرب", Some("b.المغرب"), "b.المغرب"),
        ("foo.vercel.app", Some("foo.vercel.app"), "foo.vercel.app"),
        ("vercel.app", None, "vercel.app"),
        (
            "my.site.netlify.app",
            Some("site.netlify.app"),
            "site.netlify.app",
        ),
        ("x.y.z.workers.dev", Some("z.workers.dev"), "z.workers.dev"),
        ("mail.yahoo.co.uk", Some("yahoo.co.uk"), "yahoo.co.uk"),
        ("example.de", Some("example.de"), "example.de"),
        ("example.org", Some("example.org"), "example.org"),
        ("foo.kh", Some("foo.kh"), "foo.kh"),
        ("www.foo.kh", Some("foo.kh"), "foo.kh"),
        ("foo.er", None, "foo.er"),
        ("sub.example.test", Some("example.test"), "example.test"),
        (
            "a.b.compute.amazonaws.com",
            Some("a.b.compute.amazonaws.com"),
            "a.b.compute.amazonaws.com",
        ),
        ("x.ec2.internal", Some("ec2.internal"), "ec2.internal"),
        ("foo.bar.baz", Some("bar.baz"), "bar.baz"),
        ("example.com..", Some("example.com"), "example.com"),
        ("EXAMPLE.com.", Some("example.com"), "example.com"),
    ];

    #[test]
    fn matches_tldts_through_plain_host_and_login_site() {
        for &(input, domain, site) in CASES {
            assert_eq!(
                get_domain(&plain_host(input)).as_deref(),
                domain,
                "getDomain({input:?})"
            );
            assert_eq!(login_site(input), site, "loginSite({input:?})");
        }
    }

    #[test]
    fn get_domain_on_raw_input_matches_tldts() {
        let cases: &[(&str, Option<&str>)] = &[
            ("WWW.Example.COM", Some("example.com")),
            ("www.MÜNCHEN.de", Some("münchen.de")),
            ("Ü.de", Some("Ü.de")),
            ("www.Ü.de", Some("Ü.de")),
            ("EXAMPLE.COM.", Some("example.com")),
            ("HTTPS://Foo.GitHub.IO/x", Some("foo.github.io")),
            ("example.com\t", Some("example.com")),
            ("ex\tample.com", Some("example.com")),
            ("//www.example.co.uk/a", Some("example.co.uk")),
            ("file://host.example.com/x", Some("example.com")),
            ("file:///x", None),
            ("https:www.example.com", Some("example.com")),
            ("[::1]", None),
            ("[2001:DB8::1]", None),
            ("foo:bar", None),
            ("http://user:pw@www.example.com:8080/", Some("example.com")),
            ("WS://a.b.example.com", Some("example.com")),
            ("İ.example.com", Some("example.com")),
            ("x.İ.de", Some("İ.de")),
        ];
        for &(input, expected) in cases {
            assert_eq!(
                get_domain(input).as_deref(),
                expected,
                "getDomain({input:?})"
            );
        }
    }

    #[test]
    fn label_length_limit_counts_utf16_units() {
        let long = format!("{}.com", "a".repeat(64));
        let longest = format!("{}.com", "a".repeat(63));
        assert_eq!(get_domain(&long), None);
        assert_eq!(get_domain(&longest).as_deref(), Some(longest.as_str()));
        let astral = format!("{}.com", "\u{1F600}".repeat(32));
        assert_eq!(
            get_domain(&astral),
            None,
            "32 astral chars are 64 UTF-16 units"
        );
        let astral_ok = format!("{}a.com", "\u{1F600}".repeat(31));
        assert_eq!(get_domain(&astral_ok).as_deref(), Some(astral_ok.as_str()));
    }

    #[test]
    fn plain_host_strips_one_trailing_dot() {
        assert_eq!(plain_host("Example.COM."), "example.com");
        assert_eq!(plain_host("example.com.."), "example.com.");
        assert_eq!(plain_host(""), "");
    }

    #[test]
    fn trie_tables_are_consistent() {
        let t = tables();
        assert_eq!(
            t.label.len(),
            trie::EDGE_LENGTH
                .iter()
                .map(|&l| usize::from(l))
                .sum::<usize>()
        );
        assert_eq!(
            usize::from(trie::EDGE_START[trie::NODE_FLAGS.len()]),
            trie::EDGE_LENGTH.len()
        );
    }
}
