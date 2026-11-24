//! `red-ale mcp`: standard output carries MCP messages and nothing else, and the book is closed when the client goes.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{ChildStdin, Command, Stdio};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_red-ale");

/// The binary, with every home directory a Configuration could live in pointed at one temporary directory for this
/// test binary, so a test never reads or writes the user's real Configuration.
fn red_ale() -> Command {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let home = HOME.get_or_init(|| tempfile::tempdir().unwrap()).path();
    in_home(home)
}

/// The binary, with its home directories under `home`.
fn in_home(home: &Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("APPDATA", home.join("AppData"));
    command
}

fn send(stdin: &mut ChildStdin, message: &Value) {
    writeln!(stdin, "{message}").unwrap();
    stdin.flush().unwrap();
}

/// Read standard output up to the response to `id`, checking that every line is a JSON-RPC 2.0 message.
fn response(lines: &mut impl Iterator<Item = std::io::Result<String>>, id: u64) -> Value {
    lines
        .map(|line| line.unwrap())
        .map(|line| serde_json::from_str::<Value>(&line).unwrap_or_else(|e| panic!("not a protocol message ({e}): {line}")))
        .inspect(|message| assert_eq!(message["jsonrpc"], "2.0", "{message}"))
        .find(|message| message["id"] == id)
        .expect("the server answers")
}

#[test]
#[cfg_attr(debug_assertions, ignore = "slow in debug builds; runs in release")]
fn mcp_writes_only_protocol_messages_and_releases_the_lock_on_exit() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book.gnucash");
    std::fs::copy(
        format!("{}/../../fixtures/synthetic/rich.gnucash", env!("CARGO_MANIFEST_DIR")),
        &book,
    )
    .unwrap();
    let book = book.display().to_string();
    let mut server = red_ale()
        .args(["mcp", "--book", &book, "--retention-days", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();

    let client = json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } });
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": client }),
    );
    assert_eq!(response(&mut lines, 1)["result"]["serverInfo"]["name"], "red-ale");
    send(&mut stdin, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(&mut stdin, &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    assert!(
        response(&mut lines, 2)["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "transaction.post")
    );
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "book.info" } }),
    );
    let info = response(&mut lines, 3);
    assert_eq!(
        info["result"]["structuredContent"]["readOnly"], false,
        "the book named by --book is open: {info}"
    );
    assert!(Path::new(&format!("{book}.LCK")).exists());

    drop(stdin);
    let rest: Vec<String> = lines.map(Result::unwrap).filter(|l| !l.trim().is_empty()).collect();
    assert!(rest.is_empty(), "nothing else on standard output: {rest:?}");
    assert!(server.wait().unwrap().success());
    let mut stderr = String::new();
    server.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    assert!(stderr.contains("red-ale: opened"), "reports go to standard error: {stderr}");
    assert!(
        !Path::new(&format!("{book}.LCK")).exists(),
        "closing standard input closes the book and releases the lock"
    );
}

/// Unix only: Windows has no SIGTERM.
#[cfg(unix)]
#[test]
#[cfg_attr(debug_assertions, ignore = "slow in debug builds; runs in release")]
fn sigterm_stops_mcp_and_releases_the_lock_while_standard_input_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("new.gnucash").display().to_string();
    let created = red_ale().args(["exec", "--create", "--book", &book, "book.info"]).output().unwrap();
    assert!(created.status.success());
    let mut server = red_ale()
        .args(["mcp", "--book", &book])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let client = json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } });
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": client }),
    );
    response(&mut lines, 1);
    assert!(Path::new(&format!("{book}.LCK")).exists());
    let killed = Command::new("kill").args(["-TERM", &server.id().to_string()]).status().unwrap();
    assert!(killed.success(), "kill -TERM reached the server");
    assert!(server.wait().unwrap().success());
    assert!(
        !Path::new(&format!("{book}.LCK")).exists(),
        "SIGTERM closes the book and releases the lock"
    );
}

/// The `transaction.post` tool's description from `red-ale mcp` with `extra` arguments.
fn post_description(extra: &[&str]) -> String {
    let mut server = red_ale()
        .args(["mcp", "--no-config"])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let client = json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } });
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": client }),
    );
    response(&mut lines, 1);
    send(&mut stdin, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    send(&mut stdin, &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
    let tools = response(&mut lines, 2);
    drop(stdin);
    assert!(server.wait().unwrap().success());
    let post = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "transaction.post")
        .unwrap();
    post["description"].as_str().unwrap().to_owned()
}

#[test]
#[cfg_attr(debug_assertions, ignore = "slow in debug builds; runs in release")]
fn tool_descriptions_short_keeps_the_summary_only() {
    let full = post_description(&[]);
    assert!(full.ends_with("Manual: method/transaction.post"), "{full}");
    let short = post_description(&["--tool-descriptions", "short"]);
    assert!(!short.contains("Manual:"), "{short}");
    assert!(full.starts_with(&short), "the summary leads the full description: {short} / {full}");
}

#[test]
#[cfg_attr(debug_assertions, ignore = "slow in debug builds; runs in release")]
fn release_after_frees_the_lock_when_idle_and_the_next_call_reopens_the_book() {
    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book.gnucash");
    std::fs::copy(
        format!("{}/../../fixtures/synthetic/rich.gnucash", env!("CARGO_MANIFEST_DIR")),
        &book,
    )
    .unwrap();
    let book = book.display().to_string();
    let lock = format!("{book}.LCK");
    let mut server = red_ale()
        .args(["mcp", "--no-config", "--book", &book, "--release-after", "1s"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let client = json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } });
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": client }),
    );
    response(&mut lines, 1);
    send(&mut stdin, &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while Path::new(&lock).exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!Path::new(&lock).exists(), "the idle book's lock is released");
    send(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "account.list" } }),
    );
    let listed = response(&mut lines, 2);
    assert_ne!(listed["result"]["isError"], true, "{listed}");
    assert!(Path::new(&lock).exists(), "the call reopened the book");

    drop(stdin);
    assert!(server.wait().unwrap().success());
    let mut stderr = String::new();
    server.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    assert!(
        stderr.contains(&format!("red-ale: released {book} after an idle period")),
        "{stderr}"
    );
    assert!(stderr.contains(&format!("red-ale: reopened {book}")), "{stderr}");
}

#[test]
fn release_after_needs_a_unit_and_more_than_zero() {
    [
        ("0s", "more than zero"),
        ("10", "needs a unit"),
        ("5d", "needs a unit"),
        ("h", "does not start with a whole number"),
        ("721h", "too long"),
        ("2592001s", "too long"),
        ("18446744073709551615s", "too long"),
        ("18446744073709551616s", "too long"),
    ]
    .into_iter()
    .for_each(|(duration, why)| {
        let out = red_ale()
            .args(["mcp", "--no-config", "--release-after", duration])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{duration} is refused");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains(why), "{duration}: {stderr}");
    });
}

#[test]
fn release_after_accepts_up_to_thirty_days() {
    ["720h", "43200m", "2592000s"].into_iter().for_each(|duration| {
        let out = red_ale()
            .args(["mcp", "--no-config", "--release-after", duration])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        // With no client on standard input the server stops at the handshake, after the arguments were accepted.
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("invalid value"), "{duration}: {stderr}");
        assert!(stderr.contains("starting the MCP session"), "{duration}: {stderr}");
    });
}
