use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant},
};

const WINDOW: usize = 64 * 1024;
/// Terminals that may be starting or running at once.
pub const MAX_SESSIONS: usize = 8;
/// The only launchable profiles. Anything else is refused, whatever the settings say.
pub const PROFILES: [&str; 4] = ["powershell", "cmd", "claude", "codex"];
const MAX_ARGS: usize = 32;
const MAX_ARGS_BYTES: usize = 4096;
pub enum Output {
    Data(Vec<u8>),
    Closed { exit_code: u32 },
    Error(String),
}

#[derive(Default)]
struct FlowState {
    pending: usize,
    closed: bool,
    timed_out: bool,
}
#[derive(Default)]
struct Flow {
    state: Mutex<FlowState>,
    ready: Condvar,
}
impl Flow {
    fn reserve(&self, bytes: usize) -> bool {
        let mut state = self.state.lock().unwrap();
        while !state.closed && state.pending + bytes > WINDOW {
            state = self.ready.wait(state).unwrap();
        }
        if state.closed {
            return false;
        }
        state.pending += bytes;
        true
    }
    fn ack(&self, bytes: usize) {
        let mut s = self.state.lock().unwrap();
        s.pending = s.pending.saturating_sub(bytes);
        self.ready.notify_all();
    }
    fn close(&self) {
        self.state.lock().unwrap().closed = true;
        self.ready.notify_all();
    }
    fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }
}

#[derive(Clone)]
pub struct InputPort {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    flow: Arc<Flow>,
}
impl InputPort {
    pub fn cancel(&self) {
        self.flow.close();
    }
    pub fn write(&self, data: &str) -> Result<(), String> {
        if data.len() > 64 * 1024 {
            return Err("Input chunk exceeds 64 KiB.".into());
        }
        if self.flow.closed() {
            return Err("Session is closing.".into());
        }
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| "Terminal input lock failed")?;
        writer
            .write_all(data.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string())
    }
    pub fn ack(&self, bytes: usize) {
        self.flow.ack(bytes);
    }
}

type SharedChild = Arc<Mutex<Box<dyn Child + Send + Sync>>>;
pub struct Session {
    pub id: u64,
    master: Option<Box<dyn MasterPty + Send>>,
    child: SharedChild,
    input: InputPort,
    reader: Option<thread::JoinHandle<()>>,
    monitor: Option<thread::JoinHandle<()>>,
    #[cfg(windows)]
    job: WindowsJob,
    #[cfg(unix)]
    group: Option<i32>,
}

impl Session {
    pub fn start(
        id: u64,
        profile: &str,
        cwd: &Path,
        rows: u16,
        cols: u16,
        registered: impl FnOnce(InputPort),
        output: impl Fn(Output) -> bool + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::start_with_args(id, profile, &[], cwd, rows, cols, registered, output)
    }

    /// `args` reach the profile's program as separate arguments; no shell interprets them.
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_args(
        id: u64,
        profile: &str,
        args: &[String],
        cwd: &Path,
        rows: u16,
        cols: u16,
        registered: impl FnOnce(InputPort),
        output: impl Fn(Output) -> bool + Send + Sync + 'static,
    ) -> Result<Self, String> {
        Self::start_with_environment(id, profile, args, cwd, rows, cols, None, registered, output)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_with_environment(
        id:u64, profile:&str, args:&[String], cwd:&Path, rows:u16, cols:u16,
        environment:Option<&std::collections::BTreeMap<String,String>>,
        registered:impl FnOnce(InputPort), output:impl Fn(Output)->bool+Send+Sync+'static,
    )->Result<Self,String>{
        validate_args(args)?;
        if !cwd.is_dir() {
            return Err(
                "The workspace no longer exists; refusing to start in another directory.".into(),
            );
        }
        #[cfg(windows)]
        if dunce::simplified(cwd).to_string_lossy().starts_with("\\\\") {
            return Err("Cannot start cmd in a UNC, WSL or verbatim-only path. Choose a local Windows drive path.".into());
        }
        let resolved=environment.and_then(|e|e.get("AX_RESOLVED_CLI")).map(PathBuf::from);
        if let Some(path)=&resolved {
            if !matches!(profile,"claude"|"codex")||!path.is_absolute(){return Err("Invalid named-account executable.".into());}
            let canonical=std::fs::canonicalize(path).map_err(|_|"Account executable is unavailable.")?;
            let root=std::fs::canonicalize(cwd).map_err(|_|"Workspace is unavailable.")?;
            if canonical.starts_with(root){return Err("Account executable cannot come from the project.".into());}
        }
        #[cfg(windows)]
        let line = if let Some(path)=&resolved {
            let path=dunce::simplified(path).to_string_lossy();
            if path.contains(['%','!','^','&','|','<','>','"','\r','\n']){return Err("Unsupported character in account executable path.".into());}
            Some(host_command(&format!("\"{path}\""),args)?)
        }else{launch_line(profile, args)?};
        #[cfg(windows)]
        let mut command = profile_command(profile, args)?;
        #[cfg(not(windows))]
        let mut command=if let Some(path)=&resolved{let mut c=CommandBuilder::new(path);c.args(args);c}else{profile_command(profile,args)?};
        if let Some(environment)=environment {
            command.env_clear();
            for (name,value) in environment { if name!="AX_RESOLVED_CLI" {command.env(name,value);} }
        }
        command.cwd(dunce::simplified(cwd));
        command.env("TERM", "xterm-256color");
        // xterm.js renders 24-bit colour; without this CLIs reduce their palette.
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "TX");
        #[cfg(windows)]
        if let Some(line) = &line {
            command.env(LAUNCH_VARIABLE, line);
        }
        // cmd must not search a repository for an executable before searching PATH.
        command.env("NoDefaultCurrentDirectoryInExePath", "1");
        #[cfg(windows)]
        restrict_dll_search()?;
        let pair = native_pty_system()
            .openpty(size(rows, cols)?)
            .map_err(|e| e.to_string())?;
        let reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let input = InputPort {
            writer: Arc::new(Mutex::new(
                pair.master.take_writer().map_err(|e| e.to_string())?,
            )),
            flow: Arc::new(Flow::default()),
        };
        // Register input/ack BEFORE reading/spawning: ConPTY may need a cursor-position reply during startup.
        registered(input.clone());
        let output = Arc::new(output);
        let read_flow = input.flow.clone();
        let read_output = output.clone();
        let reader_thread = thread::spawn(move || drain_output(reader, read_flow, read_output));
        if input.flow.closed() {
            drop(pair.slave);
            drop(pair.master);
            let _ = join_bounded(reader_thread);
            return Err("Startup cancelled.".into());
        }
        let child = match pair.slave.spawn_command(command) {
            Ok(child) => child,
            Err(e) => {
                input.flow.close();
                drop(pair.slave);
                drop(pair.master);
                let _ = join_bounded(reader_thread);
                return Err(format!("Could not start terminal host: {e}"));
            }
        };
        drop(pair.slave);
        #[cfg(windows)]
        let job = match child
            .process_id()
            .ok_or("No process ID".into())
            .and_then(WindowsJob::attach)
        {
            Ok(job) => job,
            Err(e) => {
                input.flow.close();
                let mut child = child;
                let _ = child.kill();
                drop(pair.master);
                let _ = join_bounded(reader_thread);
                return Err(e);
            }
        };
        #[cfg(unix)]
        let group = child.process_id().map(|id| id as i32);
        let child = Arc::new(Mutex::new(child));
        let watch_child = child.clone();
        let watch_flow = input.flow.clone();
        let watch_output = output.clone();
        let monitor = thread::spawn(move || {
            while !watch_flow.closed() {
                match watch_child.lock().unwrap().try_wait() {
                    Ok(Some(status)) => {
                        watch_output(Output::Closed {
                            exit_code: status.exit_code(),
                        });
                        return;
                    }
                    Ok(None) => thread::sleep(Duration::from_millis(100)),
                    Err(e) => {
                        watch_output(Output::Error(e.to_string()));
                        return;
                    }
                }
            }
        });
        let session = Self {
            id,
            master: Some(pair.master),
            child,
            input,
            reader: Some(reader_thread),
            monitor: Some(monitor),
            #[cfg(windows)]
            job,
            #[cfg(unix)]
            group,
        };
        #[cfg(windows)]
        {
            // /D disables cmd AutoRun. Only launch the selected workload AFTER job assignment.
            if line.is_some() {
                session.input.write(HOST_LINE)?;
            }
        }
        Ok(session)
    }
    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
        self.master
            .as_ref()
            .ok_or("Session is closing")?
            .resize(size(rows, cols)?)
            .map_err(|e| e.to_string())
    }
    pub fn stop(&mut self) -> Result<(), String> {
        self.stop_with_drain(false).map(|_| ())
    }
    pub fn stop_with_drain(&mut self, drain: bool) -> Result<Option<String>, String> {
        // Natural exit preserves final output while the UI continues acknowledging. A stalled UI
        // gets a bounded grace period, then the reader switches to discard so ConPTY can close.
        let grace = if drain {
            let flow = self.input.flow.clone();
            Some(thread::spawn(move || {
                let state = flow.state.lock().unwrap();
                let (mut state, timeout) = flow
                    .ready
                    .wait_timeout_while(state, Duration::from_secs(2), |s| !s.closed)
                    .unwrap();
                if timeout.timed_out() {
                    state.timed_out = true;
                    state.closed = true;
                    flow.ready.notify_all();
                }
            }))
        } else {
            self.input.flow.close();
            None
        };
        let mut errors = Vec::new();
        #[cfg(windows)]
        if let Err(e) = self.job.terminate() {
            errors.push(e);
        }
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        {
            let mut child = self.child.lock().map_err(|_| "Child lock failed")?;
            if child.try_wait().map_err(|e| e.to_string())?.is_none() {
                if let Err(e) = child.kill() {
                    errors.push(e.to_string());
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if self
                .child
                .lock()
                .unwrap()
                .try_wait()
                .map_err(|e| e.to_string())?
                .is_some()
            {
                break;
            }
            if Instant::now() > deadline {
                return Err(
                    "Process has not exited after Stop; retry and inspect its process tree.".into(),
                );
            }
            thread::sleep(Duration::from_millis(10));
        }
        // ClosePseudoConsole can block while flushing output. The reader is still draining on its own thread.
        drop(self.master.take());
        if let Some(reader) = self.reader.take() {
            if let Err(e) = join_bounded(reader) {
                errors.push(e);
            }
        }
        let mut warning = None;
        if drain {
            let state = self.input.flow.state.lock().unwrap();
            let (state, _) = self
                .input
                .flow
                .ready
                .wait_timeout_while(state, Duration::from_secs(2), |s| {
                    s.pending > 0 && !s.closed
                })
                .unwrap();
            if state.pending > 0 || state.timed_out {
                warning = Some("Output drain timed out; final output may be incomplete.".into());
            }
        }
        self.input.flow.close();
        if let Some(grace) = grace {
            let _ = grace.join();
        }
        if let Some(monitor) = self.monitor.take() {
            if let Err(e) = join_bounded(monitor) {
                errors.push(e);
            }
        }
        if errors.is_empty() {
            Ok(warning)
        } else {
            Err(errors.join("; "))
        }
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // One panicked session must not make the others impossible to stop.
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

enum SlotState {
    Starting,
    Running(Session),
    Stopped,
}
struct Slot {
    cancelled: AtomicBool,
    /// Usable from before the process is spawned until the slot is removed.
    input: Mutex<Option<InputPort>>,
    /// Held during this session's resize and stop, never by input, acks or other sessions.
    state: Mutex<SlotState>,
}
impl Slot {
    fn close_input(&self) {
        if let Some(port) = lock(&self.input).as_ref() {
            port.cancel();
        }
    }
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.close_input();
    }
    fn register(&self, port: InputPort) {
        let mut input = lock(&self.input);
        // Checked under the lock so a concurrent cancel sees the port or is seen here.
        if self.cancelled.load(Ordering::Acquire) {
            port.cancel();
        }
        *input = Some(port);
    }
}

#[derive(Debug, PartialEq)]
pub enum Stopped {
    /// The start call is still running; it will stop anything it created and return an error.
    Cancelling,
    Done {
        warning: Option<String>,
    },
}

/// All terminals by id. The registry lock only guards the map; no process work happens under it.
#[derive(Default)]
pub struct Sessions {
    slots: Mutex<HashMap<u64, Arc<Slot>>>,
}
impl Sessions {
    /// Blocks until the terminal host has started. `cwd` runs once the slot is reserved, so a
    /// workspace read there cannot be replaced through `if_idle` while the session exists.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        id: u64,
        profile: &str,
        args: &[String],
        rows: u16,
        cols: u16,
        cwd: impl FnOnce() -> Result<PathBuf, String>,
        output: impl Fn(Output) -> bool + Send + Sync + 'static,
    ) -> Result<(), String> {
        self.start_with_environment(id,profile,args,rows,cols,None,cwd,output)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn start_with_environment(
        &self,id:u64,profile:&str,args:&[String],rows:u16,cols:u16,
        environment:Option<&std::collections::BTreeMap<String,String>>,
        cwd:impl FnOnce()->Result<PathBuf,String>,output:impl Fn(Output)->bool+Send+Sync+'static,
    )->Result<(),String>{
        let slot = Arc::new(Slot {
            cancelled: AtomicBool::new(false),
            input: Mutex::new(None),
            state: Mutex::new(SlotState::Starting),
        });
        {
            let mut slots = lock(&self.slots);
            if slots.contains_key(&id) {
                return Err("This terminal is already running or starting.".into());
            }
            if slots.len() >= MAX_SESSIONS {
                return Err(format!(
                    "At most {MAX_SESSIONS} terminals can run at once. Stop one first."
                ));
            }
            slots.insert(id, slot.clone());
        }
        let mut reservation = Reservation {
            sessions: self,
            id,
            slot: &slot,
            keep: false,
        };
        let cwd = cwd()?;
        let session = Session::start_with_environment(
            id,
            profile,
            args,
            &cwd,
            rows,
            cols,
            environment,
            |port| slot.register(port),
            output,
        );
        let mut state = lock(&slot.state);
        if slot.cancelled.load(Ordering::Acquire) {
            drop(state);
            // Stop the process before the reservation is released.
            drop(session);
            return Err("Startup cancelled; any created terminal has been stopped.".into());
        }
        *state = SlotState::Running(session?);
        reservation.keep = true;
        Ok(())
    }

    pub fn write(&self, id: u64, data: &str) -> Result<(), String> {
        self.input(id)?.write(data)
    }
    pub fn ack(&self, id: u64, bytes: usize) -> Result<(), String> {
        self.input(id)?.ack(bytes);
        Ok(())
    }
    pub fn resize(&self, id: u64, rows: u16, cols: u16) -> Result<(), String> {
        let slot = self.slot(id).ok_or(GONE)?;
        let state = lock(&slot.state);
        match &*state {
            SlotState::Running(session) => session.resize(rows, cols),
            _ => Err(GONE.into()),
        }
    }

    /// Stopping an unknown or already stopped id succeeds. After an error the session stays
    /// registered, so Stop can be retried.
    pub fn stop(&self, id: u64, drain: bool) -> Result<Stopped, String> {
        let Some(slot) = self.slot(id) else {
            return Ok(Stopped::Done { warning: None });
        };
        if !drain {
            // Release a reader waiting for acks before waiting for a resize or draining stop.
            slot.close_input();
        }
        let mut state = lock(&slot.state);
        let warning = match &mut *state {
            SlotState::Starting => {
                slot.cancel();
                return Ok(Stopped::Cancelling);
            }
            SlotState::Running(session) => session.stop_with_drain(drain)?,
            SlotState::Stopped => None,
        };
        *state = SlotState::Stopped;
        drop(state);
        self.remove(id, &slot);
        Ok(Stopped::Done { warning })
    }

    /// Run a short action only while nothing is starting or running, and keep it that way meanwhile.
    pub fn if_idle<T>(&self, action: impl FnOnce() -> T) -> Result<T, String> {
        let slots = lock(&self.slots);
        if !slots.is_empty() {
            return Err("Stop all terminals before switching workspaces.".into());
        }
        Ok(action())
    }

    /// Forget and cancel every session without waiting, so terminals started afterwards are not
    /// affected. Call `Detached::stop` on a worker thread to finish the cleanup.
    pub fn detach_all(&self) -> Detached {
        let slots: Vec<_> = lock(&self.slots).drain().map(|(_, slot)| slot).collect();
        for slot in &slots {
            slot.cancel();
        }
        Detached(slots)
    }

    fn slot(&self, id: u64) -> Option<Arc<Slot>> {
        lock(&self.slots).get(&id).cloned()
    }
    fn input(&self, id: u64) -> Result<InputPort, String> {
        let slot = self.slot(id).ok_or(GONE)?;
        let port = lock(&slot.input).clone();
        port.ok_or(GONE.into())
    }
    fn remove(&self, id: u64, slot: &Arc<Slot>) {
        let mut slots = lock(&self.slots);
        // The id may already belong to a newer session.
        if slots.get(&id).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            slots.remove(&id);
        }
    }
}
const GONE: &str = "Session is no longer running";

/// Frees the id again on every failed start, including a panic.
struct Reservation<'a> {
    sessions: &'a Sessions,
    id: u64,
    slot: &'a Arc<Slot>,
    keep: bool,
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.sessions.remove(self.id, self.slot);
        }
    }
}

pub struct Detached(Vec<Arc<Slot>>);
impl Detached {
    /// Stop everything in parallel, so the total wait is that of the slowest session. A session
    /// that is still starting is stopped by its own start call.
    pub fn stop(self) {
        let workers: Vec<_> = self
            .0
            .into_iter()
            .map(|slot| {
                thread::spawn(move || {
                    let mut state = lock(&slot.state);
                    if matches!(*state, SlotState::Running(_)) {
                        // Dropping a session stops it.
                        *state = SlotState::Stopped;
                    }
                })
            })
            .collect();
        for worker in workers {
            let _ = worker.join();
        }
    }
}

fn join_bounded(worker: thread::JoinHandle<()>) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !worker.is_finished() {
        if Instant::now() > deadline {
            return Err("A terminal worker did not exit within two seconds.".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
    worker.join().map_err(|_| "Terminal worker panicked".into())
}
fn size(rows: u16, cols: u16) -> Result<PtySize, String> {
    if !(1..=500).contains(&rows) || !(1..=1000).contains(&cols) {
        return Err("Invalid terminal dimensions.".into());
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}
/// Limits shared by saved settings and launches. The rules are the same on every platform.
///
/// `%` and `"` are refused because cmd has no escape for them that survives both its own command
/// line and the second parse inside npm's `.cmd` launchers. Control characters would be typed.
pub fn validate_args(args: &[String]) -> Result<(), String> {
    if args.len() > MAX_ARGS || args.iter().map(String::len).sum::<usize>() > MAX_ARGS_BYTES {
        return Err(format!(
            "Profile arguments are limited to {MAX_ARGS} items and {MAX_ARGS_BYTES} bytes."
        ));
    }
    if args.iter().any(|a| a.chars().any(char::is_control)) {
        return Err("Profile arguments cannot contain control characters.".into());
    }
    if args.iter().any(|a| a.contains(['%', '"'])) {
        return Err(
            "Profile arguments cannot contain % or double quotes; use a file for such values."
                .into(),
        );
    }
    Ok(())
}

/// Quote validated arguments so cmd treats them as literal text, including when a batch launcher
/// expands them again with `%*`. Backslashes before the closing quote are doubled for the program.
#[cfg(any(windows, test))]
fn quote_args(args: &[String]) -> Result<String, String> {
    validate_args(args)?;
    let mut line = String::new();
    for arg in args {
        line.push(' ');
        let plain = |c: char| c.is_ascii_alphanumeric() || r"-_./\:=".contains(c);
        if !arg.is_empty() && arg.chars().all(plain) {
            line.push_str(arg);
        } else {
            let trailing = arg.len() - arg.trim_end_matches('\\').len();
            line.push('"');
            line.push_str(arg);
            line.push_str(&"\\".repeat(trailing));
            line.push('"');
        }
    }
    Ok(line)
}

/// Carries the launch command, so that a long one is not typed and shown in the terminal.
#[cfg(any(windows, test))]
const LAUNCH_VARIABLE: &str = "AX_LAUNCH";
/// What is typed instead. cmd expands the variable before it parses the line, so the command is
/// parsed exactly as if it had been typed, and the program does not inherit the variable.
#[cfg(any(windows, test))]
const HOST_LINE: &str = "cls&set \"AX_LAUNCH=\"&%AX_LAUNCH%\r";

/// `program` is already quoted where needed.
#[cfg(any(windows, test))]
fn host_command(program: &str, args: &[String]) -> Result<String, String> {
    let line = format!("{program}{} & exit", quote_args(args)?);
    // cmd truncates longer input, which could cut a quoted argument open.
    if line.encode_utf16().count() + HOST_LINE.len() > 8000 {
        return Err("Profile arguments are too long for one command line.".into());
    }
    Ok(line)
}

/// The command run by the supervised cmd host. None leaves the host itself as the terminal.
#[cfg(any(windows, test))]
pub(crate) fn launch_line(profile: &str, args: &[String]) -> Result<Option<String>, String> {
    let program = match profile {
        "powershell" => "powershell.exe -NoLogo -NoProfile",
        "claude" => "claude",
        "codex" => "codex",
        "cmd" if args.is_empty() => return Ok(None),
        // cmd's own /C and /K arguments are commands by definition; the host still sees plain text.
        "cmd" => "cmd.exe /D /Q",
        _ => return Err("Unsupported profile.".into()),
    };
    host_command(program, args).map(Some)
}

fn profile_command(profile: &str, args: &[String]) -> Result<CommandBuilder, String> {
    #[cfg(windows)]
    {
        if !PROFILES.contains(&profile) {
            return Err("Unsupported profile; WSL supervision is not implemented yet.".into());
        }
        let system_root = std::env::var_os("SystemRoot").ok_or("SystemRoot is not configured")?;
        let mut cmd = CommandBuilder::new(
            std::path::PathBuf::from(system_root)
                .join("System32")
                .join("cmd.exe"),
        );
        cmd.args(["/D", "/Q"]);
        if !args.is_empty() {
            // A registry default could otherwise make ! expand variables inside quoted arguments.
            cmd.arg("/V:OFF");
        }
        Ok(cmd)
    }
    #[cfg(not(windows))]
    {
        let mut cmd = match profile {
            "shell" => {
                let mut cmd = CommandBuilder::new("/bin/sh");
                cmd.arg("-i");
                cmd
            }
            "claude" | "codex" => CommandBuilder::new(profile),
            _ => return Err("Windows profiles require the Windows build.".into()),
        };
        cmd.args(args);
        Ok(cmd)
    }
}
fn drain_output(
    mut reader: Box<dyn Read + Send>,
    flow: Arc<Flow>,
    output: Arc<impl Fn(Output) -> bool>,
) {
    let mut buffer = [0_u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if !flow.reserve(n) {
                    continue;
                } // Keep draining on close: essential for ConPTY shutdown.
                if !output(Output::Data(buffer[..n].to_vec())) {
                    flow.close();
                }
            }
            Err(e) => {
                if !flow.closed() {
                    output(Output::Error(e.to_string()));
                }
                break;
            }
        }
    }
}

#[cfg(windows)]
fn restrict_dll_search() -> Result<(), String> {
    use windows_sys::Win32::System::LibraryLoader::{
        SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    if unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_APPLICATION_DIR)
    } == 0
    {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}
#[cfg(windows)]
pub(crate) struct WindowsJob(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
unsafe impl Send for WindowsJob {}
#[cfg(windows)]
impl WindowsJob {
    /// Supervise a process: its later descendants join the job and die with it.
    pub(crate) fn attach(pid: u32) -> Result<Self, String> {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::{JobObjects::*, Threading::*},
        };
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
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if process.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let assigned = AssignProcessToJobObject(handle, process);
            let err = std::io::Error::last_os_error();
            CloseHandle(process);
            if assigned == 0 {
                return Err(format!("Cannot supervise this terminal process: {err}"));
            }
            Ok(job)
        }
    }
    pub(crate) fn terminate(&self) -> Result<(), String> {
        if unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}
#[cfg(windows)]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_flow_unblocks_on_ack_and_close() {
        let flow = Arc::new(Flow::default());
        assert!(flow.reserve(WINDOW));
        let (tx, rx) = std::sync::mpsc::channel();
        let other = flow.clone();
        let worker = thread::spawn(move || {
            tx.send(other.reserve(1)).unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        flow.ack(1);
        assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap());
        worker.join().unwrap();
        flow.close();
        assert!(!flow.reserve(1));
    }
    #[cfg(unix)]
    #[test]
    fn real_pty_accepts_input_resizes_and_stops() {
        let (tx, rx) = std::sync::mpsc::channel();
        let port = Arc::new(Mutex::new(None));
        let saved = port.clone();
        let mut session = Session::start(
            1,
            "shell",
            &std::env::temp_dir(),
            24,
            80,
            move |p| *saved.lock().unwrap() = Some(p),
            move |event| tx.send(event).is_ok(),
        )
        .unwrap();
        session.resize(30, 100).unwrap();
        let input = port.lock().unwrap().clone().unwrap();
        input.write("printf 'lean-%s-ready\\n' terminal\n").unwrap();
        let mut text = String::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(Output::Data(bytes)) = rx.recv_timeout(Duration::from_millis(200)) {
                input.ack(bytes.len());
                text.push_str(&String::from_utf8_lossy(&bytes));
                if text.contains("lean-terminal-ready") {
                    break;
                }
            }
        }
        assert!(text.contains("lean-terminal-ready"), "{text}");
        session.stop().unwrap();
        assert!(session.child.lock().unwrap().try_wait().unwrap().is_some());
    }
    #[cfg(unix)]
    #[test]
    fn natural_exit_is_reported_and_flood_can_stop_without_ack() {
        let (tx, rx) = std::sync::mpsc::channel();
        let port = Arc::new(Mutex::new(None));
        let saved = port.clone();
        let mut session = Session::start(
            2,
            "shell",
            &std::env::temp_dir(),
            24,
            80,
            move |p| *saved.lock().unwrap() = Some(p),
            move |e| tx.send(e).is_ok(),
        )
        .unwrap();
        let input = port.lock().unwrap().clone().unwrap();
        input.write("exit 7\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exit = None;
        while Instant::now() < deadline {
            if let Ok(Output::Closed { exit_code }) = rx.recv_timeout(Duration::from_millis(200)) {
                exit = Some(exit_code);
                break;
            }
        }
        assert_eq!(exit, Some(7));
        session.stop().unwrap();
        let port = Arc::new(Mutex::new(None));
        let saved = port.clone();
        let mut flood = Session::start(
            3,
            "shell",
            &std::env::temp_dir(),
            24,
            80,
            move |p| *saved.lock().unwrap() = Some(p),
            |_| true,
        )
        .unwrap();
        port.lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .write("yes flood\n")
            .unwrap();
        thread::sleep(Duration::from_millis(100));
        let before = Instant::now();
        flood.stop().unwrap();
        assert!(before.elapsed() < Duration::from_secs(3));
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn arguments_are_quoted_for_cmd_and_batch_launchers() {
        let line = |profile, args: &[&str]| launch_line(profile, &strings(args)).unwrap();
        // Without arguments the launch is exactly what earlier versions ran.
        assert_eq!(line("cmd", &[]), None);
        assert_eq!(line("claude", &[]).unwrap(), "claude & exit");
        assert_eq!(line("codex", &[]).unwrap(), "codex & exit");
        assert_eq!(
            line("powershell", &[]).unwrap(),
            "powershell.exe -NoLogo -NoProfile & exit"
        );
        assert_eq!(line("codex", &["--yolo"]).unwrap(), "codex --yolo & exit");
        assert_eq!(
            line("claude", &["--dangerously-skip-permissions"]).unwrap(),
            "claude --dangerously-skip-permissions & exit"
        );
        for (arg, quoted) in [
            ("a&calc", r#""a&calc""#),
            ("a|b", r#""a|b""#),
            ("a>b<c", r#""a>b<c""#),
            ("^&", r#""^&""#),
            ("(x)", r#""(x)""#),
            ("!PATH!", r#""!PATH!""#),
            ("a b", r#""a b""#),
            ("", r#""""#),
            (r"C:\dir\", r"C:\dir\"),
            (r"C:\my dir\", r#""C:\my dir\\""#),
            (r"C:\my dir\f.txt", r#""C:\my dir\f.txt""#),
            ("世界", r#""世界""#),
        ] {
            assert_eq!(
                line("claude", &[arg]).unwrap(),
                format!("claude {quoted} & exit")
            );
        }
        assert_eq!(
            line("cmd", &["/K", r"C:\a b\dev.bat"]).unwrap(),
            "cmd.exe /D /Q /K \"C:\\a b\\dev.bat\" & exit"
        );
    }

    #[test]
    fn unsafe_arguments_and_profiles_are_refused() {
        for bad in [
            "%PATH%", "a\"b", "a\rb", "a\nb", "a\0b", "\x1b[A", "a\tb", "\u{85}",
        ] {
            assert!(launch_line("claude", &strings(&[bad])).is_err(), "{bad:?}");
        }
        assert!(validate_args(&vec!["a".into(); MAX_ARGS]).is_ok());
        assert!(validate_args(&vec!["a".into(); MAX_ARGS + 1]).is_err());
        assert!(validate_args(&["a".repeat(MAX_ARGS_BYTES)]).is_ok());
        assert!(validate_args(&["a".repeat(MAX_ARGS_BYTES + 1)]).is_err());
        // Doubling the trailing backslashes would exceed what cmd accepts on one line.
        let backslashes = format!(" {}", "\\".repeat(MAX_ARGS_BYTES - 1));
        assert!(launch_line("claude", &[backslashes]).is_err());
        for profile in ["", "claude & calc", "wsl", "Claude", "shell"] {
            assert!(launch_line(profile, &[]).is_err(), "{profile:?}");
        }
        for profile in PROFILES {
            assert!(launch_line(profile, &[]).is_ok());
        }
    }

    /// A disposable directory whose name needs quoting.
    struct Fixture(PathBuf);
    impl Fixture {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("lean & ({name}) test {}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn path(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().into()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    #[test]
    fn arguments_reach_the_program_unchanged() {
        let f = Fixture::new("args");
        std::fs::write(
            f.path("args.sh"),
            "for a; do printf '<%s>\\n' \"$a\"; done > out.tmp; mv out.tmp out\n",
        )
        .unwrap();
        let script = f.path("args.sh");
        let args = strings(&[
            &script,
            "a b",
            "a&b;c|d",
            "$(touch pwned)",
            "`id`",
            "",
            "*",
            "'",
        ]);
        let mut session =
            Session::start_with_args(1, "shell", &args, &f.0, 24, 80, |_| {}, |_| true).unwrap();
        wait_until("script output", || f.0.join("out").exists());
        session.stop().unwrap();
        assert_eq!(
            std::fs::read_to_string(f.path("out")).unwrap(),
            "<a b>\n<a&b;c|d>\n<$(touch pwned)>\n<`id`>\n<>\n<*>\n<'>\n"
        );
        assert!(!f.0.join("pwned").exists());
    }

    #[cfg(windows)]
    const TRICKY: [&str; 12] = [
        "--yolo",
        "a b",
        "a&b",
        "a|b>c<d",
        "^&^",
        "(x)",
        "!PATH!",
        "a,b;c=d",
        "'",
        "$env:PATH",
        r"C:\my dir\",
        r"C:\dir\f.txt",
    ];
    #[cfg(windows)]
    fn echo_script(f: &Fixture) {
        std::fs::write(
            f.path("echo.ps1"),
            "[IO.File]::WriteAllLines((Join-Path $PSScriptRoot 'out.tmp'), [string[]]$args)\r\n\
             [IO.File]::Move((Join-Path $PSScriptRoot 'out.tmp'), (Join-Path $PSScriptRoot 'out'))\r\n",
        )
        .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn arguments_reach_the_program_unchanged_through_conpty() {
        let f = Fixture::new("conpty");
        echo_script(&f);
        let script = f.path("echo.ps1");
        let mut args = strings(&["-ExecutionPolicy", "Bypass", "-File", &script]);
        args.extend(strings(&TRICKY));
        let port = Arc::new(Mutex::new(None::<InputPort>));
        let (saved, reader_port) = (port.clone(), port.clone());
        let queries = Mutex::new(test_support::CursorQueries::default());
        let mut session = Session::start_with_args(
            1,
            "powershell",
            &args,
            &f.0,
            24,
            200,
            move |p| *saved.lock().unwrap() = Some(p),
            move |event| {
                if let Output::Data(bytes) = event {
                    let input = reader_port.lock().unwrap().clone().unwrap();
                    for _ in 0..queries.lock().unwrap().feed(&bytes) {
                        let _ = input.write("\x1b[1;1R");
                    }
                    input.ack(bytes.len());
                }
                true
            },
        )
        .unwrap();
        wait_until("script output", || f.0.join("out").exists());
        session.stop().unwrap();
        let out = std::fs::read_to_string(f.path("out")).unwrap();
        assert_eq!(out.lines().collect::<Vec<_>>(), TRICKY);
    }

    #[cfg(windows)]
    #[test]
    fn launch_command_is_neither_shown_nor_inherited() {
        let f = Fixture::new("quiet");
        let port = Arc::new(Mutex::new(None::<InputPort>));
        let (saved, reader_port) = (port.clone(), port.clone());
        let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
        let shown = seen.clone();
        let queries = Mutex::new(test_support::CursorQueries::default());
        let mut session = Session::start_with_args(
            1,
            "cmd",
            &strings(&["/C", "if defined AX_LAUNCH (echo LEAKED) else (echo CLEAN)&pause"]),
            &f.0,
            24,
            200,
            move |p| *saved.lock().unwrap() = Some(p),
            move |event| {
                if let Output::Data(bytes) = event {
                    let input = reader_port.lock().unwrap().clone().unwrap();
                    for _ in 0..queries.lock().unwrap().feed(&bytes) {
                        let _ = input.write("\x1b[1;1R");
                    }
                    input.ack(bytes.len());
                    shown.lock().unwrap().extend(bytes);
                }
                true
            },
        )
        .unwrap();
        // cmd also puts the running command in the window title, which is not terminal text.
        let text = || {
            let raw = String::from_utf8_lossy(&seen.lock().unwrap()).into_owned();
            let mut parts = raw.split("\x1b]");
            let first = parts.next().unwrap_or_default().to_owned();
            parts.fold(first, |text, part| {
                text + part.split_once('\x07').map_or("", |(_, rest)| rest)
            })
        };
        wait_until("command output", || {
            text().contains("CLEAN") || text().contains("LEAKED")
        });
        session.stop().unwrap();
        assert!(!text().contains("LEAKED"), "{}", text());
        assert!(!text().contains("if defined"), "{}", text());
    }

    /// npm installs both agents as batch files, which parse their arguments a second time.
    #[cfg(windows)]
    #[test]
    fn arguments_survive_a_batch_launcher() {
        let f = Fixture::new("batch");
        echo_script(&f);
        std::fs::write(
            f.path("shim.cmd"),
            "@powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"%~dp0echo.ps1\" %*\r\n",
        )
        .unwrap();
        let mut line = quote_args(&[f.path("shim.cmd")]).unwrap();
        line.push_str(&quote_args(&strings(&TRICKY)).unwrap());
        // Piped input is parsed by the same interactive rules as typed input.
        let mut host = std::process::Command::new("cmd.exe")
            .args(["/D", "/Q", "/V:OFF"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = host.stdin.take().unwrap();
        stdin
            .write_all(format!("{} & exit\r\n", line.trim_start()).as_bytes())
            .unwrap();
        drop(stdin);
        host.wait().unwrap();
        let out = std::fs::read_to_string(f.path("out")).unwrap();
        assert_eq!(out.lines().collect::<Vec<_>>(), TRICKY);
    }

    #[cfg(unix)]
    fn start(sessions: &Sessions, id: u64, dir: &Path) -> Result<(), String> {
        sessions.start(id, "shell", &[], 24, 80, || Ok(dir.into()), |_| true)
    }

    #[cfg(unix)]
    #[test]
    fn sessions_are_isolated_limited_and_cleaned_up_in_parallel() {
        let f = Fixture::new("many");
        let sessions = Sessions::default();
        for id in 0..MAX_SESSIONS as u64 {
            start(&sessions, id, &f.0).unwrap();
        }
        assert!(start(&sessions, 99, &f.0).unwrap_err().contains("At most"));
        assert!(start(&sessions, 0, &f.0).unwrap_err().contains("already"));
        assert!(sessions.if_idle(|| ()).is_err());

        for id in 0..MAX_SESSIONS as u64 {
            let line = format!("echo $$ > {id}.tmp; mv {id}.tmp {id}.pid\n");
            sessions.write(id, &line).unwrap();
            sessions.resize(id, 30, 100).unwrap();
        }
        let pid = |id: u64| -> i32 {
            let path = f.0.join(format!("{id}.pid"));
            wait_until("shell pid", || path.exists());
            std::fs::read_to_string(path)
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let pids: Vec<i32> = (0..MAX_SESSIONS as u64).map(pid).collect();
        let alive = |pid: i32| unsafe { libc::kill(pid, 0) } == 0;

        // Stopping one leaves the rest usable and frees its place.
        let done = Stopped::Done { warning: None };
        assert_eq!(sessions.stop(0, false).unwrap(), done);
        assert_eq!(sessions.stop(0, false).unwrap(), done);
        assert!(!alive(pids[0]));
        assert!(pids[1..].iter().all(|p| alive(*p)));
        assert!(sessions.write(0, "x").is_err());
        assert!(sessions.ack(0, 1).is_err());
        assert!(sessions.resize(0, 24, 80).is_err());
        start(&sessions, 0, &f.0).unwrap();

        // Every session is blocked on output nobody acknowledges.
        for id in 0..MAX_SESSIONS as u64 {
            sessions.write(id, "yes flood\n").unwrap();
        }
        thread::sleep(Duration::from_millis(200));
        let begun = Instant::now();
        let detached = sessions.detach_all();
        assert!(begun.elapsed() < Duration::from_millis(500));
        // A reloaded page may reuse an id at once; cleanup must not touch the new session.
        start(&sessions, 1, &f.0).unwrap();
        detached.stop();
        assert!(begun.elapsed() < Duration::from_secs(5));
        assert!(pids.iter().all(|p| !alive(*p)));
        sessions.write(1, "touch new\n").unwrap();
        wait_until("the new session", || f.0.join("new").exists());
        sessions.stop(1, false).unwrap();
        assert!(sessions.if_idle(|| ()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_blocked_start_can_be_cancelled_without_blocking_others() {
        let f = Fixture::new("cancel");
        let sessions = Sessions::default();
        start(&sessions, 1, &f.0).unwrap();
        for detach in [false, true] {
            let (entered_tx, entered) = std::sync::mpsc::channel();
            let (release, gate) = std::sync::mpsc::channel::<()>();
            thread::scope(|scope| {
                let (sessions, dir) = (&sessions, &f.0);
                let starting = scope.spawn(move || {
                    let cwd = || {
                        entered_tx.send(()).unwrap();
                        gate.recv().unwrap();
                        Ok(dir.clone())
                    };
                    sessions.start(2, "shell", &[], 24, 80, cwd, |_| true)
                });
                entered.recv().unwrap();
                assert!(sessions.if_idle(|| ()).is_err());
                assert!(sessions.write(2, "x").is_err());
                if detach {
                    sessions.detach_all().stop();
                } else {
                    sessions.write(1, "touch other\n").unwrap();
                    wait_until("the other session", || dir.join("other").exists());
                    assert_eq!(sessions.stop(2, true).unwrap(), Stopped::Cancelling);
                    sessions.stop(1, false).unwrap();
                    assert!(sessions.if_idle(|| ()).is_err(), "still cancelling");
                }
                release.send(()).unwrap();
                assert!(starting.join().unwrap().unwrap_err().contains("cancelled"));
            });
            assert!(sessions.if_idle(|| ()).is_ok());
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_starts_release_their_place() {
        let sessions = Sessions::default();
        let temp = || Ok(std::env::temp_dir());
        let missing = || Ok("/nonexistent/lean".into());
        for _ in 0..=MAX_SESSIONS {
            assert!(sessions
                .start(1, "nope", &[], 24, 80, temp, |_| true)
                .is_err());
            assert!(sessions
                .start(2, "shell", &[], 24, 80, missing, |_| true)
                .is_err());
            assert!(sessions
                .start(3, "shell", &["%".into()], 24, 80, temp, |_| true)
                .is_err());
            assert!(sessions
                .start(4, "shell", &[], 24, 80, || Err("none".into()), |_| true)
                .is_err());
        }
        assert!(sessions.if_idle(|| ()).is_ok());
    }
}

#[cfg(all(test, windows))]
#[path = "terminal_windows_tests.rs"]
mod windows_tests;

#[cfg(test)]
#[path = "terminal_test_support.rs"]
mod test_support;
