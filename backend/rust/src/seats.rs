use std::collections::HashSet;

pub(crate) struct SeatSession<'a> {
    pub email: Option<&'a str>,
    pub token: bool,
    pub scopes: &'a [&'a str],
}

pub(crate) fn seat_count(admins: &[&str], members: &[&str], sessions: &[SeatSession<'_>]) -> usize {
    let mut people: HashSet<String> = HashSet::new();
    for entry in admins.iter().chain(members) {
        if !entry.starts_with('@') {
            people.insert(entry.trim().to_lowercase());
        }
    }
    let mut paired = false;
    let mut owner_known = admins.iter().any(|entry| !entry.starts_with('@'));
    for session in sessions {
        if session.token {
            continue;
        }
        if let Some(email) = session.email {
            people.insert(email.trim().to_lowercase());
            if session.scopes.contains(&"admin") {
                owner_known = true;
            }
        } else {
            paired = true;
        }
    }
    people.len() + usize::from(paired && !owner_known)
}

#[cfg(test)]
mod tests {
    use super::{SeatSession, seat_count};

    fn session<'a>(email: Option<&'a str>, scopes: &'a [&'a str]) -> SeatSession<'a> {
        SeatSession {
            email,
            token: false,
            scopes,
        }
    }

    #[test]
    fn counts_people_once_each_like_the_node_oracle() {
        let admins = ["ada@example.test"];
        let members = ["grace@example.test", "@example.test"];
        assert_eq!(seat_count(&admins, &members, &[]), 2);
        assert_eq!(
            seat_count(
                &admins,
                &members,
                &[
                    session(Some("Ada@Example.test"), &[]),
                    session(Some("ada@example.test"), &[]),
                    session(None, &[]),
                ],
            ),
            2
        );
        assert_eq!(
            seat_count(
                &admins,
                &members,
                &[session(Some("linus@example.test"), &[])],
            ),
            3
        );
        let token = SeatSession {
            email: Some("bot@example.test"),
            token: true,
            scopes: &[],
        };
        assert_eq!(seat_count(&admins, &members, &[token]), 2);
    }

    #[test]
    fn paired_owner_counts_once_unless_known_by_address() {
        let owner = session(None, &["admin", "client"]);
        assert_eq!(
            seat_count(
                &[],
                &["grace@example.test"],
                &[owner, session(Some("grace@example.test"), &["client"])],
            ),
            2
        );
        let owner = session(None, &["admin", "client"]);
        assert_eq!(
            seat_count(&["ada@example.test"], &["grace@example.test"], &[owner],),
            2
        );
        assert_eq!(
            seat_count(
                &[],
                &[],
                &[session(None, &[]), session(None, &[]), session(None, &[]),],
            ),
            1
        );
        assert_eq!(seat_count(&[], &[], &[]), 0);
        assert_eq!(seat_count(&[], &["@example.test"], &[]), 0);
    }

    #[test]
    fn properties_never_count_domains_tokens_or_duplicates() {
        let mut state = 0x853C_49E6_748F_EA9Bu64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        const ADDRESSES: &[&str] = &[
            "ada@example.test",
            "ADA@example.test",
            "grace@example.test",
            "@example.test",
        ];
        for _ in 0..300 {
            let listed: Vec<&str> = (0..(next() % 6) as usize)
                .map(|_| ADDRESSES[(next() % ADDRESSES.len() as u64) as usize])
                .collect();
            let plain: Vec<&str> = listed
                .iter()
                .copied()
                .filter(|entry| !entry.starts_with('@'))
                .collect();
            let count = seat_count(&listed, &[], &[]);
            let mut unique: Vec<String> = plain.iter().map(|entry| entry.to_lowercase()).collect();
            unique.sort();
            unique.dedup();
            assert_eq!(count, unique.len(), "{listed:?}");
            assert_eq!(seat_count(&listed, &listed, &[]), count, "idempotent");
        }
    }
}
