//! The red-ale binary: the JSON-RPC server, the MCP server, and a command-line front end for the same methods.

#![forbid(unsafe_code)]

mod help;
mod params;
mod setup;
mod unlock;

use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use jsonrpsee::core::client::ClientT;
use jsonrpsee::core::params::ObjectParams;
use jsonrpsee::http_client::HttpClientBuilder;
use red_ale_mcp::ToolDescriptions;
use red_ale_rpc::{Dispatcher, RpcError};
use red_ale_service::Settings;
use red_ale_service::config::ConfigStore;
use red_ale_service::files::Retention;
use serde_json::{Value, json};

/// red-ale: GnuCash books, driven by JSON-RPC.
// `help` is the Manual's; clap's own help command would take its name. `red-ale help <command>` still prints a
// command's options.
#[derive(Debug, Parser)]
#[command(version, about, disable_help_subcommand = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    #[command(flatten)]
    config: ConfigArgs,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Serve the JSON-RPC API over HTTP.
    Serve(ServeArgs),
    /// Serve every method as an MCP tool over standard input and output, for AI agents.
    Mcp(McpArgs),
    /// Call a method on a running server.
    Call(CallArgs),
    /// Open a book, run methods on it in this process, save if anything changed, and close it.
    Exec(ExecArgs),
    /// List every method: its name, Effect, Manual Page ID and summary.
    Methods,
    /// Print the API's schema document.
    Schema,
    /// Print a Page of red-ale's Manual (the Start Page without one), or search the Manual.
    Help(help::HelpArgs),
    /// Register red-ale's MCP server with the agent harnesses installed on this machine, or remove it.
    Setup(setup::SetupArgs),
    /// Clear the lock a killed red-ale or GnuCash left on each book named.
    ///
    /// Only for a caller that knows no program has these books open, such as a supervisor starting up: clearing the
    /// lock of a book GnuCash or red-ale has open lets two programs write it, which can lose data. red-ale never runs
    /// this on its own. It removes an XML book's .LCK file. An SQLite book with a lock is first copied to a backup
    /// beside it, <book>.<YYYYMMDDhhmmss>.gnucash, then its gnclock rows are deleted and a journal a killed save left
    /// is rolled back; nothing else changes. Every book is tried; it prints what it removed and why any book was
    /// refused, and fails when any was.
    Unlock(unlock::UnlockArgs),
}

#[derive(Debug, Args)]
struct SettingsArgs {
    /// Keep backups and old journals this many days (0 deletes them at every save).
    #[arg(long, default_value_t = 30, conflicts_with = "keep_backups_forever")]
    retention_days: u32,
    /// Never delete backups or old journals.
    #[arg(long)]
    keep_backups_forever: bool,
    #[command(flatten)]
    config: ConfigArgs,
}

/// Which Configuration file a process uses. Taken after serve, mcp or exec, or before the command
/// (`red-ale --config <file> mcp`), where a container's fixed arguments put it. Not a global argument: `setup` has a
/// `--config` of its own, naming the file its entries pass on.
#[derive(Debug, Args)]
struct ConfigArgs {
    /// red-ale's Configuration file (JSON), holding settings such as the accounting period. Without it, the default
    /// file every red-ale process shares (~/.config/red-ale/config.json on Linux).
    #[arg(long, conflicts_with = "no_config")]
    config: Option<PathBuf>,
    /// Keep the Configuration in memory for this process only: no Configuration file is read or written.
    #[arg(long)]
    no_config: bool,
}

impl ConfigArgs {
    fn given(&self) -> bool {
        self.config.is_some() || self.no_config
    }

    /// The one of `self` (after the command) and `outer` (before it) that was given. Both is refused, so neither
    /// position silently wins.
    fn or_outer<'a>(&'a self, outer: &'a ConfigArgs) -> Result<&'a ConfigArgs> {
        match (self.given(), outer.given()) {
            (true, true) => bail!("give --config or --no-config once, before the command or after it"),
            (false, true) => Ok(outer),
            _ => Ok(self),
        }
    }

    /// `--no-config`: memory; `--config <file>`: that file; neither: the default file (`design/api/configuration.md`).
    fn store(&self) -> Result<ConfigStore> {
        if self.no_config {
            return Ok(ConfigStore::in_memory());
        }
        let path = self.config.clone().or_else(red_ale_service::config::default_path);
        path.map(ConfigStore::at).ok_or_else(|| {
            anyhow::anyhow!(
                "no home directory to keep the Configuration in (HOME, or APPDATA on Windows); give --config <file> or --no-config"
            )
        })
    }
}

impl SettingsArgs {
    /// The settings, with the Configuration from `--config`/`--no-config` here or, failing that, `outer`'s.
    fn settings(&self, outer: &ConfigArgs) -> Result<Settings> {
        let retention = match (self.keep_backups_forever, self.retention_days) {
            (true, _) => Retention::Forever,
            (false, 0) => Retention::Never,
            (false, days) => Retention::Days(days),
        };
        Ok(Settings {
            retention,
            config: self.config.or_outer(outer)?.store()?,
            ..Settings::default()
        })
    }
}

// `--release-after`, shared by `serve` and `mcp`.
#[derive(Debug, Args)]
struct IdleArgs {
    /// After this long with no call, save the open book if it has unsaved changes, close it and release its lock;
    /// the next call that needs a book reopens it. A number with a unit: `90s`, `10m`, `2h`; at most 30 days
    /// (`720h`). Off by default.
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    release_after: Option<Duration>,
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Address to listen on. Keep it on localhost: the API has no authentication.
    #[arg(long, default_value = "127.0.0.1:7878")]
    listen: SocketAddr,
    /// Open this book at start.
    #[arg(long)]
    book: Option<String>,
    /// Open the book read-only.
    #[arg(long, requires = "book")]
    read_only: bool,
    #[command(flatten)]
    idle: IdleArgs,
    #[command(flatten)]
    settings: SettingsArgs,
}

#[derive(Debug, Args)]
struct McpArgs {
    /// Open this book at start.
    #[arg(long)]
    book: Option<String>,
    /// Open the book read-only.
    #[arg(long, requires = "book")]
    read_only: bool,
    /// How much each tool's description says: `full`, the method's summary with the lead of its Manual page and the
    /// Page ID (about 60 words at most), or `short`, the summary only, for clients short of context.
    #[arg(long, value_enum, default_value_t = ToolDescriptionsArg::Full)]
    tool_descriptions: ToolDescriptionsArg,
    #[command(flatten)]
    idle: IdleArgs,
    #[command(flatten)]
    settings: SettingsArgs,
}

/// `--tool-descriptions`.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum ToolDescriptionsArg {
    Full,
    Short,
}

impl From<ToolDescriptionsArg> for ToolDescriptions {
    fn from(arg: ToolDescriptionsArg) -> Self {
        match arg {
            ToolDescriptionsArg::Full => Self::Full,
            ToolDescriptionsArg::Short => Self::Short,
        }
    }
}

#[derive(Debug, Args)]
struct CallArgs {
    /// The server's URL.
    #[arg(long, default_value = "http://127.0.0.1:7878")]
    url: String,
    /// The method, such as `account.list`.
    method: String,
    /// Params: one JSON object, or `key=value` (a string) and `key:=json` pairs.
    params: Vec<String>,
    #[command(flatten)]
    input: InputArgs,
    #[command(flatten)]
    output: OutputArgs,
}

#[derive(Debug, Args)]
struct InputArgs {
    /// Read a file here, on the caller's side, so the server never reads a path a caller names. A method whose
    /// params have a `text` field (`report.importConfigurations`, `report.importStyleSheets`) takes one file's text
    /// there; any other (`import.preview`) gets each file added to `files` as `{name, base64}`. Repeat it for several
    /// files (QIF).
    #[arg(long = "file", value_name = "FILE")]
    files: Vec<PathBuf>,
    /// The encoding of every `--file` added to `files`, a WHATWG label such as `iso-8859-1`; default the layout's,
    /// else UTF-8.
    #[arg(long, value_name = "LABEL", requires = "files")]
    encoding: Option<String>,
}

impl InputArgs {
    /// `params` with the `--file`s read into them, as `method` takes files.
    fn fill(&self, method: &str, params: Value) -> Result<Value> {
        match self.files.as_slice() {
            [] => Ok(params),
            [path] if takes_text(method) => self.fill_text(path, params),
            _ if takes_text(method) => bail!("{method} takes one file's text; give --file once"),
            _ => self.fill_files(params),
        }
    }

    fn fill_text(&self, path: &Path, mut params: Value) -> Result<Value> {
        if self.encoding.is_some() {
            bail!("--encoding applies to files sent as bytes; this method takes text, read as UTF-8");
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let object = params.as_object_mut().context("--file needs params as an object")?;
        if object.contains_key("text") {
            bail!("--file fills the text param; do not give text as well");
        }
        object.insert("text".to_owned(), Value::String(text));
        Ok(params)
    }

    fn fill_files(&self, mut params: Value) -> Result<Value> {
        let read = self.files.iter().map(|path| {
            let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let mut file = json!({ "name": name, "base64": base64::engine::general_purpose::STANDARD.encode(bytes) });
            if let Some(encoding) = &self.encoding {
                file["encoding"] = json!(encoding);
            }
            Ok(file)
        });
        let read = read.collect::<Result<Vec<Value>>>()?;
        let object = params.as_object_mut().context("params must be a JSON object")?;
        match object.entry("files").or_insert_with(|| json!([])) {
            Value::Array(files) => files.extend(read),
            _ => bail!("--file adds to files, which the params give as something other than a list"),
        }
        Ok(params)
    }
}

/// Whether `method`'s params have a top-level `text` field, from this build's own method schemas.
fn takes_text(method: &str) -> bool {
    let schema = Dispatcher::new(Settings::default()).schema();
    let params = schema["methods"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["name"] == method)
        .map(|m| &m["params"]);
    let resolved = params.and_then(|p| match p["$ref"].as_str() {
        Some(r) => r.strip_prefix("#/$defs/").map(|name| &schema["$defs"][name]),
        None => Some(p),
    });
    resolved.is_some_and(|p| p["properties"].get("text").is_some())
}

#[derive(Debug, Args)]
struct OutputArgs {
    /// Write the result's `html` (from `report.export`) or `csv` (from `report.exportCsv`, `export.csvTree` and
    /// `export.csvTransactions`) to this file, here rather than on the server, and print what was written instead of the result: `{title, path,
    /// bytes}` for a report, the result's other fields with `path` and `bytes` for a CSV export.
    #[arg(long, value_name = "FILE")]
    output: Option<PathBuf>,
}

impl OutputArgs {
    /// Print a result, or with `--output` write its `html` or `csv` to the file and print what was written.
    fn emit(&self, result: &Value) -> Result<()> {
        let Some(path) = &self.output else { return print_json(result) };
        let (field, text) = ["html", "csv"]
            .into_iter()
            .find_map(|f| result.get(f).and_then(Value::as_str).map(|t| (f, t)))
            .context("--output needs a result with an html or csv field, such as report.export's or export.csvTree's")?;
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
        let (path, bytes) = (json!(path.display().to_string()), json!(text.len()));
        if field == "html" {
            let title = result.get("title").cloned().unwrap_or(Value::Null);
            return print_json(&json!({ "title": title, "path": path, "bytes": bytes }));
        }
        let mut summary = result.as_object().cloned().unwrap_or_default();
        summary.remove(field);
        summary.insert("path".to_owned(), path);
        summary.insert("bytes".to_owned(), bytes);
        print_json(&Value::Object(summary))
    }
}

#[derive(Debug, Args)]
struct ExecArgs {
    /// The book: a path or `xml://` URI. Without it the methods run with no book open, as the Configuration methods
    /// can.
    #[arg(long)]
    book: Option<String>,
    /// Create the book instead of opening it.
    #[arg(long, conflicts_with = "read_only", requires = "book")]
    create: bool,
    /// Open read-only.
    #[arg(long, requires = "book")]
    read_only: bool,
    /// Do not save, even if methods changed the book.
    #[arg(long)]
    no_save: bool,
    /// Run the methods in this file (`-` for standard input): one per line, either `method {json}` or
    /// `{"method": ..., "params": ...}`. Blank lines and lines starting with `#` are skipped. The first failure stops
    /// the script and nothing is saved.
    #[arg(long, conflicts_with = "method")]
    script: Option<PathBuf>,
    /// The method, such as `account.create`.
    #[arg(required_unless_present = "script")]
    method: Option<String>,
    /// Params: one JSON object, or `key=value` (a string) and `key:=json` pairs.
    params: Vec<String>,
    #[command(flatten)]
    input: InputArgs,
    #[command(flatten)]
    output: OutputArgs,
    #[command(flatten)]
    settings: SettingsArgs,
}

/// How a command ended, short of a failure it could not report as an RPC error.
enum Ended {
    /// Everything succeeded.
    Done,
    /// A method failed.
    Failed(RpcError),
    /// A Quote fetch finished with this many commodities getting no price; its status was printed.
    QuotesFailed(usize),
    /// `setup` ended with this exit status, having reported why.
    Status(u8),
}

impl From<Option<RpcError>> for Ended {
    fn from(error: Option<RpcError>) -> Self {
        error.map_or(Self::Done, Self::Failed)
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let config = &cli.config;
    let outcome = match cli.command {
        Command::Serve(args) => serve(&args, config).map(Ended::from),
        Command::Mcp(args) => mcp(&args, config).map(Ended::from),
        Command::Exec(args) => exec(&args, config),
        _ if config.given() => Err(anyhow::anyhow!("--config and --no-config go with serve, mcp and exec")),
        Command::Call(args) => call(&args).map(Ended::from),
        Command::Methods => methods().map(|()| Ended::Done),
        Command::Schema => print_json(&Dispatcher::new(Settings::default()).schema()).map(|()| Ended::Done),
        Command::Setup(args) => setup::run(&args).map(Ended::Status),
        Command::Unlock(args) => unlock::run(&args).map(|()| Ended::Done),
        Command::Help(args) => help::run(&args, Cli::command()).map(Ended::Status),
    };
    match outcome {
        Ok(Ended::Done) => ExitCode::SUCCESS,
        Ok(Ended::Status(status)) => ExitCode::from(status),
        Ok(Ended::Failed(e)) => {
            eprintln!(
                "{}",
                serde_json::to_string_pretty(&json!({ "error": e })).unwrap_or_else(|_| e.to_string())
            );
            ExitCode::from(2)
        }
        // As `gnucash-cli --quotes get` exits when a quote failed (`5.17:gnucash/gnucash-commands.cpp:368-372`).
        Ok(Ended::QuotesFailed(count)) => {
            eprintln!(
                "red-ale: the Quote fetch found no price for {count} commodit{}",
                if count == 1 { "y" } else { "ies" }
            );
            ExitCode::from(2)
        }
        // A reader that stops early, as `red-ale schema | head` does, is not a failure. Every command closes its book
        // before printing, so nothing is lost.
        Err(e) if is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("red-ale: {e:#}");
            ExitCode::from(1)
        }
    }
}

fn print_json(v: &Value) -> Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, v)?;
    writeln!(out)?;
    Ok(())
}

fn is_broken_pipe(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        let io = cause.downcast_ref::<std::io::Error>().map(std::io::Error::kind);
        let json = cause.downcast_ref::<serde_json::Error>().and_then(serde_json::Error::io_error_kind);
        io.or(json) == Some(std::io::ErrorKind::BrokenPipe)
    })
}

/// One line per method: name, Effect, the Page ID of its Reference page and summary, the first three in columns.
fn methods() -> Result<()> {
    let dispatcher = Dispatcher::new(Settings::default());
    let rows: Vec<[String; 4]> = dispatcher
        .methods()
        .map(|m| {
            let effect = format!("{:?}", m.effect).to_lowercase();
            [
                m.name.to_owned(),
                effect,
                red_ale_docs::method_page_id(m.name),
                m.summary.to_owned(),
            ]
        })
        .collect();
    let width = |column: usize| rows.iter().map(|r| r[column].len()).max().unwrap_or(0);
    let (name, effect, page) = (width(0), width(1), width(2));
    let mut out = std::io::stdout().lock();
    rows.iter()
        .try_for_each(|[n, e, p, s]| writeln!(out, "{n:<name$} {e:<effect$} {p:<page$} {s}"))?;
    Ok(())
}

/// A dispatcher for a server, with `book` opened in it if given. Reports go to standard error, never standard output.
fn server_dispatcher(settings: Settings, book: Option<&str>, read_only: bool) -> Result<Arc<Mutex<Dispatcher>>> {
    let mut dispatcher = Dispatcher::new(settings);
    if let Some(book) = book {
        let info = dispatcher
            .call("book.open", json!({ "path": book, "readOnly": read_only }))
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        eprintln!("red-ale: opened {}", info["path"].as_str().unwrap_or_default());
    }
    Ok(Arc::new(Mutex::new(dispatcher)))
}

/// `--release-after`: release the book after that long with no call, saying so on standard error.
fn release_when_idle(dispatcher: &Arc<Mutex<Dispatcher>>, after: Option<Duration>) -> Result<()> {
    let Some(after) = after else { return Ok(()) };
    // Standard error may be closed; a note that cannot be written is dropped, as `shut_down`'s are.
    let report = Arc::new(|event: &red_ale_rpc::idle::IdleEvent| {
        let _ = writeln!(std::io::stderr(), "red-ale: {event}");
    });
    red_ale_rpc::idle::release_when_idle(dispatcher, after, report).context("starting idle release")
}

/// The longest `--release-after`: 30 days. Longer would never fall due in practice, and keeps the deadline well
/// inside the clock's range.
const MAX_RELEASE_AFTER: Duration = Duration::from_hours(720);

/// A `--release-after` duration: a whole number of seconds (`s`), minutes (`m`) or hours (`h`), more than zero and at
/// most [`MAX_RELEASE_AFTER`].
fn parse_duration(text: &str) -> Result<Duration, String> {
    let split = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    if number.is_empty() {
        return Err(format!("{text:?} does not start with a whole number"));
    }
    let unit_seconds = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err(format!("{text:?} needs a unit: s, m or h, as in 10m")),
    };
    // `number` is all digits, so a parse failure means it is too large for `u64`.
    let seconds = number.parse::<u64>().ok().and_then(|n| n.checked_mul(unit_seconds));
    match seconds.map(Duration::from_secs) {
        Some(Duration::ZERO) => Err("the duration must be more than zero".to_owned()),
        Some(duration) if duration <= MAX_RELEASE_AFTER => Ok(duration),
        _ => Err(format!("{text:?} is too long: the most is 30 days (720h)")),
    }
}

/// Run the server until interrupted. An RPC error is never returned from here, so `Ok(None)` on success.
fn serve(args: &ServeArgs, config: &ConfigArgs) -> Result<Option<RpcError>> {
    let settings = args.settings.settings(config)?;
    let limits = (
        settings.config.jsonrpc_max_request_bytes()?,
        settings.config.jsonrpc_max_response_bytes()?,
    );
    let dispatcher = server_dispatcher(settings, args.book.as_deref(), args.read_only)?;
    release_when_idle(&dispatcher, args.idle.release_after)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async {
        let (addr, handle) = red_ale_rpc::server::serve(dispatcher.clone(), args.listen, limits).await?;
        eprintln!("red-ale: serving JSON-RPC on http://{addr}");
        shutdown_signal().await?;
        handle.stop().ok();
        handle.stopped().await;
        anyhow::Ok(())
    })?;
    shut_down(&dispatcher);
    Ok(None)
}

/// Serve MCP on standard input and output until the client closes standard input or a signal arrives, then close
/// the book as `serve` does. Standard output carries the protocol only.
fn mcp(args: &McpArgs, config: &ConfigArgs) -> Result<Option<RpcError>> {
    let settings = args.settings.settings(config)?;
    let max_request_bytes = settings.config.mcp_max_request_bytes()?;
    let dispatcher = server_dispatcher(settings, args.book.as_deref(), args.read_only)?;
    release_when_idle(&dispatcher, args.idle.release_after)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let outcome = runtime.block_on(async {
        tokio::select! {
            served = red_ale_mcp::serve_stdio(dispatcher.clone(), max_request_bytes, args.tool_descriptions.into()) =>
                served.map_err(anyhow::Error::from),
            signalled = shutdown_signal() => signalled,
        }
    });
    shut_down(&dispatcher);
    // Reading standard input blocks a thread that a plain drop of the runtime would wait for.
    runtime.shutdown_background();
    outcome.map(|()| None)
}

/// Wait for Ctrl-C (SIGINT) or SIGTERM, so a service manager stopping the server also releases the book's lock.
#[cfg(unix)]
async fn shutdown_signal() -> Result<()> {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).context("installing the SIGTERM handler")?;
    tokio::select! {
        r = tokio::signal::ctrl_c() => r.context("waiting for Ctrl-C")?,
        _ = term.recv() => {}
    }
    Ok(())
}

/// Wait for Ctrl-C, Ctrl-Break or the console closing, so each releases the book's lock. For a close, tokio holds
/// Windows' handler until the process exits, and Windows ends the process when its timeout runs out (5 seconds by
/// default), which leaves time to close the book. Windows sends logoff and shutdown only to services, and not to a
/// process that loads user32 or gdi32 (`HandlerRoutine` docs; docs-only); they are listened for, but an interactive
/// `serve` may not see them and can leave its lock behind.
#[cfg(windows)]
async fn shutdown_signal() -> Result<()> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let mut c = ctrl_c().context("installing the Ctrl-C handler")?;
    let mut brk = ctrl_break().context("installing the Ctrl-Break handler")?;
    let mut close = ctrl_close().context("installing the console close handler")?;
    let mut logoff = ctrl_logoff().context("installing the logoff handler")?;
    let mut shutdown = ctrl_shutdown().context("installing the shutdown handler")?;
    tokio::select! {
        _ = c.recv() => {}
        _ = brk.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
    Ok(())
}

/// Close the open book, if any. Unsaved changes are not saved without being asked; the journal still holds them.
fn shut_down(dispatcher: &Mutex<Dispatcher>) {
    let mut d = dispatcher.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Ok(info) = d.call("book.info", Value::Null) else { return };
    // Standard error may already be closed (a supervisor that stopped reading it); `eprintln!` would then panic, so
    // these notes are written with their errors ignored.
    if info["dirty"].as_bool() == Some(true) {
        let journal = info["journal"].as_str().unwrap_or("the journal");
        let _ = writeln!(
            std::io::stderr(),
            "red-ale: unsaved changes were not saved; they are recorded in {journal}"
        );
    }
    if let Err(e) = d.call("book.close", json!({ "discard": true })) {
        let _ = writeln!(std::io::stderr(), "red-ale: closing the book failed: {e}");
    }
}

fn call(args: &CallArgs) -> Result<Option<RpcError>> {
    let params = args.input.fill(&args.method, params::parse(&args.params)?)?;
    let runtime = tokio::runtime::Runtime::new()?;
    let result: Result<Value, jsonrpsee::core::ClientError> = runtime.block_on(async {
        // The server's own limit bounds what it sends (`jsonRpc.maxResponseBytes`), so the client takes any size.
        let client = HttpClientBuilder::default().max_response_size(u32::MAX).build(&args.url)?;
        let mut object = ObjectParams::new();
        params
            .as_object()
            .into_iter()
            .flatten()
            .try_for_each(|(k, v)| object.insert(k, v))?;
        client.request(&args.method, object).await
    });
    match result {
        Ok(v) => args.output.emit(&v).map(|()| None),
        Err(jsonrpsee::core::ClientError::Call(e)) => {
            let data = e.data().and_then(|d| serde_json::from_str(d.get()).ok());
            Ok(Some(RpcError {
                code: e.code(),
                message: e.message().to_owned(),
                data,
            }))
        }
        Err(e) => Err(anyhow::anyhow!("calling {}: {e}", args.url)),
    }
}

fn exec(args: &ExecArgs, config: &ConfigArgs) -> Result<Ended> {
    if args.script.is_some() && (args.output.output.is_some() || !args.input.files.is_empty()) {
        bail!("--output and --file go with one method; they do not combine with --script");
    }
    let calls = match (&args.script, &args.method) {
        (Some(script), _) => read_script(script)?,
        (None, Some(method)) => vec![(method.clone(), args.input.fill(method, params::parse(&args.params)?)?)],
        (None, None) => bail!("give a method or --script"),
    };
    let mut d = Dispatcher::new(args.settings.settings(config)?);
    if let Err(e) = open_book(&mut d, args) {
        return Ok(Ended::Failed(e));
    }
    let outcome = run_calls(&mut d, calls);
    let finish = match &outcome {
        _ if !d.context().has_session() => Ok(Value::Null),
        Ok(_) if !args.no_save => d.call("book.close", json!({ "save": true })),
        _ => d.call("book.close", json!({ "discard": true })),
    };
    let (results, quotes_failed) = match (outcome, finish) {
        (Err(e), _) | (Ok(_), Err(e)) => return Ok(Ended::Failed(e)),
        (Ok(results), Ok(_)) => results,
    };
    if args.script.is_some() {
        print_json(&Value::Array(results))?;
    } else {
        args.output.emit(&results.into_iter().next().unwrap_or(Value::Null))?;
    }
    Ok(if quotes_failed > 0 {
        Ended::QuotesFailed(quotes_failed)
    } else {
        Ended::Done
    })
}

/// Open or create `--book`, if given.
fn open_book(d: &mut Dispatcher, args: &ExecArgs) -> Result<(), RpcError> {
    let opened = match &args.book {
        None => return Ok(()),
        Some(book) if args.create => d.call("book.create", json!({ "path": book })),
        Some(book) => d.call("book.open", json!({ "path": book, "readOnly": args.read_only })),
    };
    opened.map(drop)
}

/// Run the calls in order: their results, and how many commodities their Quote fetches found no price for.
fn run_calls(d: &mut Dispatcher, calls: Vec<(String, Value)>) -> Result<(Vec<Value>, usize), RpcError> {
    let results = calls
        .into_iter()
        .map(|(method, params)| run_call(d, &method, params))
        .collect::<Result<Vec<_>, _>>()?;
    let failed = results.iter().map(|(_, failed)| failed).sum();
    Ok((results.into_iter().map(|(result, _)| result).collect(), failed))
}

/// Run one method. `price.fetchQuotes` waits for its Quote fetch and gives the fetch's final status, as
/// `gnucash-cli --quotes get` waits for Finance::Quote.
fn run_call(d: &mut Dispatcher, method: &str, params: Value) -> Result<(Value, usize), RpcError> {
    let result = d.call(method, params)?;
    if method != "price.fetchQuotes" {
        return Ok((result, 0));
    }
    d.wait_for_quotes();
    let status = d.call("price.fetchStatus", json!({ "fetch": result["fetch"] }))?;
    let failed = status["failed"].as_u64().map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
    Ok((status, failed))
}

fn read_script(path: &Path) -> Result<Vec<(String, Value)>> {
    let reader: Box<dyn BufRead> = if path == Path::new("-") {
        Box::new(std::io::stdin().lock())
    } else {
        Box::new(std::io::BufReader::new(
            std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?,
        ))
    };
    reader
        .lines()
        .enumerate()
        .map(|(i, line)| line.map(|l| (i + 1, l)))
        .filter(|r| {
            r.as_ref()
                .map_or(true, |(_, l)| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        })
        .map(|r| {
            let (number, line) = r?;
            params::script_line(&line).with_context(|| format!("{}:{number}", path.display()))
        })
        .collect()
}
