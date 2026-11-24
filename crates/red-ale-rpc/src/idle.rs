//! Idle release: a server started with `--release-after` saves and closes a writable book when no call has arrived for
//! that long, so its lock is free for other processes, and reopens it on the next call that needs a book.
//!
//! The released book is remembered in the [`Context`], beside the session it replaces. Reopening is lazy:
//! [`Context::session`] and [`Context::query_any`] reopen it, so "a call that needs a book" is exactly a call that asks
//! for one. A call that needs only the environment uses [`Context::query_env`], which never reopens. Both doors share
//! the dispatcher, so JSON-RPC and MCP behave the same.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use red_ale_service::Session;

use crate::dispatch::{Context, Dispatcher};
use crate::error::RpcError;
use crate::methods::book::{BookInfo, describe};

/// What idle release did, for the server to log.
#[derive(Debug)]
pub enum IdleEvent {
    /// The book was closed and its lock released; `saved` when it had unsaved changes that were saved first.
    Released {
        /// The book's file.
        path: String,
        /// Unsaved changes were saved first.
        saved: bool,
    },
    /// Saving before release failed, so the book stays open; release is tried again after the next idle period.
    SaveFailed {
        /// The book's file.
        path: String,
        /// Why the save failed.
        error: RpcError,
    },
    /// The book was saved but closing it failed. It is remembered as released all the same.
    CloseFailed {
        /// The book's file.
        path: String,
        /// Why the close failed.
        error: RpcError,
    },
    /// A call that needed the released book reopened it.
    Reopened {
        /// The book's file.
        path: String,
    },
}

impl fmt::Display for IdleEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Released { path, saved: true } => write!(f, "saved and released {path} after an idle period"),
            Self::Released { path, saved: false } => write!(f, "released {path} after an idle period"),
            Self::SaveFailed { path, error } => write!(f, "warning: kept {path} open: saving it before release failed: {error}"),
            Self::CloseFailed { path, error } => write!(f, "warning: closing {path} at release failed: {error}"),
            Self::Reopened { path } => write!(f, "reopened {path}"),
        }
    }
}

/// Where idle release says what it did.
pub type IdleReport = Arc<dyn Fn(&IdleEvent) + Send + Sync>;

impl Context {
    /// The released book's `book.info`, if a book is released.
    pub(crate) fn released_info(&self) -> Option<&BookInfo> {
        self.released.as_ref()
    }

    /// Forget the released book, as an explicit `book.close` does. True if there was one.
    pub(crate) fn forget_released(&mut self) -> bool {
        self.released.take().is_some()
    }

    /// Reopen the released book for writing, if there is one. On failure it stays remembered, so the next call tries
    /// again.
    pub(crate) fn reopen_released(&mut self) -> Result<(), RpcError> {
        let Some(path) = self.released_info().map(|info| info.path.clone()) else {
            return Ok(());
        };
        let session = Session::open(&path, false, self.settings.clone())?;
        self.install(session)?;
        self.report(&IdleEvent::Reopened { path });
        Ok(())
    }

    /// Save the open book if it has unsaved changes, close it and remember it. A read-only book holds no lock and is
    /// left open, as is one with a Quote fetch running, whose prices would be lost.
    fn release(&mut self) {
        // Checked first: `session()` would reopen a released book.
        if !self.has_session() || self.quote_fetches.is_running() {
            return;
        }
        let Some((info, saved)) = self.save_for_release() else { return };
        let path = info.path.clone();
        self.released = Some(info);
        let closed = self.take_session().and_then(|s| s.close(false).map_err(RpcError::from));
        self.report(&match closed {
            Ok(()) => IdleEvent::Released { path, saved },
            Err(error) => IdleEvent::CloseFailed { path, error },
        });
    }

    /// Save the open, writable book if it is dirty: its `book.info` as released, and whether it was saved. `None` for a
    /// read-only book, or, having reported why, when the save failed.
    fn save_for_release(&mut self) -> Option<(BookInfo, bool)> {
        let session = self.session().ok().filter(|s| !s.is_read_only())?;
        let dirty = session.is_dirty();
        let saved = if dirty { session.save(None).map(drop) } else { Ok(()) };
        if let Err(e) = saved {
            let path = session.path().display().to_string();
            self.report(&IdleEvent::SaveFailed { path, error: e.into() });
            return None;
        }
        let mut info = describe(session);
        info.released = true;
        info.journal = None;
        Some((info, dirty))
    }

    fn report(&self, event: &IdleEvent) {
        if let Some(report) = &self.idle_report {
            report(event);
        }
    }
}

impl Dispatcher {
    /// Release the open book if no call has arrived for `after` by `now`. Whatever happens, the next idle period
    /// counts from `now`, so a failed save is tried again only after another full period.
    pub fn release_if_idle(&mut self, now: Instant, after: Duration) {
        let ctx = self.context();
        if now.saturating_duration_since(ctx.idle_since) < after {
            return;
        }
        ctx.idle_since = now;
        ctx.release();
    }

    /// Send what idle release does to `report`.
    pub fn set_idle_report(&mut self, report: IdleReport) {
        self.context().idle_report = Some(report);
    }

    /// When the book is next due for release: `after` from the last call, or `None` past the clock's range.
    fn release_due(&mut self, after: Duration) -> Option<Instant> {
        self.context().idle_since.checked_add(after)
    }
}

/// Release the book of `dispatcher` whenever no call has arrived for `after`, telling `report` what was done. A
/// thread wakes when release is due; it stops once the dispatcher is dropped.
///
/// # Errors
///
/// The thread could not be started.
pub fn release_when_idle(dispatcher: &Arc<Mutex<Dispatcher>>, after: Duration, report: IdleReport) -> std::io::Result<()> {
    lock(dispatcher).set_idle_report(report);
    let weak = Arc::downgrade(dispatcher);
    std::thread::Builder::new()
        .name("idle-release".to_owned())
        .spawn(move || std::iter::from_fn(|| next_wait(&weak, after)).for_each(std::thread::sleep))
        .map(drop)
}

/// Release the book if it is due, and how long to sleep before looking again; `None` once the dispatcher is gone, or
/// when release could never fall due because `after` reaches past the clock's range.
fn next_wait(dispatcher: &Weak<Mutex<Dispatcher>>, after: Duration) -> Option<Duration> {
    let dispatcher = dispatcher.upgrade()?;
    let mut d = lock(&dispatcher);
    let now = Instant::now();
    d.release_if_idle(now, after);
    d.release_due(after).map(|due| due.saturating_duration_since(now))
}

fn lock(m: &Mutex<Dispatcher>) -> MutexGuard<'_, Dispatcher> {
    // A poisoned lock means a method panicked; the dispatcher's state is still whole because mutations are atomic.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
