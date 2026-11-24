//! Idle release: saving and closing a writable book after an idle period, and reopening it on the next call that needs
//! a book. Most tests pass the instant to `release_if_idle`, so none waits out a real idle period.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use red_ale_rpc::idle::{IdleEvent, release_when_idle};
use red_ale_rpc::{Dispatcher, codes};
use red_ale_service::Settings;
use serde_json::{Value, json};

const AFTER: Duration = Duration::from_secs(600);

/// A dispatcher with a copy of a book open for writing, recording what idle release says.
struct Server {
    dir: tempfile::TempDir,
    d: Dispatcher,
    events: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = format!("{}/../../fixtures/synthetic/rich.gnucash", env!("CARGO_MANIFEST_DIR"));
        std::fs::copy(fixture, dir.path().join("book.gnucash")).unwrap();
        let mut d = Dispatcher::new(Settings::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        d.set_idle_report(Arc::new(move |e: &IdleEvent| sink.lock().unwrap().push(e.to_string())));
        let mut server = Self { dir, d, events };
        server.d.call("book.open", json!({ "path": server.path() })).unwrap();
        server
    }

    fn path(&self) -> String {
        self.dir.path().join("book.gnucash").display().to_string()
    }

    fn lock_file(&self) -> PathBuf {
        self.dir.path().join("book.gnucash.LCK")
    }

    /// Run release as if `AFTER` had passed with no call.
    fn idle(&mut self) {
        self.d.release_if_idle(Instant::now() + AFTER, AFTER);
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn add_account(&mut self, name: &str) {
        self.d
            .call("account.create", json!({ "name": name, "type": "ASSET", "commodity": "USD" }))
            .unwrap();
    }

    fn info(&mut self) -> Value {
        self.d.call("book.info", json!({})).unwrap()
    }
}

/// The account names in the book file at `path`, read by a separate, read-only dispatcher.
fn saved_accounts(path: &str) -> Vec<String> {
    let mut d = Dispatcher::new(Settings::default());
    d.call("book.open", json!({ "path": path, "readOnly": true })).unwrap();
    let list = d.call("account.list", json!({})).unwrap();
    let names = list["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap().to_owned());
    names.collect()
}

#[test]
fn release_after_idle_saves_a_dirty_book_first() {
    let mut s = Server::new();
    s.add_account("Idle savings");
    s.d.release_if_idle(Instant::now(), AFTER);
    assert!(s.lock_file().exists(), "not idle for long enough yet");

    s.idle();
    assert!(!s.lock_file().exists(), "the lock is released");
    assert!(
        saved_accounts(&s.path()).contains(&"Idle savings".to_owned()),
        "saved before release"
    );
    let info = s.info();
    assert_eq!(info["released"], true);
    assert_eq!(info["path"], s.path());
    assert_eq!(info["dirty"], false);
    assert_eq!(s.events(), [format!("saved and released {} after an idle period", s.path())]);
    assert!(!s.lock_file().exists(), "book.info does not reopen the book");
}

#[test]
fn a_clean_book_is_released_without_a_save() {
    let mut s = Server::new();
    s.idle();
    assert_eq!(s.events(), [format!("released {} after an idle period", s.path())]);
    let names: Vec<String> = std::fs::read_dir(s.dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names.iter().any(|n| n.starts_with("book.gnucash.") && n.ends_with(".gnucash")),
        "no backup, so nothing was saved: {names:?}"
    );
}

#[test]
fn a_read_only_book_is_not_released() {
    let mut s = Server::new();
    s.d.call("book.close", json!({})).unwrap();
    s.d.call("book.open", json!({ "path": s.path(), "readOnly": true })).unwrap();
    s.idle();
    assert_eq!(s.info()["released"], false);
    assert!(s.events().is_empty());
}

#[test]
fn a_released_book_reopens_on_the_next_call() {
    let mut s = Server::new();
    s.idle();
    let list = s.d.call("account.list", json!({})).unwrap();
    assert!(!list["accounts"].as_array().unwrap().is_empty());
    assert!(s.lock_file().exists(), "reopened for writing");
    let info = s.info();
    assert_eq!((info["released"].clone(), info["readOnly"].clone()), (json!(false), json!(false)));
    s.add_account("After reopening");
    assert_eq!(s.events().last().unwrap(), &format!("reopened {}", s.path()));
}

#[test]
fn a_reopen_that_hits_a_lock_answers_book_locked_and_retries() {
    let mut s = Server::new();
    s.idle();
    let mut other = Dispatcher::new(Settings::default());
    other.call("book.open", json!({ "path": s.path() })).unwrap();

    let refused = s.d.call("account.list", json!({})).unwrap_err();
    assert_eq!(refused.code, codes::BOOK_LOCKED);
    assert_eq!(s.info()["released"], true, "still remembered");

    other.call("book.close", json!({})).unwrap();
    s.d.call("account.list", json!({})).unwrap();
    assert_eq!(s.info()["released"], false);
}

#[test]
fn a_call_that_needs_only_the_environment_does_not_reopen() {
    let mut s = Server::new();
    s.idle();
    let imported =
        s.d.call("report.importConfigurations", json!({ "text": "", "dryRun": true }))
            .unwrap();
    assert_eq!(imported["imported"], json!([]));
    assert!(!s.lock_file().exists(), "the lock stays free");
    assert_eq!(s.info()["released"], true);
    assert!(!s.events().iter().any(|e| e.starts_with("reopened")), "{:?}", s.events());
}

#[test]
fn an_explicit_close_forgets_the_released_book() {
    let mut s = Server::new();
    s.idle();
    assert_eq!(
        s.d.call("book.close", json!({})).unwrap(),
        json!({ "saved": false, "discarded": false })
    );
    assert!(!s.lock_file().exists(), "closing does not reopen");
    assert_eq!(s.d.call("book.info", json!({})).unwrap_err().code, codes::NO_BOOK);
    assert_eq!(s.d.call("account.list", json!({})).unwrap_err().code, codes::NO_BOOK);
}

#[test]
fn an_explicit_open_replaces_the_released_book() {
    let mut s = Server::new();
    s.idle();
    let other = s.dir.path().join("other.gnucash");
    std::fs::copy(Path::new(&s.path()), &other).unwrap();
    s.d.call("book.open", json!({ "path": other })).unwrap();
    s.d.call("book.close", json!({})).unwrap();
    assert_eq!(s.d.call("account.list", json!({})).unwrap_err().code, codes::NO_BOOK);
    assert!(!s.lock_file().exists());
}

#[cfg(unix)]
#[test]
fn a_failed_save_keeps_the_book_open() {
    use std::os::unix::fs::PermissionsExt;
    let mut s = Server::new();
    s.add_account("Unsaved");
    let set_mode = |mode| std::fs::set_permissions(s.dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
    set_mode(0o555);
    let failed_at = Instant::now() + AFTER;
    s.d.release_if_idle(failed_at, AFTER);
    set_mode(0o755);

    let events = s.events();
    assert_eq!(events.len(), 1);
    assert!(events[0].starts_with(&format!("warning: kept {} open", s.path())), "{events:?}");
    // The next try waits a full idle period from the failed one, even with no call in between.
    s.d.release_if_idle(failed_at + AFTER / 2, AFTER);
    assert_eq!(s.events().len(), 1);
    let info = s.info();
    assert_eq!((info["released"].clone(), info["dirty"].clone()), (json!(false), json!(true)));
    assert!(s.lock_file().exists());

    s.d.release_if_idle(failed_at + AFTER, AFTER);
    assert_eq!(s.info()["released"], true);
    assert!(saved_accounts(&s.path()).contains(&"Unsaved".to_owned()));
}

#[test]
fn the_idle_thread_releases_the_book() {
    let s = Server::new();
    let path = s.path();
    let events = s.events.clone();
    let lock_file = s.lock_file();
    let d = Arc::new(Mutex::new(s.d));
    let sink = events.clone();
    let report = Arc::new(move |e: &IdleEvent| sink.lock().unwrap().push(e.to_string()));
    release_when_idle(&d, Duration::from_millis(20), report).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while events.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*events.lock().unwrap(), [format!("released {path} after an idle period")]);
    assert!(!lock_file.exists());
    drop(s.dir);
}

#[test]
fn an_idle_period_past_the_clock_never_releases_and_does_not_panic() {
    let s = Server::new();
    let lock_file = s.lock_file();
    let d = Arc::new(Mutex::new(s.d));
    release_when_idle(&d, Duration::MAX, Arc::new(|_: &IdleEvent| ())).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(!d.is_poisoned(), "the idle thread did not panic holding the dispatcher");
    assert!(s.events.lock().unwrap().is_empty());
    assert!(lock_file.exists());
    drop(s.dir);
}
