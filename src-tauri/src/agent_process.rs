//! Bounded CLI subprocess transport. Account/provider policy belongs to its caller.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
const OUT: usize = 2 * 1024 * 1024;
const ERR: usize = 64 * 1024;
const INPUT: usize = 256 * 1024;
const REQUEST: usize = 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub remove_env: Vec<String>,
    pub stdin: String,
    pub timeout_seconds: u64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ProcessResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub cancelled: bool,
}
fn validate(r: &Request) -> Result<(), String> {
    if !r.program.is_absolute() || !r.cwd.is_absolute() {
        return Err("Program and working directory must be absolute.".into());
    }
    if r.stdin.len() > INPUT
        || r.args.len() > 128
        || r.args.iter().any(|a| a.len() > 8192 || a.contains('\0'))
        || r.env.len() > 128
        || r.remove_env.len() > 128
    {
        return Err("Agent request exceeds its input limits.".into());
    }
    if r.timeout_seconds == 0 || r.timeout_seconds > 86400 {
        return Err("Agent timeout must be between 1 and 86400 seconds.".into());
    }
    if r.env.iter().any(|(k, v)| {
        k.is_empty()
            || k.contains(['=', '\0'])
            || v.contains('\0')
            || k.len() > 256
            || v.len() > 65536
    }) || r
        .remove_env
        .iter()
        .any(|k| k.is_empty() || k.contains(['=', '\0']))
    {
        return Err("Invalid agent environment entry.".into());
    }
    Ok(())
}
fn command(r: &Request) -> Result<Command, String> {
    #[allow(unused_mut)]
    let mut cmd = Command::new(dunce::simplified(&r.program));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if r.program
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("cmd") || x.eq_ignore_ascii_case("bat"))
        {
            let safe =
                |s: &str| !s.contains(['%', '!', '^', '&', '|', '<', '>', '"', '\r', '\n', '\0']);
            let program = dunce::simplified(&r.program)
                .to_str()
                .ok_or("Launcher path is not Unicode.")?;
            if dunce::simplified(&r.cwd)
                .to_string_lossy()
                .starts_with("\\\\")
            {
                return Err("Batch CLI launch needs a local Windows drive workspace.".into());
            }
            if !safe(program) || r.args.iter().any(|a| !safe(a)) {
                return Err(
                    "Batch launcher arguments contain unsupported shell characters.".into(),
                );
            }
            let shell =
                std::env::var_os("SystemRoot").ok_or("Windows SystemRoot is unavailable.")?;
            cmd = Command::new(PathBuf::from(shell).join("System32").join("cmd.exe"));
            cmd.args(["/D", "/S", "/C"]);
            let mut line = format!("\"\"{program}\"");
            for arg in &r.args {
                line.push_str(&format!(" \"{arg}\""));
            }
            line.push('"');
            cmd.raw_arg(line);
        } else {
            cmd.args(&r.args);
        }
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        cmd.args(&r.args);
    }
    cmd.env_clear();
    for name in &r.remove_env {
        cmd.env_remove(name);
    }
    cmd.envs(&r.env)
        .current_dir(dunce::simplified(&r.cwd))
        .env("NoDefaultCurrentDirectoryInExePath", "1");
    Ok(cmd)
}
/// Resolve only these trusted CLIs. Relative PATH entries and workspace-local executables are skipped.
pub fn resolve_builtin(name: &str, workspace: &Path) -> Result<PathBuf, String> {
    if !matches!(name, "claude" | "codex") {
        return Err("Unsupported agent executable.".into());
    }
    let root = std::fs::canonicalize(workspace).map_err(|_| "Workspace is unavailable.")?;
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        if !directory.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        let names = vec![format!("{name}.exe"), format!("{name}.cmd")];
        #[cfg(not(windows))]
        let names = vec![name.to_owned()];
        for candidate in names {
            let path = directory.join(candidate);
            if let Ok(real) = std::fs::canonicalize(&path) {
                if real.is_file() && !real.starts_with(&root) {
                    return Ok(real);
                }
            }
        }
    }
    Err(format!("{name} was not found on a trusted PATH."))
}
#[derive(Clone, Copy, Debug)]
pub enum Stream {
    Stdout,
    Stderr,
    /// A single stdout line exceeded the cap. The payload is its bounded prefix.
    OversizedStdout,
}
pub type LineHandler = Arc<dyn Fn(Stream, &str) + Send + Sync>;
fn read_bounded(
    mut pipe: impl Read + Send + 'static,
    cap: usize,
    overflow: Arc<AtomicBool>,
    tx: mpsc::Sender<Result<Vec<u8>, String>>,
    stream: Stream,
    handler: Option<LineHandler>,
) {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut pending = Vec::new();
        let mut discarding = false;
        let mut buf = [0; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Some(handler) = &handler {
                        for &byte in &buf[..n] {
                            if discarding { if byte == b'\n' { discarding=false; } continue; }
                            if byte == b'\n' {
                                if matches!(stream, Stream::Stderr) { handler(stream,&String::from_utf8_lossy(&pending));pending.clear();continue; }
                                match std::str::from_utf8(&pending) {
                                    Ok(line) => handler(stream, line),
                                    Err(_) => {
                                        let _ = tx.send(Err("Agent stream is not UTF-8.".into()));
                                        overflow.store(true, Ordering::Release);
                                        return;
                                    }
                                }
                                pending.clear();
                            } else {
                                pending.push(byte);
                                if pending.len() > cap {
                                    if matches!(stream, Stream::Stdout) {
                                        handler(Stream::OversizedStdout, &String::from_utf8_lossy(&pending));
                                    }
                                    pending.clear();
                                    discarding = true;
                                }
                            }
                        }
                        bytes.extend_from_slice(&buf[..n]);
                        if bytes.len() > cap {
                            let excess = bytes.len() - cap;
                            let cut = bytes[excess..]
                                .iter()
                                .position(|b| *b == b'\n')
                                .map(|p| excess + p + 1)
                                .unwrap_or(excess);
                            bytes.drain(..cut);
                        }
                    } else {
                        if bytes.len() + n > cap {
                            overflow.store(true, Ordering::Release);
                            let _ = tx.send(Err("Agent output exceeded its limit.".into()));
                            return;
                        }
                        bytes.extend_from_slice(&buf[..n]);
                    }
                }
                Err(_) => {
                    let _ = tx.send(Err("Could not read agent output.".into()));
                    return;
                }
            }
        }
        if let Some(handler) = handler {
            if !pending.is_empty() && matches!(stream,Stream::Stderr) { handler(stream,&String::from_utf8_lossy(&pending));pending.clear(); }
            if !pending.is_empty() {
                match std::str::from_utf8(&pending) {
                    Ok(line) => handler(stream, line),
                    Err(_) => {
                        let _ = tx.send(Err("Agent stream is not UTF-8.".into()));
                        return;
                    }
                }
            }
        }
        let _ = tx.send(Ok(bytes));
    });
}
/// The handler runs on reader threads and must return promptly. It must filter provider reasoning
/// before exposing content. Streaming mode retains only bounded tail buffers, not a full transcript.
pub fn run_with_lines(
    r: Request,
    cancel: Arc<AtomicBool>,
    handler: LineHandler,
) -> Result<ProcessResult, String> {
    run_inner(r, cancel, Some(handler))
}
pub fn run(r: Request, cancel: Arc<AtomicBool>) -> Result<ProcessResult, String> {
    run_inner(r, cancel, None)
}
/// Cancellation never waits on stdin. A dedicated Linux subreaper or Windows Job owns descendants.
fn run_inner(
    r: Request,
    cancel: Arc<AtomicBool>,
    handler: Option<LineHandler>,
) -> Result<ProcessResult, String> {
    validate(&r)?;
    if cancel.load(Ordering::Acquire) {
        return Ok(ProcessResult {
            exit_code: -1,
            stdout: String::new(),
            stderr: String::new(),
            cancelled: true,
        });
    }
    let bytes = serde_json::to_vec(&r).map_err(|_| "Could not encode agent request.")?;
    if bytes.len() > REQUEST {
        return Err("Agent request is too large.".into());
    }
    // The WSL helper unlinks its temporary executable after startup. Re-execute the
    // running image through procfs instead of the now-deleted installation pathname.
    #[cfg(target_os = "linux")]
    let worker = PathBuf::from("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let worker = std::env::current_exe().map_err(|_| "App executable unavailable.")?;
    let mut cmd = Command::new(worker);
    #[cfg(not(test))]
    cmd.arg("--ax-agent-worker");
    #[cfg(test)]
    cmd.args([
        "--exact",
        "agent_process::tests::worker_entry",
        "--ignored",
        "--nocapture",
    ]);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let input = bytes;
    cmd.env_clear().envs(&r.env);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|_| "Could not start agent process.")?;
    #[cfg(windows)]
    let job = match crate::terminal::WindowsJob::attach(child.id()) {
        Ok(job) => job,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    let stop = |child: &mut std::process::Child| {
        #[cfg(windows)]
        {
            let _ = job.terminate();
        }
        #[cfg(unix)]
        {
            unsafe {
                libc::kill(child.id() as i32, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
        }
        let _ = child.kill();
    };
    let mut stdin = child.stdin.take().unwrap();
    thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let overflow = Arc::new(AtomicBool::new(false));
    let streaming = handler.is_some();
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    read_bounded(
        child.stdout.take().unwrap(),
        OUT,
        overflow.clone(),
        out_tx,
        Stream::Stdout,
        handler.clone(),
    );
    read_bounded(
        child.stderr.take().unwrap(),
        ERR,
        overflow.clone(),
        err_tx,
        Stream::Stderr,
        handler,
    );
    let started = Instant::now();
    let mut cancelled = false;
    let mut timeout = false;
    let status = loop {
        if cancel.load(Ordering::Acquire)
            || overflow.load(Ordering::Acquire)
            || started.elapsed() >= Duration::from_secs(r.timeout_seconds)
        {
            cancelled = cancel.load(Ordering::Acquire);
            timeout = started.elapsed() >= Duration::from_secs(r.timeout_seconds);
            stop(&mut child);
            break child.wait().map_err(|_| "Could not reap agent process.")?;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => {
                stop(&mut child);
                let _ = child.wait();
                return Err("Could not observe agent process.".into());
            }
        }
    };
    #[cfg(windows)]
    stop(&mut child); // Worker cleans Unix descendants before reporting completion.
    if timeout {
        return Err("Agent execution timed out.".into());
    }
    if overflow.load(Ordering::Acquire) {
        return Err("Agent output exceeded its limit.".into());
    }
    let stdout = out_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "Agent output did not close.")??;
    let stderr = err_rx
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| "Agent error output did not close.")??;
    #[cfg(test)]
    let stdout = match stdout.iter().position(|b| *b == 0x1e) {
        Some(i) => stdout[i + 1..].to_vec(),
        None => stdout,
    };
    Ok(ProcessResult {
        exit_code: status.code().unwrap_or(-1),
        stdout: if streaming { String::from_utf8_lossy(&stdout).into_owned() } else { String::from_utf8(stdout).map_err(|_| "Agent stdout is not UTF-8.")? },
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        cancelled,
    })
}
/// Must be called before desktop initialization. The worker receives no workload before Job attach.
pub fn worker_main_if_requested() -> bool {
    if !std::env::args_os().any(|a| a == "--ax-agent-worker") {
        return false;
    }
    worker_main()
}
fn worker_main() -> ! {
    #[cfg(target_os = "linux")]
    linux_supervise::init();
    let result = (|| -> Result<i32, String> {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take((REQUEST + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| "Request read failed.")?;
        if bytes.len() > REQUEST {
            return Err("Request too large.".into());
        }
        let r: Request = serde_json::from_slice(&bytes).map_err(|_| "Invalid request.")?;
        validate(&r)?;
        #[cfg(target_os = "linux")]
        if linux_supervise::cancelled() {
            return Err("Agent worker cancelled before launch.".into());
        }
        let mut cmd = command(&r)?;
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|_| "Agent launch failed.")?;
        let mut stdin = child.stdin.take().unwrap();
        thread::spawn(move || {
            let _ = stdin.write_all(r.stdin.as_bytes());
        });
        #[cfg(target_os = "linux")]
        {
            let code = loop {
                if linux_supervise::cancelled() {
                    break 130;
                }
                match child.try_wait() {
                    Ok(Some(status)) => break status.code().unwrap_or(1),
                    Ok(None) => thread::sleep(Duration::from_millis(10)),
                    Err(_) => break 125,
                }
            };
            if !linux_supervise::reap_all() {
                return Err("Agent descendants could not be stopped.".into());
            }
            Ok(code)
        }
        #[cfg(not(target_os = "linux"))]
        child
            .wait()
            .map(|s| s.code().unwrap_or(1))
            .map_err(|_| "Agent wait failed.".into())
    })();
    if let Err(message) = &result {
        eprintln!("{message}");
    }
    std::process::exit(result.unwrap_or(125));
}
#[cfg(target_os = "linux")]
mod linux_supervise {
    use super::*;
    static CANCEL: AtomicBool = AtomicBool::new(false);
    extern "C" fn terminate(_: i32) {
        CANCEL.store(true, Ordering::Release);
    }
    pub fn init() {
        unsafe {
            if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0 {
                std::process::exit(125);
            }
            libc::signal(libc::SIGTERM, terminate as *const () as usize);
            libc::signal(libc::SIGINT, terminate as *const () as usize);
            let parent = libc::getppid();
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
            if parent == 1 || libc::getppid() != parent {
                CANCEL.store(true, Ordering::Release);
            }
        }
    }
    pub fn cancelled() -> bool {
        CANCEL.load(Ordering::Acquire)
    }
    pub fn reap_all() -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            // Only direct children of this dedicated worker. They cannot have their PID reused
            // until this thread reaps them. Killing a parent adopts its orphaned descendants here.
            if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
                for task in tasks.flatten() {
                    if let Ok(children) = std::fs::read_to_string(task.path().join("children")) {
                        for pid in children
                            .split_whitespace()
                            .filter_map(|s| s.parse::<i32>().ok())
                        {
                            unsafe {
                                libc::kill(pid, libc::SIGKILL);
                            }
                        }
                    }
                }
            }
            loop {
                let result = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
                if result > 0 {
                    continue;
                }
                if result < 0
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
                {
                    return true;
                }
                break;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    #[ignore]
    fn worker_entry() {
        print!("\x1e");
        let _ = std::io::stdout().flush();
        worker_main();
    }
    fn request(script: &str) -> Request {
        Request {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
            remove_env: vec![],
            stdin: String::new(),
            timeout_seconds: 5,
        }
    }
    #[cfg(target_os="linux")]
    #[test]
    #[ignore]
    fn unlinked_worker_host() {
        let Some(expected)=std::env::var_os("AX_UNLINK_TEST") else {return;};
        let exe=std::env::current_exe().unwrap();assert_eq!(exe,PathBuf::from(expected));
        assert!(exe.parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("ax-unlinked-worker-"));
        std::fs::remove_file(&exe).unwrap();
        let result=run(request("printf unlinked-worker-ok"),Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(result.stdout,"unlinked-worker-ok");assert_eq!(result.exit_code,0);
    }
    #[cfg(target_os="linux")]
    #[test]
    fn worker_starts_after_running_executable_is_unlinked() {
        let folder=std::env::temp_dir().join(format!("ax-unlinked-worker-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&folder).unwrap();let exe=folder.join("host");
        std::fs::copy(std::env::current_exe().unwrap(),&exe).unwrap();
        let output=Command::new(&exe).args(["--exact","agent_process::tests::unlinked_worker_host","--ignored","--nocapture"]).env("AX_UNLINK_TEST",&exe).output().unwrap();
        let _=std::fs::remove_dir_all(&folder);
        assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    }
    #[test]
    fn output_exit_and_env_are_preserved() {
        let mut r = request("printf '%s' \"$AX_TEST_VALUE\"; printf err >&2; exit 7");
        r.env.insert("AX_TEST_VALUE".into(), "literal $()".into());
        let result = run(r, Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(result.stdout, "literal $()");
        assert_eq!(result.stderr, "err");
        assert_eq!(result.exit_code, 7);
    }
    #[test]
    fn blocked_stdin_can_be_cancelled() {
        let mut r = request("sleep 30");
        r.stdin = "x".repeat(INPUT);
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            signal.store(true, Ordering::Release);
        });
        let now = Instant::now();
        assert!(run(r, cancel).unwrap().cancelled);
        assert!(now.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn detached_double_fork_is_reaped_after_cancel() {
        let fixture = std::env::temp_dir().join(format!(
            "ax-detached-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let mut r = request("unused");
        r.program = PathBuf::from("/usr/bin/python3");
        r.args=vec!["-c".into(),"import os,time,sys; pid=os.fork();\nif pid==0:\n os.setsid(); pid=os.fork();\n if pid==0:\n  open(sys.argv[1]+'.tmp','w').write(str(os.getpid())); os.replace(sys.argv[1]+'.tmp',sys.argv[1]); time.sleep(60)\n os._exit(0)\ntime.sleep(60)".into(),fixture.to_string_lossy().into_owned()];
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let path = fixture.clone();
        let task = thread::spawn(move || run(r, signal));
        let end = Instant::now() + Duration::from_secs(3);
        while !path.exists() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        let pid = std::fs::read_to_string(&path)
            .unwrap()
            .parse::<u32>()
            .unwrap();
        cancel.store(true, Ordering::Release);
        assert!(task.join().unwrap().unwrap().cancelled);
        assert!(!Path::new(&format!("/proc/{pid}")).exists());
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn parent_exit_triggers_worker_descendant_cleanup() {
        let path = std::env::temp_dir().join(format!("ax-parent-death-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut r = request("unused");
        r.program = PathBuf::from("/usr/bin/python3");
        r.args=vec!["-c".into(),"import os,time,sys; os.setsid(); open(sys.argv[1]+'.tmp','w').write(str(os.getpid())); os.replace(sys.argv[1]+'.tmp',sys.argv[1]); time.sleep(60)".into(),path.to_string_lossy().into_owned()];
        let payload = serde_json::to_string(&r).unwrap();
        let script="import subprocess,sys,time,os; p=subprocess.Popen([sys.argv[1],'--exact','agent_process::tests::worker_entry','--ignored','--nocapture'],stdin=subprocess.PIPE,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); p.stdin.write(sys.argv[2].encode()); p.stdin.close();\nfor _ in range(300):\n if os.path.exists(sys.argv[3]): break\n time.sleep(.01)\nos._exit(0)";
        let status = Command::new("/usr/bin/python3")
            .args(["-c", script])
            .arg(std::env::current_exe().unwrap())
            .arg(payload)
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let pid = std::fs::read_to_string(&path).unwrap();
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let end = Instant::now() + Duration::from_secs(4);
        while proc.exists() && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!proc.exists());
        let _ = std::fs::remove_file(path);
    }
    #[test]
    fn streaming_drains_oversized_lines_and_keeps_later_results() {
        let mut r=request("unused");r.program=PathBuf::from("/usr/bin/python3");
        r.args=vec!["-c".into(),"import sys; print('x'*3000000); print('e'*200000,file=sys.stderr); print('FINAL')".into()];
        let seen=Arc::new(std::sync::Mutex::new(Vec::new()));let sink=seen.clone();
        let result=run_with_lines(r,Arc::new(AtomicBool::new(false)),Arc::new(move|stream,line|{sink.lock().unwrap().push((matches!(stream,Stream::OversizedStdout),line.len(),line=="FINAL"));})).unwrap();
        let seen=seen.lock().unwrap();assert_eq!(seen.iter().filter(|x|x.0).count(),1);assert!(seen.iter().any(|x|x.2));assert!(seen.iter().all(|x|x.1<=OUT+1));assert!(result.stdout.len()<=OUT);assert!(result.stderr.len()<=ERR);
    }
    #[test]
    fn streaming_keeps_tail_without_storing_full_transcript() {
        let mut r = request("unused");
        r.program = PathBuf::from("/usr/bin/python3");
        r.args = vec![
            "-c".into(),
            "import sys; [print('x'*1024) for _ in range(2500)]; print('FINAL')".into(),
        ];
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sink = count.clone();
        let result = run_with_lines(
            r,
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |stream, line| {
                if matches!(stream, Stream::Stdout)
                    && line.trim_start_matches('\x1e').starts_with('x')
                {
                    sink.fetch_add(1, Ordering::SeqCst);
                }
            }),
        )
        .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 2500);
        assert!(result.stdout.len() <= OUT);
        assert!(result.stdout.ends_with("FINAL\n"));
    }
    #[test]
    fn child_environment_does_not_inherit_home() {
        let r = request("printf '%s' \"${HOME-unset}\"");
        let result = run(r, Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(result.stdout, "unset");
    }
    #[test]
    fn output_flood_is_bounded() {
        let r = request("yes x");
        assert!(run(r, Arc::new(AtomicBool::new(false)))
            .unwrap_err()
            .contains("limit"));
    }
    #[test]
    fn background_child_does_not_hold_output_open() {
        let r = request("sleep 30 & printf done");
        let now = Instant::now();
        assert_eq!(
            run(r, Arc::new(AtomicBool::new(false))).unwrap().stdout,
            "done"
        );
        assert!(now.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn timeout_and_invalid_requests_are_explicit() {
        let mut r = request("sleep 30");
        r.timeout_seconds = 1;
        assert!(run(r, Arc::new(AtomicBool::new(false)))
            .unwrap_err()
            .contains("timed out"));
        let mut r = request("true");
        r.stdin = "x".repeat(INPUT + 1);
        assert!(run(r, Arc::new(AtomicBool::new(false))).is_err());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    #[ignore]
    fn worker_entry() {
        print!("\x1e");
        let _ = std::io::stdout().flush();
        worker_main();
    }
    fn fixture(script: &str) -> (PathBuf, Request) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ax canonical worker {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("dummy agent.cmd");
        std::fs::write(&program, script).unwrap();
        let mut env = BTreeMap::new();
        for key in ["SystemRoot", "WINDIR", "ComSpec", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                env.insert(key.into(), value.to_string_lossy().into_owned());
            }
        }
        let request = Request {
            program: std::fs::canonicalize(program).unwrap(),
            args: vec![],
            cwd: std::fs::canonicalize(&dir).unwrap(),
            env,
            remove_env: vec![],
            stdin: String::new(),
            timeout_seconds: 10,
        };
        (dir, request)
    }
    #[test]
    fn canonical_cmd_and_cwd_work_through_real_worker() {
        let (dir, mut request) = fixture("@echo off\r\necho ARG=%~1\r\necho CWD=%CD%\r\nset /p LINE=\r\necho INPUT=%LINE%\r\nif defined USERPROFILE echo HOME_LEAK\r\nif defined OPENAI_API_KEY echo PROVIDER_LEAK\r\nexit /b 7\r\n");
        assert!(request.program.to_string_lossy().starts_with("\\\\?\\"));
        request.args = vec!["literal spaced argument".into()];
        request.stdin = "dummy prompt only\r\n".into();
        let result = run(request, Arc::new(AtomicBool::new(false)));
        let _ = std::fs::remove_dir_all(&dir);
        let result = result.unwrap();
        assert_eq!(result.exit_code, 7, "{}", result.stderr);
        assert!(
            result.stdout.contains("ARG=literal spaced argument"),
            "{}",
            result.stdout
        );
        assert!(
            result.stdout.contains(&format!("CWD={}", dir.display())),
            "{}",
            result.stdout
        );
        assert!(
            result.stdout.contains("INPUT=dummy prompt only"),
            "{}",
            result.stdout
        );
        assert!(!result.stdout.contains("HOME_LEAK"));
        assert!(!result.stdout.contains("PROVIDER_LEAK"));
    }
    #[test]
    fn canonical_cmd_blocked_stdin_is_cancellable() {
        let (dir, mut request) =
            fixture("@echo off\r\n\"%SystemRoot%\\System32\\ping.exe\" -n 60 127.0.0.1 >nul\r\n");
        request.stdin = "x".repeat(INPUT);
        let cancel = Arc::new(AtomicBool::new(false));
        let signal = cancel.clone();
        let timer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(250));
            signal.store(true, Ordering::Release);
        });
        let started = Instant::now();
        let result = run(request, cancel);
        timer.join().unwrap();
        let _ = std::fs::remove_dir_all(dir);
        assert!(result.unwrap().cancelled);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
