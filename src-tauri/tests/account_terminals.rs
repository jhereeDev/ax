//! Uses only /bin/sh in temporary directories; no real CLI, profile or credential is consulted.
#[cfg(unix)]
#[test]
fn simultaneous_account_environments_remain_separate() {
    use lean_ide::terminal::{Output, Sessions};
    use std::{
        collections::BTreeMap,
        fs,
        sync::{mpsc, Arc},
        time::{Duration, Instant},
    };
    let root = std::env::temp_dir().join(format!("ax-account-transport-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    struct Cleanup {
        root: std::path::PathBuf,
        sessions: Arc<Sessions>,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            self.sessions.detach_all().stop();
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    let sessions = Arc::new(Sessions::default());
    let _cleanup = Cleanup {
        root: root.clone(),
        sessions: sessions.clone(),
    };
    let script = root.join("probe.sh");
    fs::write(
        &script,
        r#"printf 'READY:%s:%s\n' "$CODEX_HOME" "$CLAUDE_CONFIG_DIR"
read finish
printf 'END:%s\n' "$CODEX_HOME"
"#,
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    for (id, name) in [(1, "account-one"), (2, "account-two")] {
        let mut environment = BTreeMap::new();
        environment.insert("PATH".into(), "/usr/bin:/bin".into());
        environment.insert("HOME".into(), root.to_string_lossy().into_owned());
        environment.insert("CODEX_HOME".into(), format!("{}/{}", root.display(), name));
        environment.insert(
            "CLAUDE_CONFIG_DIR".into(),
            format!("{}/{}-claude", root.display(), name),
        );
        let out = tx.clone();
        let ack = sessions.clone();
        sessions
            .start_with_environment(
                id,
                "shell",
                &[script.to_string_lossy().into_owned()],
                24,
                80,
                Some(&environment),
                || Ok(root.clone()),
                move |event| {
                    if let Output::Data(data) = event {
                        let _ = ack.ack(id, data.len());
                        let _ = out.send((id, data));
                    }
                    true
                },
            )
            .unwrap();
    }
    let mut text = [String::new(), String::new()];
    let deadline = Instant::now() + Duration::from_secs(5);
    while !text.iter().all(|s| s.contains("READY:")) && Instant::now() < deadline {
        if let Ok((id, data)) = rx.recv_timeout(Duration::from_millis(100)) {
            text[id as usize - 1].push_str(&String::from_utf8_lossy(&data));
        }
    }
    assert!(
        text[0].contains("account-one") && !text[0].contains("account-two"),
        "{}",
        text[0]
    );
    assert!(
        text[1].contains("account-two") && !text[1].contains("account-one"),
        "{}",
        text[1]
    );
    sessions.write(1, "done\n").unwrap();
    sessions.write(2, "done\n").unwrap();
    while !text.iter().all(|s| s.contains("END:")) && Instant::now() < deadline {
        if let Ok((id, data)) = rx.recv_timeout(Duration::from_millis(100)) {
            text[id as usize - 1].push_str(&String::from_utf8_lossy(&data));
        }
    }
    assert!(text.iter().all(|s| s.contains("END:")), "{text:?}");
}
