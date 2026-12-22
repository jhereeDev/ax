//! Guarded saves for existing workspace text files.
//!
//! Conflict detection is optimistic. The target is compared with the caller's expected bytes twice,
//! the second time immediately before the replacement, but another process can still write in the
//! remaining gap. On Windows the replaced file is kept until it has been compared as well, so such
//! an edit is reported and preserved; elsewhere it would be lost.
use crate::workspace::{Workspace, MAX_TEXT};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
};

/// Returned when the file no longer holds the expected bytes; nothing was written.
pub const CONFLICT: &str =
    "File changed on disk since it was opened. Nothing was saved; reload or copy your edits first.";

/// Serializes saves within this process; it does not exclude other programs.
static SAVING: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Staged,
    Rechecked,
}

impl Workspace {
    /// Replace an existing UTF-8 file, provided it still contains exactly `expected`.
    /// Both strings are raw file content: line endings and any BOM are never normalized.
    ///
    /// `Ok` means `text` is now the file's content. `Ok(Some(warning))` adds that the version it
    /// replaced was kept, because another program changed it or it could not be checked. `Err`
    /// means `text` was not installed.
    pub fn save(
        &self,
        relative: &str,
        expected: &str,
        text: &str,
    ) -> Result<Option<String>, String> {
        self.save_observed(relative, expected, text, |_| {})
    }

    /// `observe` lets tests act as another process at the two points where a race matters.
    fn save_observed(
        &self,
        relative: &str,
        expected: &str,
        text: &str,
        mut observe: impl FnMut(Stage),
    ) -> Result<Option<String>, String> {
        if text.len() > MAX_TEXT {
            return Err("Text exceeds the 2 MiB limit.".into());
        }
        if text.contains('\0') {
            return Err("Text containing NUL characters cannot be saved.".into());
        }
        let parts = components(relative)?;
        let _guard = SAVING.lock().unwrap_or_else(|e| e.into_inner());

        let target = locate(self.root(), &parts)?;
        let before = inspect(&target, expected)?;
        if text == expected {
            return Ok(None);
        }
        let mut staged = Staged::create(target.parent().ok_or("File has no parent directory.")?)?;
        staged.fill(text, &before)?;
        observe(Stage::Staged);

        locate(self.root(), &parts)?;
        if inspect(&target, expected)? != before {
            return Err(CONFLICT.into());
        }
        observe(Stage::Rechecked);
        replace(&target, staged, expected)
    }
}

/// Split a workspace-relative path, refusing anything Windows could interpret as another name.
/// The same rules apply on every platform so they can be tested anywhere.
fn components(relative: &str) -> Result<Vec<&str>, String> {
    if !cfg!(windows) && relative.contains('\\') {
        return Err("Backslashes are not supported in file names.".into());
    }
    let parts: Vec<&str> = relative.split(['/', '\\']).collect();
    for part in &parts {
        if part.is_empty() || matches!(*part, "." | "..") {
            return Err("Use a file path relative to the selected workspace.".into());
        }
        if part.ends_with(['.', ' '])
            || part.contains(|c: char| c.is_control() || r#"<>:"|?*"#.contains(c))
            || is_device(part)
        {
            return Err("This path contains a name Windows reserves or reinterprets.".into());
        }
        refuse_git(part)?;
    }
    Ok(parts)
}

fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return true;
    }
    let Some(port) = stem.strip_prefix("COM").or(stem.strip_prefix("LPT")) else {
        return false;
    };
    let mut chars = port.chars();
    matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
}

fn refuse_git(name: &str) -> Result<(), String> {
    if name.eq_ignore_ascii_case(".git") {
        return Err("Git metadata cannot be edited here.".into());
    }
    Ok(())
}

/// Resolve to a regular file reached only through real directories, under its real name.
fn locate(root: &Path, parts: &[&str]) -> Result<PathBuf, String> {
    for part in root.components() {
        refuse_git(&part.as_os_str().to_string_lossy())?;
    }
    let mut path = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        path.push(part);
        let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if is_link(&metadata) {
            return Err("Files reached through links or junctions cannot be saved.".into());
        }
        if index + 1 < parts.len() {
            if !metadata.is_dir() {
                return Err("Path does not lead to a file.".into());
            }
        } else if !metadata.is_file() {
            return Err("Choose a regular file.".into());
        }
    }
    // Catches a redirected root, and 8.3 short names such as GIT~1 that alias another entry.
    let real = fs::canonicalize(&path).map_err(|e| e.to_string())?;
    let inside = real
        .strip_prefix(root)
        .map_err(|_| "Path leaves the selected workspace.")?;
    let names: Vec<String> = inside
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    if names != parts.iter().map(|p| p.to_lowercase()).collect::<Vec<_>>() {
        return Err("Path is an alias of another file name.".into());
    }
    Ok(path)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

/// Identity and protection of the opened file; any difference counts as an external change.
#[derive(PartialEq)]
struct Snapshot {
    volume: u64,
    index: u64,
    links: u64,
    /// Unix mode or Windows attributes.
    mode: u32,
    #[cfg(unix)]
    owner: (u32, u32),
}

/// Check the target through a single handle. Opening for writing proves access without changing it.
fn inspect(target: &Path, expected: &str) -> Result<Snapshot, String> {
    let metadata = fs::symlink_metadata(target).map_err(|e| e.to_string())?;
    if metadata.permissions().readonly() {
        return Err("File is read-only.".into());
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(target)
        .map_err(|e| format!("File is not writable: {e}"))?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if is_link(&metadata) || !metadata.is_file() {
        return Err("Choose a regular file.".into());
    }
    let snapshot = Snapshot::of(&file, &metadata)?;
    if snapshot.links != 1 {
        return Err("Files with multiple hard links cannot be saved.".into());
    }
    let mut bytes = Vec::new();
    file.take((MAX_TEXT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_TEXT {
        return Err("File on disk exceeds the 2 MiB limit.".into());
    }
    if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
        return Err("File on disk is not UTF-8 text.".into());
    }
    if bytes != expected.as_bytes() {
        return Err(CONFLICT.into());
    }
    Ok(snapshot)
}

impl Snapshot {
    #[cfg(unix)]
    fn of(_: &File, metadata: &fs::Metadata) -> Result<Self, String> {
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            volume: metadata.dev(),
            index: metadata.ino(),
            links: metadata.nlink(),
            mode: metadata.mode() & 0o7777,
            owner: (metadata.uid(), metadata.gid()),
        })
    }

    #[cfg(windows)]
    fn of(file: &File, _: &fs::Metadata) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        // SAFETY: the handle is open and the zeroed structure is writable for the call.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error().to_string());
        }
        Ok(Self {
            volume: info.dwVolumeSerialNumber.into(),
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            links: info.nNumberOfLinks.into(),
            mode: info.dwFileAttributes,
        })
    }
}

/// A temp file this save created. It is removed on drop unless it was installed or must be kept.
struct Staged {
    path: PathBuf,
    file: Option<File>,
    owned: bool,
}

impl Staged {
    fn create(directory: &Path) -> Result<Self, String> {
        for _ in 0..8 {
            let path = directory.join(unique_name("tmp"));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        owned: true,
                    })
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Could not create a temporary file: {e}")),
            }
        }
        Err("Could not create a unique temporary file.".into())
    }

    /// Write, protect, sync and close. On Windows, ReplaceFileW merges the protection later.
    fn fill(&mut self, text: &str, original: &Snapshot) -> Result<(), String> {
        let mut file = self.file.take().ok_or("Temporary file is closed.")?;
        let failed = |e: io::Error| format!("Could not write the temporary file: {e}");
        file.write_all(text.as_bytes()).map_err(failed)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};
            let current = file.metadata().map_err(failed)?;
            if (current.uid(), current.gid()) != original.owner {
                fchown(&file, Some(original.owner.0), Some(original.owner.1))
                    .map_err(|e| format!("Could not preserve file ownership: {e}"))?;
            }
            file.set_permissions(fs::Permissions::from_mode(original.mode))
                .map_err(|e| format!("Could not preserve file permissions: {e}"))?;
        }
        #[cfg(not(unix))]
        let _ = original;
        file.sync_all().map_err(failed)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        // Windows may refuse to remove a file that is still open.
        drop(self.file.take());
        if self.owned {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn unique_name(extension: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        ".lean-ide-{}-{nanos}-{count}.{extension}",
        std::process::id()
    )
}

#[cfg(not(windows))]
fn replace(target: &Path, mut staged: Staged, _expected: &str) -> Result<Option<String>, String> {
    fs::rename(&staged.path, target).map_err(|e| format!("Could not replace the file: {e}"))?;
    staged.owned = false;
    // The new content is already installed, so a directory sync failure is not a failed save.
    if let Some(directory) = target.parent() {
        let _ = File::open(directory).and_then(|d| d.sync_all());
    }
    Ok(None)
}

/// ReplaceFileW keeps the original's ACL, attributes and alternate streams. A backup name is always
/// given: without one, a partial failure can leave no file at the target and lose the original.
#[cfg(windows)]
fn replace(target: &Path, mut staged: Staged, expected: &str) -> Result<Option<String>, String> {
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
    let backup = target.with_file_name(unique_name("bak"));
    if fs::symlink_metadata(&backup).is_ok() {
        return Err("Could not reserve a backup name. Nothing was saved.".into());
    }
    let (to, from, old) = (wide(target), wide(&staged.path), wide(&backup));
    // SAFETY: all three paths are NUL-terminated and outlive the synchronous call.
    let replaced = unsafe {
        ReplaceFileW(
            to.as_ptr(),
            from.as_ptr(),
            old.as_ptr(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced == 0 {
        let error = io::Error::last_os_error();
        // With no backup, the target was not moved by this call; if missing, it was deleted elsewhere.
        if fs::symlink_metadata(&backup).is_ok() && fs::symlink_metadata(target).is_err() {
            if let Err(restore) = move_without_overwrite(&backup, target) {
                staged.owned = false;
                return Err(format!(
                    "Save failed ({error}) and the original could not be restored ({restore}). \
                     Original: {}. Your edits: {}.",
                    backup.display(),
                    staged.path.display()
                ));
            }
        }
        return Err(format!("Could not replace the file: {error}"));
    }
    staged.owned = false;
    // The backup is the file actually replaced, including any write made after the last check.
    match fs::read(&backup) {
        Ok(bytes) if bytes == expected.as_bytes() => {
            // The save succeeded; a scanner holding the backup open must not turn it into an error.
            for _ in 0..5 {
                match fs::remove_file(&backup) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        std::thread::sleep(std::time::Duration::from_millis(20))
                    }
                    _ => break,
                }
            }
            Ok(None)
        }
        Ok(_) => Ok(Some(format!(
            "Your edits were saved, but another program changed the file at the same moment. \
             Its version was kept as {}.",
            backup.display()
        ))),
        Err(e) => Ok(Some(format!(
            "Your edits were saved, but the previous version could not be checked ({e}). \
             It was kept as {}.",
            backup.display()
        ))),
    }
}

#[cfg(windows)]
fn move_without_overwrite(from: &Path, to: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both paths are NUL-terminated and outlive the synchronous call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A disposable workspace, removed even when a test fails.
    struct Fixture {
        dir: PathBuf,
        ws: Workspace,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(unique_name("fixture"));
            fs::create_dir(&dir).unwrap();
            let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
            Self { dir, ws }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }
        fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
            fs::write(self.path(name), bytes).unwrap();
        }
        fn bytes(&self, name: &str) -> Vec<u8> {
            fs::read(self.path(name)).unwrap()
        }
        fn names(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn saves_nested_files_repeatedly_and_leaves_no_temps() {
        let f = Fixture::new();
        fs::create_dir(f.path("src")).unwrap();
        f.write("src/a.txt", "one");
        assert_eq!(f.ws.save("src/a.txt", "one", "two").unwrap(), None);
        f.ws.save("src/a.txt", "two", "").unwrap();
        f.ws.save("src/a.txt", "", "three").unwrap();
        assert_eq!(f.ws.save("src/a.txt", "three", "three").unwrap(), None);
        assert_eq!(f.bytes("src/a.txt"), b"three");
        assert_eq!(fs::read_dir(f.path("src")).unwrap().count(), 1);
    }

    #[test]
    fn stale_expected_text_preserves_external_content() {
        let f = Fixture::new();
        f.write("a.txt", "external");
        assert_eq!(f.ws.save("a.txt", "opened", "mine").unwrap_err(), CONFLICT);
        // Saving unchanged text must still report the conflict.
        assert_eq!(
            f.ws.save("a.txt", "opened", "opened").unwrap_err(),
            CONFLICT
        );
        assert_eq!(f.bytes("a.txt"), b"external");
        assert_eq!(f.names(), ["a.txt"]);
    }

    #[test]
    fn edit_during_staging_is_preserved_and_temp_removed() {
        let f = Fixture::new();
        f.write("a.txt", "opened");
        let result = f.ws.save_observed("a.txt", "opened", "mine", |stage| {
            if stage == Stage::Staged {
                assert_eq!(f.names().len(), 2, "the temp should be beside the target");
                f.write("a.txt", "external");
            }
        });
        assert_eq!(result.unwrap_err(), CONFLICT);
        assert_eq!(f.bytes("a.txt"), b"external");
        assert_eq!(f.names(), ["a.txt"]);
    }

    #[test]
    fn deletion_during_staging_does_not_recreate_the_file() {
        let f = Fixture::new();
        f.write("a.txt", "opened");
        let result = f.ws.save_observed("a.txt", "opened", "mine", |stage| {
            if stage == Stage::Staged {
                fs::remove_file(f.path("a.txt")).unwrap();
            }
        });
        assert!(result.is_err());
        assert!(f.names().is_empty());
    }

    #[test]
    fn failed_replacement_removes_the_temp() {
        let f = Fixture::new();
        f.write("a.txt", "opened");
        // A directory in the target's place makes the replacement call itself fail.
        let result = f.ws.save_observed("a.txt", "opened", "mine", |stage| {
            if stage == Stage::Rechecked {
                fs::remove_file(f.path("a.txt")).unwrap();
                fs::create_dir(f.path("a.txt")).unwrap();
            }
        });
        assert!(result.is_err());
        assert!(f.path("a.txt").is_dir());
        assert_eq!(f.names(), ["a.txt"]);
    }

    #[test]
    fn crlf_bom_and_unicode_roundtrip_exactly() {
        let f = Fixture::new();
        let before = "\u{feff}one\r\ntwo\n世界\r\n";
        let after = "\u{feff}one\r\nchanged\n世界 🦀\r\n\r\n";
        f.write("a.txt", before);
        let opened = f.ws.read("a.txt").unwrap();
        f.ws.save("a.txt", &opened, after).unwrap();
        assert_eq!(f.bytes("a.txt"), after.as_bytes());
        // Expected text that lost its BOM or CRLF is a mismatch, not an equivalent.
        for normalized in [
            after.replace("\r\n", "\n"),
            after.replacen('\u{feff}', "", 1),
        ] {
            assert_eq!(f.ws.save("a.txt", &normalized, "x").unwrap_err(), CONFLICT);
        }
        assert_eq!(f.bytes("a.txt"), after.as_bytes());
    }

    #[test]
    fn refuses_read_only_files() {
        let f = Fixture::new();
        f.write("a.txt", "one");
        let original = fs::metadata(f.path("a.txt")).unwrap().permissions();
        let mut locked = original.clone();
        locked.set_readonly(true);
        fs::set_permissions(f.path("a.txt"), locked).unwrap();
        let error = f.ws.save("a.txt", "one", "two").unwrap_err();
        fs::set_permissions(f.path("a.txt"), original).unwrap();
        assert!(error.contains("read-only"), "{error}");
        assert_eq!(f.bytes("a.txt"), b"one");
        assert_eq!(f.names(), ["a.txt"]);
    }

    #[test]
    fn enforces_text_and_size_limits() {
        let f = Fixture::new();
        f.write("a.txt", "one");
        let largest = "x".repeat(MAX_TEXT);
        let oversized = "x".repeat(MAX_TEXT + 1);
        assert!(f.ws.save("a.txt", "one", &oversized).is_err());
        assert!(f.ws.save("a.txt", "one", "nul\0").is_err());
        assert_eq!(f.bytes("a.txt"), b"one");
        f.ws.save("a.txt", "one", &largest).unwrap();
        assert_eq!(f.bytes("a.txt").len(), MAX_TEXT);

        f.write("large", &oversized);
        f.write("binary.dat", b"a\0b");
        f.write("latin1", [b'a', 0xff]);
        assert!(f.ws.save("large", &oversized, "x").is_err());
        assert!(f.ws.save("binary.dat", "a\0b", "x").is_err());
        assert!(f.ws.save("latin1", "a", "x").is_err());
        assert_eq!(f.bytes("large").len(), MAX_TEXT + 1);
        assert_eq!(f.bytes("binary.dat"), b"a\0b");
        assert_eq!(f.bytes("latin1"), [b'a', 0xff]);
    }

    #[test]
    fn refuses_unsafe_paths() {
        for path in [
            "",
            ".",
            "..",
            "../a",
            "a/../b",
            "./a",
            "/a",
            "a//b",
            "a/",
            "C:/a",
            "C:a",
            r"\\server\share\a",
            r"\\?\C:\a",
            r"..\a",
            "a.txt:stream",
            "a.txt::$DATA",
            "a.txt.",
            "a.txt ",
            "dir./a",
            "CON",
            "nul.txt",
            "dir/Aux.rs",
            "aux .txt",
            "com1",
            "LPT9.log",
            "COM¹",
            "conout$",
            "a\nb",
            "a?",
            ".git",
            ".git/config",
            "sub/.GIT/hooks/pre-commit",
            ".git./config",
            ".git::$INDEX_ALLOCATION/config",
        ] {
            assert!(components(path).is_err(), "accepted {path:?}");
        }
        for path in [
            "a",
            ".gitignore",
            ".github/ci.yml",
            "com10",
            "console.rs",
            "auxiliary/a b.txt",
            "a..b",
            "世界.txt",
        ] {
            assert!(components(path).is_ok(), "refused {path:?}");
        }
    }

    #[test]
    fn refuses_missing_directories_and_git_metadata() {
        let f = Fixture::new();
        fs::create_dir_all(f.path(".git/hooks")).unwrap();
        f.write(".git/config", "one");
        f.write(".git/hooks/a", "one");
        f.write("file", "one");
        for path in [
            "new.txt",
            "none/new.txt",
            ".git/config",
            // The 8.3 alias of .git, where the volume generates one; otherwise it is missing.
            "GIT~1/config",
            "file/child",
        ] {
            assert!(f.ws.save(path, "one", "two").is_err(), "saved {path}");
        }
        assert!(f.ws.save("new.txt", "", "two").is_err());
        fs::create_dir(f.path("folder")).unwrap();
        assert!(f.ws.save("folder", "", "two").is_err());
        // Opening the metadata directory itself as the workspace is not a way around this.
        let inner = Workspace::open(f.path(".git/hooks").to_str().unwrap()).unwrap();
        assert!(inner.save("a", "one", "two").is_err());
        assert_eq!(f.bytes(".git/config"), b"one");
        assert_eq!(f.bytes(".git/hooks/a"), b"one");
        assert_eq!(f.names(), [".git", "file", "folder"]);
    }

    #[test]
    fn refuses_hard_links() {
        let f = Fixture::new();
        f.write("a.txt", "one");
        fs::hard_link(f.path("a.txt"), f.path("b.txt")).unwrap();
        let error = f.ws.save("a.txt", "one", "two").unwrap_err();
        assert!(error.contains("hard links"), "{error}");
        assert_eq!(f.bytes("b.txt"), b"one");
        assert_eq!(f.names(), ["a.txt", "b.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_inside_and_outside_the_workspace() {
        use std::os::unix::fs::symlink;
        let (f, outside) = (Fixture::new(), Fixture::new());
        outside.write("a.txt", "one");
        fs::create_dir(f.path("real")).unwrap();
        f.write("real/a.txt", "one");
        symlink(outside.path("a.txt"), f.path("file-out")).unwrap();
        symlink(&outside.dir, f.path("dir-out")).unwrap();
        symlink("real/a.txt", f.path("file-in")).unwrap();
        symlink("real", f.path("dir-in")).unwrap();
        for path in ["file-out", "dir-out/a.txt", "file-in", "dir-in/a.txt"] {
            assert!(f.ws.save(path, "one", "two").is_err(), "saved {path}");
        }
        assert_eq!(outside.bytes("a.txt"), b"one");
        assert_eq!(f.bytes("real/a.txt"), b"one");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_swapped_in_during_staging_is_refused() {
        let (f, outside) = (Fixture::new(), Fixture::new());
        f.write("a.txt", "one");
        outside.write("a.txt", "one");
        let result = f.ws.save_observed("a.txt", "one", "two", |stage| {
            if stage == Stage::Staged {
                fs::remove_file(f.path("a.txt")).unwrap();
                std::os::unix::fs::symlink(outside.path("a.txt"), f.path("a.txt")).unwrap();
            }
        });
        assert!(result.is_err());
        assert_eq!(outside.bytes("a.txt"), b"one");
        assert_eq!(f.names(), ["a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn preserves_unix_mode() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new();
        for mode in [0o755, 0o600, 0o666] {
            f.write("a.sh", "one");
            fs::set_permissions(f.path("a.sh"), fs::Permissions::from_mode(mode)).unwrap();
            f.ws.save("a.sh", "one", "two").unwrap();
            let saved = fs::metadata(f.path("a.sh")).unwrap().permissions().mode();
            assert_eq!(saved & 0o7777, mode);
        }
    }

    #[cfg(windows)]
    fn run(program: &str, args: &[&std::ffi::OsStr]) -> Vec<u8> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{program}: {output:?}");
        output.stdout
    }

    #[cfg(windows)]
    #[test]
    fn preserves_windows_acl_attributes_and_streams() {
        use std::os::windows::fs::MetadataExt;
        let f = Fixture::new();
        f.write("a.txt", "one");
        f.write("a.txt:note", "stream");
        let path = f.path("a.txt");
        // An explicit entry for the built-in Guests group, by SID so any display language works.
        run(
            "icacls",
            &[
                path.as_os_str(),
                "/grant".as_ref(),
                "*S-1-5-32-546:(R)".as_ref(),
            ],
        );
        run("attrib", &["+H".as_ref(), path.as_os_str()]);
        let acl = run("icacls", &[path.as_os_str()]);
        let attributes = fs::metadata(&path).unwrap().file_attributes();
        f.ws.save("a.txt", "one", "two").unwrap();
        assert_eq!(f.bytes("a.txt"), b"two");
        assert_eq!(run("icacls", &[path.as_os_str()]), acl);
        assert_eq!(fs::metadata(&path).unwrap().file_attributes(), attributes);
        assert_eq!(f.bytes("a.txt:note"), b"stream");
        assert_eq!(f.names(), ["a.txt"]);
    }

    #[cfg(windows)]
    #[test]
    fn refuses_junctions() {
        let (f, outside) = (Fixture::new(), Fixture::new());
        outside.write("a.txt", "one");
        let link = f.path("link");
        run(
            "cmd",
            &[
                "/D".as_ref(),
                "/C".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                link.as_os_str(),
                outside.dir.as_os_str(),
            ],
        );
        let result = f.ws.save("link/a.txt", "one", "two");
        fs::remove_dir(&link).unwrap();
        assert!(result.is_err());
        assert_eq!(outside.bytes("a.txt"), b"one");
    }

    #[cfg(windows)]
    #[test]
    fn write_after_the_last_check_is_reported_and_kept() {
        let f = Fixture::new();
        f.write("a.txt", "opened");
        let warning =
            f.ws.save_observed("a.txt", "opened", "mine", |stage| {
                if stage == Stage::Rechecked {
                    f.write("a.txt", "external");
                }
            })
            .unwrap()
            .expect("the displaced version should be reported");
        assert!(warning.contains("another program"), "{warning}");
        assert_eq!(f.bytes("a.txt"), b"mine");
        let names = f.names();
        assert_eq!(names.len(), 2, "{names:?}");
        let backup = names.iter().find(|n| n.ends_with(".bak")).unwrap();
        assert_eq!(f.bytes(backup), b"external");
        assert!(warning.contains(backup.as_str()), "{warning}");
        // The save counted, so the saved text is the baseline for the next one.
        assert_eq!(f.ws.save("a.txt", "mine", "next").unwrap(), None);
    }

    #[cfg(windows)]
    #[test]
    fn deletion_after_the_last_check_leaves_nothing_behind() {
        let f = Fixture::new();
        f.write("a.txt", "opened");
        let result = f.ws.save_observed("a.txt", "opened", "mine", |stage| {
            if stage == Stage::Rechecked {
                fs::remove_file(f.path("a.txt")).unwrap();
            }
        });
        assert!(result.is_err());
        assert!(f.names().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn restoring_the_original_never_overwrites() {
        let f = Fixture::new();
        f.write("backup", "original");
        f.write("a.txt", "newer");
        assert!(move_without_overwrite(&f.path("backup"), &f.path("a.txt")).is_err());
        assert_eq!(f.bytes("a.txt"), b"newer");
        fs::remove_file(f.path("a.txt")).unwrap();
        move_without_overwrite(&f.path("backup"), &f.path("a.txt")).unwrap();
        assert_eq!(f.bytes("a.txt"), b"original");
        assert_eq!(f.names(), ["a.txt"]);
    }
}
