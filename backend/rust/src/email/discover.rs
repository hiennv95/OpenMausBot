//! Where a mailbox's mail servers are, from its address alone, as far as pinned Node's server/email/discover.ts finds
//! them without a DNS lookup: the domain's own autoconfig file, its well-known autoconfig file, the well-known providers,
//! Thunderbird's public list, and last the usual names. Each is only a list of places to try; nothing here sees a
//! password. The mail clients (wire.rs) send it only over TLS to a host whose certificate is valid for that exact name,
//! and never on a connection that did not upgrade.
//!
//! Not looked up: MX, SRV, CNAME and PTR records. A domain whose mail host is only named there is not found by this.
use super::rules::{
    Candidates, discover_host, domain_of, guessed_candidates, known_candidates, parse_autoconfig,
};
use super::wire::Fut;
use futures_util::future::join3;
use std::time::Duration;

/// A fetch of an autoconfig file gives up after this long and reads at most this many bytes.
pub const FETCH_WITHIN: Duration = Duration::from_secs(4);
pub const FETCH_MAX: usize = 256 * 1024;

/// The text at an https address, or none: an address that is not https, a redirect, a status outside 200..=299, a
/// body past `FETCH_MAX`, a slow or failed answer.
pub trait Fetch: Send + Sync {
    fn text<'a>(&'a self, url: &'a str) -> Fut<'a, Option<String>>;
}

async fn autoconfig(fetch: &dyn Fetch, url: &str, domain: &str) -> Candidates {
    match fetch.text(url).await {
        Some(xml) if !xml.is_empty() => parse_autoconfig(&xml, domain),
        _ => Candidates::default(),
    }
}

/// Every place to try for this address, likeliest first, each once.
pub async fn discover(address: &str, fetch: &dyn Fetch) -> Candidates {
    let domain = domain_of(address);
    let mut out = Candidates::default();
    if !discover_host(&domain) {
        return out;
    }
    let (own, well_known, listed) = join3(
        autoconfig(
            fetch,
            &format!("https://autoconfig.{domain}/mail/config-v1.1.xml"),
            &domain,
        ),
        autoconfig(
            fetch,
            &format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
            &domain,
        ),
        autoconfig(
            fetch,
            &format!("https://autoconfig.thunderbird.net/v1.1/{domain}"),
            &domain,
        ),
    )
    .await;
    out.merge(own);
    out.merge(well_known);
    let known = known_candidates(&domain);
    out.provider = known.provider.clone();
    out.merge(known);
    out.merge(listed);
    out.merge(guessed_candidates(&domain));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::rules::Username;
    use crate::email::store::Server;
    use std::sync::Mutex;

    struct Files {
        files: Vec<(String, String)>,
        asked: Mutex<Vec<String>>,
    }

    impl Fetch for Files {
        fn text<'a>(&'a self, url: &'a str) -> Fut<'a, Option<String>> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(url.to_owned());
                self.files
                    .iter()
                    .find(|(at, _)| at == url)
                    .map(|(_, text)| text.clone())
            })
        }
    }

    fn files(files: Vec<(&str, String)>) -> Files {
        Files {
            files: files
                .into_iter()
                .map(|(at, text)| (at.to_owned(), text))
                .collect(),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn config(imap: &str, smtp: &str) -> String {
        format!(
            r#"<clientConfig><emailProvider>
<incomingServer type="imap"><hostname>{imap}</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILLOCALPART%</username></incomingServer>
<outgoingServer type="smtp"><hostname>{smtp}</hostname><port>587</port><socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider></clientConfig>"#
        )
    }

    fn at(servers: &[Server]) -> Vec<(String, u16, bool)> {
        servers
            .iter()
            .map(|s| (s.host.clone(), s.port, s.secure))
            .collect()
    }

    #[tokio::test]
    async fn the_three_files_are_asked_for_over_https_and_the_usual_names_come_last() {
        let none = files(vec![]);
        let found = discover("Ann@Shop.Example", &none).await;
        let mut asked = none.asked.lock().unwrap().clone();
        asked.sort();
        assert_eq!(
            asked,
            [
                "https://autoconfig.shop.example/mail/config-v1.1.xml",
                "https://autoconfig.thunderbird.net/v1.1/shop.example",
                "https://shop.example/.well-known/autoconfig/mail/config-v1.1.xml",
            ]
        );
        assert!(asked.iter().all(|url| url.starts_with("https://")));
        assert_eq!(
            at(&found.imap),
            [
                ("imap.shop.example".to_owned(), 993, true),
                ("imap.shop.example".to_owned(), 143, false),
                ("mail.shop.example".to_owned(), 993, true),
                ("mail.shop.example".to_owned(), 143, false)
            ]
        );
        assert_eq!(
            found.smtp.first().map(|s| (s.host.as_str(), s.port)),
            Some(("smtp.shop.example", 587))
        );
        assert_eq!(found.username, None);
    }

    #[tokio::test]
    async fn a_domains_own_file_comes_before_its_well_known_file_the_provider_list_and_the_guesses()
    {
        let own = config("own-imap.shop.example", "own-smtp.shop.example");
        let well_known = config("wk-imap.%EMAILDOMAIN%", "wk-smtp.%EMAILDOMAIN%");
        let listed = config("listed-imap.shop.example", "listed-smtp.shop.example");
        let fetch = files(vec![
            ("https://autoconfig.shop.example/mail/config-v1.1.xml", own),
            (
                "https://shop.example/.well-known/autoconfig/mail/config-v1.1.xml",
                well_known,
            ),
            (
                "https://autoconfig.thunderbird.net/v1.1/shop.example",
                listed,
            ),
        ]);
        let found = discover("ann@shop.example", &fetch).await;
        let names: Vec<&str> = found
            .imap
            .iter()
            .filter(|s| s.port == 993)
            .map(|s| s.host.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "own-imap.shop.example",
                "wk-imap.shop.example",
                "listed-imap.shop.example",
                "imap.shop.example",
                "mail.shop.example"
            ]
        );
        assert_eq!(found.username, Some(Username::Localpart));
        let sending: Vec<(&str, u16, bool)> = found
            .smtp
            .iter()
            .take(3)
            .map(|s| (s.host.as_str(), s.port, s.secure))
            .collect();
        assert_eq!(
            sending,
            [
                ("own-smtp.shop.example", 587, false),
                ("wk-smtp.shop.example", 587, false),
                ("listed-smtp.shop.example", 587, false)
            ]
        );
    }

    #[tokio::test]
    async fn a_well_known_provider_is_found_by_its_domain_and_keeps_its_sign_in_rule() {
        let found = discover("ann@gmail.com", &files(vec![])).await;
        assert_eq!(
            found.imap.first().map(|s| s.host.as_str()),
            Some("imap.gmail.com")
        );
        assert_eq!(
            found.provider.as_ref().map(|p| p.hint.provider),
            Some("Google")
        );
    }

    #[tokio::test]
    async fn a_domain_that_is_no_host_name_asks_nobody() {
        let fetch = files(vec![]);
        assert_eq!(
            discover("ann@not a host", &fetch).await,
            Candidates::default()
        );
        assert!(fetch.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_empty_or_bad_file_adds_nothing() {
        let fetch = files(vec![
            (
                "https://autoconfig.shop.example/mail/config-v1.1.xml",
                String::new(),
            ),
            (
                "https://shop.example/.well-known/autoconfig/mail/config-v1.1.xml",
                "<not-config>".to_owned(),
            ),
        ]);
        let found = discover("ann@shop.example", &fetch).await;
        assert_eq!(found.imap.len(), 4);
    }
}
