#[test]
fn linked_sqlite_includes_the_wal_page_cache_fix() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let version: String = db
        .query_row("SELECT sqlite_version()", [], |row| row.get(0))
        .unwrap();
    let parts: Vec<u32> = version
        .split('.')
        .map(|part| part.parse().unwrap())
        .collect();
    assert!(
        parts.as_slice() >= [3, 54, 0].as_slice(),
        "SQLite {version} predates the CVE-2026-119375 fix (RUSTSEC-2026-0459)"
    );
}

#[test]
fn the_backend_binary_reports_the_sqlite_it_links() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    let (version, source): (String, String) = db
        .query_row("SELECT sqlite_version(), sqlite_source_id()", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_omb-backend"))
        .arg("sqlite-version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{version}\n{source}\n")
    );
}

#[test]
fn linked_sqlite_has_the_full_text_search_pinned_node_creates() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE VIRTUAL TABLE search USING fts5(body);
         INSERT INTO search(body) VALUES ('hello world');",
    )
    .unwrap();
    let hits: i64 = db
        .query_row(
            "SELECT count(*) FROM search WHERE search MATCH 'world'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1);
}
