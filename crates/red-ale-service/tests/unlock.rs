//! Clearing the locks a killed writer left behind, on copies of the fixtures in a temporary directory.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use red_ale_service::unlock::{Cleared, UnlockError, clear};
use red_ale_service::{Session, Settings};
use red_ale_sql::{LockOwner, SqlError};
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

/// The names of the files in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

/// The one backup of `book` in its folder, `<book>.<YYYYMMDDhhmmss>.gnucash`.
fn backup_of(book: &Path) -> PathBuf {
    let name = book.file_name().unwrap().to_str().unwrap();
    let found: Vec<_> = names(book.parent().unwrap())
        .into_iter()
        .filter(|n| {
            n.strip_prefix(&format!("{name}."))
                .and_then(|rest| rest.strip_suffix(".gnucash"))
                .is_some_and(|stamp| stamp.len() == 14 && stamp.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    book.with_file_name(&found[0])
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
    assert_eq!(clear(&book).unwrap(), Some(Cleared::LockFile(lock(&book))));
    assert!(!lock(&book).exists());
    assert_eq!(std::fs::read(&book).unwrap(), before);
    assert_eq!(names(dir.path()), ["book.gnucash"], "an XML book gets no backup");
    opens(&book);
}

#[test]
fn a_never_saved_books_lock_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("new.gnucash");
    std::fs::write(lock(&book), b"").unwrap();
    assert_eq!(clear(&book).unwrap(), Some(Cleared::LockFile(lock(&book))));
    assert!(names(dir.path()).is_empty());
}

#[test]
fn an_sqlite_lock_row_is_removed_after_a_backup_and_every_other_row_kept() {
    let dir = tempfile::tempdir().unwrap();
    let book = locked_sqlite(dir.path(), "book.gnucash");
    let before = rows(&book);
    let bytes = std::fs::read(&book).unwrap();
    let removed = clear(&book).unwrap().unwrap();
    let backup = backup_of(&book);
    assert_eq!(
        removed,
        Cleared::LockRows {
            book: book.clone(),
            holders: vec![LockOwner::new("gone", 4242)],
            backup: backup.clone(),
        }
    );
    assert_eq!(std::fs::read(&backup).unwrap(), bytes, "the backup is the book as it was");
    assert_eq!(rows(&book), before);
    opens(&book);
}

/// A writer killed mid-save leaves a `gnclock` row and a hot journal: the book file holds half-written pages, and
/// the journal the pages they replaced.
fn crashed_mid_save(dir: &Path) -> (PathBuf, PathBuf) {
    let saved = locked_sqlite(dir, "saved.gnucash");
    let book = dir.join("book.gnucash");
    let conn = rusqlite::Connection::open(&saved).unwrap();
    conn.execute_batch("BEGIN; UPDATE accounts SET name = 'half-saved'; DELETE FROM splits;")
        .unwrap();
    conn.cache_flush().unwrap();
    std::fs::copy(&saved, &book).unwrap();
    std::fs::copy(with_suffix(&saved, "-journal"), with_suffix(&book, "-journal")).unwrap();
    conn.execute_batch("ROLLBACK").unwrap();
    drop(conn);
    (book, saved)
}

#[test]
fn a_hot_journal_is_backed_up_with_the_book_then_rolled_back() {
    let dir = tempfile::tempdir().unwrap();
    let (book, saved) = crashed_mid_save(dir.path());
    let journal = with_suffix(&book, "-journal");
    let (bytes, journal_bytes) = (std::fs::read(&book).unwrap(), std::fs::read(&journal).unwrap());
    assert!(!journal_bytes.is_empty());
    let removed = clear(&book).unwrap().unwrap();
    let backup = backup_of(&book);
    assert_eq!(
        removed,
        Cleared::LockRows {
            book: book.clone(),
            holders: vec![LockOwner::new("gone", 4242)],
            backup: backup.clone(),
        }
    );
    assert_eq!(
        std::fs::read(&backup).unwrap(),
        bytes,
        "the backup is the book as the crash left it"
    );
    assert_eq!(
        std::fs::read(with_suffix(&backup, "-journal")).unwrap(),
        journal_bytes,
        "with its journal"
    );
    assert!(
        !std::fs::metadata(&journal).is_ok_and(|m| m.len() > 0),
        "the journal was rolled back"
    );
    assert_eq!(rows(&book), rows(&saved), "the book keeps its last committed rows");
    opens(&book);
}

#[test]
fn no_lock_is_a_no_op_and_makes_no_backup() {
    let dir = tempfile::tempdir().unwrap();
    let xml = copy_to(dir.path(), "synthetic/rich.gnucash", "a.gnucash");
    let sqlite = copy_to(dir.path(), "sqlite/synthetic/rich.gnucash", "b.gnucash");
    let before = [std::fs::read(&xml).unwrap(), std::fs::read(&sqlite).unwrap()];
    assert_eq!(clear(&xml).unwrap(), None);
    assert_eq!(clear(&sqlite).unwrap(), None);
    assert_eq!([std::fs::read(&xml).unwrap(), std::fs::read(&sqlite).unwrap()], before);
    assert_eq!(names(dir.path()), ["a.gnucash", "b.gnucash"]);
}

#[test]
fn a_path_that_is_not_a_book_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = dir.path().join("notes.txt");
    std::fs::write(&text, b"not a book").unwrap();
    std::fs::write(lock(&text), b"").unwrap();
    let folder = dir.path().join("books");
    std::fs::create_dir(&folder).unwrap();
    let in_folder = locked_xml(&folder, "a.gnucash");
    let missing = dir.path().join("missing.gnucash");
    [text.clone(), folder, missing].iter().for_each(|path| {
        let err = clear(path).unwrap_err();
        assert!(matches!(&err, UnlockError::NotABook(p) if p == path), "{err}");
    });
    assert!(lock(&text).exists(), "a refused path's neighbours are left alone");
    assert!(lock(&in_folder).exists(), "and so are the books in a folder");
}

#[test]
fn a_wal_file_is_refused_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let book = locked_sqlite(dir.path(), "wal.gnucash");
    let mut bytes = std::fs::read(&book).unwrap();
    bytes[18] = 2;
    bytes[19] = 2;
    std::fs::write(&book, &bytes).unwrap();
    let err = clear(&book).unwrap_err();
    assert!(
        matches!(
            &err,
            UnlockError::Sql {
                source: SqlError::WriteAheadLog,
                ..
            }
        ),
        "{err}"
    );
    assert_eq!(std::fs::read(&book).unwrap(), bytes);
    assert_eq!(names(dir.path()), ["wal.gnucash"]);
}
