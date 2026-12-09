//! Shell log for builds that have no console.
//!
//! Debug `cargo run` still prints to stderr. A Windows release is a GUI
//! program, so the same lines are also appended to `data/LOG/gpng.log`.
//!
//! Each start renames a non-empty `gpng.log` to `lastlog.log` and begins a
//! new file, so a restart leaves the previous run beside the current one.
//! A process left up for days rolls the same way once the file reaches
//! [`ROTATE_AT`], which keeps the two files from growing without bound.
//!
//! A `gpng.running` marker tracks unclean exits. Catchable forced closes
//! (session end, Ctrl+C, SIGTERM, …) write a `FORCED CLOSE:` line before the
//! process dies. A hard kill leaves the marker; the next start notes it.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

use crate::paths;

/// Roll the shell log once it reaches this size while the program is running.
const ROTATE_AT: u64 = 1024 * 1024;

const LAST_NAME: &str = "lastlog.log";
const RUNNING_NAME: &str = "gpng.running";

static FORCED_NOTED: AtomicBool = AtomicBool::new(false);

struct LogFile {
    file: Option<File>,
    path: PathBuf,
    bytes: u64,
}

struct ShellLog {
    inner: Arc<Mutex<LogFile>>,
}

struct ShellWrite<'a> {
    inner: MutexGuard<'a, LogFile>,
}

impl Write for ShellWrite<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stderr().write_all(buf);
        let log = &mut *self.inner;
        let file = log
            .file
            .as_mut()
            .ok_or_else(|| io::Error::new(ErrorKind::Other, "log closed"))?;
        file.write_all(buf)?;
        log.bytes = log.bytes.saturating_add(buf.len() as u64);
        if log.bytes >= ROTATE_AT {
            if let Err(err) = rotate(log) {
                let _ = writeln!(io::stderr(), "log rotate: {err}");
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        if let Some(file) = self.inner.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for ShellLog {
    type Writer = ShellWrite<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        ShellWrite {
            inner: self.inner.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }
}

/// `info` for libraries, `debug` for this crate, unless `RUST_LOG` is set.
fn filter() -> EnvFilter {
    EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,graphic_packet=debug"))
}

/// Open `data/LOG/gpng.log` and install the global tracing subscriber.
///
/// A panic is appended to that same file. Release builds are a Windows GUI
/// program, so the default panic text never reaches a console or the tracing
/// log. The hook writes the file itself and does not take the tracing lock.
pub fn init() {
    let dir = paths::data_dir().join("LOG");
    let path = dir.join("gpng.log");
    let _ = paths::ensure_dir(&dir);
    let unclean = running_path(&dir).is_file();
    let file = open_log(&path).ok();
    let filter = filter();
    match file {
        Some(file) => {
            let log = ShellLog {
                inner: Arc::new(Mutex::new(file)),
            };
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(log)
                .with_ansi(false)
                .with_target(false)
                .init();
        }
        None => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(io::stderr)
                .with_ansi(false)
                .with_target(false)
                .init();
        }
    }
    if unclean {
        append_raw(
            "previous run ended without a clean shutdown (forced kill, crash, or power loss)",
        );
        clear_running_marker();
    }
    touch_running_marker();
    install_panic_log();
    install_os_termination_hooks();
}

/// Clear the running marker after a normal exit so the next start stays quiet.
pub fn mark_clean_exit() {
    clear_running_marker();
}

/// Best-effort line in `gpng.log` when the OS is ending us. Safe from session
/// / console handlers: opens the file itself and flushes, no tracing lock.
pub fn note_forced_close(reason: &str) {
    if FORCED_NOTED.swap(true, Ordering::SeqCst) {
        return;
    }
    append_raw(&format!("FORCED CLOSE: {reason}"));
    // We recorded the reason; do not also flag the next start as unclean.
    clear_running_marker();
}

/// Watch Ctrl+C / SIGTERM (and friends) on the Tokio runtime and log them.
pub fn watch_termination(handle: &tokio::runtime::Handle) {
    handle.spawn(async {
        wait_termination_signal().await;
        note_forced_close(termination_reason());
    });
}

fn running_path(dir: &Path) -> PathBuf {
    dir.join(RUNNING_NAME)
}

fn touch_running_marker() {
    let path = running_path(&paths::data_dir().join("LOG"));
    if let Some(parent) = path.parent() {
        let _ = paths::ensure_dir(parent);
    }
    let _ = File::create(path);
}

fn clear_running_marker() {
    let path = running_path(&paths::data_dir().join("LOG"));
    let _ = fs::remove_file(path);
}

fn append_raw(line: &str) {
    let path = paths::data_dir().join("LOG").join("gpng.log");
    if let Some(parent) = path.parent() {
        let _ = paths::ensure_dir(parent);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
        // Windows: push through to the volume before the process is killed.
        let _ = file.sync_all();
    }
    let _ = writeln!(io::stderr(), "{line}");
    let _ = io::stderr().flush();
}

fn open_log(path: &Path) -> io::Result<LogFile> {
    roll_previous(path);
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let bytes = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    Ok(LogFile {
        file: Some(file),
        path: path.to_path_buf(),
        bytes,
    })
}

/// Move a non-empty `gpng.log` aside to `lastlog.log`. An empty current file
/// leaves the previous `lastlog.log` in place. A failure keeps the current
/// file so logging can continue.
fn roll_previous(path: &Path) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() == 0 {
        return;
    }
    let Some(last) = last_log(path) else {
        return;
    };
    let _ = fs::remove_file(&last);
    let _ = fs::rename(path, last);
}

fn last_log(path: &Path) -> Option<PathBuf> {
    Some(path.parent()?.join(LAST_NAME))
}

/// Close the open file, rename it to `lastlog.log`, and start a new one.
fn rotate(log: &mut LogFile) -> io::Result<()> {
    if let Some(file) = log.file.as_mut() {
        file.flush()?;
    }
    // Windows will not rename a file that still has a handle.
    log.file.take();
    let Some(last) = last_log(&log.path) else {
        reopen(log)?;
        return Err(io::Error::new(ErrorKind::Other, "log has no directory"));
    };
    let _ = fs::remove_file(&last);
    if let Err(err) = fs::rename(&log.path, &last) {
        reopen(log)?;
        return Err(err);
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&log.path)?;
    log.file = Some(file);
    log.bytes = 0;
    if let Some(file) = log.file.as_mut() {
        let note = "previous log renamed to lastlog.log\n";
        file.write_all(note.as_bytes())?;
        log.bytes = note.len() as u64;
    }
    Ok(())
}

fn reopen(log: &mut LogFile) -> io::Result<()> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log.path)?;
    log.bytes = file.metadata().map(|meta| meta.len()).unwrap_or(log.bytes);
    log.file = Some(file);
    Ok(())
}

fn install_panic_log() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info.location().map_or_else(
            || "unknown location".to_string(),
            |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
        );
        let payload = info.payload();
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-text panic".to_string());
        append_raw(&format!("panic at {loc}: {message}"));
        previous(info);
    }));
}

fn install_os_termination_hooks() {
    #[cfg(windows)]
    install_console_ctrl();
}

#[cfg(windows)]
fn install_console_ctrl() {
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(console_ctrl), 1);
    }
}

#[cfg(windows)]
unsafe extern "system" fn console_ctrl(ctrl: u32) -> i32 {
    // https://learn.microsoft.com/en-us/windows/console/handlerroutine
    const CTRL_C_EVENT: u32 = 0;
    const CTRL_BREAK_EVENT: u32 = 1;
    const CTRL_CLOSE_EVENT: u32 = 2;
    const CTRL_LOGOFF_EVENT: u32 = 5;
    const CTRL_SHUTDOWN_EVENT: u32 = 6;
    let reason = match ctrl {
        CTRL_C_EVENT => "Windows CTRL_C",
        CTRL_BREAK_EVENT => "Windows CTRL_BREAK",
        CTRL_CLOSE_EVENT => "Windows CTRL_CLOSE (console closed)",
        CTRL_LOGOFF_EVENT => "Windows CTRL_LOGOFF",
        CTRL_SHUTDOWN_EVENT => "Windows CTRL_SHUTDOWN",
        _ => return 0,
    };
    let _ = std::panic::catch_unwind(|| note_forced_close(reason));
    // CLOSE / LOGOFF / SHUTDOWN: OS ends us after the handler returns.
    // Claim them so we still get our flush; C/BREAK fall through to default.
    match ctrl {
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => 1,
        _ => 0,
    }
}

#[cfg(unix)]
fn termination_reason() -> &'static str {
    "Unix termination signal (SIGINT/SIGTERM/SIGHUP)"
}

#[cfg(windows)]
fn termination_reason() -> &'static str {
    "Windows Ctrl+C"
}

#[cfg(not(any(unix, windows)))]
fn termination_reason() -> &'static str {
    "termination signal"
}

async fn wait_termination_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sighup = signal(SignalKind::hangup()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(s) = sigterm.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(s) = sighup.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
            _ = async {
                if let Some(s) = sigint.as_mut() {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
