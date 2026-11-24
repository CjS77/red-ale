//! Clearing the lock a killed writer left behind, for a caller that knows no program has the book open.
//!
//! red-ale never breaks a lock on its own: neither lock has a staleness check (`crate::lock`, `red_ale_sql`'s
//! `gnclock`). A process killed while it held a book leaves its `.LCK` file or `gnclock` row, and every later open
//! is refused with `book-locked`. Only a caller that knows no writer can be running, such as a supervisor starting up,
//! may clear it, and it does so through the CLI's `red-ale unlock`, never through the API.
//!
//! What counts as a book: a regular file starting with SQLite's header is an SQLite book; one that is gzipped, or
//! whose first non-blank character is `<`, is an XML book. In a folder, every regular file named `*.LCK` is an XML
//! book's lock, whether or not its book is beside it (a new book's lock is taken before its first save writes the
//! file), and every SQLite file's `gnclock` rows are its lock.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use red_ale_sql::{LockOwner, SqlError};

use crate::lock::lock_path;

/// The first bytes of every SQLite database.
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";

/// The first bytes of a gzip stream.
const GZIP_MAGIC: &[u8] = &[0x1f, 0x8b];

/// What one lock was, now removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cleared {
    /// An XML book's `.LCK` file, deleted.
    LockFile(PathBuf),
    /// An SQLite book's `gnclock` rows, deleted, with the holders they named.
    LockRows {
        /// The book.
        book: PathBuf,
        /// The `Hostname` and `PID` of each row, in `rowid` order.
        holders: Vec<LockOwner>,
    },
}

/// Why a lock could not be cleared.
#[derive(Debug, thiserror::Error)]
pub enum UnlockError {
    /// The path is neither a book nor a folder, nor a book never saved whose `.LCK` is beside where it would be.
    #[error("{0} is neither a book nor a folder")]
    NotABook(PathBuf),
    /// A file could not be read or removed.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What failed.
        source: io::Error,
    },
    /// An SQLite book's lock could not be cleared; nothing in it changed.
    #[error("{path}: {source}")]
    Sql {
        /// The book.
        path: PathBuf,
        /// What failed.
        source: SqlError,
    },
}

/// The format of a book, as far as clearing its lock needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Xml,
    Sqlite,
}

/// Clear the lock of the book at `path`, or of every book directly in the folder at `path`, passing each lock
/// removed to `cleared` as it goes, so a failure part way still reports what was already removed. Nothing but the
/// locks changes: for an SQLite book only its `gnclock` rows.
pub fn clear(path: &Path, cleared: &mut dyn FnMut(&Cleared)) -> Result<(), UnlockError> {
    let mut report = |lock: Option<Cleared>| lock.iter().for_each(&mut *cleared);
    if path.is_dir() {
        folder_files(path)?
            .iter()
            .try_for_each(|file| clear_in_folder(file).map(&mut report))
    } else {
        clear_book(path).map(report)
    }
}

fn clear_book(book: &Path) -> Result<Option<Cleared>, UnlockError> {
    let lock = lock_path(book);
    match kind(book)? {
        Some(Kind::Sqlite) => clear_rows(book),
        Some(Kind::Xml) => remove_lock_file(&lock),
        None if !book.exists() && lock.is_file() => remove_lock_file(&lock),
        None => Err(UnlockError::NotABook(book.to_owned())),
    }
}

fn clear_in_folder(file: &Path) -> Result<Option<Cleared>, UnlockError> {
    if file.extension().is_some_and(|e| e == "LCK") {
        return remove_lock_file(file);
    }
    match kind(file)? {
        Some(Kind::Sqlite) => clear_rows(file),
        _ => Ok(None),
    }
}

/// The regular files directly in `dir`, by name, so the output is the same on every run.
fn folder_files(dir: &Path) -> Result<Vec<PathBuf>, UnlockError> {
    let io_error = |source| UnlockError::Io {
        path: dir.to_owned(),
        source,
    };
    let mut files = fs::read_dir(dir)
        .map_err(io_error)?
        .map(|entry| entry.and_then(|e| Ok((e.file_type()?.is_file(), e.path()))))
        .filter_map(|entry| entry.map(|(is_file, path)| is_file.then_some(path)).transpose())
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_error)?;
    files.sort();
    Ok(files)
}

/// The book's format by its first bytes, or `None` for a path that is not a regular file or not a book.
fn kind(path: &Path) -> Result<Option<Kind>, UnlockError> {
    if !path.is_file() {
        return Ok(None);
    }
    let mut start = Vec::with_capacity(SQLITE_MAGIC.len());
    File::open(path)
        .and_then(|f| f.take(SQLITE_MAGIC.len() as u64).read_to_end(&mut start))
        .map_err(|source| UnlockError::Io {
            path: path.to_owned(),
            source,
        })?;
    let text = start.strip_prefix("\u{feff}".as_bytes()).unwrap_or(&start);
    Ok(if start == SQLITE_MAGIC {
        Some(Kind::Sqlite)
    } else if start.starts_with(GZIP_MAGIC) || text.trim_ascii_start().starts_with(b"<") {
        Some(Kind::Xml)
    } else {
        None
    })
}

/// Delete an SQLite book's `gnclock` rows; `None` when it had none.
fn clear_rows(book: &Path) -> Result<Option<Cleared>, UnlockError> {
    let holders = red_ale_sql::clear_lock(book).map_err(|source| UnlockError::Sql {
        path: book.to_owned(),
        source,
    })?;
    Ok((!holders.is_empty()).then(|| Cleared::LockRows {
        book: book.to_owned(),
        holders,
    }))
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
