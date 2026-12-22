//! App-private settings and crash recovery. Callers pass the app's own config or data directory;
//! nothing here ever reads a workspace, because settings decide what gets executed.
use crate::terminal::{validate_args, MAX_SESSIONS, PROFILES};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

pub const MAX_SETTINGS: usize = 64 * 1024;
pub const MAX_RECOVERY: usize = 32 * 1024 * 1024;
const SETTINGS_FILE: &str = "settings.json";
const RECOVERY_FILE: &str = "recovery.json";

/// The login shell of a non-Windows or WSL session. Allowed in settings on every platform; whether it
/// can start is decided at launch.
const SHELL: &str = "shell";

/// Serializes writes and archiving within this process.
static WRITING: Mutex<()> = Mutex::new(());
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn is_builtin(command: &str) -> bool {
    command == SHELL || PROFILES.contains(&command)
}

#[derive(Debug, Serialize)]
pub struct SettingsFile {
    pub path: String,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct Recovery {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub version: u32,
    pub terminal: TerminalSettings,
    pub language: LanguageSettings,
    #[serde(default)]
    pub editor: EditorSettings,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TerminalSettings {
    pub scrollback: u32,
    pub max_sessions: usize,
    pub profiles: Vec<Profile>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub label: String,
    /// A built-in profile name, not a path or a command line.
    pub command: String,
    pub args: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LanguageSettings {
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct EditorSettings {
    pub vim_mode: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let profile = |id: &str, label: &str| Profile {
            id: id.into(),
            label: label.into(),
            command: id.into(),
            args: Vec::new(),
        };
        Self {
            version: 1,
            editor: EditorSettings::default(),
            terminal: TerminalSettings {
                scrollback: 3000,
                max_sessions: MAX_SESSIONS,
                profiles: vec![
                    profile("powershell", "PowerShell"),
                    profile("cmd", "Command Prompt"),
                    profile("claude", "Claude Code"),
                    profile("codex", "Codex"),
                ],
            },
            language: LanguageSettings {
                enabled: false,
                command: "tsc".into(),
                args: vec!["--lsp".into(), "--stdio".into()],
            },
        }
    }
}

impl Settings {
    /// Parse and validate. Older files may omit editor; unknown fields are refused so misspellings
    /// are reported instead of ignored.
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_SETTINGS {
            return Err("Settings exceed the 64 KiB limit.".into());
        }
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let settings: Self =
            serde_json::from_str(text).map_err(|e| format!("Invalid settings: {e}"))?;
        settings
            .validate()
            .map_err(|e| format!("Invalid settings: {e}"))?;
        Ok(settings)
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("version must be 1.".into());
        }
        let terminal = &self.terminal;
        if terminal.scrollback > 50_000 {
            return Err("terminal.scrollback must be 0 to 50000.".into());
        }
        if !(1..=MAX_SESSIONS).contains(&terminal.max_sessions) {
            return Err(format!("terminal.maxSessions must be 1 to {MAX_SESSIONS}."));
        }
        if !(1..=16).contains(&terminal.profiles.len()) {
            return Err("terminal.profiles must list 1 to 16 profiles.".into());
        }
        let mut ids = HashSet::new();
        for profile in &terminal.profiles {
            let id = profile.id.as_str();
            if !(1..=64).contains(&id.len())
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Err(
                    "profile id must be 1 to 64 letters, digits, hyphens or underscores.".into(),
                );
            }
            if !ids.insert(id) {
                return Err(format!("profile id {id} is used twice."));
            }
            if !is_builtin(&profile.command) {
                return Err(format!(
                    "profile {id}: command must be one of {} or {SHELL}.",
                    PROFILES.join(", ")
                ));
            }
            // "codex-yolo" may run codex, but "cmd" must not quietly run something else.
            if is_builtin(id) && id != profile.command {
                return Err(format!(
                    "profile {id}: this id is reserved for its command."
                ));
            }
            if profile.label.trim().is_empty()
                || profile.label.chars().count() > 64
                || profile.label.chars().any(char::is_control)
            {
                return Err(format!(
                    "profile {id}: label must be 1 to 64 printable characters."
                ));
            }
            validate_args(&profile.args).map_err(|e| format!("profile {id}: {e}"))?;
        }
        let language = &self.language;
        if language.command.trim().is_empty() {
            return Err("language.command is empty.".into());
        }
        let parts = || language.args.iter().chain([&language.command]);
        if language.args.len() > 32 || parts().map(String::len).sum::<usize>() > 4096 {
            return Err("language command and args are limited to 32 args and 4096 bytes.".into());
        }
        if parts().any(|a| a.chars().any(char::is_control)) {
            return Err("language command and args cannot contain control characters.".into());
        }
        Ok(())
    }
}

/// The current settings file, or the defaults if none was saved yet (nothing is written).
/// An invalid file is an error naming its path; it is left alone until valid settings are saved.
pub fn read_settings(directory: &Path) -> Result<SettingsFile, String> {
    let path = directory.join(SETTINGS_FILE);
    let text = match read(&path, MAX_SETTINGS)? {
        Some(text) => {
            Settings::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            text.strip_prefix('\u{feff}')
                .map(Into::into)
                .unwrap_or(text)
        }
        None => {
            serde_json::to_string_pretty(&Settings::default()).map_err(|e| e.to_string())? + "\n"
        }
    };
    Ok(SettingsFile {
        path: path.to_string_lossy().into_owned(),
        text,
    })
}

/// Validated settings for backend use, such as the language server command.
pub fn load(directory: &Path) -> Result<Settings, String> {
    Settings::parse(&read_settings(directory)?.text)
}

/// Save the text as written if it is valid; otherwise the previous file stays untouched.
pub fn write_settings(directory: &Path, text: &str) -> Result<SettingsFile, String> {
    Settings::parse(text)?;
    write(directory, SETTINGS_FILE, text)?;
    read_settings(directory)
}

/// Save only if the file still holds `expected`, the text last returned by `read_settings` (the
/// defaults if there is no file). Another program can still write between the check and the rename.
pub fn write_settings_checked(
    directory: &Path,
    text: &str,
    expected: &str,
) -> Result<SettingsFile, String> {
    Settings::parse(text)?;
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let current = read_settings(directory).map_err(|e| {
        format!("{e} Nothing was saved. If the file is damaged, archive it first, then save again.")
    })?;
    if current.text != expected.strip_prefix('\u{feff}').unwrap_or(expected) {
        return Err(
            "Settings changed on disk since they were loaded. Nothing was saved; reload them first."
                .into(),
        );
    }
    write_locked(directory, SETTINGS_FILE, text)?;
    read_settings(directory)
}

/// Move the settings or recovery file aside, whatever it contains, and return the backup's absolute
/// path, or `None` if there is no file. The content is never read, so damaged and oversized files
/// are kept byte for byte. Links are refused and an existing backup is never replaced.
pub fn archive(directory: &Path, recovery: bool) -> Result<Option<String>, String> {
    let name = if recovery {
        RECOVERY_FILE
    } else {
        SETTINGS_FILE
    };
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let source = directory.join(name);
    let failed = |e: io::Error| format!("Could not archive {}: {e}", source.display());
    let source_path = std::path::absolute(&source).map_err(failed)?;
    match fs::symlink_metadata(&source_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
        Ok(metadata) if !is_regular(&metadata) => {
            return Err(format!("{} is not a regular file.", source.display()))
        }
        Ok(_) => {}
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let backup = source_path.with_file_name(format!(
        "{name}.{millis}-{}-{count}.bak",
        std::process::id()
    ));
    retry_denied(|| move_new(&source_path, &backup)).map_err(failed)?;
    Ok(Some(backup.to_string_lossy().into_owned()))
}

/// The last snapshot, or an empty string if there is none.
pub fn read_recovery(directory: &Path) -> Result<Recovery, String> {
    let text = read(&directory.join(RECOVERY_FILE), MAX_RECOVERY)?.unwrap_or_default();
    if !text.is_empty() {
        check_json(&text)?;
    }
    Ok(Recovery { text })
}

/// Replace the snapshot. Empty text removes it.
pub fn write_recovery(directory: &Path, text: &str) -> Result<(), String> {
    if text.len() > MAX_RECOVERY {
        return Err("Recovery data exceeds the 32 MiB limit.".into());
    }
    if text.is_empty() {
        let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        return match fs::remove_file(directory.join(RECOVERY_FILE)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                Err(format!("Could not remove recovery data: {e}"))
            }
            _ => Ok(()),
        };
    }
    check_json(text)?;
    write(directory, RECOVERY_FILE, text)
}

/// Reports only the position: recovery data holds unsaved user text.
fn check_json(text: &str) -> Result<(), String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text)
        .map(|_| ())
        .map_err(|e| {
            format!(
                "Recovery data is not valid JSON (line {}, column {}).",
                e.line(),
                e.column()
            )
        })
}

fn read(path: &Path, limit: usize) -> Result<Option<String>, String> {
    let failed = |e: io::Error| format!("Could not read {}: {e}", path.display());
    if !is_regular_or_missing(path).map_err(failed)? {
        return Err(format!("{} is not a regular file.", path.display()));
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(e)),
    };
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() > limit {
        return Err(format!("{} exceeds its size limit.", path.display()));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| format!("{} is not UTF-8 text.", path.display()))
}

/// A link could make a repository file act as the app's settings, so links are not followed.
fn is_regular_or_missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(is_regular(&metadata)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

/// `metadata` must come from `symlink_metadata`.
fn is_regular(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

/// Rename within one directory, failing if the new name exists.
#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both paths are NUL-terminated and outlive the synchronous call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A hard link refuses an existing name, unlike rename. Both names exist briefly.
#[cfg(not(windows))]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from).inspect_err(|_| {
        // The original name is still there, so only the extra one is removed.
        let _ = fs::remove_file(to);
    })
}

/// Windows scanners and indexers can hold a file open for a moment.
fn retry_denied(mut operation: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 0..5 {
        match operation() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result,
        }
    }
    operation()
}

fn write(directory: &Path, name: &str, text: &str) -> Result<(), String> {
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    write_locked(directory, name, text)
}

/// Write beside the target, sync, then rename over it, so a crash leaves the old or the new file.
/// The caller holds `WRITING`.
fn write_locked(directory: &Path, name: &str, text: &str) -> Result<(), String> {
    let target = directory.join(name);
    let failed = |e: io::Error| format!("Could not save {}: {e}", target.display());
    fs::create_dir_all(directory).map_err(failed)?;
    if !is_regular_or_missing(&target).map_err(failed)? {
        return Err(format!("{} is not a regular file.", target.display()));
    }
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = Temp(directory.join(format!("{name}.{}-{count}.tmp", std::process::id())));
    // A leftover from a crashed process that had the same id.
    let _ = fs::remove_file(&temp.0);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp.0).map_err(failed)?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(failed)?;
    drop(file);
    retry_denied(|| fs::rename(&temp.0, &target)).map_err(failed)
}

/// Removed on drop; after a successful rename there is nothing left to remove.
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        /// The app directory itself does not exist yet, as on a first launch.
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("lean-settings-{name}-{}", std::process::id()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn dir(&self) -> PathBuf {
            self.0.join("app")
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.dir())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn edited(edit: impl FnOnce(&mut serde_json::Value)) -> String {
        let mut value = serde_json::to_value(Settings::default()).unwrap();
        edit(&mut value);
        value.to_string()
    }

    #[test]
    fn older_settings_without_editor_default_to_standard_keys() {
        let mut value = serde_json::to_value(Settings::default()).unwrap();
        value.as_object_mut().unwrap().remove("editor");
        assert!(!Settings::parse(&value.to_string()).unwrap().editor.vim_mode);
    }

    #[test]
    fn vim_mode_round_trips_with_camel_case_name() {
        let mut settings = Settings::default();
        settings.editor.vim_mode = true;
        let text = serde_json::to_string(&settings).unwrap();
        assert!(text.contains("\"vimMode\":true"));
        assert_eq!(Settings::parse(&text).unwrap(), settings);
    }

    #[test]
    fn invalid_editor_settings_are_rejected() {
        for editor in [
            serde_json::json!({"vimMode":"true"}),
            serde_json::json!({"vimMode":true,"unknown":false}),
            serde_json::json!({"vim_mode":true}),
            serde_json::json!(null),
        ] {
            let mut value = serde_json::to_value(Settings::default()).unwrap();
            value["editor"] = editor;
            assert!(Settings::parse(&value.to_string()).is_err());
        }
    }

    #[test]
    fn defaults_match_the_shared_contract() {
        let contract = r#"{"version":1,"terminal":{"scrollback":3000,"maxSessions":8,"profiles":[
            {"id":"powershell","label":"PowerShell","command":"powershell","args":[]},
            {"id":"cmd","label":"Command Prompt","command":"cmd","args":[]},
            {"id":"claude","label":"Claude Code","command":"claude","args":[]},
            {"id":"codex","label":"Codex","command":"codex","args":[]}]},
            "language":{"enabled":false,"command":"tsc","args":["--lsp","--stdio"]}}"#;
        assert_eq!(Settings::parse(contract).unwrap(), Settings::default());
        let f = Fixture::new("defaults");
        let read = read_settings(&f.dir()).unwrap();
        assert_eq!(Settings::parse(&read.text).unwrap(), Settings::default());
        assert!(read.path.ends_with("settings.json"));
        assert!(!f.dir().exists(), "reading must not create files");
    }

    #[test]
    fn user_chosen_agent_flags_round_trip_as_written() {
        let f = Fixture::new("flags");
        let text = edited(|v| {
            let profiles = v["terminal"]["profiles"].as_array_mut().unwrap();
            profiles[2]["args"] = serde_json::json!(["--dangerously-skip-permissions"]);
            profiles.push(serde_json::json!(
                {"id": "codex-yolo", "label": "Codex (yolo)", "command": "codex", "args": ["--yolo"]}
            ));
        }) + "\r\n";
        assert_eq!(write_settings(&f.dir(), &text).unwrap().text, text);
        assert_eq!(read_settings(&f.dir()).unwrap().text, text);
        let loaded = load(&f.dir()).unwrap();
        assert_eq!(loaded.terminal.profiles[4].args, ["--yolo"]);
        assert_eq!(f.names(), ["settings.json"]);
    }

    #[test]
    fn invalid_settings_are_refused_and_keep_the_old_file() {
        let f = Fixture::new("invalid");
        let good = edited(|v| v["terminal"]["scrollback"] = 100.into());
        write_settings(&f.dir(), &good).unwrap();
        let profile = |key: &'static str, value: serde_json::Value| {
            edited(move |v| v["terminal"]["profiles"][2][key] = value)
        };
        let bad = [
            String::new(),
            "{".into(),
            "[]".into(),
            format!("{good} trailing"),
            format!("{good}{}", " ".repeat(MAX_SETTINGS)),
            edited(|v| v["version"] = 2.into()),
            edited(|v| v["extra"] = 1.into()),
            edited(|v| drop(v.as_object_mut().unwrap().remove("language"))),
            edited(|v| v["terminal"]["maxSessions"] = 9.into()),
            edited(|v| v["terminal"]["maxSessions"] = 0.into()),
            edited(|v| v["terminal"]["scrollback"] = 50_001.into()),
            edited(|v| v["terminal"]["scrollback"] = (-1).into()),
            edited(|v| v["terminal"]["profiles"] = serde_json::json!([])),
            profile("command", "calc.exe".into()),
            profile("command", "claude --flag".into()),
            profile("command", "codex".into()), // under the reserved id "claude"
            profile("id", "cmd".into()),
            profile("id", "a b".into()),
            profile("label", " ".into()),
            profile("args", "--flag".into()),
            profile("args", serde_json::json!(["%PATH%"])),
            profile("args", serde_json::json!(["a\u{0}b"])),
            profile("args", serde_json::json!(["a\rcalc"])),
            profile("args", serde_json::json!(vec!["a"; 33])),
            edited(|v| v["language"]["command"] = "".into()),
            edited(|v| v["language"]["command"] = "a\u{0}".into()),
            edited(|v| v["language"]["args"] = serde_json::json!(["a\u{0}"])),
            edited(|v| v["language"]["enabled"] = "yes".into()),
        ];
        for text in bad {
            assert!(write_settings(&f.dir(), &text).is_err(), "accepted {text}");
        }
        assert_eq!(read_settings(&f.dir()).unwrap().text, good);
        assert_eq!(f.names(), ["settings.json"]);
    }

    #[test]
    fn a_broken_file_is_reported_and_only_replaced_by_valid_settings() {
        let f = Fixture::new("broken");
        fs::create_dir(f.dir()).unwrap();
        let path = f.dir().join("settings.json");
        for broken in [&b"{oops"[..], b"\xff", &[b' '; MAX_SETTINGS + 1]] {
            fs::write(&path, broken).unwrap();
            assert!(read_settings(&f.dir())
                .unwrap_err()
                .contains("settings.json"));
            assert_eq!(fs::read(&path).unwrap(), broken);
        }
        // Notepad may add a BOM.
        fs::write(&path, format!("\u{feff}{}", edited(|_| ()))).unwrap();
        assert!(read_settings(&f.dir()).unwrap().text.starts_with('{'));
        fs::write(&path, "{oops").unwrap();
        write_settings(&f.dir(), &edited(|_| ())).unwrap();
        assert!(read_settings(&f.dir()).is_ok());
    }

    #[test]
    fn recovery_round_trips_clears_and_hides_content_in_errors() {
        let f = Fixture::new("recovery");
        assert_eq!(read_recovery(&f.dir()).unwrap().text, "");
        write_recovery(&f.dir(), "").unwrap();
        let text = r#"{"files":[{"path":"a","text":"世界\r\n"}]}"#;
        write_recovery(&f.dir(), text).unwrap();
        assert_eq!(read_recovery(&f.dir()).unwrap().text, text);
        let error = write_recovery(&f.dir(), r#"{"text": hunter2}"#).unwrap_err();
        assert!(!error.contains("hunter2"), "{error}");
        let largest = format!("\"{}\"", "x".repeat(MAX_RECOVERY - 2));
        assert!(write_recovery(&f.dir(), &format!("{largest} ")).is_err());
        assert_eq!(read_recovery(&f.dir()).unwrap().text, text);
        write_recovery(&f.dir(), &largest).unwrap();
        assert_eq!(read_recovery(&f.dir()).unwrap().text.len(), MAX_RECOVERY);
        assert_eq!(f.names(), ["recovery.json"]);
        write_recovery(&f.dir(), "").unwrap();
        assert_eq!(read_recovery(&f.dir()).unwrap().text, "");
        assert!(f.names().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused_and_files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new("links");
        let text = edited(|_| ());
        write_settings(&f.dir(), &text).unwrap();
        let path = f.dir().join("settings.json");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let repo = f.0.join("repo.json");
        fs::rename(&path, &repo).unwrap();
        std::os::unix::fs::symlink(&repo, &path).unwrap();
        assert!(read_settings(&f.dir()).is_err());
        assert!(write_settings(&f.dir(), &text).is_err());
    }

    #[test]
    fn archive_keeps_the_exact_bytes_of_unreadable_files() {
        let f = Fixture::new("archive");
        assert_eq!(archive(&f.dir(), false).unwrap(), None);
        assert!(!f.dir().exists(), "archiving nothing must not create files");
        fs::create_dir(f.dir()).unwrap();
        let mut backups = HashSet::new();
        for (recovery, name, limit) in [
            (false, "settings.json", MAX_SETTINGS),
            (true, "recovery.json", MAX_RECOVERY),
        ] {
            let path = f.dir().join(name);
            for broken in [b"{oops".to_vec(), b"\xff\0".to_vec(), vec![b' '; limit + 1]] {
                fs::write(&path, &broken).unwrap();
                let backup = PathBuf::from(archive(&f.dir(), recovery).unwrap().unwrap());
                assert!(!path.exists());
                assert!(backup.is_absolute());
                assert_eq!(backup.parent(), Some(f.dir().as_path()));
                let backup_name = backup.file_name().unwrap().to_str().unwrap();
                assert!(backup_name.starts_with(name) && backup_name.ends_with(".bak"));
                assert!(fs::read(&backup).unwrap() == broken);
                assert!(backups.insert(backup), "a backup name was reused");
            }
            assert_eq!(archive(&f.dir(), recovery).unwrap(), None);
        }
        assert_eq!(f.names().len(), 6);
    }

    #[test]
    fn archive_touches_only_the_requested_file() {
        let f = Fixture::new("archive-one");
        let text = edited(|_| ());
        write_settings(&f.dir(), &text).unwrap();
        write_recovery(&f.dir(), "[1]").unwrap();
        archive(&f.dir(), true).unwrap().unwrap();
        assert_eq!(read_settings(&f.dir()).unwrap().text, text);
        assert_eq!(read_recovery(&f.dir()).unwrap().text, "");
    }

    #[test]
    fn moving_aside_never_replaces_an_existing_file() {
        let f = Fixture::new("move");
        let (from, to) = (f.0.join("from"), f.0.join("to"));
        fs::write(&from, "new").unwrap();
        fs::write(&to, "old backup").unwrap();
        assert!(move_new(&from, &to).is_err());
        assert_eq!(fs::read(&from).unwrap(), b"new");
        assert_eq!(fs::read(&to).unwrap(), b"old backup");
    }

    #[test]
    fn checked_save_refuses_external_changes() {
        let f = Fixture::new("checked");
        let scrollback = |lines: u32| edited(|v| v["terminal"]["scrollback"] = lines.into());
        let (first, second, external) = (scrollback(1), scrollback(2), scrollback(3));
        // With no file, the defaults are what the user saw.
        assert!(write_settings_checked(&f.dir(), &first, &second).is_err());
        assert!(!f.dir().exists());
        let defaults = read_settings(&f.dir()).unwrap().text;
        let saved = write_settings_checked(&f.dir(), &first, &defaults).unwrap();
        assert_eq!(saved.text, first);
        assert!(write_settings_checked(&f.dir(), "{", &first).is_err());

        let path = f.dir().join("settings.json");
        fs::write(&path, format!("\u{feff}{external}")).unwrap();
        let error = write_settings_checked(&f.dir(), &second, &first).unwrap_err();
        assert!(error.contains("changed on disk"), "{error}");
        assert_eq!(read_settings(&f.dir()).unwrap().text, external);
        // The BOM is not part of the text that was shown.
        write_settings_checked(&f.dir(), &second, &external).unwrap();
        // Deleting the file is an external change too.
        fs::remove_file(&path).unwrap();
        assert!(write_settings_checked(&f.dir(), &first, &second).is_err());
        assert!(f.names().is_empty());
    }

    #[test]
    fn checked_save_needs_a_broken_file_archived_first() {
        let f = Fixture::new("checked-broken");
        fs::create_dir(f.dir()).unwrap();
        let path = f.dir().join("settings.json");
        fs::write(&path, "{oops").unwrap();
        let (text, defaults) = (
            edited(|_| ()),
            serde_json::to_string_pretty(&Settings::default()).unwrap() + "\n",
        );
        for expected in ["{oops", &defaults] {
            let error = write_settings_checked(&f.dir(), &text, expected).unwrap_err();
            assert!(error.contains("archive it first"), "{error}");
            assert_eq!(fs::read(&path).unwrap(), b"{oops");
        }
        let backup = archive(&f.dir(), false).unwrap().unwrap();
        write_settings_checked(&f.dir(), &text, &defaults).unwrap();
        assert_eq!(fs::read(backup).unwrap(), b"{oops");
        assert_eq!(read_settings(&f.dir()).unwrap().text, text);
    }

    #[test]
    fn only_one_of_several_concurrent_checked_saves_wins() {
        let f = Fixture::new("checked-race");
        let defaults = read_settings(&f.dir()).unwrap().text;
        let wins = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8_u32)
                .map(|n| {
                    let (dir, defaults) = (f.dir(), &defaults);
                    scope.spawn(move || {
                        let text = edited(|v| v["terminal"]["scrollback"] = n.into());
                        write_settings_checked(&dir, &text, defaults).is_ok()
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .filter(|won| *won)
                .count()
        });
        assert_eq!(wins, 1);
        assert_eq!(f.names(), ["settings.json"]);
    }

    #[test]
    fn shell_is_an_allowed_command_with_a_reserved_id() {
        let with = |id: &str, command: &str| {
            Settings::parse(&edited(|v| {
                v["terminal"]["profiles"].as_array_mut().unwrap().push(
                    serde_json::json!({"id": id, "label": "Shell", "command": command, "args": []}),
                )
            }))
        };
        assert!(with("shell", "shell").is_ok());
        assert!(with("wsl-shell", "shell").is_ok());
        assert!(with("shell", "codex").is_err());
        assert!(with("other", "/bin/sh").is_err());
        assert!(Settings::default()
            .terminal
            .profiles
            .iter()
            .all(|p| p.command != "shell"));
    }

    #[cfg(unix)]
    #[test]
    fn archive_and_checked_save_refuse_links_and_directories() {
        let f = Fixture::new("archive-links");
        fs::create_dir(f.dir()).unwrap();
        let text = edited(|_| ());
        let outside = f.0.join("outside.json");
        fs::write(&outside, &text).unwrap();
        for (recovery, name) in [(false, "settings.json"), (true, "recovery.json")] {
            let path = f.dir().join(name);
            // A dangling link must not be mistaken for a missing file.
            for target in [outside.clone(), f.0.join("missing")] {
                std::os::unix::fs::symlink(&target, &path).unwrap();
                assert!(archive(&f.dir(), recovery).is_err());
                if !recovery {
                    assert!(write_settings_checked(&f.dir(), &text, &text).is_err());
                }
                assert_eq!(fs::read_link(&path).unwrap(), target);
                fs::remove_file(&path).unwrap();
            }
            fs::create_dir(&path).unwrap();
            assert!(archive(&f.dir(), recovery).is_err());
            fs::remove_dir(&path).unwrap();
        }
        assert_eq!(fs::read_to_string(&outside).unwrap(), text);
        assert!(f.names().is_empty());
    }
}
