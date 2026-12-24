//! Bridge to a project that lives inside a WSL distribution.
//!
//! The app runs `lean-ide-bridge`, a Linux build of this crate, through `wsl.exe --exec` and talks
//! to it over stdin and stdout. Files, Git, terminals and the language server therefore run on the
//! Linux side with Linux paths. There is no socket, and no shell command contains caller text.
//!
//! One JSON object per line:
//! - request `{"id":1,"method":"read_file","args":{"path":"a.txt"}}`; without `id` nothing is returned
//! - response `{"id":1,"result":...}` or `{"id":1,"error":"..."}`
//! - event `{"event":"output"|"lifecycle"|"workspace_changed"|"language","session":1,"data":...}`
//!
//! Methods and arguments match the app's IPC commands. Binary data is base64.
use crate::{services::ImageData, terminal::Output};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

pub const PROTOCOL: u64 = 1;
/// Calls that may be waiting for an answer at once.
pub const MAX_PENDING: usize = 64;
/// Extra room for acks and stops, so terminals that ignore their input cannot block Stop.
const RESERVED: usize = 16;
/// A save carries two texts of up to 2 MiB, and JSON can expand a byte to six.
const MAX_LINE: usize = 40 * 1024 * 1024;
const MAX_HELPER: usize = 64 * 1024 * 1024;
/// Starting a stopped WSL virtual machine can take a while.
const BOOT: Duration = Duration::from_secs(60);
/// Longer than the helper's own cleanup limits.
const STOP: Duration = Duration::from_secs(9);

/// Contains no double quotes or caller text. `$1` is the expected size, which detects a transfer
/// that was cut off. `mktemp -d` creates a new private directory, so nobody can plant a link.
const INSTALL: &str = "umask 077; d=$(mktemp -d /tmp/lean-ide.XXXXXXXX) || exit 1; \
cat > $d/bridge && test $(wc -c < $d/bridge) -eq $1 && chmod 700 $d/bridge && printf %s $d/bridge \
|| { rm -rf $d; exit 1; }";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn urgent(method: &str) -> bool {
    matches!(method, "stop_terminal" | "terminal_ack" | "stop_language")
}

/// Read one line without its newline. `None` is a clean end of the stream.
fn read_line(input: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    input
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated or oversized message",
        ));
    }
    Ok(Some(line))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[cfg(any(target_os = "linux", test))]
fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            text.push(if i <= chunk.len() {
                ALPHABET[(word >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    text
}

fn decode(text: &str) -> Option<Vec<u8>> {
    let mut table = [255_u8; 256];
    for (value, letter) in ALPHABET.iter().enumerate() {
        table[usize::from(*letter)] = value as u8;
    }
    if text.len() % 4 != 0 {
        return None;
    }
    let body = text.trim_end_matches('=').as_bytes();
    if text.len() - body.len() > 2 {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    for chunk in body.chunks(4) {
        let mut word = 0_u32;
        for letter in chunk {
            let value = table[usize::from(*letter)];
            if value == 255 {
                return None;
            }
            word = (word << 6) | u32::from(value);
        }
        word <<= 6 * (4 - chunk.len());
        bytes.extend_from_slice(&word.to_be_bytes()[1..chunk.len()]);
    }
    Some(bytes)
}

// ---------------------------------------------------------------------------------------------
// Names and paths

/// WSL itself only registers names made of these characters.
pub fn validate_distro(name: &str) -> Result<(), String> {
    let safe = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if name.is_empty() || name.len() > 128 || name.starts_with('-') || !name.chars().all(safe) {
        return Err("Unsupported WSL distribution name.".into());
    }
    Ok(())
}

/// The root shown to the frontend: `wsl://archlinux/home/me/project`.
pub fn public_root(distro: &str, linux_root: &str) -> String {
    format!("wsl://{distro}{linux_root}")
}

/// Split `public_root` into the distribution and the Linux path.
pub fn parse_public_root(root: &str) -> Option<(String, String)> {
    let rest = root.strip_prefix("wsl://")?;
    let (distro, path) = rest.split_at(rest.find('/')?);
    validate_distro(distro).ok()?;
    Some((distro.into(), path.into()))
}

/// Translate a folder picked in Windows, such as `\\wsl.localhost\archlinux\home\me`.
pub fn parse_unc(path: &str) -> Option<(String, String)> {
    let rest = path
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| path.strip_prefix(r"\\"))?;
    let (server, rest) = rest.split_once('\\')?;
    if !server.eq_ignore_ascii_case("wsl.localhost") && !server.eq_ignore_ascii_case("wsl$") {
        return None;
    }
    let (distro, path) = rest.split_once('\\').unwrap_or((rest, ""));
    validate_distro(distro).ok()?;
    let path = path.trim_end_matches('\\').replace('\\', "/");
    Some((distro.into(), format!("/{path}")))
}

fn validate_helper(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.chars().any(|c| c.is_control() || r#""\"#.contains(c)) {
        return Err("The WSL helper needs an absolute Linux path.".into());
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// wsl.exe

#[cfg(windows)]
fn wsl() -> Result<Command, String> {
    use std::os::windows::process::CommandExt;
    let root = std::env::var_os("SystemRoot").ok_or("SystemRoot is not configured")?;
    let system = std::path::PathBuf::from(root).join("System32");
    let mut command = Command::new(system.join("wsl.exe"));
    // A fixed directory that WSL can always translate.
    command.current_dir(system).env("WSL_UTF8", "1");
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    Ok(command)
}
#[cfg(not(windows))]
fn wsl() -> Result<Command, String> {
    if cfg!(test) {
        // Inside WSL this starts the real wsl.exe, for the ignored interop test.
        let mut command = Command::new("/init");
        // The second one is the program's own name.
        command.args(["/mnt/c/Windows/System32/wsl.exe"; 2]);
        return Ok(command);
    }
    Err("WSL is only available on Windows.".into())
}

/// Run a short command, optionally sending `input`, and return its output.
fn run(mut command: Command, input: Option<Vec<u8>>, limit: Duration) -> Result<Vec<u8>, String> {
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start WSL: {e}"))?;
    if let (Some(mut pipe), Some(input)) = (child.stdin.take(), input) {
        // A failed write shows up as a failed command.
        thread::spawn(move || pipe.write_all(&input));
    }
    let stdout = child.stdout.take().ok_or("WSL output unavailable")?;
    let (send, output) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take(64 * 1024).read_to_end(&mut bytes);
        let _ = send.send(result.map(|_| bytes));
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match other {
                    Err(e) => e.to_string(),
                    _ => "WSL did not answer in time.".into(),
                });
            }
        }
    };
    if !status.success() {
        return Err("The WSL command failed.".into());
    }
    output
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "WSL output did not end.")?
        .map_err(|e| e.to_string())
}

/// `wsl.exe` writes UTF-16 unless it supports and sees `WSL_UTF8`.
fn parse_distributions(bytes: &[u8]) -> Vec<String> {
    let text = if bytes.contains(&0) {
        let words: Vec<_> = bytes
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect();
        String::from_utf16_lossy(&words)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        // Docker's internal distributions hold no projects and lack the usual tools.
        .filter(|name| validate_distro(name).is_ok() && !name.starts_with("docker-desktop"))
        .map(String::from)
        .collect()
}

/// Installed distributions. This does not start any of them.
pub fn distributions() -> Result<Vec<String>, String> {
    let mut command = wsl()?;
    command.args(["--list", "--quiet"]);
    run(command, None, Duration::from_secs(20))
        .map(|bytes| parse_distributions(&bytes))
        .map_err(|e| format!("Could not list WSL distributions; check that WSL is installed. {e}"))
}

/// Copy the packaged Linux helper into a new private directory under the distribution's `/tmp`.
/// The helper deletes that directory when it starts, so every launch needs its own copy.
pub fn install(distro: &str, helper: &[u8]) -> Result<String, String> {
    validate_distro(distro)?;
    if !helper.starts_with(b"\x7fELF") || helper.len() > MAX_HELPER {
        return Err("The packaged WSL helper is not a Linux program.".into());
    }
    let mut command = wsl()?;
    command.args(["--distribution", distro, "--exec", "/bin/sh", "-c", INSTALL]);
    command.args(["sh", &helper.len().to_string()]);
    let path = run(command, Some(helper.to_vec()), BOOT)
        .map_err(|e| format!("Could not copy the helper into {distro}. {e}"))?;
    let path = String::from_utf8(path).unwrap_or_default();
    if !is_ephemeral(&path) {
        return Err("WSL returned an unexpected helper location.".into());
    }
    Ok(path)
}

/// Exactly the locations that `INSTALL` creates. Nothing else is ever deleted.
fn is_ephemeral(path: &str) -> bool {
    path.strip_prefix("/tmp/lean-ide.")
        .and_then(|rest| rest.strip_suffix("/bridge"))
        .is_some_and(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

// ---------------------------------------------------------------------------------------------
// Client

/// Delivered in order on one thread. The callback must be quick and must not wait for `call`.
pub enum Event {
    /// The same values a native `terminal::Session` reports.
    Terminal {
        session: u64,
        output: Output,
    },
    /// `root` is the Linux path. As in `services::watch_paths`, no `paths` means anything may have
    /// changed.
    WorkspaceChanged {
        root: String,
        paths: Vec<String>,
    },
    Language {
        message: String,
    },
    /// The helper ended without `stop`. Its terminals and language server are gone.
    Disconnected {
        message: String,
    },
}

#[derive(Default)]
struct Calls {
    waiting: HashMap<u64, mpsc::SyncSender<Result<Value, String>>>,
    closed: bool,
}
struct Shared {
    calls: Mutex<Calls>,
    /// `None` once closed. The writer thread owns the pipe, so a blocked pipe never blocks callers.
    outgoing: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    next: AtomicU64,
    stopping: AtomicBool,
}
const CLOSED: &str = "The WSL connection is closed.";

impl Shared {
    fn send(&self, line: Vec<u8>) -> Result<(), String> {
        lock(&self.outgoing)
            .as_ref()
            .and_then(|pipe| pipe.send(line).ok())
            .ok_or(CLOSED.into())
    }

    fn call(&self, method: &str, args: Value, limit: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let line = line(&json!({ "id": id, "method": method, "args": args }))?;
        let (answer, reply) = mpsc::sync_channel(1);
        {
            let mut calls = lock(&self.calls);
            if calls.closed {
                return Err(CLOSED.into());
            }
            let room = MAX_PENDING + if urgent(method) { RESERVED } else { 0 };
            if calls.waiting.len() >= room {
                return Err("Too many WSL requests are waiting. Try again shortly.".into());
            }
            calls.waiting.insert(id, answer);
        }
        if let Err(e) = self.send(line) {
            lock(&self.calls).waiting.remove(&id);
            return Err(e);
        }
        match reply.recv_timeout(limit) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(format!(
                "The WSL connection ended during {method}; it may still have completed."
            )),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.calls).waiting.remove(&id);
                Err(format!(
                    "WSL did not answer {method} in time; it may still complete."
                ))
            }
        }
    }

    /// Dropping the senders fails every waiting call.
    fn close(&self) {
        lock(&self.outgoing).take();
        let mut calls = lock(&self.calls);
        calls.closed = true;
        calls.waiting.clear();
    }
}

fn line(message: &Value) -> Result<Vec<u8>, String> {
    let mut line = serde_json::to_vec(message).map_err(|e| e.to_string())?;
    if line.len() >= MAX_LINE {
        return Err("This message exceeds the WSL bridge limit.".into());
    }
    line.push(b'\n');
    Ok(line)
}

/// What the helper reports when it starts.
#[derive(Clone, Debug, Deserialize)]
pub struct Hello {
    pub protocol: u64,
    pub version: String,
    /// The Linux user's home directory, a useful starting point for choosing a folder.
    pub home: String,
}

struct Host {
    child: Child,
    /// Covers only wsl.exe on the Windows side. The helper cleans up the Linux side.
    #[cfg(windows)]
    job: crate::terminal::WindowsJob,
}

pub struct Client {
    shared: Arc<Shared>,
    host: Mutex<Option<Host>>,
    stop_result: std::sync::OnceLock<Result<(), String>>,
    reader: thread::ThreadId,
    hello: Hello,
}

impl Client {
    /// Install and start the packaged helper. Blocks, possibly while WSL boots.
    pub fn launch(
        distro: &str,
        helper: &[u8],
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, String> {
        if !distributions()?.iter().any(|name| name == distro) {
            return Err("This WSL distribution is not installed.".into());
        }
        Self::new(distro, &install(distro, helper)?, events)
    }

    /// Start a helper that already exists inside the distribution.
    pub fn new(
        distro: &str,
        helper: &str,
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, String> {
        validate_distro(distro)?;
        validate_helper(helper)?;
        let mut command = wsl()?;
        command.args(["--distribution", distro, "--exec", helper]);
        Self::connect(command, events)
    }

    fn connect(
        mut command: Command,
        events: impl Fn(Event) + Send + 'static,
    ) -> Result<Self, String> {
        #[allow(unused_mut)]
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Never shown or logged, and a full pipe cannot block the helper.
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Could not start WSL: {e}"))?;
        #[cfg(windows)]
        let job = match crate::terminal::WindowsJob::attach(child.id()) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let host = Host {
            child,
            #[cfg(windows)]
            job,
        };
        let mut stdin = stdin.ok_or("WSL input unavailable")?;
        let stdout = stdout.ok_or("WSL output unavailable")?;
        let (outgoing, lines) = mpsc::channel::<Vec<u8>>();
        let shared = Arc::new(Shared {
            calls: Mutex::default(),
            outgoing: Mutex::new(Some(outgoing)),
            next: AtomicU64::new(1),
            stopping: AtomicBool::new(false),
        });
        // Ends when the sender is dropped. That closes the pipe, which tells the helper to exit.
        thread::spawn(move || {
            for line in lines {
                if stdin.write_all(&line).and_then(|_| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        let peer = shared.clone();
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            while let Ok(Some(line)) = read_line(&mut stdout) {
                if receive(&peer, &line, &events).is_none() {
                    break;
                }
            }
            // Drop the pipe first, so a helper with more to say is not left blocked.
            drop(stdout);
            peer.close();
            if !peer.stopping.load(Ordering::Acquire) {
                events(Event::Disconnected {
                    message: "The WSL helper stopped. Its terminals have ended.".into(),
                });
            }
        });
        let mut client = Self {
            shared,
            host: Mutex::new(Some(host)),
            stop_result: std::sync::OnceLock::new(),
            reader: reader.thread().id(),
            hello: Hello {
                protocol: 0,
                version: String::new(),
                home: String::new(),
            },
        };
        // On failure `client` is dropped, which stops wsl.exe.
        let hello = client
            .shared
            .call("hello", Value::Null, BOOT)
            .map_err(|e| format!("The WSL helper did not start. {e}"))?;
        client.hello = serde_json::from_value(hello).map_err(|e| e.to_string())?;
        if client.hello.protocol != PROTOCOL {
            return Err("The WSL helper does not match this version of TX.".into());
        }
        Ok(client)
    }

    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    /// Send a request and wait for its answer. Arguments have the names used by the app's IPC;
    /// `workspaceRoot` must be the Linux path returned by `open_workspace`.
    pub fn call(&self, method: &str, args: Value) -> Result<Value, String> {
        if thread::current().id() == self.reader {
            return Err("WSL requests cannot be made from the event callback.".into());
        }
        // Git may take 60 seconds before the helper gives up on it.
        let limit = Duration::from_secs(if urgent(method) { 20 } else { 75 });
        let session = args.get("id").cloned();
        let result = self.shared.call(method, args, limit);
        if method == "start_terminal" && result.is_err() {
            // The caller sees a failed start, so a late success must not leave a hidden terminal.
            // A refused duplicate must not stop the terminal that already has the id.
            if let (Some(id), Err(e)) = (session, &result) {
                if e.starts_with("WSL did not answer") {
                    self.notify("stop_terminal", json!({ "id": id, "drain": false }))?;
                }
            }
        }
        result
    }

    /// Bounded long-running orchestration request, on a dedicated client only.
    pub fn call_timeout(&self, method: &str, args: Value, seconds: u64) -> Result<Value, String> {
        if !method.starts_with("agent_") || !(1..=86520).contains(&seconds) {
            return Err("Invalid orchestration timeout.".into());
        }
        if thread::current().id() == self.reader {
            return Err("WSL requests cannot run in the event callback.".into());
        }
        self.shared.call(method, args, Duration::from_secs(seconds))
    }

    /// Send a request without an answer. Never blocks; intended for `terminal_ack`.
    pub fn notify(&self, method: &str, args: Value) -> Result<(), String> {
        self.shared
            .send(line(&json!({ "method": method, "args": args }))?)
    }

    /// `read_image` with the content decoded, so 10 MiB never becomes a JSON number array here.
    pub fn read_image(&self, args: Value) -> Result<ImageData, String> {
        #[derive(Deserialize)]
        struct Encoded {
            mime: String,
            base64: String,
        }
        let image: Encoded =
            serde_json::from_value(self.call("read_image", args)?).map_err(|e| e.to_string())?;
        Ok(ImageData {
            mime: image.mime,
            bytes: decode(&image.base64).ok_or("WSL returned damaged image data.")?,
        })
    }

    /// End the helper with all its terminals. Waits up to about ten seconds; normally much less.
    pub fn stop(&self) -> Result<(), String> {
        self.stop_result.get_or_init(|| self.stop_once()).clone()
    }
    fn stop_once(&self) -> Result<(), String> {
        self.shared.stopping.store(true, Ordering::Release);
        lock(&self.shared.outgoing).take();
        let Some(mut host) = lock(&self.host).take() else {
            return Ok(());
        };
        let result = match wait(&mut host.child, STOP) {
            true => match host.child.try_wait() {
                Ok(Some(status)) if status.code()==Some(3) => Err("The WSL helper could not stop all descendants. Check the distribution before continuing.".into()),
                Ok(Some(_))=>Ok(()),
                _=>Err("WSL helper exit status unavailable.".into()),
            },
            false => {
                #[cfg(windows)]
                let _ = host.job.terminate();
                let _ = host.child.kill();
                wait(&mut host.child, Duration::from_secs(2));
                Err("The WSL helper did not confirm its cleanup in time. Check the distribution for leftover processes.".into())
            }
        };
        self.shared.close();
        result
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn wait(child: &mut Child, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            Ok(status) => return status.is_some(),
            Err(_) => return false,
        }
    }
}

/// `None` means the peer broke the protocol.
fn receive(shared: &Shared, line: &[u8], events: &impl Fn(Event)) -> Option<()> {
    #[derive(Deserialize)]
    struct Message {
        id: Option<u64>,
        #[serde(default)]
        result: Value,
        error: Option<String>,
        event: Option<String>,
        session: Option<u64>,
        #[serde(default)]
        data: Value,
    }
    let message: Message = serde_json::from_slice(line).ok()?;
    if let Some(id) = message.id {
        // A call that timed out is no longer waiting.
        if let Some(caller) = lock(&shared.calls).waiting.remove(&id) {
            let _ = caller.try_send(match message.error {
                Some(error) => Err(error),
                None => Ok(message.result),
            });
        }
        return Some(());
    }
    let event = match message.event.as_deref()? {
        "output" => Event::Terminal {
            session: message.session?,
            output: Output::Data(decode(message.data.as_str()?)?),
        },
        "lifecycle" => Event::Terminal {
            session: message.session?,
            output: match message.data["kind"].as_str()? {
                "closed" => Output::Closed {
                    exit_code: message.data["exit_code"].as_u64()? as u32,
                },
                _ => Output::Error(message.data["message"].as_str()?.into()),
            },
        },
        "workspace_changed" => Event::WorkspaceChanged {
            root: message.data["root"].as_str()?.into(),
            paths: serde_json::from_value(message.data["paths"].clone()).ok()?,
        },
        "language" => Event::Language {
            message: message.data.as_str()?.into(),
        },
        _ => return None,
    };
    if !shared.stopping.load(Ordering::Acquire) {
        events(event);
    }
    Some(())
}

// ---------------------------------------------------------------------------------------------
// Helper

/// The Linux side. Two processes share the work: a supervisor that adopts every orphan, and a
/// worker that serves requests. Whatever happens to the worker, the supervisor then kills
/// everything that is left, so not even a detached grandchild survives.
#[cfg(target_os = "linux")]
pub mod helper {
    use super::*;
    use crate::{
        language::{LanguageInput, LanguageSession},
        services::{self, WatchHandle},
        terminal::{Sessions, Stopped},
        workspace::Workspace,
    };
    use serde::{de::DeserializeOwned, Serialize};
    use std::{
        collections::{HashSet, VecDeque},
        fs::{self, File},
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        os::unix::process::CommandExt,
        panic::{catch_unwind, AssertUnwindSafe},
        sync::{
            atomic::{AtomicI32, AtomicUsize},
            Condvar, OnceLock,
        },
    };

    const VARIABLE: &str = "LEAN_IDE_TERMINAL";
    /// Queued bytes after which terminals, searches and the language server wait for the app.
    const BACKLOG: usize = 4 * 1024 * 1024;
    const PATH_MARK: &str = "__LEAN_IDE_PATH__";

    /// Entry point of the `lean-ide-bridge` program.
    pub fn main() -> ! {
        if let Ok(path) = fs::read_link("/proc/self/exe") {
            if path.to_str().is_some_and(is_ephemeral) {
                let _ = fs::remove_file(&path);
                let _ = path.parent().map(fs::remove_dir);
            }
        }
        // Do not keep a Windows drive or a project busy.
        let _ = std::env::set_current_dir("/");
        let code = match (take_fd(0), take_fd(1)) {
            (Ok(input), Ok(output)) => supervise(input, output),
            _ => 1,
        };
        std::process::exit(code)
    }

    /// Move a protocol pipe where child processes cannot inherit it, and leave /dev/null behind so
    /// a stray print cannot corrupt the protocol.
    pub(super) fn take_fd(fd: i32) -> io::Result<OwnedFd> {
        let null = File::options().read(true).write(true).open("/dev/null")?;
        // SAFETY: plain descriptor calls; the new descriptor has no other owner.
        unsafe {
            let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
            if copy < 0 {
                return Err(io::Error::last_os_error());
            }
            let copy = OwnedFd::from_raw_fd(copy);
            if libc::dup2(null.as_raw_fd(), fd) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(copy)
        }
    }

    static WORKER: AtomicI32 = AtomicI32::new(0);
    extern "C" fn end_worker(_: i32) {
        let worker = WORKER.load(Ordering::Relaxed);
        if worker > 0 {
            // SAFETY: kill is async-signal-safe and the worker has not been reaped yet.
            unsafe { libc::kill(worker, libc::SIGKILL) };
        }
    }

    /// Serve until `input` ends, then return once no descendant is left. Call while the process
    /// has a single thread, because it forks.
    pub(super) fn supervise(input: OwnedFd, output: OwnedFd) -> i32 {
        const SIGNALS: [i32; 3] = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM];
        // SAFETY: the process is single-threaded, so the forked child may keep using it normally.
        let worker = unsafe {
            if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0 {
                return 1;
            }
            let mut blocked: libc::sigset_t = std::mem::zeroed();
            let mut before: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut blocked);
            for signal in SIGNALS {
                libc::sigaddset(&mut blocked, signal);
            }
            // A signal must not arrive between fork and storing the worker's id.
            libc::sigprocmask(libc::SIG_BLOCK, &blocked, &mut before);
            let worker = libc::fork();
            if worker > 0 {
                WORKER.store(worker, Ordering::Relaxed);
                for signal in SIGNALS {
                    libc::signal(signal, end_worker as *const () as libc::sighandler_t);
                }
            }
            libc::sigprocmask(libc::SIG_SETMASK, &before, std::ptr::null_mut());
            worker
        };
        if worker < 0 {
            return 1;
        }
        if worker == 0 {
            let result = catch_unwind(AssertUnwindSafe(|| serve(input.into(), output.into())));
            // SAFETY: ends the worker without running the parent's exit handlers.
            unsafe { libc::_exit(if result.is_ok() { 0 } else { 70 }) }
        }
        drop((input, output));
        let mut status = 0;
        loop {
            // SAFETY: waits for direct and adopted children of this process only.
            let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
            if pid == worker {
                break;
            }
            if pid < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
        WORKER.store(0, Ordering::Relaxed);
        let me = std::process::id() as i32;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let mut family = HashSet::from([me]);
            let all = processes();
            add_descendants(&all, &mut family);
            family.remove(&me);
            for pid in family {
                kill(pid);
            }
            // SAFETY: as above, without blocking.
            while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
            // SAFETY: only checks whether any child is left.
            let none = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } < 0;
            if none {
                break;
            }
            if Instant::now() > deadline {
                return 3;
            }
            thread::sleep(Duration::from_millis(10));
        }
        i32::from(!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0))
    }

    // Processes

    struct Process {
        pid: i32,
        parent: i32,
        session: i32,
        /// Device number of the controlling terminal.
        terminal: i32,
        zombie: bool,
    }

    fn processes() -> Vec<Process> {
        fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse().ok()?;
                let stat = fs::read(entry.path().join("stat")).ok()?;
                // The name in parentheses can contain anything, including more parentheses.
                let end = stat.iter().rposition(|b| *b == b')')?;
                let rest = String::from_utf8_lossy(&stat[end + 1..]).into_owned();
                let mut fields = rest.split_ascii_whitespace();
                let state = fields.next()?;
                Some(Process {
                    pid,
                    zombie: matches!(state, "Z" | "X"),
                    parent: fields.next()?.parse().ok()?,
                    session: fields.nth(1)?.parse().ok()?,
                    terminal: fields.next()?.parse().ok()?,
                })
            })
            .collect()
    }

    fn add_descendants(all: &[Process], family: &mut HashSet<i32>) {
        loop {
            let before = family.len();
            for process in all {
                if family.contains(&process.parent) {
                    family.insert(process.pid);
                }
            }
            if family.len() == before {
                return;
            }
        }
    }

    fn has_mark(pid: i32, mark: &str) -> bool {
        let entry = format!("{VARIABLE}={mark}");
        fs::read(format!("/proc/{pid}/environ"))
            .is_ok_and(|env| env.split(|b| *b == 0).any(|e| e == entry.as_bytes()))
    }

    /// Copy this process's side of the terminal that a just started, marked program runs in.
    /// `None` if the program has already ended.
    fn find_master(mark: &str) -> Option<OwnedFd> {
        let process = processes().into_iter().find(|p| has_mark(p.pid, mark))?;
        // Linux numbers its pseudo-terminals as the minor numbers of device 136.
        if libc::major(process.terminal as libc::dev_t) != 136 {
            return None;
        }
        let number = libc::minor(process.terminal as libc::dev_t);
        fs::read_dir("/proc/self/fd").ok()?.flatten().find_map(|e| {
            let fd: i32 = e.file_name().to_str()?.parse().ok()?;
            // SAFETY: copying and querying a descriptor is harmless if it is something else or was
            // closed meanwhile; the copy has no other owner.
            unsafe {
                let copy = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
                if copy < 0 {
                    return None;
                }
                let copy = OwnedFd::from_raw_fd(copy);
                let mut found: libc::c_uint = 0;
                let ok = libc::ioctl(copy.as_raw_fd(), libc::TIOCGPTN, &mut found) == 0;
                (ok && found == number as libc::c_uint).then_some(copy)
            }
        })
    }

    /// Returns false when the process belongs to another user, such as one started with sudo.
    fn kill(pid: i32) -> bool {
        // SAFETY: `pid` is positive, so this never signals a group.
        pid <= 0
            || unsafe { libc::kill(pid, libc::SIGKILL) } == 0
            || io::Error::last_os_error().raw_os_error() != Some(libc::EPERM)
    }

    /// Kill what was started with this mark in its environment, everything in the same terminal
    /// sessions, and their descendants. This finds background jobs and daemons that left the
    /// terminal's process group. Returns false if something survived.
    fn kill_marked(mark: &str) -> bool {
        // SAFETY: no arguments or memory involved.
        let (me, parent, own_session) =
            unsafe { (libc::getpid(), libc::getppid(), libc::getsid(0)) };
        let mut sessions = HashSet::new();
        let mut foreign = HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let all = processes();
            let mut family: HashSet<_> = all
                .iter()
                .filter(|p| sessions.contains(&p.session) || has_mark(p.pid, mark))
                .map(|p| p.pid)
                .collect();
            add_descendants(&all, &mut family);
            family.remove(&me);
            family.remove(&parent);
            let mut left = false;
            for process in all.iter().filter(|p| family.contains(&p.pid)) {
                // The language server shares the worker's own session.
                if process.session > 0 && process.session != own_session {
                    sessions.insert(process.session);
                }
                if process.zombie || foreign.contains(&process.pid) {
                    continue;
                }
                if kill(process.pid) {
                    left = true;
                } else {
                    foreign.insert(process.pid);
                }
            }
            if !left {
                return foreign.is_empty();
            }
            if Instant::now() > deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Children copy this process's environment when they are started, and the shared terminal and
    /// language modules take no environment argument. So one start at a time sets the mark.
    static ENVIRONMENT: Mutex<()> = Mutex::new(());
    struct Marked<'a>(#[allow(dead_code)] MutexGuard<'a, ()>);
    fn mark_children(mark: &str) -> Marked<'static> {
        let guard = lock(&ENVIRONMENT);
        std::env::set_var(VARIABLE, mark);
        Marked(guard)
    }
    impl Drop for Marked<'_> {
        fn drop(&mut self) {
            std::env::remove_var(VARIABLE);
        }
    }
    fn new_mark() -> String {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        static RUN: OnceLock<String> = OnceLock::new();
        let run = RUN.get_or_init(|| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            format!("{}-{}", std::process::id(), now.as_nanos())
        });
        format!("{run}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// `wsl.exe --exec` skips the login shell, so tools in `~/.local/bin` or under a Node version
    /// manager would be missing. Ask the user's own shell for its PATH once, when first needed.
    fn use_login_path() {
        static DONE: OnceLock<()> = OnceLock::new();
        DONE.get_or_init(|| {
            let found = login_path(&login_shell(), Duration::from_secs(8));
            let path = found.unwrap_or_else(|| {
                let path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
                match std::env::var("HOME") {
                    Ok(home) => format!("{home}/.local/bin:{path}"),
                    Err(_) => path,
                }
            });
            std::env::set_var("PATH", path);
        });
    }

    fn login_shell() -> String {
        // SAFETY: no arguments or memory involved.
        let user = unsafe { libc::getuid() }.to_string();
        fs::read_to_string("/etc/passwd")
            .unwrap_or_default()
            .lines()
            .map(|line| line.split(':').collect::<Vec<_>>())
            .find(|fields| fields.len() == 7 && fields[2] == user)
            .map(|fields| fields[6].to_string())
            .filter(|shell| shell.starts_with('/'))
            .unwrap_or("/bin/sh".into())
    }

    pub(super) fn login_path(shell: &str, limit: Duration) -> Option<String> {
        let mut command = Command::new(shell);
        command
            .args(["-l", "-i", "-c"])
            .arg(format!("printf '%s%s%s' {PATH_MARK} \"$PATH\" {PATH_MARK}"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: setsid is async-signal-safe. Without a terminal the shell cannot be suspended.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = command.spawn().ok()?;
        let mut stdout = child.stdout.take()?;
        let (send, found) = mpsc::channel();
        // Not read to the end: something started by the user's profile may keep the pipe open.
        thread::spawn(move || {
            let (mut text, mut chunk) = (Vec::new(), [0; 4096]);
            while let Ok(read @ 1..) = stdout.read(&mut chunk) {
                text.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&text);
                if let Some((path, _)) = text
                    .split_once(PATH_MARK)
                    .and_then(|(_, rest)| rest.split_once(PATH_MARK))
                {
                    let _ = send.send(path.to_string());
                    return;
                }
                if text.len() > 1024 * 1024 {
                    return;
                }
            }
        });
        let path = found.recv_timeout(limit).ok();
        // SAFETY: the child is not reaped yet, so its group id cannot have been reused.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        path.filter(|path| path.contains('/'))
    }

    // Output

    #[derive(Default)]
    struct Queue {
        lines: VecDeque<Vec<u8>>,
        bytes: usize,
        writing: bool,
        closed: bool,
    }
    /// One thread writes; everyone else queues, so a slow app never blocks reading requests.
    #[derive(Default)]
    struct Outbox {
        queue: Mutex<Queue>,
        changed: Condvar,
    }
    impl Outbox {
        /// With `wait`, block while much is queued. Returns false once the connection is closed.
        fn push(&self, message: &Value, wait: bool) -> bool {
            let line = line(message).unwrap_or_else(|e| {
                // The id is kept, so the caller still gets an answer.
                line(&json!({ "id": message["id"], "error": e })).unwrap_or_default()
            });
            let mut queue = lock(&self.queue);
            while wait && !queue.closed && queue.bytes > BACKLOG {
                queue = self.changed.wait(queue).unwrap_or_else(|e| e.into_inner());
            }
            if queue.closed {
                return false;
            }
            queue.bytes += line.len();
            queue.lines.push_back(line);
            self.changed.notify_all();
            true
        }
        fn write_to(&self, mut output: File) {
            loop {
                let mut queue = lock(&self.queue);
                queue.writing = false;
                self.changed.notify_all();
                let line = loop {
                    if let Some(line) = queue.lines.pop_front() {
                        break line;
                    }
                    if queue.closed {
                        return;
                    }
                    queue = self.changed.wait(queue).unwrap_or_else(|e| e.into_inner());
                };
                queue.bytes -= line.len();
                queue.writing = true;
                drop(queue);
                if output.write_all(&line).is_err() {
                    return self.close();
                }
            }
        }
        fn close(&self) {
            let mut queue = lock(&self.queue);
            queue.closed = true;
            queue.lines.clear();
            self.changed.notify_all();
        }
        fn flush(&self, limit: Duration) {
            let busy = |q: &mut Queue| !q.closed && (q.writing || !q.lines.is_empty());
            let _ = self
                .changed
                .wait_timeout_while(lock(&self.queue), limit, busy);
        }
    }

    // Requests

    #[derive(Deserialize)]
    struct Request {
        id: Option<u64>,
        method: String,
        #[serde(default)]
        args: Value,
    }

    /// Requests that must keep their order run one after another; all others run in parallel.
    #[derive(Clone, PartialEq, Eq, Hash)]
    enum Lane {
        Input(u64),
        Resize(u64),
        LanguageInput,
        LanguageControl,
    }

    struct Terminal {
        mark: String,
        /// Set by Stop, so a killed shell is not also reported as having exited by itself.
        quiet: AtomicBool,
        /// Set while a write is running.
        writing: AtomicBool,
        /// A copy of the session's terminal device, needed only to release a blocked write.
        master: Mutex<Option<OwnedFd>>,
    }
    impl Terminal {
        fn write(&self, sessions: &Sessions, id: u64, data: &str) -> Result<(), String> {
            self.writing.store(true, Ordering::Release);
            let result = sessions.write(id, data);
            self.writing.store(false, Ordering::Release);
            result
        }
        /// Linux leaves a write to a full terminal blocked even after every program in it has
        /// ended. Reopening the other end and discarding its input lets the write finish.
        /// Returns whether a write may still be blocked.
        fn release(&self) -> bool {
            if !self.writing.load(Ordering::Acquire) {
                return false;
            }
            let master = lock(&self.master);
            let Some(master) = master.as_ref() else {
                return false;
            };
            let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK;
            // SAFETY: `master` is an open terminal device; the new descriptor has no other owner.
            unsafe {
                let peer = libc::ioctl(master.as_raw_fd(), libc::TIOCGPTPEER, flags);
                if peer >= 0 {
                    let peer = OwnedFd::from_raw_fd(peer);
                    libc::tcflush(peer.as_raw_fd(), libc::TCIFLUSH);
                }
            }
            true
        }
    }
    struct Language {
        session: LanguageSession,
        mark: String,
        /// Set by Stop, so the server's end is not reported as a crash.
        quiet: Arc<AtomicBool>,
    }

    #[derive(Default)]
    struct Server {
        outbox: Outbox,
        /// Held during every modification, so a workspace switch cannot redirect it.
        workspace: Mutex<Option<Workspace>>,
        watch: Mutex<Option<WatchHandle>>,
        sessions: Sessions,
        terminals: Mutex<HashMap<u64, Arc<Terminal>>>,
        language: Mutex<Option<Language>>,
        /// Separate, so a blocked write does not stop `stop_language`.
        language_input: Mutex<Option<LanguageInput>>,
        lanes: Mutex<HashMap<Lane, VecDeque<Request>>>,
        active: AtomicUsize,
        closing: AtomicBool,
    }

    fn serve(input: File, output: File) {
        let server = Arc::new(Server::default());
        let writer = server.clone();
        thread::spawn(move || {
            writer.outbox.write_to(output);
            // The app stopped reading. Its end of stdin may stay open, so do not wait for that.
            if !writer.closing.load(Ordering::Acquire) {
                writer.shut_down();
                // SAFETY: ends the worker; the supervisor cleans up.
                unsafe { libc::_exit(0) }
            }
        });
        let mut input = BufReader::new(input);
        while let Ok(Some(line)) = read_line(&mut input) {
            // Continuing after a message that cannot be understood could lose a request silently.
            let Ok(request) = serde_json::from_slice(&line) else {
                break;
            };
            server.accept(request);
        }
        server.shut_down();
    }

    fn args<T: DeserializeOwned>(args: &Value) -> Result<T, String> {
        T::deserialize(args).map_err(|e| format!("Invalid request: {e}"))
    }
    fn reply<T: Serialize>(value: T) -> Result<Value, String> {
        serde_json::to_value(value).map_err(|e| e.to_string())
    }
    fn root_text(ws: &Workspace) -> Result<String, String> {
        let root = ws.root().to_str().ok_or("Folder path is not UTF-8")?;
        Ok(root.into())
    }

    #[derive(Deserialize)]
    struct PathArgs {
        path: String,
    }
    #[derive(Deserialize)]
    struct SaveArgs {
        path: String,
        expected: String,
        text: String,
    }
    #[derive(Deserialize)]
    struct CreateArgs {
        path: String,
        directory: bool,
    }
    #[derive(Deserialize)]
    struct RenameArgs {
        from: String,
        to: String,
    }
    #[derive(Deserialize)]
    struct RevertArgs {
        path: String,
        expected: String,
    }
    #[derive(Deserialize)]
    struct StageArgs {
        path: String,
        staged: bool,
        reviewed: Option<String>,
    }
    #[derive(Deserialize)]
    struct QueryArgs {
        query: String,
    }
    #[derive(Deserialize)]
    struct StartArgs {
        id: u64,
        profile: String,
        args: Option<Vec<String>>,
        rows: u16,
        cols: u16,
        #[serde(default)]
        account: Option<crate::agent_accounts::Account>,
        #[serde(default)]
        login: bool,
        #[serde(default)]
        peers: Vec<crate::agent_accounts::Account>,
    }
    #[derive(Deserialize)]
    struct InputArgs {
        id: u64,
        data: String,
    }
    #[derive(Deserialize)]
    struct AckArgs {
        id: u64,
        bytes: usize,
    }
    #[derive(Deserialize)]
    struct ResizeArgs {
        id: u64,
        rows: u16,
        cols: u16,
    }
    #[derive(Deserialize)]
    struct StopArgs {
        id: u64,
        #[serde(default)]
        drain: bool,
    }
    #[derive(Deserialize)]
    struct LanguageArgs {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    }
    #[derive(Deserialize)]
    struct DataArgs {
        data: String,
    }

    impl Server {
        /// Runs on the reading thread, so it must never wait for a terminal or a file.
        fn accept(self: &Arc<Self>, request: Request) {
            if request.method == "terminal_ack" {
                let result = args(&request.args)
                    .and_then(|a: AckArgs| self.sessions.ack(a.id, a.bytes))
                    .map(|_| Value::Null);
                return self.answer(request.id, result, false);
            }
            let room = MAX_PENDING + if urgent(&request.method) { RESERVED } else { 0 };
            if self.active.fetch_add(1, Ordering::AcqRel) >= room {
                self.active.fetch_sub(1, Ordering::AcqRel);
                let busy = "Too many requests are running in WSL. Try again shortly.";
                return self.answer(request.id, Err(busy.into()), false);
            }
            let session = request.args["id"].as_u64().unwrap_or_default();
            let lane = match request.method.as_str() {
                "terminal_write" => Lane::Input(session),
                "terminal_resize" => Lane::Resize(session),
                "language_write" => Lane::LanguageInput,
                "start_language" | "stop_language" => Lane::LanguageControl,
                _ => {
                    // Wait until a new terminal's id is reserved. Otherwise a Stop sent right after
                    // the start could run first, find nothing, and leave the terminal running.
                    let (reserved, ready) = mpsc::channel();
                    self.spawn(request.id, move |server| server.run(request, reserved));
                    let _ = ready.recv();
                    return;
                }
            };
            let mut lanes = lock(&self.lanes);
            if let Some(queue) = lanes.get_mut(&lane) {
                return queue.push_back(request);
            }
            lanes.insert(lane.clone(), VecDeque::new());
            drop(lanes);
            self.spawn(request.id, move |server| {
                let mut next = Some(request);
                while let Some(request) = next {
                    server.run(request, mpsc::channel().0);
                    let mut lanes = lock(&server.lanes);
                    next = lanes.get_mut(&lane).and_then(VecDeque::pop_front);
                    if next.is_none() {
                        lanes.remove(&lane);
                    }
                }
            });
        }

        fn spawn(self: &Arc<Self>, id: Option<u64>, work: impl FnOnce(Arc<Self>) + Send + 'static) {
            let server = self.clone();
            if let Err(e) = thread::Builder::new().spawn(move || work(server)) {
                // Only happens when the system is out of resources. A lane stays unusable then.
                self.active.fetch_sub(1, Ordering::AcqRel);
                self.answer(id, Err(e.to_string()), false);
            }
        }

        fn run(self: &Arc<Self>, request: Request, reserved: mpsc::Sender<()>) {
            // Only a terminal start keeps the reading thread waiting.
            let reserved = (request.method == "start_terminal").then_some(reserved);
            let result = catch_unwind(AssertUnwindSafe(|| {
                self.handle(&request.method, &request.args, reserved)
            }))
            .unwrap_or_else(|_| Err("The WSL helper failed on this request.".into()));
            self.answer(request.id, result, true);
            self.active.fetch_sub(1, Ordering::AcqRel);
        }

        fn answer(&self, id: Option<u64>, result: Result<Value, String>, wait: bool) {
            let Some(id) = id else { return };
            let message = match result {
                Ok(result) => json!({ "id": id, "result": result }),
                Err(error) => json!({ "id": id, "error": error }),
            };
            self.outbox.push(&message, wait);
        }

        fn check<'a>(open: &'a Option<Workspace>, args: &Value) -> Result<&'a Workspace, String> {
            let ws = open.as_ref().ok_or("Open a workspace first.")?;
            match args["workspaceRoot"].as_str() {
                Some(root) if ws.root().to_str() != Some(root) => {
                    Err("Workspace changed; nothing was modified.".into())
                }
                _ => Ok(ws),
            }
        }
        fn open_workspace(&self, args: &Value) -> Result<Workspace, String> {
            Self::check(&lock(&self.workspace), args).cloned()
        }
        fn change<T: Serialize>(
            &self,
            args: &Value,
            action: impl FnOnce(&Workspace) -> Result<T, String>,
        ) -> Result<Value, String> {
            let open = lock(&self.workspace);
            reply(action(Self::check(&open, args)?)?)
        }

        fn handle(
            self: &Arc<Self>,
            method: &str,
            given: &Value,
            reserved: Option<mpsc::Sender<()>>,
        ) -> Result<Value, String> {
            match method {
                method if method.starts_with("agent_") => {
                    if matches!(
                        method,
                        "agent_chat"
                            | "agent_execute"
                            | "agent_preflight"
                            | "agent_subscription_status"
                    ) {
                        use_login_path();
                    }
                    crate::agent_runtime::helper_call(method, given)
                }
                "terminal_tools_state" => {
                    let id=given["id"].as_u64().ok_or("Missing terminal ID.")?;
                    crate::terminal_bridge::state(&crate::terminal_bridge::linux_base()?,id,self.open_workspace(&Value::Null)?.root())
                },
                "terminal_peer_authorize" => {
                    let id=given["id"].as_u64().ok_or("Missing terminal ID.")?;
                    let account=given["accountId"].as_str().ok_or("Missing peer account.")?;
                    crate::terminal_bridge::authorize(&crate::terminal_bridge::linux_base()?,id,self.open_workspace(&Value::Null)?.root(),account,given["allow"].as_bool().unwrap_or(false))?;
                    Ok(Value::Null)
                },
                "hello" => reply(json!({
                    "protocol": PROTOCOL,
                    "version": env!("CARGO_PKG_VERSION"),
                    "home": std::env::var("HOME").unwrap_or("/".into()),
                })),
                "open_workspace" => self.switch(&args::<PathArgs>(given)?.path),
                "list_directory" => {
                    let a: PathArgs = args(given)?;
                    reply(self.open_workspace(given)?.list(&a.path)?)
                }
                "read_file" => {
                    let a: PathArgs = args(given)?;
                    reply(self.open_workspace(given)?.read(&a.path)?)
                }
                "read_document" => {
                    let a: PathArgs = args(given)?;
                    let (path, text) = self.open_workspace(given)?.document(&a.path)?;
                    reply(json!({ "path": path, "text": text }))
                }
                "read_image" => {
                    let a: PathArgs = args(given)?;
                    let image = services::image(&self.open_workspace(given)?, &a.path)?;
                    reply(json!({ "mime": image.mime, "base64": encode(&image.bytes) }))
                }
                "search_workspace" => {
                    let a: QueryArgs = args(given)?;
                    reply(services::search(&self.open_workspace(given)?, &a.query)?)
                }
                "git_changes" => reply(self.open_workspace(given)?.changes()?),
                "git_diff" => {
                    let a: PathArgs = args(given)?;
                    reply(self.open_workspace(given)?.diff(&a.path)?)
                }
                "save_file" => {
                    let a: SaveArgs = args(given)?;
                    if !given["workspaceRoot"].is_string() {
                        return Err("Invalid request: missing workspaceRoot".into());
                    }
                    self.change(given, |ws| ws.save(&a.path, &a.expected, &a.text))
                }
                "create_entry" => {
                    let a: CreateArgs = args(given)?;
                    self.change(given, |ws| services::create(ws, &a.path, a.directory))
                }
                "rename_entry" => {
                    let a: RenameArgs = args(given)?;
                    self.change(given, |ws| services::rename(ws, &a.from, &a.to))
                }
                "trash_entry" => {
                    let a: PathArgs = args(given)?;
                    self.change(given, |ws| services::trash(ws, &a.path))
                }
                "git_branch" => reply(self.open_workspace(given)?.branch()?),
                "git_compare" => {
                    let a: PathArgs = args(given)?;
                    reply(self.open_workspace(given)?.compare(&a.path)?)
                }
                "git_revert" => {
                    let a: RevertArgs = args(given)?;
                    self.change(given, |ws| services::git_revert(ws, &a.path, &a.expected))
                }
                "git_stage" => {
                    let a: StageArgs = args(given)?;
                    self.change(given, |ws| match &a.reviewed {
                        Some(seen) if a.staged => services::git_accept(ws, &a.path, seen),
                        _ => services::git_stage(ws, &a.path, a.staged),
                    })
                }
                "watch_workspace" => self.watch(given),
                "start_terminal" => self.start_terminal(args(given)?, reserved),
                "terminal_write" => {
                    let a: InputArgs = args(given)?;
                    let terminal = lock(&self.terminals).get(&a.id).cloned();
                    let terminal = terminal.ok_or("Session is no longer running")?;
                    reply(terminal.write(&self.sessions, a.id, &a.data)?)
                }
                "terminal_resize" => {
                    let a: ResizeArgs = args(given)?;
                    reply(self.sessions.resize(a.id, a.rows, a.cols)?)
                }
                "stop_terminal" => self.stop_terminal(args(given)?),
                "start_language" => self.start_language(args(given)?),
                "language_write" => {
                    let a: DataArgs = args(given)?;
                    let input = lock(&self.language_input).clone();
                    reply(
                        input
                            .ok_or("The language server is not running.")?
                            .write(&a.data)?,
                    )
                }
                "stop_language" => reply(self.stop_language()?),
                _ => Err(format!("The WSL helper does not support {method}.")),
            }
        }

        fn switch(&self, path: &str) -> Result<Value, String> {
            self.sessions.if_idle(|| ())?;
            let home = || std::env::var("HOME").map_err(|_| "No home directory");
            let path = match path.strip_prefix('~') {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => home()? + rest,
                _ if path.starts_with('/') => path.into(),
                _ => return Err("Use an absolute Linux path, such as /home/me/project.".into()),
            };
            let ws = Workspace::open(&path)?;
            let root = root_text(&ws)?;
            let mut open = lock(&self.workspace);
            self.sessions.if_idle(|| *open = Some(ws))?;
            lock(&self.watch).take();
            drop(open);
            self.stop_language()?;
            reply(root)
        }

        fn watch(self: &Arc<Self>, given: &Value) -> Result<Value, String> {
            let ws = self.open_workspace(given)?;
            let root = root_text(&ws)?;
            let server = Arc::downgrade(self);
            let handle = services::watch_paths(&ws, move |paths| {
                if let Some(server) = server.upgrade() {
                    let event = json!({ "event": "workspace_changed", "data": { "root": root, "paths": paths } });
                    server.outbox.push(&event, true);
                }
            })?;
            let open = lock(&self.workspace);
            if open.as_ref().map(|c| c.root()) != Some(ws.root()) {
                return Err("Workspace changed; the watch was not started.".into());
            }
            *lock(&self.watch) = Some(handle);
            Ok(Value::Null)
        }

        fn start_terminal(
            self: &Arc<Self>,
            a: StartArgs,
            reserved: Option<mpsc::Sender<()>>,
        ) -> Result<Value, String> {
            let id = a.id;
            let terminal = Arc::new(Terminal {
                mark: new_mark(),
                quiet: AtomicBool::new(false),
                writing: AtomicBool::new(false),
                master: Mutex::new(None),
            });
            let (server, own) = (self.clone(), terminal.clone());
            let output = move |event| {
                let message = match event {
                    Output::Data(bytes) => {
                        json!({ "event": "output", "session": id, "data": encode(&bytes) })
                    }
                    _ if own.quiet.load(Ordering::Acquire) => return true,
                    Output::Closed { exit_code } => {
                        let data = json!({ "kind": "closed", "exit_code": exit_code });
                        json!({ "event": "lifecycle", "session": id, "data": data })
                    }
                    Output::Error(message) => {
                        let data = json!({ "kind": "error", "message": message });
                        json!({ "event": "lifecycle", "session": id, "data": data })
                    }
                };
                server.outbox.push(&message, true)
            };
            // Kept until the process exists, because it copies the environment.
            let mut environment = None;
            let mut explicit_env = None;
            let mut launch_args = a.args.unwrap_or_default();
            let mut profile = a.profile;
            if let Some(account) = a.account {
                let root = self.open_workspace(&Value::Null)?.root().to_path_buf();
                let distro = std::env::var("WSL_DISTRO_NAME")
                    .map_err(|_| "WSL distribution identity unavailable.")?;
                if account.runtime != format!("wsl:{distro}")
                    || !matches!(account.provider.as_str(), "codex" | "claude")
                    || !matches!(account.auth_mode.as_str(), "cli-current" | "cli-isolated")
                    || account.endpoint.is_some()
                    || account.env_key.is_some()
                {
                    return Err("Terminal account does not match this WSL CLI runtime.".into());
                }
                profile = account.provider.clone();
                if !a.login { launch_args=if account.model.is_empty(){vec![]}else{vec!["--model".into(),account.model.clone()]}; }
                use_login_path();
                let mut env = crate::agent_cli::runtime_environment();
                env.insert(VARIABLE.into(), terminal.mark.clone());
                if account.auth_mode == "cli-isolated" {
                    let config = std::path::PathBuf::from(
                        account
                            .config_dir
                            .ok_or("CLI profile directory required.")?,
                    );
                    if !config.is_absolute() {
                        return Err("CLI profile directory must be absolute.".into());
                    }
                    // Resolve the nearest existing ancestor before creating a login profile.
                    let mut ancestor = config.as_path();
                    while !ancestor.exists() {
                        ancestor = ancestor.parent().ok_or("Profile parent unavailable.")?;
                    }
                    let ancestor =
                        fs::canonicalize(ancestor).map_err(|_| "Profile parent unavailable.")?;
                    if ancestor.starts_with(&root)
                        || config
                            .components()
                            .any(|c| matches!(c, std::path::Component::ParentDir))
                    {
                        return Err("CLI profile must be outside the project.".into());
                    }
                    if a.login && !config.exists() {
                        use std::os::unix::fs::DirBuilderExt;
                        fs::DirBuilder::new()
                            .recursive(true)
                            .mode(0o700)
                            .create(&config)
                            .map_err(|e| e.to_string())?;
                    }
                    let config = fs::canonicalize(config)
                        .map_err(|_| "Complete profile login setup first.")?;
                    if !config.is_dir() || config.starts_with(&root) {
                        return Err("CLI profile must be outside the project.".into());
                    }
                    env.insert(
                        if profile == "codex" {
                            "CODEX_HOME"
                        } else {
                            "CLAUDE_CONFIG_DIR"
                        }
                        .into(),
                        config.to_string_lossy().into_owned(),
                    );
                } else if account.config_dir.is_some() {
                    return Err("Current login cannot override its config directory.".into());
                }
                if a.login {
                    launch_args = if profile == "claude" {
                        vec!["auth".into(), "login".into()]
                    } else {
                        vec!["login".into()]
                    };
                }
                let resolved = crate::agent_process::resolve_builtin(&profile, &root)?;
                env.insert(
                    "AX_RESOLVED_CLI".into(),
                    dunce::simplified(&resolved).to_string_lossy().into_owned(),
                );
                for (name, value) in &mut env {
                    if name.eq_ignore_ascii_case("PATH") {
                        *value = crate::agent_runtime::trusted_path(value, &root, &root)?;
                    }
                }
                explicit_env = Some(env);
            } else if a.login {
                return Err("Select an account before login.".into());
            }
            let mut tools_warning=None;
            if !a.login && matches!(profile.as_str(),"claude"|"codex") {
                let workspace=self.open_workspace(&Value::Null)?;
                let distro=std::env::var("WSL_DISTRO_NAME").unwrap_or_default();
                let peers=a.peers.into_iter().filter(|p|p.runtime==format!("wsl:{distro}")).take(8).collect();
                if let Err(error)=crate::terminal_bridge::linux_base().and_then(|base|crate::terminal_bridge::attach(&base,a.id,workspace.root(),&profile,peers,&mut launch_args)){tools_warning=Some(format!("TX checkpoint tools unavailable: {error}"));}
            }

            let result = self.sessions.start_with_environment(
                id,
                &profile,
                &launch_args,
                a.rows,
                a.cols,
                explicit_env.as_ref(),
                || {
                    lock(&self.terminals).insert(id, terminal.clone());
                    drop(reserved);
                    if self.closing.load(Ordering::Acquire) {
                        return Err("The WSL helper is closing.".into());
                    }
                    let root = self.open_workspace(&Value::Null)?.root().to_path_buf();
                    use_login_path();
                    environment = Some(mark_children(&terminal.mark));
                    Ok(root)
                },
                output,
            );
            drop(environment);
            if let Err(e) = result {
                kill_marked(&terminal.mark);
                self.forget(id, &terminal);
                return Err(e);
            }
            *lock(&terminal.master) = find_master(&terminal.mark);
            Ok(tools_warning.map(Value::String).unwrap_or(Value::Null))
        }

        fn stop_terminal(&self, a: StopArgs) -> Result<Value, String> {
            let terminal = lock(&self.terminals).get(&a.id).cloned();
            let mut complete = true;
            if let Some(terminal) = &terminal {
                if !a.drain {
                    terminal.quiet.store(true, Ordering::Release);
                }
                // First, because a background job can hold the terminal open and block the drain.
                complete = kill_marked(&terminal.mark);
            }
            let (state, mut warning) = match self.sessions.stop(a.id, a.drain)? {
                // The start request is still running and does the cleanup.
                Stopped::Cancelling => ("cancelling", None),
                Stopped::Done { warning } => {
                    if let Some(terminal) = &terminal {
                        self.forget(a.id, terminal);
                        let deadline = Instant::now() + Duration::from_secs(1);
                        while terminal.release() && Instant::now() < deadline {
                            thread::sleep(Duration::from_millis(2));
                        }
                        lock(&terminal.master).take();
                    }
                    ("stopped", warning)
                }
            };
            if !complete && warning.is_none() {
                warning = Some(
                    "Some processes of this terminal could not be ended, for example under sudo."
                        .into(),
                );
            }
            reply(json!({ "state": state, "warning": warning, "cleanupConfirmed":complete && state=="stopped" }))
        }

        fn forget(&self, id: u64, terminal: &Arc<Terminal>) {
            let mut terminals = lock(&self.terminals);
            // The id may already belong to a newer terminal.
            if terminals.get(&id).is_some_and(|t| Arc::ptr_eq(t, terminal)) {
                terminals.remove(&id);
            }
        }

        fn start_language(self: &Arc<Self>, a: LanguageArgs) -> Result<Value, String> {
            self.stop_language()?;
            let ws = self.open_workspace(&Value::Null)?;
            use_login_path();
            let mark = new_mark();
            let quiet = Arc::new(AtomicBool::new(false));
            let (server, silent) = (self.clone(), quiet.clone());
            let mut language = lock(&self.language);
            if self.closing.load(Ordering::Acquire) {
                return Err("The WSL helper is closing.".into());
            }
            let session = {
                let _environment = mark_children(&mark);
                LanguageSession::start(ws.root(), &a.command, &a.args, move |message| {
                    if silent.load(Ordering::Acquire) {
                        return;
                    }
                    let event = json!({ "event": "language", "data": message });
                    server.outbox.push(&event, true);
                })?
            };
            *lock(&self.language_input) = Some(session.input());
            *language = Some(Language {
                session,
                mark,
                quiet,
            });
            Ok(Value::Null)
        }

        fn stop_language(&self) -> Result<(), String> {
            lock(&self.language_input).take();
            let mut language = lock(&self.language);
            if let Some(running) = language.as_mut() {
                running.quiet.store(true, Ordering::Release);
                // First, because a detached child can hold the server's output open.
                kill_marked(&running.mark);
                running.session.stop()?;
            }
            language.take();
            Ok(())
        }

        /// Give running requests, above all saves, a short time to finish. The supervisor then
        /// kills whatever is left.
        fn shut_down(&self) {
            self.closing.store(true, Ordering::Release);
            let detached = self.sessions.detach_all();
            let terminals: Vec<_> = lock(&self.terminals).values().cloned().collect();
            for terminal in &terminals {
                terminal.quiet.store(true, Ordering::Release);
            }
            thread::spawn(move || detached.stop());
            let deadline = Instant::now() + Duration::from_secs(3);
            while self.active.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
                for terminal in &terminals {
                    terminal.release();
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.outbox.flush(Duration::from_millis(500));
        }
    }
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_and_rejects_damage() {
        let bytes: Vec<u8> = (0..=255).collect();
        for length in 0..bytes.len() {
            assert_eq!(decode(&encode(&bytes[..length])).unwrap(), bytes[..length]);
        }
        assert_eq!(encode(b"light w"), "bGlnaHQgdw==");
        for bad in ["a", "ab=c", "====", "a===", "ab\n=", "ab!="] {
            assert!(decode(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn distribution_names_and_roots_are_checked() {
        let utf16: Vec<u8> =
            "\u{feff}archlinux\r\nUbuntu-24.04\r\ndocker-desktop\r\n\r\n--exec\r\n"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
        assert_eq!(parse_distributions(&utf16), ["archlinux", "Ubuntu-24.04"]);
        assert_eq!(parse_distributions(b"archlinux\n"), ["archlinux"]);
        for bad in ["", "-d", "a b", "a\"b", "a\\b", "a;b", "ä"] {
            assert!(validate_distro(bad).is_err(), "{bad}");
        }
        let root = public_root("archlinux", "/home/me/a b");
        assert_eq!(root, "wsl://archlinux/home/me/a b");
        assert_eq!(
            parse_public_root(&root),
            Some(("archlinux".into(), "/home/me/a b".into()))
        );
        assert_eq!(parse_public_root("wsl://--exec/x"), None);
        assert_eq!(parse_public_root(r"C:\x"), None);
        for unc in [
            r"\\wsl.localhost\Arch\home\me",
            r"\\wsl$\Arch\home\me\",
            r"\\?\UNC\wsl.localhost\Arch\home\me",
        ] {
            assert_eq!(parse_unc(unc), Some(("Arch".into(), "/home/me".into())));
        }
        assert_eq!(parse_unc(r"\\wsl$\Arch"), Some(("Arch".into(), "/".into())));
        assert_eq!(parse_unc(r"\\server\share"), None);
        assert!(is_ephemeral("/tmp/lean-ide.aB3dE6gH/bridge"));
        for bad in [
            "/tmp/lean-ide.aB3d/6gH/bridge",
            "/tmp/lean-ide.../../bridge",
            "/usr/bin/bridge",
        ] {
            assert!(!is_ephemeral(bad), "{bad}");
        }
    }

    #[test]
    fn lines_are_bounded() {
        let mut input = BufReader::new(&b"{}\n\npartial"[..]);
        assert_eq!(read_line(&mut input).unwrap().unwrap(), b"{}");
        assert_eq!(read_line(&mut input).unwrap().unwrap(), b"");
        assert!(read_line(&mut input).is_err());
        assert!(read_line(&mut input).unwrap().is_none());
        let endless = io::repeat(b'x').take(MAX_LINE as u64 * 2);
        assert!(read_line(&mut BufReader::new(endless)).is_err());
    }

    /// These run the real helper as a separate process: this test program starts itself again.
    #[cfg(target_os = "linux")]
    mod linux {
        use super::*;
        use std::{
            fs,
            path::{Path, PathBuf},
            sync::mpsc::Receiver,
        };

        #[test]
        #[ignore = "started by the other tests as their helper process"]
        fn helper_process() {
            if std::env::var_os("LEAN_IDE_TEST_HELPER").is_none() {
                return;
            }
            let (input, output) = (helper::take_fd(0).unwrap(), helper::take_fd(3).unwrap());
            std::process::exit(helper::supervise(input, output));
        }

        fn helper_command() -> Command {
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                // The test runner prints to stdout, so the protocol uses descriptor 3 here.
                .arg("exec \"$0\" --exact wsl::tests::linux::helper_process --ignored --nocapture --test-threads=1 3>&1 >/dev/null")
                .arg(std::env::current_exe().unwrap())
                .env("LEAN_IDE_TEST_HELPER", "1");
            command
        }

        #[test]
        fn orchestration_rpc_isolated_copy_hash_apply_and_private_run_storage() {
            let root = std::env::temp_dir().join(format!("ax-agent-rpc-{}", std::process::id()));
            fs::create_dir_all(root.join("home")).unwrap();
            fs::create_dir_all(root.join("project")).unwrap();
            fs::write(root.join("project/a.txt"), "before").unwrap();
            let mut command = helper_command();
            command
                .env("HOME", root.join("home"))
                .env("WSL_DISTRO_NAME", "Test");
            let client = Client::connect(command, |_| {}).unwrap();
            let snapshot: crate::agent_workspace::Snapshot = serde_json::from_value(
                client
                    .call_timeout(
                        "agent_prepare",
                        json!({"id":"test-run","source":root.join("project")}),
                        30,
                    )
                    .unwrap(),
            )
            .unwrap();
            assert!(snapshot
                .directory
                .starts_with(root.join("home/.local/share/ax/runs")));
            fs::write(snapshot.isolated.join("a.txt"), "after").unwrap();
            let hash = client
                .call_timeout("agent_hash", json!({"id":"test-run","source":snapshot.source,"baseline":format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(&snapshot.baseline).unwrap()))}), 30)
                .unwrap();
            assert_eq!(
                fs::read_to_string(root.join("project/a.txt")).unwrap(),
                "before"
            );
            let baseline = format!(
                "{:x}",
                <sha2::Sha256 as sha2::Digest>::digest(
                    serde_json::to_vec(&snapshot.baseline).unwrap()
                )
            );
            let account = json!({"id":"mock-api","name":"Mock API","provider":"openai-compatible","model":"dummy-model","endpoint":"http://127.0.0.1:1","authMode":"api-key","runtime":"wsl:Test"});
            let status: crate::agent_engine::SubscriptionStatus = serde_json::from_value(client.call_timeout("agent_subscription_status", json!({"id":"test-run","source":snapshot.source,"baseline":baseline,"account":account}), 30).unwrap()).unwrap();
            assert!(matches!(
                status,
                crate::agent_engine::SubscriptionStatus::RequiresApproval(_)
            ));
            {
                use std::io::{Read, Write};
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let endpoint = format!("http://{}", listener.local_addr().unwrap());
                listener.set_nonblocking(true).unwrap();
                let server = std::thread::spawn(move || {
                    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(_) if std::time::Instant::now() < end => {
                                std::thread::sleep(std::time::Duration::from_millis(10))
                            }
                            Err(error) => panic!("mock server: {error}"),
                        }
                    };
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let _ = stream.read(&mut [0; 8192]);
                    let body = r#"{"error":{"code":"insufficient_quota","message":"PRIVATE MOCK ERROR BODY"}}"#;
                    write!(stream, "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                });
                let mut account = account.clone();
                account["endpoint"] = json!(endpoint);
                let step = json!({"id":"writer","name":"Writer","accountId":"mock-api","instructions":"dummy","write":true,"timeoutSeconds":10,"maxTurns":1,"maxOutputTokens":100});
                let run = json!({"id":"test-run","workspace":snapshot.source,"task":"dummy","workflow":{"id":"mock","name":"Mock","steps":[step]},"state":"running","currentStep":0,"events":[],"outputs":[],"snapshot":snapshot,"changes":[],"reviewHash":null,"runtimeFingerprint":"dummy","error":null,"applyReceipt":null});
                let mut missing = account.clone();
                missing["authMode"] = json!("env");
                missing["envKey"] = json!("AX_FIXTURE_DELIBERATELY_MISSING_8823");
                let setup = client.call_timeout("agent_execute", json!({"run":run,"step":step,"account":missing,"source":snapshot.source,"baseline":baseline}), 30).unwrap();
                assert_eq!(setup["failure"]["kind"], "other");
                assert!(setup["failure"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("unavailable"));
                let response = client.call_timeout("agent_execute", json!({"run":run,"step":step,"account":account,"key":"dummy-not-real","source":snapshot.source,"baseline":baseline}), 30).unwrap();
                server.join().unwrap();
                let failure: crate::agent_engine::ExecutionFailure =
                    serde_json::from_value(response["failure"].clone()).unwrap();
                assert!(matches!(failure.kind, crate::agent_cli::FailureKind::Quota));
                assert!(!response.to_string().contains("PRIVATE MOCK"));
            }
            for method in [
                "agent_hash",
                "agent_changes",
                "agent_review_omissions",
                "agent_recover",
                "agent_read_snapshot",
            ] {
                assert!(
                    client
                        .call_timeout(
                            method,
                            json!({"id":"test-run","source":snapshot.source,"baseline":"forged"}),
                            30
                        )
                        .is_err(),
                    "{method}"
                );
                assert!(
                    client
                        .call_timeout(
                            method,
                            json!({"id":"test-run","source":root,"baseline":baseline}),
                            30
                        )
                        .is_err(),
                    "{method}"
                );
            }
            assert!(client
                .call_timeout(
                    "agent_apply",
                    json!({"id":"test-run","expected":hash,
                "source":root,"baseline":baseline}),
                    30
                )
                .is_err());
            assert!(client
                .call_timeout(
                    "agent_apply",
                    json!({"id":"test-run","expected":hash,
                "source":snapshot.source,"baseline":"forged"}),
                    30
                )
                .is_err());
            assert_eq!(
                fs::read_to_string(root.join("project/a.txt")).unwrap(),
                "before"
            );
            let refused: Result<crate::agent_workspace::ApplyReport, crate::agent_engine::ApplyFailure> =
                serde_json::from_value(client.call_timeout("agent_apply_checked",
                    json!({"id":"test-run","expected":"stale-hash","source":snapshot.source,"baseline":baseline}), 30).unwrap()).unwrap();
            assert!(matches!(
                refused.unwrap_err().phase,
                crate::agent_workspace::ApplyPhase::Refused
            ));
            assert!(!snapshot.directory.join("apply-receipt.json").exists());
            let report = client
                .call_timeout("agent_apply", json!({"id":"test-run","expected":hash,"source":snapshot.source,
                    "baseline":format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(serde_json::to_vec(&snapshot.baseline).unwrap()))}), 30)
                .unwrap();
            assert_eq!(report["changed"], 1);
            let recovered = client
                .call_timeout(
                    "agent_recover",
                    json!({"id":"test-run","source":root.join("project"),"baseline":baseline}),
                    30,
                )
                .unwrap();
            assert_eq!(recovered["status"], "committed");
            assert!(client
                .call_timeout(
                    "agent_recover",
                    json!({"id":"test-run","source":root.join("home"),"baseline":baseline}),
                    30
                )
                .is_err());
            assert_eq!(
                fs::read_to_string(root.join("project/a.txt")).unwrap(),
                "after"
            );
            assert!(client
                .call_timeout("agent_read_snapshot", json!({"id":"../test-run"}), 30)
                .is_err());
            client
                .call("open_workspace", json!({"path":root.join("project")}))
                .unwrap();
            let config = root.join("project/forbidden-profile");
            let error = client.call("start_terminal", json!({"id":999,"profile":"codex","rows":24,"cols":80,"login":true,
                "account":{"id":"test","name":"Test","provider":"codex","model":"","authMode":"cli-isolated","configDir":config,"runtime":"wsl:Test"}})).unwrap_err();
            assert!(error.contains("outside the project"), "{error}");
            assert!(
                !config.exists(),
                "rejected profile must not be created in project"
            );
            client.stop().unwrap();
            fs::remove_dir_all(root).unwrap();
        }

        struct Fixture {
            client: Arc<Client>,
            events: Receiver<Event>,
            root: PathBuf,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.client.stop();
                let _ = fs::remove_dir_all(&self.root);
            }
        }
        fn fixture(name: &str) -> Fixture {
            let root = std::env::temp_dir().join(format!("lean-wsl-{}-{name}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            let (send, events) = mpsc::channel();
            let client = Client::connect(helper_command(), move |event| {
                let _ = send.send(event);
            })
            .unwrap();
            let opened = client.call("open_workspace", json!({ "path": root }));
            assert_eq!(opened.unwrap(), json!(root));
            Fixture {
                client: Arc::new(client),
                events,
                root,
            }
        }
        impl Fixture {
            fn start(&self, id: u64) {
                let args = json!({ "id": id, "profile": "shell", "rows": 24, "cols": 80 });
                self.client.call("start_terminal", args).unwrap();
            }
            fn write(&self, id: u64, data: &str) {
                let args = json!({ "id": id, "data": data });
                self.client.call("terminal_write", args).unwrap();
            }
            /// Acknowledge output until `done` accepts an event.
            fn until(&self, mut done: impl FnMut(&Event) -> bool) {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let left = deadline.saturating_duration_since(Instant::now());
                    let event = self.events.recv_timeout(left).expect("event in time");
                    if let Event::Terminal {
                        session,
                        output: Output::Data(bytes),
                    } = &event
                    {
                        let args = json!({ "id": session, "bytes": bytes.len() });
                        // Output may still be queued here after the connection has closed.
                        let _ = self.client.notify("terminal_ack", args);
                    }
                    if done(&event) {
                        return;
                    }
                }
            }
            fn pid(&self, name: &str) -> i32 {
                let file = self.root.join(name);
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let text = fs::read_to_string(&file).unwrap_or_default();
                    if let (true, Ok(pid)) = (text.ends_with('\n'), text.trim().parse()) {
                        assert!(alive(pid), "{name} should be running");
                        return pid;
                    }
                    assert!(Instant::now() < deadline, "{name} did not start");
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        fn alive(pid: i32) -> bool {
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| !stat.rsplit(')').next().unwrap_or(" Z").starts_with(" Z"))
        }

        /// Starts a normal background job, one that ignores hangups, a daemon in its own session,
        /// and a daemon that also cleared its environment while its parent is still running.
        fn spawn_children(f: &Fixture, id: u64) -> Vec<i32> {
            let kinds = [
                ("job", "sleep 300 &"),
                ("nohup", "nohup sleep 300 >/dev/null 2>&1 &"),
                (
                    "daemon",
                    "(setsid sh -c 'echo $$ > daemon.pid; exec sleep 300' &)",
                ),
                (
                    "clean",
                    "sh -c 'env -i setsid sleep 300 & echo $! > clean.pid; wait' &",
                ),
            ];
            let mut pids = Vec::new();
            for (kind, command) in kinds {
                let name = format!("{id}-{kind}.pid");
                let command = command.replace(&format!("{kind}.pid"), &name);
                let record = if command.contains(&name) {
                    String::new()
                } else {
                    format!(" echo $! > {name}")
                };
                f.write(id, &format!("{command}{record}\n"));
                pids.push(f.pid(&name));
            }
            pids
        }

        #[test]
        fn files_git_and_roots_work_through_the_helper() {
            let f = fixture("files");
            let root = json!(f.root);
            let call = |method: &str, args: Value| f.client.call(method, args);
            assert_eq!(f.client.hello().protocol, PROTOCOL);
            call(
                "create_entry",
                json!({ "workspaceRoot": root, "path": "a.txt", "directory": false }),
            )
            .unwrap();
            let save = |root: &Value, expected: &str, text: &str| {
                let args = json!({ "workspaceRoot": root, "path": "a.txt", "expected": expected, "text": text });
                f.client.call("save_file", args)
            };
            assert_eq!(save(&root, "", "żółw\r\n").unwrap(), Value::Null);
            assert_eq!(
                fs::read(f.root.join("a.txt")).unwrap(),
                "żółw\r\n".as_bytes()
            );
            assert_eq!(
                save(&root, "stale", "x").unwrap_err(),
                crate::editing::CONFLICT
            );
            assert!(save(&json!("/elsewhere"), "żółw\r\n", "x").is_err());
            assert!(save(&Value::Null, "żółw\r\n", "x").is_err());
            // The largest text in its most expanded form still fits in one message.
            let large = "\u{1}".repeat(2 * 1024 * 1024);
            save(&root, "żółw\r\n", &large).unwrap();
            let read = call("read_document", json!({ "path": "a.txt" })).unwrap();
            assert_eq!(read, json!({ "path": "a.txt", "text": large }));
            assert!(call("read_file", json!({ "path": "../x" })).is_err());

            let listed = call("list_directory", json!({ "path": "" })).unwrap();
            assert_eq!(listed["entries"][0]["name"], "a.txt");
            let rename = json!({ "workspaceRoot": root, "from": "a.txt", "to": "b.txt" });
            call("rename_entry", rename).unwrap();
            let git = Command::new("git")
                .args(["init", "-q"])
                .current_dir(&f.root)
                .status();
            assert!(git.unwrap().success());
            let stage = json!({ "workspaceRoot": root, "path": "b.txt", "staged": true });
            call("git_stage", stage).unwrap();
            let changes = call("git_changes", Value::Null).unwrap();
            assert_eq!(changes, json!([{ "status": "A ", "path": "b.txt" }]));

            let mut image = b"\x89PNG\r\n\x1a\n".to_vec();
            image.resize(services_limit(), 7);
            fs::write(f.root.join("i.png"), &image).unwrap();
            let read = f.client.read_image(json!({ "path": "i.png" })).unwrap();
            assert!(read.mime == "image/png" && read.bytes == image);

            let trash = json!({ "workspaceRoot": root, "path": "b.txt" });
            assert!(call("trash_entry", trash).unwrap().is_string());
            assert!(call("nothing", Value::Null).is_err());
            assert!(call("read_file", json!({ "path": 1 })).is_err());
            assert!(call("open_workspace", json!({ "path": "relative" })).is_err());
        }
        fn services_limit() -> usize {
            crate::services::MAX_IMAGE
        }

        #[test]
        fn watching_reports_the_linux_root() {
            let f = fixture("watch");
            f.client.call("watch_workspace", Value::Null).unwrap();
            fs::write(f.root.join("new.txt"), "x").unwrap();
            f.until(|e| matches!(e, Event::WorkspaceChanged { root, paths } if Path::new(root) == f.root && paths.iter().any(|p| p == "new.txt")));
        }

        #[test]
        fn terminals_are_independent_and_stop_ends_their_daemons() {
            let f = fixture("terminals");
            f.start(1);
            f.start(2);
            let duplicate = json!({ "id": 1, "profile": "shell", "rows": 24, "cols": 80 });
            assert!(f.client.call("start_terminal", duplicate).is_err());
            let windows = json!({ "id": 3, "profile": "powershell", "rows": 24, "cols": 80 });
            assert!(f.client.call("start_terminal", windows).is_err());
            assert!(f
                .client
                .call("open_workspace", json!({ "path": "/" }))
                .is_err());

            let first = spawn_children(&f, 1);
            let second = spawn_children(&f, 2);
            let stop = |id: u64, drain: bool| {
                let args = json!({ "id": id, "drain": drain });
                f.client.call("stop_terminal", args).unwrap()
            };
            assert_eq!(
                stop(1, false),
                json!({ "state": "stopped", "warning": null, "cleanupConfirmed": true })
            );
            assert!(!first.iter().any(|pid| alive(*pid)), "terminal 1 cleanup");
            assert!(second.iter().all(|pid| alive(*pid)), "terminal 2 untouched");

            // Its own exit is reported once; Stop for terminal 1 was not reported as an exit.
            f.write(2, "exit 7\n");
            f.until(|event| match event {
                Event::Terminal {
                    session,
                    output: Output::Closed { exit_code },
                } => {
                    assert_eq!((*session, *exit_code), (2, 7));
                    true
                }
                _ => false,
            });
            let started = Instant::now();
            stop(2, true);
            assert!(started.elapsed() < Duration::from_secs(4));
            assert!(!second.iter().any(|pid| alive(*pid)), "terminal 2 cleanup");
            f.start(1);
        }

        #[test]
        fn input_keeps_its_order_and_a_stop_sent_after_a_start_wins() {
            let f = fixture("order");
            let expected: String = (0..300).map(|i| format!("{i}\n")).collect();
            f.start(1);
            f.write(1, "cat > order.txt\n");
            for i in 0..300 {
                let args = json!({ "id": 1, "data": format!("{i}\n") });
                f.client.notify("terminal_write", args).unwrap();
                if i % 40 == 39 {
                    // Flow control for the test itself; the helper accepts 64 at a time.
                    f.write(1, "");
                }
            }
            f.write(1, "\u{4}");
            let deadline = Instant::now() + Duration::from_secs(10);
            while fs::read_to_string(f.root.join("order.txt")).unwrap_or_default() != expected {
                assert!(Instant::now() < deadline, "input was lost or reordered");
                thread::sleep(Duration::from_millis(20));
            }
            for id in 10..30 {
                let start = json!({ "id": id, "profile": "shell", "rows": 24, "cols": 80 });
                f.client.notify("start_terminal", start).unwrap();
                let stop = json!({ "id": id, "drain": false });
                f.client.call("stop_terminal", stop).unwrap();
            }
            f.client
                .call("stop_terminal", json!({ "id": 1, "drain": false }))
                .unwrap();
            // Succeeds only when no terminal is left, including any still being cancelled.
            let deadline = Instant::now() + Duration::from_secs(5);
            while let Err(e) = f.client.call("open_workspace", json!({ "path": f.root })) {
                assert!(Instant::now() < deadline, "{e}");
                thread::sleep(Duration::from_millis(20));
            }
        }

        #[test]
        fn a_terminal_that_ignores_input_can_still_be_stopped() {
            let f = fixture("blocked");
            f.start(1);
            f.write(1, "stty raw -echo; echo go; sleep 300\n");
            thread::sleep(Duration::from_millis(300));
            let data = "x".repeat(32 * 1024);
            let writers: Vec<_> = (0..MAX_PENDING)
                .map(|_| {
                    let (client, data) = (f.client.clone(), data.clone());
                    thread::spawn(move || {
                        client.call("terminal_write", json!({ "id": 1, "data": data }))
                    })
                })
                .collect();
            thread::sleep(Duration::from_millis(500));
            assert!(f
                .client
                .call("list_directory", json!({ "path": "" }))
                .unwrap_err()
                .contains("Too many"));
            f.client
                .call("stop_terminal", json!({ "id": 1, "drain": false }))
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            for writer in writers {
                while !writer.is_finished() {
                    assert!(Instant::now() < deadline, "a write is still blocked");
                    thread::sleep(Duration::from_millis(5));
                }
                let _ = writer.join().unwrap();
            }
            f.client
                .call("list_directory", json!({ "path": "" }))
                .unwrap();
        }

        #[test]
        fn closing_the_connection_ends_all_terminals_and_their_daemons() {
            let f = fixture("eof");
            f.start(1);
            f.start(2);
            let mut pids = spawn_children(&f, 1);
            pids.extend(spawn_children(&f, 2));
            // Output nobody acknowledges must not delay the end.
            f.write(1, "yes flood\n");
            let started = Instant::now();
            f.client.stop().unwrap();
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(!pids.iter().any(|pid| alive(*pid)), "all children ended");
            assert!(f.client.call("git_changes", Value::Null).is_err());
            assert!(!f
                .events
                .try_iter()
                .any(|e| matches!(e, Event::Disconnected { .. })));
        }

        #[test]
        fn a_killed_worker_is_reported_and_leaves_nothing_behind() {
            let f = fixture("crash");
            f.start(1);
            let pids = spawn_children(&f, 1);
            f.write(1, "echo $PPID > worker.pid\n");
            let worker = f.pid("worker.pid");
            // SAFETY: the worker of this test's own helper.
            unsafe { libc::kill(worker, libc::SIGKILL) };
            f.until(|e| matches!(e, Event::Disconnected { .. }));
            f.client.stop().unwrap();
            assert!(!pids.iter().any(|pid| alive(*pid)), "all children ended");
        }

        #[test]
        fn a_language_server_exchanges_messages_and_is_stopped() {
            let f = fixture("language");
            let start = json!({ "command": "/bin/sh", "args": ["-c", "(setsid sleep 300 & echo $! > \"$0\"); exec cat", f.root.join("server.pid")] });
            f.client.call("start_language", start).unwrap();
            let child = f.pid("server.pid");
            for i in 0..20 {
                let data = format!("{{\"n\":{i}}}");
                f.client
                    .notify("language_write", json!({ "data": data }))
                    .unwrap();
            }
            let mut next = 0;
            f.until(|event| {
                if let Event::Language { message } = event {
                    assert_eq!(*message, format!("{{\"n\":{next}}}"));
                    next += 1;
                }
                next == 20
            });
            f.client.call("stop_language", Value::Null).unwrap();
            assert!(!alive(child));
            assert!(f
                .client
                .call("language_write", json!({ "data": "{}" }))
                .is_err());
        }

        #[test]
        fn a_program_that_is_not_the_helper_is_refused() {
            for script in ["echo There is no such distribution", "exit 1"] {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", script]);
                assert!(Client::connect(command, |_| ()).is_err());
            }
        }

        #[test]
        fn the_login_path_ignores_other_output_and_a_stuck_shell() {
            let dir = std::env::temp_dir().join(format!("lean-shell-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let shell = |name: &str, body: &str| {
                use std::os::unix::fs::PermissionsExt;
                let file = dir.join(name);
                fs::write(&file, format!("#!/bin/sh\n{body}")).unwrap();
                fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
                file.to_str().unwrap().to_string()
            };
            let noisy = shell(
                "noisy",
                "echo welcome; sleep 300 & PATH=/custom/bin:$PATH; eval \"$4\"; echo bye",
            );
            let limit = Duration::from_secs(5);
            let path = helper::login_path(&noisy, limit).unwrap();
            assert!(path.starts_with("/custom/bin:/"), "{path}");
            let stuck = shell("stuck", "sleep 300");
            assert_eq!(helper::login_path(&stuck, Duration::from_millis(200)), None);
            assert_eq!(helper::login_path("/missing", limit), None);
            fs::remove_dir_all(&dir).unwrap();
        }

        /// Real `wsl.exe`, run by hand inside WSL:
        /// `LEAN_IDE_BRIDGE=path/to/lean-ide-bridge cargo test real_wsl -- --ignored`
        #[test]
        #[ignore = "needs WSL interop and a built helper"]
        fn real_wsl_installs_runs_and_removes_the_helper() {
            let Some(helper) = std::env::var_os("LEAN_IDE_BRIDGE") else {
                return;
            };
            let distro = std::env::var("WSL_DISTRO_NAME").unwrap();
            let helper = fs::read(helper).unwrap();
            let (send, events) = mpsc::channel();
            let client = Client::launch(&distro, &helper, move |event| {
                let _ = send.send(event);
            })
            .unwrap();
            assert!(client.hello().home.starts_with('/'));
            let root = std::env::temp_dir().join(format!("lean-real-{}", std::process::id()));
            fs::create_dir_all(&root).unwrap();
            let f = Fixture {
                client: Arc::new(client),
                events,
                root,
            };
            f.client
                .call("open_workspace", json!({ "path": f.root }))
                .unwrap();
            f.start(1);
            f.start(2);
            let mut pids = spawn_children(&f, 1);
            pids.extend(spawn_children(&f, 2));
            f.write(1, "echo $PPID > worker.pid\n");
            let worker = f.pid("worker.pid");
            let exe = fs::read_link(format!("/proc/{worker}/exe")).unwrap();
            let exe = exe.to_str().unwrap().trim_end_matches(" (deleted)");
            assert!(is_ephemeral(exe), "{exe}");
            assert!(!Path::new(exe).parent().unwrap().exists());
            if std::env::var_os("LEAN_IDE_KILL_HOST").is_some() {
                // What happens when the app and wsl.exe are killed together.
                let mut host = lock(&f.client.host).take().unwrap();
                host.child.kill().unwrap();
                host.child.wait().unwrap();
                drop(host);
                lock(&f.client.shared.outgoing).take();
            } else {
                f.client.stop().unwrap();
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            while alive(worker) || pids.iter().any(|pid| alive(*pid)) {
                assert!(Instant::now() < deadline, "processes left in WSL");
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}
