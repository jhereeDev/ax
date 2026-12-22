//! Real PTY tests using stand-in executables only. Never starts an authenticated agent.
use crate::terminal::{Output, Sessions, Stopped};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    root: PathBuf,
    workspace: PathBuf,
    program: PathBuf,
    sessions: Arc<Sessions>,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "ax named terminal {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        let workspace = root.join("project");
        fs::create_dir(&workspace).unwrap();
        #[cfg(windows)]
        let program = root.join("dummy claude.cmd");
        #[cfg(not(windows))]
        let program = root.join("dummy claude");
        #[cfg(windows)] let script="@echo off\r\necho CONFIG=%CLAUDE_CONFIG_DIR%\r\necho MARKER=%AX_TEST_MARKER%\r\nif not \"%~1\"==\"\" echo ARG_LEAK\r\nif defined ANTHROPIC_API_KEY echo PROVIDER_LEAK\r\nif defined ANTHROPIC_AUTH_TOKEN echo PROVIDER_LEAK\r\nif defined CODEX_API_KEY echo PROVIDER_LEAK\r\nif defined OPENAI_API_KEY echo PROVIDER_LEAK\r\nif defined AX_RESOLVED_CLI echo INTERNAL_LEAK\r\nif defined USERPROFILE echo HOME_LEAK\r\necho READY_%AX_TEST_MARKER%\r\n:read\r\nset \"LINE=\"\r\nset /p \"LINE=\"\r\nif \"%LINE%\"==\"ping\" echo PONG_%AX_TEST_MARKER%\r\ngoto read\r\n";
        #[cfg(not(windows))] let script="#!/bin/sh\nprintf 'CONFIG=%s\\nMARKER=%s\\n' \"$CLAUDE_CONFIG_DIR\" \"$AX_TEST_MARKER\"\n[ \"$#\" -gt 0 ] && echo ARG_LEAK\n[ \"${ANTHROPIC_API_KEY+x}${ANTHROPIC_AUTH_TOKEN+x}${CODEX_API_KEY+x}${OPENAI_API_KEY+x}\" ] && echo PROVIDER_LEAK\n[ \"${AX_RESOLVED_CLI+x}\" ] && echo INTERNAL_LEAK\n[ \"${HOME+x}\" ] && echo HOME_LEAK\nprintf 'READY_%s\\n' \"$AX_TEST_MARKER\"\nwhile IFS= read -r line; do [ \"$line\" = ping ] && printf 'PONG_%s\\n' \"$AX_TEST_MARKER\"; done\n";
        fs::write(&program, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self {
            root,
            workspace: fs::canonicalize(workspace).unwrap(),
            program: fs::canonicalize(program).unwrap(),
            sessions: Arc::new(Sessions::default()),
        }
    }
    fn environment(&self, marker: &str) -> BTreeMap<String, String> {
        let config = self.root.join(format!("account-{marker}"));
        fs::create_dir_all(&config).unwrap();
        let mut env = BTreeMap::from([
            (
                "AX_RESOLVED_CLI".into(),
                self.program.to_string_lossy().into_owned(),
            ),
            (
                "CLAUDE_CONFIG_DIR".into(),
                config.to_string_lossy().into_owned(),
            ),
            ("AX_TEST_MARKER".into(), marker.into()),
        ]);
        #[cfg(windows)]
        for name in ["SystemRoot", "WINDIR", "ComSpec", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(name) {
                env.insert(name.into(), value.to_string_lossy().into_owned());
            }
        }
        #[cfg(not(windows))]
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        env
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.sessions.detach_all().stop();
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn launch(
    sessions: Arc<Sessions>,
    id: u64,
    root: PathBuf,
    env: BTreeMap<String, String>,
    output: mpsc::Sender<(u64, Vec<u8>)>,
) -> Result<(), String> {
    let input = sessions.clone();
    let pending = Mutex::new(Vec::new());
    sessions.start_with_environment(
        id,
        "claude",
        &[],
        24,
        220,
        Some(&env),
        move || Ok(root),
        move |event| {
            if let Output::Data(bytes) = event {
                let queries = {
                    let mut data = pending.lock().unwrap();
                    data.extend_from_slice(&bytes);
                    let mut count = 0;
                    while let Some(pos) = data.windows(4).position(|x| x == b"\x1b[6n") {
                        data.drain(..pos + 4);
                        count += 1;
                    }
                    let keep = data.len().saturating_sub(3);
                    data.drain(..keep);
                    count
                };
                for _ in 0..queries {
                    let _ = input.write(id, "\x1b[1;1R");
                }
                let _ = input.ack(id, bytes.len());
                return output.send((id, bytes)).is_ok();
            }
            true
        },
    )
}
fn await_text(
    receiver: &mpsc::Receiver<(u64, Vec<u8>)>,
    buffers: &mut BTreeMap<u64, String>,
    id: u64,
    text: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !buffers.get(&id).is_some_and(|s| s.contains(text)) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "Timed out waiting for dummy terminal {id} marker {text}; output {buffers:?}"
        );
        let (id, bytes) = receiver
            .recv_timeout(remaining)
            .expect("Dummy terminal stopped before ready");
        buffers
            .entry(id)
            .or_default()
            .push_str(&String::from_utf8_lossy(&bytes));
    }
}
#[test]
fn named_accounts_use_distinct_child_environments_and_stop_independently() {
    let fixture = Fixture::new();
    let one = fixture.environment("ONE");
    let two = fixture.environment("TWO");
    let config_one = one["CLAUDE_CONFIG_DIR"].clone();
    let config_two = two["CLAUDE_CONFIG_DIR"].clone();
    let (tx, rx) = mpsc::channel();
    thread::scope(|scope| {
        let first = scope.spawn(|| {
            launch(
                fixture.sessions.clone(),
                101,
                fixture.workspace.clone(),
                one,
                tx.clone(),
            )
        });
        let second = scope.spawn(|| {
            launch(
                fixture.sessions.clone(),
                102,
                fixture.workspace.clone(),
                two,
                tx.clone(),
            )
        });
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
    });
    let mut buffers = BTreeMap::new();
    await_text(&rx, &mut buffers, 101, "READY_ONE");
    await_text(&rx, &mut buffers, 102, "READY_TWO");
    assert!(buffers[&101].contains(&config_one));
    assert!(!buffers[&101].contains(&config_two));
    assert!(buffers[&102].contains(&config_two));
    assert!(!buffers[&102].contains(&config_one));
    for output in buffers.values() {
        for bad in ["PROVIDER_LEAK", "HOME_LEAK", "INTERNAL_LEAK", "ARG_LEAK"] {
            assert!(!output.contains(bad), "Dummy child reported {bad}");
        }
    }
    assert!(matches!(
        fixture.sessions.stop(101, false).unwrap(),
        Stopped::Done { .. }
    ));
    assert!(fixture.sessions.write(101, "ping\r").is_err());
    fixture.sessions.write(102, "ping\r").unwrap();
    await_text(&rx, &mut buffers, 102, "PONG_TWO");
    assert!(matches!(
        fixture.sessions.stop(102, false).unwrap(),
        Stopped::Done { .. }
    ));
    assert!(fixture.sessions.if_idle(|| ()).is_ok());
}
#[test]
fn named_account_executable_inside_project_or_relative_is_rejected() {
    let fixture = Fixture::new();
    let name = fixture.program.file_name().unwrap();
    let local = fixture.workspace.join(name);
    fs::copy(&fixture.program, &local).unwrap();
    let mut env = fixture.environment("GUARD");
    env.insert(
        "AX_RESOLVED_CLI".into(),
        local.to_string_lossy().into_owned(),
    );
    let (tx, _) = mpsc::channel();
    let error = launch(
        fixture.sessions.clone(),
        201,
        fixture.workspace.clone(),
        env.clone(),
        tx.clone(),
    )
    .unwrap_err();
    assert!(error.contains("project"), "{error}");
    assert!(fixture.sessions.if_idle(|| ()).is_ok());
    env.insert(
        "AX_RESOLVED_CLI".into(),
        Path::new(name).to_string_lossy().into_owned(),
    );
    assert!(launch(
        fixture.sessions.clone(),
        202,
        fixture.workspace.clone(),
        env,
        tx
    )
    .unwrap_err()
    .contains("Invalid named-account"));
    assert!(fixture.sessions.if_idle(|| ()).is_ok());
}
