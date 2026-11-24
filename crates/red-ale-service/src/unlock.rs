//! Clearing the lock a killed writer left behind, for a caller that knows no program has the book open.
//!
//! red-ale never breaks a lock on its own: neither lock has a staleness check (`crate::lock`, `red_ale_sql`'s
//! `gnclock`). A process killed while it held a book leaves its `.LCK` file or `gnclock` row, and every later open
//! is refused with `book-locked`. Only a caller that knows no writer can be running, such as a supervisor starting up,
//! may clear it, and it does so through the CLI's `red-ale unlock`, never through the API.
//!
//! What counts as a book: a regular file starting with SQLite's header is an SQLite book; one that is gzipped, or
//! whose first non-blank character is `<`, is an XML book. A path where no file exists is a book never saved when its
//! `.LCK` exists, since a new book's lock is taken before its first save writes the file. Anything else, a folder
//! included, is refused.
//!
//! This module owns the order of the SQLite case: back the book up, then clear. `red_ale_sql` owns `gnclock` and the
//! connection; the backup is a file beside the book, named as [`crate::files`] names every backup.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use red_ale_sql::{LockOwner, SqlError};

use crate::backend::{Format, first_bytes};
use crate::error::ServiceError;
use crate::files::backup_with;
use crate::lock::lock_path;

/// The first bytes of a gzip stream.
const GZIP_MAGIC: &[u8] = &[0x1f, 0x8b];

/// How many bytes of a file to read to tell its format: SQLite's 16-byte header.
const SNIFF_LEN: usize = 16;

/// What one lock was, now removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cleared {
    /// An XML book's `.LCK` file, deleted.
    LockFile(PathBuf),
    /// An SQLite book's lock, cleared after the book was backed up: its `gnclock` rows deleted, and a hot journal
    /// rolled back.
    LockRows {
        /// The book.
        book: PathBuf,
        /// The `Hostname` and `PID` of each row, in `rowid` order; none when only a hot journal was rolled back.
        holders: Vec<LockOwner>,
        /// The copy of the book taken before anything changed, `<book>.<YYYYMMDDhhmmss>.gnucash`, with the hot
        /// journal beside it as `<backup>-journal` when there was one.
        backup: PathBuf,
    },
}

/// Why a lock could not be cleared.
#[derive(Debug, thiserror::Error)]
pub enum UnlockError {
    /// The path is not a book, nor a book never saved whose `.LCK` is beside where it would be.
    #[error("{0} is not a book")]
    NotABook(PathBuf),
    /// A file could not be read or removed.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
    /// The backup of an SQLite book could not be made; nothing in the book changed.
    #[error("{0}")]
    Backup(ServiceError),
    /// An SQLite book's lock could not be cleared.
    #[error("{path}: {source}")]
    Sql {
        /// The book.
        path: PathBuf,
        /// What failed.
        source: SqlError,
    },
}

/// Clear the lock of the book at `book`, returning what was removed, or `None` when it held no lock. Nothing but the
/// lock changes: for an XML book its `.LCK` file; for an SQLite book its `gnclock` rows and a hot journal, which is
/// rolled back to the last committed state, both only after the book and journal are copied to a backup.
pub fn clear(book: &Path) -> Result<Option<Cleared>, UnlockError> {
    let lock = lock_path(book);
    match format(book)? {
        Some(Format::Sqlite) => clear_sqlite(book),
        Some(Format::Xml) => remove_lock_file(&lock),
        None if !book.exists() && lock.is_file() => remove_lock_file(&lock),
        None => Err(UnlockError::NotABook(book.to_owned())),
    }
}

/// The book's format by its first bytes, or `None` for a path that is not a regular file or not a book.
fn format(path: &Path) -> Result<Option<Format>, UnlockError> {
    if !path.is_file() {
        return Ok(None);
    }
    let start = first_bytes(path, SNIFF_LEN).map_err(|source| UnlockError::Io {
        path: path.to_owned(),
        source,
    })?;
    let text = start.strip_prefix("\u{feff}".as_bytes()).unwrap_or(&start);
    let is_xml = start.starts_with(GZIP_MAGIC) || text.trim_ascii_start().starts_with(b"<");
    Ok(match Format::of_start(&start) {
        Format::Sqlite => Some(Format::Sqlite),
        Format::Xml => is_xml.then_some(Format::Xml),
    })
}

/// Back an SQLite book up and clear its lock; `None`, with no backup and no write, when it has no lock to clear.
fn clear_sqlite(book: &Path) -> Result<Option<Cleared>, UnlockError> {
    let sql_error = |source| UnlockError::Sql {
        path: book.to_owned(),
        source,
    };
    if !red_ale_sql::has_lock_to_clear(book).map_err(sql_error)? {
        return Ok(None);
    }
    let backup = back_up(book)?;
    let holders = red_ale_sql::clear_lock(book).map_err(sql_error)?;
    Ok(Some(Cleared::LockRows {
        book: book.to_owned(),
        holders,
        backup,
    }))
}

/// Copy the book to `<book>.<YYYYMMDDhhmmss>.gnucash`, and a hot journal with it to `<backup>-journal`, before any
/// connection opens the book for writing, so the pair recovers to the state the book does. The backup is a copy,
/// never a hard link, since clearing then changes the book in place.
fn back_up(book: &Path) -> Result<PathBuf, UnlockError> {
    let backup = backup_with(book, |tmp| {
        fs::copy(book, tmp).map(drop).map_err(|source| ServiceError::Io {
            path: tmp.to_owned(),
            source,
        })
    })
    .map_err(UnlockError::Backup)?;
    let journal = with_suffix(book, "-journal");
    if fs::metadata(&journal).is_ok_and(|meta| meta.len() > 0) {
        let target = with_suffix(&backup, "-journal");
        copy_new(&journal, &target).map_err(|source| {
            let _ = fs::remove_file(&backup);
            UnlockError::Backup(ServiceError::Backup { path: target, source })
        })?;
    }
    Ok(backup)
}

/// Copy `from` to `to`, which must not exist yet, keeping `from`'s permissions.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut out = OpenOptions::new().write(true).create_new(true).open(to)?;
    io::copy(&mut File::open(from)?, &mut out)?;
    out.set_permissions(fs::metadata(from)?.permissions())?;
    out.sync_all()
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Delete a `.LCK` file; `None` when there was none.
fn remove_lock_file(lock: &Path) -> Result<Option<Cleared>, UnlockError> {
    match fs::remove_file(lock) {
        Ok(()) => Ok(Some(Cleared::LockFile(lock.to_owned()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(UnlockError::Io {
            path: lock.to_owned(),
            source,
        }),
    }
}
