//! Native tests run in disposable test processes so even a stuck ConPTY call has a deadline.
//! Run on Windows: cargo test --no-default-features --lib terminal::windows_tests -- --nocapture
use super::*;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::Threading::{
        GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE,
    },
};

#[test]
fn conpty_start_and_exit_7() {
    run_isolated("exit");
}
#[test]
fn conpty_flood_stops_without_ack() {
    run_isolated("flood");
}
#[test]
fn conpty_stop_removes_child_and_grandchild() {
    run_isolated("tree");
}

fn run_isolated(case: &str) {
    let dir = std::env::temp_dir().join(format!("lean-conpty-{}-{case}", std::process::id()));
    fs::create_dir(&dir).expect("fresh isolated fixture");
    let mut guard = WorkerGuard {
        dir,
        worker: None,
        job: None,
    };
    guard.worker = Some(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "terminal::windows_tests::conpty_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("LEAN_CONPTY_TEST_CASE", case)
            .env("LEAN_CONPTY_TEST_DIR", &guard.dir)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let worker = guard.worker.as_mut().unwrap();
    // The worker waits on stdin. Attach it before allowing any terminal or descendant to start.
    guard.job = Some(WindowsJob::attach(worker.id()).expect("supervise test worker"));
    worker.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let result = loop {
        if let Some(status) = worker.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    // Exit zero alone can mean that libtest matched no tests. Require a completion receipt.
    let completed = fs::read_to_string(guard.dir.join("completed.txt")).ok();
    guard
        .cleanup()
        .expect("clean up isolated worker and fixture");
    assert!(result.is_some(), "{case}: native test exceeded 60 seconds");
    assert!(result.unwrap().success(), "{case}: native worker failed");
    assert_eq!(
        completed.as_deref(),
        Some(case),
        "worker did not complete this scenario"
    );
}

struct WorkerGuard {
    dir: PathBuf,
    worker: Option<std::process::Child>,
    job: Option<WindowsJob>,
}
impl WorkerGuard {
    fn cleanup(&mut self) -> Result<(), String> {
        if let Some(job) = self.job.take() {
            let _ = job.terminate();
            drop(job);
        }
        if let Some(worker) = self.worker.as_mut() {
            let _ = worker.kill();
            let deadline = Instant::now() + Duration::from_secs(5);
            while worker.try_wait().map_err(|e| e.to_string())?.is_none() {
                if Instant::now() >= deadline {
                    return Err("worker did not exit after cleanup".into());
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        self.worker.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match fs::remove_dir_all(&self.dir) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if Instant::now() >= deadline => {
                    return Err(format!("fixture {}: {e}", self.dir.display()))
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if let Err(e) = self.cleanup() {
            eprintln!("test cleanup failed: {e}");
        }
    }
}

#[test]
#[ignore = "launched by isolated Windows tests with a supervisor and deadline"]
fn conpty_worker() {
    let case = std::env::var("LEAN_CONPTY_TEST_CASE").expect("use the supervised tests");
    let dir = PathBuf::from(std::env::var_os("LEAN_CONPTY_TEST_DIR").unwrap());
    let mut gate = String::new();
    std::io::stdin().read_line(&mut gate).unwrap();
    assert_eq!(gate, "go\n");
    let (tx, rx) = std::sync::mpsc::channel();
    let port = Arc::new(Mutex::new(None::<InputPort>));
    let registered = port.clone();
    let reader_port = port.clone();
    let ack = Arc::new(AtomicBool::new(true));
    let reader_ack = ack.clone();
    let pending_query = Mutex::new(test_support::CursorQueries::default());
    let replies = Arc::new(AtomicUsize::new(0));
    let reader_replies = replies.clone();
    let mut session = Session::start(
        1,
        "cmd",
        &dir,
        24,
        80,
        move |p| *registered.lock().unwrap() = Some(p),
        move |event| {
            if let Output::Data(bytes) = &event {
                let input = reader_port.lock().unwrap().clone().unwrap();
                let count = pending_query.lock().unwrap().feed(bytes);
                for _ in 0..count {
                    if input.write("\x1b[1;1R").is_err() {
                        return false;
                    }
                    reader_replies.fetch_add(1, Ordering::Release);
                }
                if reader_ack.load(Ordering::Acquire) {
                    input.ack(bytes.len());
                }
            }
            tx.send(event).is_ok()
        },
    )
    .unwrap();
    let input = port.lock().unwrap().clone().unwrap();
    session.resize(30, 100).unwrap();
    // Token is assembled by cmd so echoing the input command cannot satisfy readiness.
    input.write("set LEAN_READY=ready\r").unwrap();
    input.write("echo lean-%LEAN_READY%-ok\r").unwrap();
    let mut output = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !output.contains("lean-ready-ok") {
        assert!(Instant::now() < deadline, "no interactive prompt: {output}");
        if let Ok(event) = rx.recv_timeout(Duration::from_millis(100)) {
            match event {
                Output::Data(bytes) => output.push_str(&String::from_utf8_lossy(&bytes)),
                Output::Error(e) => panic!("{e}"),
                Output::Closed { exit_code } => panic!("early exit {exit_code}"),
            }
        }
    }
    assert!(
        replies.load(Ordering::Acquire) > 0,
        "no ConPTY cursor query/reply was exercised"
    );
    match case.as_str() {
        "exit" => {
            input.write("exit 7\r").unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                assert!(Instant::now() < deadline, "natural exit was not reported");
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(Output::Closed { exit_code }) => {
                        assert_eq!(exit_code, 7);
                        break;
                    }
                    Ok(Output::Error(e)) => panic!("{e}"),
                    _ => {}
                }
            }
            assert!(session.stop_with_drain(true).unwrap().is_none());
        }
        "flood" => {
            ack.store(false, Ordering::Release);
            input.write("for /L %i in (1,1,10000000) do @echo flood-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\r").unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while input.flow.state.lock().unwrap().pending < WINDOW - 8192 {
                assert!(
                    Instant::now() < deadline,
                    "flood did not reach backpressure"
                );
                thread::sleep(Duration::from_millis(10));
            }
            let mut previous = input.flow.state.lock().unwrap().pending;
            let mut stable_since = Instant::now();
            while stable_since.elapsed() < Duration::from_millis(250) {
                assert!(
                    Instant::now() < deadline,
                    "flood did not settle under backpressure"
                );
                thread::sleep(Duration::from_millis(20));
                let pending = input.flow.state.lock().unwrap().pending;
                if pending != previous {
                    previous = pending;
                    stable_since = Instant::now();
                }
            }
            let start = Instant::now();
            session.stop().unwrap();
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "Stop took too long"
            );
            assert!(session.child.lock().unwrap().try_wait().unwrap().is_some());
        }
        "tree" => {
            fs::write(dir.join("tree.ps1"), r#"param([int]$Depth = 2)
$ErrorActionPreference = 'Stop'
$me = Get-Process -Id $PID
"$PID $($me.StartTime.ToFileTimeUtc())" | Set-Content -LiteralPath (Join-Path $PSScriptRoot "pid-$Depth.txt") -Encoding ASCII
if ($Depth -gt 0) {
  $quoted = '"' + $PSCommandPath + '"'
  $si = New-Object System.Diagnostics.ProcessStartInfo
  $si.FileName = $me.Path
  $si.Arguments = "-NoProfile -ExecutionPolicy Bypass -File $quoted -Depth $($Depth-1)"
  $si.WorkingDirectory = $PSScriptRoot
  $si.UseShellExecute = $false
  $si.CreateNoWindow = $true
  [void][System.Diagnostics.Process]::Start($si)
}
Start-Sleep -Seconds 60
"#).unwrap();
            // Absolute system binary: the fixture and PATH cannot supply the test executable.
            let ps = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32/WindowsPowerShell/v1.0/powershell.exe");
            input
                .write(&format!(
                    "\"{}\" -NoProfile -ExecutionPolicy Bypass -File tree.ps1\r",
                    ps.display()
                ))
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(15);
            let records = loop {
                let records: Vec<_> = (0..=2)
                    .filter_map(|depth| {
                        let text = fs::read_to_string(dir.join(format!("pid-{depth}.txt"))).ok()?;
                        let fields: Vec<_> = text.split_whitespace().collect();
                        if fields.len() != 2 {
                            return None;
                        }
                        Some((
                            fields[0].parse::<u32>().ok()?,
                            fields[1].parse::<u64>().ok()?,
                        ))
                    })
                    .collect();
                if records.len() == 3 {
                    break records;
                }
                assert!(
                    Instant::now() < deadline,
                    "child/grandchild did not record identity"
                );
                thread::sleep(Duration::from_millis(20));
            };
            let handles: Vec<_> = records
                .into_iter()
                .map(|(pid, start)| ProcessHandle::open(pid, start))
                .collect();
            for h in &handles {
                assert_eq!(unsafe { WaitForSingleObject(h.0, 0) }, WAIT_TIMEOUT);
            }
            session.stop().unwrap();
            for h in &handles {
                assert_eq!(
                    unsafe { WaitForSingleObject(h.0, 5000) },
                    WAIT_OBJECT_0,
                    "descendant survived Stop"
                );
            }
        }
        _ => panic!("unknown case"),
    }
    drop(session);
    fs::write(dir.join("completed.txt"), case).unwrap();
}

struct ProcessHandle(HANDLE);
impl ProcessHandle {
    fn open(pid: u32, expected_start: u64) -> Self {
        let handle = Self(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        });
        assert!(!handle.0.is_null(), "cannot open recorded pid {pid}");
        let mut start: FILETIME = unsafe { std::mem::zeroed() };
        let mut exit = start;
        let mut kernel = start;
        let mut user = start;
        assert_ne!(
            unsafe { GetProcessTimes(handle.0, &mut start, &mut exit, &mut kernel, &mut user) },
            0
        );
        assert_eq!(
            (u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime),
            expected_start,
            "PID was reused"
        );
        handle
    }
}
impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
