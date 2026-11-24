//! Clearing the locks a killed writer left behind, on copies of the fixtures in a temporary directory.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use red_ale_service::unlock::{Cleared, UnlockError, clear};
use red_ale_service::{Session, Settings};
use red_ale_sql::LockOwner;
use rusqlite::types::Value;

fn copy_to(dir: &Path, fixture: &str, name: &str) -> PathBuf {
    let dest = dir.join(name);
    std::fs::copy(format!("{}/../../fixtures/{fixture}", env!("CARGO_MANIFEST_DIR")), &dest).unwrap();
    dest
}

/// An XML book whose writer was killed: the book and its empty `.LCK`.
fn locked_xml(dir: &Path, name: &str) -> PathBuf {
    let book = copy_to(dir, "synthetic/rich.gnucash", name);
    std::fs::write(lock(&book), b"").unwrap();
    book
}

/// An SQLite book whose writer was killed: the book with a `gnclock` row.
fn locked_sqlite(dir: &Path, name: &str) -> PathBuf {
    let book = copy_to(dir, "sqlite/synthetic/rich.gnucash", name);
    let conn = rusqlite::Connection::open(&book).unwrap();
    conn.execute("INSERT INTO gnclock VALUES ('gone', 4242)", []).unwrap();
    book
}

fn lock(book: &Path) -> PathBuf {
    PathBuf::from(format!("{}.LCK", book.display()))
}

fn cleared(path: &Path) -> Result<Vec<Cleared>, UnlockError> {
    let mut found = Vec::new();
    clear(path, &mut |lock| found.push(lock.clone()))?;
    Ok(found)
}

fn rows_of(book: &Path, name: &str) -> Cleared {
    Cleared::LockRows {
        book: book.to_owned(),
        holders: vec![LockOwner::new(name, 4242)],
    }
}

/// Every row of every table but `gnclock`, by `rowid`, with `sqlite_master`.
fn rows(book: &Path) -> Vec<(String, Vec<Value>)> {
    let conn = rusqlite::Connection::open_with_flags(book, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name != 'gnclock' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let all = |sql: &str, table: &str| -> Vec<(String, Vec<Value>)> {
        let mut statement = conn.prepare(sql).unwrap();
        let width = statement.column_count();
        statement
            .query_map([], |r| (0..width).map(|i| r.get(i)).collect::<Result<Vec<Value>, _>>())
            .unwrap()
            .map(|row| (table.to_owned(), row.unwrap()))
            .collect()
    };
    let master = all("SELECT * FROM sqlite_master ORDER BY rowid", "sqlite_master");
    master
        .into_iter()
        .chain(
            tables
                .iter()
                .flat_map(|t| all(&format!("SELECT rowid, * FROM \"{t}\" ORDER BY rowid"), t)),
        )
        .collect()
}

fn opens(book: &Path) {
    Session::open(&book.display().to_string(), false, Settings::default())
        .unwrap()
        .close(false)
        .unwrap();
}

#[test]
fn an_xml_lock_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let book = locked_xml(dir.path(), "book.gnucash");
    let before = std::fs::read(&book).unwrap();
    assert_eq!(cleared(&book).unwrap(), [Cleared::LockFile(lock(&book))]);
    assert!(!lock(&book).exists());
    assert_eq!(std::fs::read(&book).unwrap(), before);
    opens(&book);
}

#[test]
fn an_sqlite_lock_row_is_removed_and_every_other_row_kept() {
    let dir = tempfile::tempdir().unwrap();
    let book = locked_sqlite(dir.path(), "book.gnucash");
    let before = rows(&book);
    assert_eq!(cleared(&book).unwrap(), [rows_of(&book, "gone")]);
    assert_eq!(rows(&book), before);
    opens(&book);
}

#[test]
fn a_folder_has_every_kind_of_lock_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let xml = locked_xml(dir.path(), "a.gnucash");
    let sqlite = locked_sqlite(dir.path(), "b.gnucash");
    let unsaved = dir.path().join("c.gnucash");
    std::fs::write(lock(&unsaved), b"").unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"not a book").unwrap();
    assert_eq!(
        cleared(dir.path()).unwrap(),
        [
            Cleared::LockFile(lock(&xml)),
            rows_of(&sqlite, "gone"),
            Cleared::LockFile(lock(&unsaved))
        ]
    );
    opens(&xml);
    opens(&sqlite);
}

#[test]
fn no_lock_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let xml = copy_to(dir.path(), "synthetic/rich.gnucash", "a.gnucash");
    let sqlite = copy_to(dir.path(), "sqlite/synthetic/rich.gnucash", "b.gnucash");
    let before = [std::fs::read(&xml).unwrap(), std::fs::read(&sqlite).unwrap()];
    assert_eq!(cleared(&xml).unwrap(), []);
    assert_eq!(cleared(&sqlite).unwrap(), []);
    assert_eq!(cleared(dir.path()).unwrap(), []);
    assert_eq!([std::fs::read(&xml).unwrap(), std::fs::read(&sqlite).unwrap()], before);
    let mut names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, ["a.gnucash", "b.gnucash"]);
}

#[test]
fn a_path_that_is_neither_a_book_nor_a_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = dir.path().join("notes.txt");
    std::fs::write(&text, b"not a book").unwrap();
    std::fs::write(lock(&text), b"").unwrap();
    let missing = dir.path().join("missing.gnucash");
    [text.clone(), missing].iter().for_each(|path| {
        let err = cleared(path).unwrap_err();
        assert!(matches!(&err, UnlockError::NotABook(p) if p == path), "{err}");
    });
    assert!(lock(&text).exists(), "a refused path's neighbours are left alone");
}
