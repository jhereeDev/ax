//! Transport for an optional language server: one child process speaking LSP over stdio.
//!
//! The server is a program the user configured. It is looked up on PATH and never inside the
//! workspace, starts without a shell of ours, and is killed with its descendants on stop. This
//! module moves framed messages and does not interpret them.
use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// Largest message accepted in either direction.
pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_HEADER: usize = 8 * 1024;
const PATIENCE: Duration = Duration::from_secs(2);

/// Sent through `output` once if the server ends or breaks the protocol without `stop`.
/// It is a JSON-RPC notification so it can share the message channel.
pub const EXITED: &str = r#"{"jsonrpc":"2.0","method":"$/leanIde/exited","params":{}}"#;

/// Cloneable writer. Use it for commands so that a blocked write never holds the session's lock
/// while `stop` needs it.
#[derive(Clone)]
pub struct LanguageInput {
    pipe: Arc<Mutex<ChildStdin>>,
    closed: Arc<AtomicBool>,
}

impl LanguageInput {
    /// Send one JSON message. Blocks while the server is not reading, so call it off the UI thread.
    pub fn write(&self, json: &str) -> Result<(), String> {
        if json.len() > MAX_MESSAGE {
            return Err("This message exceeds the 4 MiB language server limit.".into());
        }
        let mut pipe = self.pipe.lock().map_err(|_| "Language input lock failed")?;
        if self.closed.load(Ordering::Acquire) {
            return Err("The language server is not running.".into());
        }
        write!(pipe, "Content-Length: {}\r\n\r\n", json.len())
            .and_then(|_| pipe.write_all(json.as_bytes()))
            .and_then(|_| pipe.flush())
            .map_err(|e| format!("Could not write to the language server: {e}"))
    }
}

pub struct LanguageSession {
    child: Child,
    input: LanguageInput,
    reader: Option<thread::JoinHandle<()>>,
    stopped: bool,
    #[cfg(windows)]
    job: Job,
}

impl LanguageSession {
    /// Start `command` for the workspace at `root`. `command` is a bare name found on PATH or an
    /// absolute path. `output` receives each message in order, then `EXITED` if the server dies.
    pub fn start(
        root: &Path,
        command: &str,
        args: &[String],
        output: impl Fn(String) + Send + 'static,
    ) -> Result<Self, String> {
        let root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        let search = trusted_path(&root, env::var_os("PATH").unwrap_or_default());
        let program = resolve(command, &root, &search)?;
        let mut builder = Command::new(&program);
        builder
            .args(args)
            .env("PATH", env::join_paths(&search).map_err(|e| e.to_string())?)
            // An npm .cmd shim looks up node; it must not find one in the current directory.
            .env("NoDefaultCurrentDirectoryInExePath", "1")
            // The server learns the workspace from the protocol. Starting elsewhere means nothing
            // in the repository is picked up just because it is the current directory.
            .current_dir(program.parent().ok_or("Invalid language server path")?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            builder.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            builder.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        }
        #[cfg(windows)]
        let job = Job::new()?;
        let mut child = builder
            .spawn()
            .map_err(|e| format!("Could not start {command}: {e}"))?;
        // Assigned immediately after creation. A child started in between would not be tracked.
        #[cfg(windows)]
        if let Err(e) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let closed = Arc::new(AtomicBool::new(false));
        let input = LanguageInput {
            pipe: Arc::new(Mutex::new(stdin.ok_or("Language input unavailable")?)),
            closed: closed.clone(),
        };
        let stdout = stdout.ok_or("Language output unavailable")?;
        let reader = thread::spawn(move || {
            let mut stdout = BufReader::new(stdout);
            while let Ok(Some(message)) = read_message(&mut stdout) {
                if closed.load(Ordering::Acquire) {
                    return;
                }
                output(message);
            }
            if !closed.swap(true, Ordering::AcqRel) {
                output(EXITED.into());
            }
        });
        Ok(Self {
            child,
            input,
            reader: Some(reader),
            stopped: false,
            #[cfg(windows)]
            job,
        })
    }

    pub fn input(&self) -> LanguageInput {
        self.input.clone()
    }

    pub fn write(&self, json: &str) -> Result<(), String> {
        self.input.write(json)
    }

    /// Kill the server and its descendants. Safe to call again.
    pub fn stop(&mut self) -> Result<(), String> {
        self.input.closed.store(true, Ordering::Release);
        if !self.stopped {
            // Killing first also releases a writer blocked on a server that stopped reading.
            #[cfg(windows)]
            self.job.terminate()?;
            #[cfg(unix)]
            // SAFETY: the child is not reaped yet, so its process group ID cannot be reused.
            unsafe {
                libc::kill(-(self.child.id() as i32), libc::SIGKILL);
            }
            let deadline = Instant::now() + PATIENCE;
            while self.child.try_wait().map_err(|e| e.to_string())?.is_none() {
                if Instant::now() > deadline {
                    return Err("The language server did not exit after Stop.".into());
                }
                thread::sleep(Duration::from_millis(5));
            }
            self.stopped = true;
        }
        if let Some(reader) = &self.reader {
            let deadline = Instant::now() + PATIENCE;
            while !reader.is_finished() {
                if Instant::now() > deadline {
                    return Err("The language server output did not close after Stop.".into());
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        match self.reader.take().map(|reader| reader.join()) {
            Some(Err(_)) => Err("The language output reader failed.".into()),
            _ => Ok(()),
        }
    }
}

impl Drop for LanguageSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Read one framed message. `None` means the stream ended between messages.
fn read_message(input: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut length = None;
    let mut remaining = MAX_HEADER;
    loop {
        let mut line = Vec::new();
        let read = input
            .by_ref()
            .take(remaining as u64)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if read == 0 && remaining == MAX_HEADER {
            return Ok(None);
        }
        remaining -= read;
        let line = line
            .strip_suffix(b"\r\n")
            .ok_or("Malformed or oversized language server header")?;
        if line.is_empty() {
            break;
        }
        let line = std::str::from_utf8(line).map_err(|e| e.to_string())?;
        let (name, value) = line.split_once(':').ok_or("Malformed header")?;
        if name.trim().eq_ignore_ascii_case("content-length") {
            let value: usize = value.trim().parse().map_err(|_| "Invalid length")?;
            if value > MAX_MESSAGE || length.replace(value).is_some() {
                return Err("Oversized or repeated message length".into());
            }
        }
    }
    let mut body = vec![0; length.ok_or("Missing message length")?];
    input.read_exact(&mut body).map_err(|e| e.to_string())?;
    String::from_utf8(body).map(Some).map_err(|e| e.to_string())
}

/// PATH without relative entries or anything that leads into the workspace.
fn trusted_path(root: &Path, path: OsString) -> Vec<PathBuf> {
    env::split_paths(&path)
        .filter(|dir| dir.is_absolute() && outside(dir, root))
        .collect()
}

/// `root` must be canonical. Paths that do not resolve are not trusted.
fn outside(path: &Path, root: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|real| !real.starts_with(root))
}

fn resolve(command: &str, root: &Path, search: &[PathBuf]) -> Result<PathBuf, String> {
    let given = Path::new(command);
    if given.is_absolute() {
        if !runnable(given) {
            return Err(format!("{command} is not an executable file."));
        }
        if !outside(given, root) {
            return Err("The language server must not come from the open workspace.".into());
        }
        return Ok(given.into());
    }
    if command.is_empty() || command.contains(['/', '\\', ':', '\0']) {
        return Err("Use a language server name from PATH, or an absolute path.".into());
    }
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd"]
    } else {
        &[""]
    };
    search
        .iter()
        .flat_map(|dir| {
            names
                .iter()
                .map(move |suffix| dir.join(format!("{command}{suffix}")))
        })
        .find(|file| runnable(file) && outside(file, root))
        .ok_or_else(|| {
            format!("{command} was not found on PATH. Install it, then restart TX.")
        })
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        // Other extensions would need a file association or a shell to run.
        path.is_file()
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("cmd"))
    }
}

/// Kills every process assigned to it when terminated or closed.
#[cfg(windows)]
struct Job(windows_sys::Win32::Foundation::HANDLE);
// SAFETY: a job handle may be used from any thread.
#[cfg(windows)]
unsafe impl Send for Job {}
#[cfg(windows)]
impl Job {
    fn new() -> Result<Self, String> {
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: plain Win32 calls with a correctly sized, initialized structure.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let job = Self(handle);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                std::mem::size_of_val(&limits) as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            Ok(job)
        }
    }
    fn assign(&self, child: &Child) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: both handles are open for the duration of the call.
        if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) } == 0 {
            let error = std::io::Error::last_os_error();
            return Err(format!("Cannot supervise the language server: {error}"));
        }
        Ok(())
    }
    fn terminate(&self) -> Result<(), String> {
        // SAFETY: the job handle stays open until drop.
        if unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}
#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the handle.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver};

    const WAIT: Duration = Duration::from_secs(20);

    struct Fixture(PathBuf);
    impl Fixture {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = env::temp_dir().join(format!(
                "lean-language-{name}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn real(&self) -> PathBuf {
            std::fs::canonicalize(&self.0).unwrap()
        }
        /// Create an executable the platform's lookup accepts, returning its path.
        fn program(&self, name: &str) -> PathBuf {
            let path = self.0.join(if cfg!(windows) {
                format!("{name}.cmd")
            } else {
                name.into()
            });
            std::fs::write(&path, "").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Run a script in the platform's own shell; these stand in for a language server.
    fn script(root: &Path, unix: &str, windows: &str) -> (LanguageSession, Receiver<String>) {
        let (tx, rx) = channel();
        let output = move |message| {
            let _ = tx.send(message);
        };
        let (command, args) = if cfg!(windows) {
            ("powershell", ["-NoProfile", "-Command", windows].to_vec())
        } else {
            ("sh", ["-c", unix].to_vec())
        };
        let args: Vec<String> = args.into_iter().map(String::from).collect();
        let session = LanguageSession::start(root, command, &args, output).unwrap();
        (session, rx)
    }
    const ECHO: &str =
        "[Console]::OpenStandardInput().CopyTo([Console]::OpenStandardOutput(), 1024)";

    fn parse(bytes: &[u8]) -> Result<Option<String>, String> {
        read_message(&mut BufReader::with_capacity(3, bytes))
    }

    #[test]
    fn framing_handles_split_reads_extra_headers_and_unicode() {
        let bytes = "Content-Type: x\r\ncontent-length: 6\r\n\r\n世界Content-Length: 2\r\n\r\n{}";
        let mut input = BufReader::with_capacity(3, bytes.as_bytes());
        assert_eq!(read_message(&mut input).unwrap().unwrap(), "世界");
        assert_eq!(read_message(&mut input).unwrap().unwrap(), "{}");
        assert_eq!(read_message(&mut input).unwrap(), None);
    }

    #[test]
    fn framing_rejects_malformed_and_oversized_input() {
        for bytes in [
            "\r\n",
            "Content-Length: 2\n\n{}",
            "Content-Length: -1\r\n\r\n",
            "Content-Length: 1\r\nContent-Length: 1\r\n\r\nx",
            "Content-Length: 5\r\n\r\n{}",
            "Content-Length: 2\r\n",
            "error TS5023: Unknown compiler option\r\n",
        ] {
            assert!(parse(bytes.as_bytes()).is_err(), "accepted {bytes:?}");
        }
        let oversized = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE + 1);
        assert!(parse(oversized.as_bytes()).is_err());
        assert!(parse(&vec![b'a'; MAX_HEADER * 2]).is_err());
        assert!(parse(b"Content-Length: 1\r\n\r\n\xff").is_err());
    }

    #[test]
    fn lookup_ignores_the_workspace_and_relative_entries() {
        let (repo, tools) = (Fixture::new("repo"), Fixture::new("tools"));
        let planted = repo.program("server");
        let root = repo.real();
        let path = env::join_paths([&repo.0, Path::new("."), Path::new("")]).unwrap();
        assert!(trusted_path(&root, path).is_empty());
        assert!(resolve("server", &root, &[]).is_err());
        assert!(resolve(planted.to_str().unwrap(), &root, &[]).is_err());

        let installed = tools.program("server");
        let path = env::join_paths([&repo.0, &tools.0]).unwrap();
        let search = trusted_path(&root, path);
        assert_eq!(resolve("server", &root, &search).unwrap(), installed);
        assert_eq!(
            resolve(installed.to_str().unwrap(), &root, &[]).unwrap(),
            installed
        );
        for command in [
            "",
            "./server",
            "../tools/server",
            r"tools\server",
            "C:server",
        ] {
            assert!(
                resolve(command, &root, &search).is_err(),
                "accepted {command:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn lookup_refuses_links_into_the_workspace_and_plain_files() {
        let (repo, tools) = (Fixture::new("repo"), Fixture::new("tools"));
        std::os::unix::fs::symlink(repo.program("server"), tools.0.join("server")).unwrap();
        std::fs::write(tools.0.join("notes"), "").unwrap();
        let search = [tools.0.clone()];
        assert!(resolve("server", &repo.real(), &search).is_err());
        assert!(resolve("notes", &repo.real(), &search).is_err());
    }

    #[test]
    fn messages_round_trip_in_order_and_stop_is_quiet() {
        let root = Fixture::new("echo");
        let (mut session, rx) = script(&root.0, "exec cat", ECHO);
        let large = format!("\"{}\"", "世".repeat(200_000));
        for message in ["{\"id\":1}", large.as_str(), "{\"id\":2}"] {
            session.write(message).unwrap();
            assert_eq!(rx.recv_timeout(WAIT).unwrap(), message);
        }
        assert!(session.write(&"x".repeat(MAX_MESSAGE + 1)).is_err());
        session.stop().unwrap();
        session.stop().unwrap();
        assert!(session.write("{}").is_err());
        assert!(rx.recv().is_err(), "a requested stop is not an exit");
    }

    #[test]
    fn exit_and_protocol_errors_are_reported_once() {
        let root = Fixture::new("exit");
        for (unix, windows) in [
            ("exit 3", "exit 3"),
            ("echo not a header; sleep 60", "'not a header'; sleep 60"),
        ] {
            let (mut session, rx) = script(&root.0, unix, windows);
            assert_eq!(rx.recv_timeout(WAIT).unwrap(), EXITED);
            assert!(session.write("{}").is_err());
            session.stop().unwrap();
            assert!(rx.recv().is_err());
        }
    }

    #[test]
    fn stop_releases_a_writer_blocked_on_a_server_that_does_not_read() {
        let root = Fixture::new("blocked");
        let (mut session, _rx) = script(&root.0, "sleep 60", "sleep 60");
        let input = session.input();
        let (tx, rx) = channel();
        let writer = thread::spawn(move || tx.send(input.write(&"x".repeat(MAX_MESSAGE))));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        session.stop().unwrap();
        assert!(rx.recv_timeout(WAIT).unwrap().is_err());
        writer.join().unwrap().unwrap();
    }

    #[test]
    fn stop_removes_descendants() {
        let root = Fixture::new("tree");
        // The child reports its own ID in a frame, then outlives its parent unless killed.
        let (mut session, rx) = script(
            &root.0,
            "sleep 60 & printf 'Content-Length: %s\\r\\n\\r\\n%s' ${#!} $!; wait",
            "$p = Start-Process ping -ArgumentList '-n 60 127.0.0.1' -NoNewWindow -PassThru \
             -RedirectStandardOutput ([IO.Path]::GetTempFileName()); $id = [string]$p.Id; \
             [Console]::Out.Write(\"Content-Length: $($id.Length)`r`n`r`n$id\"); sleep 60",
        );
        let id: u32 = rx.recv_timeout(WAIT).unwrap().parse().unwrap();
        assert!(alive(id));
        session.stop().unwrap();
        let deadline = Instant::now() + WAIT;
        while alive(id) {
            assert!(Instant::now() < deadline, "descendant {id} survived");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn alive(id: u32) -> bool {
        // A killed orphan can remain as a zombie until init reaps it.
        std::fs::read_to_string(format!("/proc/{id}/stat"))
            .is_ok_and(|s| !s.rsplit(')').next().unwrap_or("").starts_with(" Z"))
    }
    #[cfg(windows)]
    fn alive(id: u32) -> bool {
        let filter = format!("PID eq {id}");
        let output = Command::new("tasklist")
            .args(["/NH", "/FO", "CSV", "/FI", &filter])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains(&format!("\"{id}\""))
    }
}
