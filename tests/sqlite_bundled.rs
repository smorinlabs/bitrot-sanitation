//! V7: SQLite is compiled in (`rusqlite` `bundled`) and usable.
#[test]
fn bundled_sqlite_opens_and_reports_a_version() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let v: String = conn
        .query_row("select sqlite_version()", [], |r| r.get(0))
        .unwrap();
    assert_eq!(v, bitrot_sanitation::sqlite_version());
    assert!(v.starts_with("3."), "{v}");
}
