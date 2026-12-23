//! Workspace search, file management, image/PDF reads, Git staging and change notification.
//!
//! Every path is workspace-relative and is refused if it passes through a link, junction or Git
//! metadata. Paths are checked and then used by name, so another process that swaps a parent
//! directory in between is not caught. Moves never overwrite, even in that gap.
use crate::workspace::{Workspace, MAX_TEXT};
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

/// Workspace trash. This is an ordinary folder, not the operating system's recycle bin.
pub const TRASH: &str = ".lean-ide-trash";
pub const MAX_IMAGE: usize = 10 * 1024 * 1024;

const MAX_MATCHES: usize = 300;
const MAX_FILES: usize = 5000;
const MAX_DIRECTORIES: usize = 20_000;
const MAX_SEARCH_BYTES: usize = 128 * 1024 * 1024;
const MAX_QUERY: usize = 256;
const EXCERPT: usize = 240;
const EXCERPT_LEAD: usize = 60;

const GIT_TIMEOUT: Duration = Duration::from_secs(60);
const QUIET: Duration = Duration::from_millis(150);
/// Longest wait after the first change, leaving margin below the one-second contract.
const MAX_LATENCY: Duration = Duration::from_millis(750);
/// Most paths reported per callback. A larger burst is reported as "unknown".
const MAX_CHANGED: usize = 2000;

// ---------------------------------------------------------------------------------------------
// Paths

/// Split a workspace-relative path, refusing anything Windows could interpret as another name.
/// Same rules as `editing.rs`, applied on every platform so they can be tested anywhere.
fn components(relative: &str) -> Result<Vec<&str>, String> {
    if !cfg!(windows) && relative.contains('\\') {
        return Err("Backslashes are not supported in file names.".into());
    }
    let parts: Vec<&str> = relative.split(['/', '\\']).collect();
    for part in &parts {
        if part.is_empty() || matches!(*part, "." | "..") {
            return Err("Use a path relative to the selected workspace, not its root.".into());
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
        return Err("Git metadata cannot be changed here.".into());
    }
    Ok(())
}

fn is_trash(name: &str) -> bool {
    name.eq_ignore_ascii_case(TRASH)
}

fn refuse_trash(parts: &[&str]) -> Result<(), String> {
    if parts.iter().any(|p| is_trash(p)) {
        return Err("The workspace trash is managed by AX.".into());
    }
    Ok(())
}

/// Resolve an existing entry reached only through real directories, under its real name.
/// No parts means the root itself.
fn locate(root: &Path, parts: &[&str]) -> Result<(PathBuf, fs::Metadata), String> {
    for part in root.components() {
        refuse_git(&part.as_os_str().to_string_lossy())?;
    }
    let mut path = root.to_path_buf();
    let mut metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    for part in parts {
        if !metadata.is_dir() {
            return Err("Part of this path is not a directory.".into());
        }
        path.push(part);
        metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if is_link(&metadata) {
            return Err("Links and junctions are not supported here.".into());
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
    Ok((path, metadata))
}

/// Where a new entry would go. Its parent must already exist; whether the name is free is decided
/// by the operation itself, never by a check beforehand.
fn destination(root: &Path, parts: &[&str]) -> Result<PathBuf, String> {
    let (name, parents) = parts.split_last().ok_or("Enter a file name.")?;
    let (parent, metadata) =
        locate(root, parents).map_err(|e| format!("Destination folder is not usable: {e}"))?;
    if !metadata.is_dir() {
        return Err("Destination folder is not a directory.".into());
    }
    Ok(parent.join(name))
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

/// Read a regular file without following a link in the last component.
/// `Ok(None)` means it holds more than `limit` bytes.
fn read_bounded(path: &Path, limit: usize) -> Result<Option<Vec<u8>>, String> {
    let mut options = OpenOptions::new();
    options.read(true);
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
    let file = options.open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if is_link(&metadata) || !metadata.is_file() {
        return Err("Choose a regular file.".into());
    }
    if metadata.len() > limit as u64 {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((limit + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok((bytes.len() <= limit).then_some(bytes))
}

// ---------------------------------------------------------------------------------------------
// Search

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchMatch {
    /// Workspace-relative, with forward slashes.
    pub path: String,
    /// 1-based.
    pub line: usize,
    /// 1-based, in UTF-16 units like JavaScript strings. A leading BOM is not counted.
    pub column: usize,
    /// The matching line, or an excerpt around the match when the line is long.
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct SearchResults {
    pub matches: Vec<SearchMatch>,
    /// A limit was reached, so there may be more matches. Skipped files do not set this.
    pub truncated: bool,
}

#[derive(Clone, Copy)]
struct Limits {
    matches: usize,
    files: usize,
    directories: usize,
    bytes: usize,
}

const LIMITS: Limits = Limits {
    matches: MAX_MATCHES,
    files: MAX_FILES,
    directories: MAX_DIRECTORIES,
    bytes: MAX_SEARCH_BYTES,
};

/// Find `query` literally, ignoring case. Files come before subdirectories, each sorted by name, so
/// the same tree always gives the same results. Binary, non-UTF-8, unreadable and over-2 MiB files
/// are skipped, as are links and generated directories.
pub fn search(ws: &Workspace, query: &str) -> Result<SearchResults, String> {
    search_within(ws, query, LIMITS)
}

fn search_within(ws: &Workspace, query: &str, limits: Limits) -> Result<SearchResults, String> {
    if query.is_empty() {
        return Err("Enter text to search for.".into());
    }
    if query.chars().count() > MAX_QUERY || query.contains(['\n', '\r', '\0']) {
        return Err(format!(
            "Search for a single line of at most {MAX_QUERY} characters."
        ));
    }
    locate(ws.root(), &[])?;
    let needle = Needle::new(query);
    let mut found = SearchResults {
        matches: Vec::new(),
        truncated: false,
    };
    let (mut files, mut directories, mut bytes) = (0, 0, 0);
    let mut pending = vec![(ws.root().to_path_buf(), String::new())];
    while let Some((directory, prefix)) = pending.pop() {
        if directories == limits.directories {
            found.truncated = true;
            break;
        }
        directories += 1;
        let Ok(items) = fs::read_dir(&directory) else {
            continue;
        };
        let (mut texts, mut children) = (Vec::new(), Vec::new());
        for item in items.flatten() {
            // Not followed: this describes the entry itself.
            let Ok(metadata) = item.metadata() else {
                continue;
            };
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if is_link(&metadata) || always_ignored(&name) {
                continue;
            }
            if metadata.is_dir() {
                if !generated(&name) {
                    children.push(name);
                }
            } else if metadata.is_file() {
                texts.push(name);
            }
        }
        texts.sort();
        children.sort_by(|a, b| b.cmp(a)); // The stack pops the last one first.
        for name in texts {
            if files == limits.files || bytes >= limits.bytes {
                found.truncated = true;
                return Ok(found);
            }
            files += 1;
            let Ok(Some(content)) = read_bounded(&directory.join(&name), MAX_TEXT) else {
                continue;
            };
            bytes += content.len();
            if content.contains(&0) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&content) else {
                continue;
            };
            if !needle.collect(text, &format!("{prefix}{name}"), limits.matches, &mut found) {
                return Ok(found);
            }
        }
        for name in children {
            pending.push((directory.join(&name), format!("{prefix}{name}/")));
        }
    }
    Ok(found)
}

/// Never searched or watched, whether file or directory. `.git` is a file in linked worktrees.
fn always_ignored(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git") || is_trash(name)
}

/// Directories of dependencies and build output. A regular file with such a name is not ignored.
fn generated(name: &str) -> bool {
    ["node_modules", "target", ".tools", "dist", "build"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
}

struct Needle {
    lower: Vec<char>,
    /// Set for ASCII queries, which can use a byte comparison on ASCII lines.
    ascii: Option<Vec<u8>>,
}

impl Needle {
    fn new(query: &str) -> Self {
        Self {
            lower: query.chars().flat_map(char::to_lowercase).collect(),
            ascii: query.is_ascii().then(|| query.as_bytes().to_vec()),
        }
    }

    /// Add matches from one file; false once the limit is exceeded and the search must stop.
    fn collect(&self, text: &str, path: &str, limit: usize, found: &mut SearchResults) -> bool {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut number = 0;
        // CRLF, LF and a lone CR each end a line, as in the editor.
        for chunk in text.split('\n') {
            for line in chunk.strip_suffix('\r').unwrap_or(chunk).split('\r') {
                number += 1;
                let ascii = line.is_ascii();
                let mut from = 0;
                while let Some((start, end)) = self.find(line, from, ascii) {
                    if found.matches.len() == limit {
                        found.truncated = true;
                        return false;
                    }
                    found.matches.push(SearchMatch {
                        path: path.into(),
                        line: number,
                        column: line[..start].encode_utf16().count() + 1,
                        text: excerpt(line, start),
                    });
                    from = end;
                }
            }
        }
        true
    }

    /// Byte range of the next match at or after `from`, always on character boundaries.
    fn find(&self, line: &str, from: usize, ascii: bool) -> Option<(usize, usize)> {
        if ascii {
            // An ASCII line cannot contain a match for a query with other characters.
            let query = self.ascii.as_ref()?;
            return line.as_bytes()[from..]
                .windows(query.len())
                .position(|w| w.eq_ignore_ascii_case(query))
                .map(|at| (from + at, from + at + query.len()));
        }
        line[from..].char_indices().find_map(|(offset, _)| {
            let start = from + offset;
            self.matches_at(&line[start..])
                .map(|length| (start, start + length))
        })
    }

    fn matches_at(&self, rest: &str) -> Option<usize> {
        let mut wanted = self.lower.iter();
        for (offset, c) in rest.char_indices() {
            for lower in c.to_lowercase() {
                if wanted.next() != Some(&lower) {
                    return None;
                }
            }
            if wanted.as_slice().is_empty() {
                return Some(offset + c.len_utf8());
            }
        }
        None
    }
}

fn excerpt(line: &str, at: usize) -> String {
    if line.chars().nth(EXCERPT).is_none() {
        return line.into();
    }
    let start = line[..at]
        .char_indices()
        .rev()
        .nth(EXCERPT_LEAD - 1)
        .map_or(0, |(i, _)| i);
    let rest = &line[start..];
    let end = rest.char_indices().nth(EXCERPT).map(|(i, _)| i);
    format!(
        "{}{}{}",
        if start > 0 { "…" } else { "" },
        &rest[..end.unwrap_or(rest.len())],
        if end.is_some() { "…" } else { "" }
    )
}

// ---------------------------------------------------------------------------------------------
// File management

/// Create an empty file or directory. The parent must exist and nothing is ever overwritten.
pub fn create(ws: &Workspace, path: &str, directory: bool) -> Result<(), String> {
    let parts = components(path)?;
    refuse_trash(&parts)?;
    let target = destination(ws.root(), &parts)?;
    let result = if directory {
        fs::create_dir(&target)
    } else {
        // create_new fails on any existing entry, including a dangling link.
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map(drop)
    };
    result.map_err(|e| describe("Could not create this entry", e))
}

/// Rename or move a file or directory within the workspace without overwriting anything.
/// `from` may be an item inside the workspace trash, which is how trashed items are recovered.
pub fn rename(ws: &Workspace, from: &str, to: &str) -> Result<(), String> {
    let source = components(from)?;
    let target = components(to)?;
    let recovering = is_trash(source[0]) && source.len() >= 3;
    if !recovering {
        refuse_trash(&source)?;
    }
    refuse_trash(&target)?;
    let (source_path, metadata) = locate(ws.root(), &source)?;
    refuse_special(&metadata)?;
    if target.len() > source.len()
        && source
            .iter()
            .zip(&target)
            .all(|(a, b)| a == b || (cfg!(windows) && a.to_lowercase() == b.to_lowercase()))
    {
        return Err("A folder cannot be moved into itself.".into());
    }
    let target_path = destination(ws.root(), &target)?;
    move_new(&source_path, &target_path).map_err(|e| describe("Could not rename", e))?;
    if recovering && source.len() == 3 {
        // Drop the item's own trash folder. This only succeeds when it is empty.
        if let Some(slot) = source_path.parent() {
            let _ = fs::remove_dir(slot);
        }
    }
    Ok(())
}

/// Move an entry to `.lean-ide-trash/<unique>/<original name>` and return that relative path.
/// Nothing is deleted; pass the result to `rename` to recover the item.
pub fn trash(ws: &Workspace, path: &str) -> Result<String, String> {
    let parts = components(path)?;
    refuse_trash(&parts)?;
    let (source, metadata) = locate(ws.root(), &parts)?;
    refuse_special(&metadata)?;
    let name = *parts.last().ok_or("Choose a file or folder.")?;
    let bin = trash_directory(ws.root())?;
    for _ in 0..8 {
        let unique = unique_name();
        let slot = bin.join(&unique);
        match fs::create_dir(&slot) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(describe("Could not prepare the workspace trash", e)),
        }
        if let Err(e) = move_new(&source, &slot.join(name)) {
            let _ = fs::remove_dir(&slot);
            return Err(describe(
                "Could not move this entry to the workspace trash",
                e,
            ));
        }
        return Ok(format!("{TRASH}/{unique}/{name}"));
    }
    Err("Could not create a unique trash folder.".into())
}

fn trash_directory(root: &Path) -> Result<PathBuf, String> {
    match fs::create_dir(root.join(TRASH)) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            return Err(describe("Could not create the workspace trash", e))
        }
        _ => {}
    }
    let (bin, metadata) = locate(root, &[TRASH])
        .map_err(|e| format!("The workspace trash folder is not usable: {e}"))?;
    if !metadata.is_dir() {
        return Err("The workspace trash is not a directory.".into());
    }
    // Keeps trashed files out of Git status and commits. Cosmetic, so failure is not an error.
    if let Ok(mut file) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(bin.join(".gitignore"))
    {
        let _ = file.write_all(b"*\n");
    }
    Ok(bin)
}

fn refuse_special(metadata: &fs::Metadata) -> Result<(), String> {
    if metadata.is_file() || metadata.is_dir() {
        return Ok(());
    }
    Err("Only files and folders can be moved.".into())
}

fn unique_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos}-{}-{count}", std::process::id())
}

fn describe(action: &str, error: io::Error) -> String {
    if error.kind() == io::ErrorKind::AlreadyExists {
        return "An entry with this name already exists. Nothing was changed.".into();
    }
    format!("{action}: {error}")
}

/// Flags 0 means no overwrite and no copy to another volume. Case-only renames are allowed.
#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both paths are NUL-terminated and outlive the synchronous call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from_c = CString::new(from.as_os_str().as_bytes())?;
    let to_c = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and outlive the synchronous call.
    // Call the kernel directly: musl does not expose a renameat2 wrapper.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        // The filesystem or kernel has no RENAME_NOREPLACE.
        Some(libc::EINVAL | libc::ENOSYS) => link_new(from, to),
        _ => Err(error),
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    link_new(from, to)
}

/// Files only: a hard link refuses an existing name, unlike rename. Both names exist briefly.
#[cfg(unix)]
fn link_new(from: &Path, to: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(from)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "this filesystem cannot move folders without risking an overwrite",
        ));
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from).inspect_err(|_| {
        // The original name is still there, so only the extra one is removed.
        let _ = fs::remove_file(to);
    })
}

// ---------------------------------------------------------------------------------------------
// Images and PDF

#[derive(Debug, Serialize)]
pub struct ImageData {
    pub mime: String,
    /// Raw file content, for a frontend Blob URL.
    pub bytes: Vec<u8>,
}

/// Read a PNG, JPEG, GIF, WebP, ICO or PDF of at most 10 MiB. The type comes from the content, not
/// the extension. SVG is text and is refused here.
pub fn image(ws: &Workspace, path: &str) -> Result<ImageData, String> {
    let (target, _) = locate(ws.root(), &components(path)?)?;
    let bytes =
        read_bounded(&target, MAX_IMAGE)?.ok_or("File exceeds the 10 MiB preview limit.")?;
    let mime = sniff(&bytes).ok_or("Not a PNG, JPEG, GIF, WebP, ICO or PDF file.")?;
    Ok(ImageData {
        mime: mime.into(),
        bytes,
    })
}

fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"%PDF-") {
        Some("application/pdf")
    } else if is_icon(bytes) {
        Some("image/x-icon")
    } else {
        None
    }
}

/// The ICO signature is only four common bytes, so the first directory entry is checked as well.
fn is_icon(bytes: &[u8]) -> bool {
    let word = |at: usize| -> Option<usize> {
        let b = bytes.get(at..at + 4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let (Some(size), Some(offset)) = (word(14), word(18)) else {
        return false;
    };
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    bytes.starts_with(&[0, 0, 1, 0])
        && count > 0
        && size > 0
        && offset >= 6 + 16 * count
        && offset
            .checked_add(size)
            .is_some_and(|end| end <= bytes.len())
}

// ---------------------------------------------------------------------------------------------
// Git staging

/// Stage or unstage one path. Deleted files can be staged. Unstaging needs an initial commit.
const CHANGED_SINCE_REVIEW: &str =
    "The file changed after you opened this review. Check the new diff first.";

/// Save text that has no file of its own into a new workspace Trash folder.
fn keep_text(ws: &Workspace, literal: &str, text: &str) -> Result<String, String> {
    let name = format!("{}.staged", literal.rsplit('/').next().unwrap_or("file"));
    let bin = trash_directory(ws.root())?;
    let unique = unique_name();
    let slot = bin.join(&unique);
    fs::create_dir(&slot).map_err(|e| describe("Could not prepare the workspace trash", e))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(slot.join(&name))
        .map_err(|e| describe("Could not keep the staged version", e))?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| describe("Could not keep the staged version", e))?;
    Ok(format!("{TRASH}/{unique}/{name}"))
}

/// Stage exactly what was reviewed, or refuse.
pub fn git_accept(ws: &Workspace, path: &str, expected: &str) -> Result<(), String> {
    if ws.compare(path)?.review != expected {
        return Err(CHANGED_SINCE_REVIEW.into());
    }
    git_stage(ws, path, true)
}

pub fn git_stage(ws: &Workspace, path: &str, staged: bool) -> Result<(), String> {
    let parts = components(path)?;
    refuse_trash(&parts)?;
    // A deleted path cannot be resolved, so check as much of it as still exists.
    let mut existing = parts.len();
    while existing > 0 {
        let prefix: PathBuf = parts[..existing].iter().collect();
        match fs::symlink_metadata(ws.root().join(prefix)) {
            Ok(_) => break,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                existing -= 1
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    locate(ws.root(), &parts[..existing])?;
    let literal = parts.join("/");
    if staged {
        return git(ws.root(), &["add", "--", &literal]);
    }
    git(ws.root(), &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map_err(|_| "Unstaging requires a Git repository with an initial commit.")?;
    git(ws.root(), &["restore", "--staged", "--", &literal])
}

/// Put one file back to its HEAD version. The current content goes to the workspace Trash first, so
/// a revert can always be undone. Returns the Trash path, or `None` when the file was deleted.
pub fn git_revert(ws: &Workspace, path: &str, expected: &str) -> Result<Option<String>, String> {
    let parts = components(path)?;
    refuse_trash(&parts)?;
    let literal = parts.join("/");
    let status = ws
        .changes()?
        .into_iter()
        .find(|c| c.path == literal)
        .map(|c| c.status)
        .ok_or("This file has no changes to revert.")?;
    // The user approved a specific diff. An agent may have written or staged the file since then.
    let seen = ws.compare(&literal)?;
    if seen.review != expected {
        return Err(CHANGED_SINCE_REVIEW.into());
    }
    // A staged version that differs from the file on disk exists nowhere else, so keep it as well.
    let staged = ws
        .staged(&literal)?
        .filter(|text| *text != seen.current && *text != seen.original);
    let staged = match staged {
        Some(text) => Some(keep_text(ws, &literal, &text)?),
        None => None,
    };
    let exists = fs::symlink_metadata(ws.root().join(&literal)).is_ok();
    let untracked = status == "??";
    let added = status.starts_with('A');
    let kept = if exists { Some(trash(ws, path)?) } else { None };
    let result = if untracked {
        Ok(())
    } else if added {
        git(ws.root(), &["restore", "--staged", "--", &literal])
    } else {
        git(
            ws.root(),
            &["restore", "--source=HEAD", "--staged", "--worktree", "--", &literal],
        )
    };
    if let Err(error) = result {
        // Leave the user where they started when Git refuses.
        if let Some(kept) = &kept {
            if fs::symlink_metadata(ws.root().join(&literal)).is_err() {
                let _ = move_new(&ws.root().join(kept), &ws.root().join(&literal));
            } else {
                return Err(format!("{error} Your version is kept at {kept}."));
            }
        }
        return Err(error);
    }
    Ok(kept.or(staged))
}

fn git(root: &Path, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dunce::simplified(root))
        .args([
            "--no-pager",
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start Git: {e}"))?;
    let mut stderr = child.stderr.take().ok_or("Git stderr unavailable")?;
    let (sender, message) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut bytes);
        let _ = sender.send(bytes);
        // Keep draining so that Git never blocks on a full pipe.
        let _ = io::copy(&mut stderr, &mut io::sink());
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < GIT_TIMEOUT => thread::sleep(Duration::from_millis(10)),
            outcome => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(match outcome {
                    Err(e) => e.to_string(),
                    _ => "Git took longer than 60 seconds and was stopped. If later commands \
                          report index.lock, remove it once no Git process is running."
                        .into(),
                });
            }
        }
    };
    if status.success() {
        return Ok(());
    }
    // A helper process could still hold the pipe, so do not wait for it indefinitely.
    let bytes = message
        .recv_timeout(Duration::from_secs(1))
        .unwrap_or_default();
    let detail = String::from_utf8_lossy(&bytes);
    Err(format!("Git command failed. {}", detail.trim())
        .trim_end()
        .into())
}

// ---------------------------------------------------------------------------------------------
// Watching

/// Keeps a workspace watch alive. After it is dropped no new callback starts, although one that is
/// already running may still finish. Dropping never waits, so it is safe while holding a lock.
pub struct WatchHandle {
    stopped: Arc<AtomicBool>,
    wake: SyncSender<()>,
    _watcher: RecommendedWatcher,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        // If the channel is full, the worker is about to wake up anyway.
        let _ = self.wake.try_send(());
    }
}

/// Call `callback` on a background thread after the workspace changes. Bursts are combined: it runs
/// once changes pause for 150 ms, and at least every 750 ms while they continue. It carries no
/// details, and nothing runs while the workspace is idle.
pub fn watch(ws: &Workspace, callback: impl Fn() + Send + 'static) -> Result<WatchHandle, String> {
    watch_paths(ws, move |_| callback())
}

/// Like `watch`, but reports what changed as sorted, distinct workspace-relative paths with `/`.
///
/// - **An empty list means the paths are unknown**: events were lost or there were over 2,000. Treat
///   everything as possibly changed.
/// - A path may be created, changed or gone; look at the disk to find out. A rename gives both names.
/// - A folder that is moved or deleted may be reported without the files in it. `.` is the workspace
///   itself.
pub fn watch_paths(
    ws: &Workspace,
    callback: impl Fn(Vec<String>) + Send + 'static,
) -> Result<WatchHandle, String> {
    locate(ws.root(), &[])?;
    // One slot is enough: a full channel already means "something changed".
    let (wake, changes) = mpsc::sync_channel(1);
    let stopped = Arc::new(AtomicBool::new(false));
    let root = ws.root().to_path_buf();
    let sender = wake.clone();
    let pending = Arc::new(Mutex::new(Changed::default()));
    let collected = pending.clone();
    let mut watcher = RecommendedWatcher::new(
        move |event: notify::Result<notify::Event>| {
            let Ok(mut changed) = collected.lock() else {
                return;
            };
            match event {
                Ok(event) if !relevant(&root, &event) => return,
                Ok(event) => changed.add(&root, &event),
                // Errors can mean lost events.
                Err(_) => changed.lose_track(),
            }
            drop(changed);
            let _ = sender.try_send(());
        },
        Config::default().with_follow_symlinks(false),
    )
    .map_err(|e| format!("Could not watch the workspace: {e}"))?;
    watcher
        .watch(ws.root(), RecursiveMode::Recursive)
        .map_err(|e| format!("Could not watch the workspace: {e}"))?;
    let flag = stopped.clone();
    thread::Builder::new()
        .name("workspace-watch".into())
        .spawn(move || forward(&changes, &flag, &pending, callback))
        .map_err(|e| e.to_string())?;
    Ok(WatchHandle {
        stopped,
        wake,
        _watcher: watcher,
    })
}

/// Changes since the last callback.
#[derive(Default)]
struct Changed {
    paths: BTreeSet<String>,
    unknown: bool,
}

impl Changed {
    fn lose_track(&mut self) {
        self.unknown = true;
        self.paths.clear();
    }

    /// Record a relevant event.
    fn add(&mut self, root: &Path, event: &notify::Event) {
        if event.need_rescan() || event.paths.is_empty() {
            self.lose_track();
        }
        let content_only = content_only(event);
        for path in &event.paths {
            if self.unknown {
                return;
            }
            if ignored(root, path, content_only) {
                continue;
            }
            match relative(root, path) {
                Some(path) => self.paths.insert(path),
                None => return self.lose_track(),
            };
            if self.paths.len() > MAX_CHANGED {
                self.lose_track();
            }
        }
    }
}

/// `None` if the path is outside the workspace or cannot be written as text.
fn relative(root: &Path, path: &Path) -> Option<String> {
    let names: Option<Vec<_>> = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect();
    let names = names?;
    Some(if names.is_empty() {
        ".".into()
    } else {
        names.join("/")
    })
}

fn forward(
    changes: &Receiver<()>,
    stopped: &AtomicBool,
    pending: &Mutex<Changed>,
    callback: impl Fn(Vec<String>),
) {
    while changes.recv().is_ok() {
        let deadline = Instant::now() + MAX_LATENCY;
        loop {
            if stopped.load(Ordering::Acquire) {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            match changes.recv_timeout(left.min(QUIET)) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if stopped.load(Ordering::Acquire) {
            return;
        }
        let Ok(changed) = pending.lock().map(|mut p| std::mem::take(&mut *p)) else {
            return;
        };
        // A wake-up can arrive after its change was already reported with the previous batch.
        if changed.unknown || !changed.paths.is_empty() {
            callback(changed.paths.into_iter().collect());
        }
    }
}

fn relevant(root: &Path, event: &notify::Event) -> bool {
    // Reads must not count, or refreshing after a callback would trigger the next one.
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    if event.need_rescan() || event.paths.is_empty() {
        return true;
    }
    let content_only = content_only(event);
    event
        .paths
        .iter()
        .any(|path| !ignored(root, path, content_only))
}

/// True unless the event creates, removes or renames something.
fn content_only(event: &notify::Event) -> bool {
    use notify::event::ModifyKind;
    matches!(
        event.kind,
        EventKind::Any
            | EventKind::Other
            | EventKind::Modify(
                ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_) | ModifyKind::Other
            )
    )
}

fn ignored(root: &Path, path: &Path, content_only: bool) -> bool {
    let Ok(inside) = path.strip_prefix(root) else {
        return false;
    };
    // Whatever changed in a directory is reported under its own name. Windows also reports the
    // directory, sometimes only once it is listed, so a refresh would cause another refresh.
    if content_only && path.is_dir() {
        return true;
    }
    let names: Vec<_> = inside
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    let Some((last, parents)) = names.split_last() else {
        return false;
    };
    // Creating, removing or renaming a build directory itself still matters to the file list.
    always_ignored(last) || parents.iter().any(|n| always_ignored(n) || generated(n))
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
            let dir = std::env::temp_dir().join(format!("lean-ide-services-{}", unique_name()));
            fs::create_dir(&dir).unwrap();
            let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
            Self { dir, ws }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.join(name)
        }
        fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fn text(&self, name: &str) -> String {
            fs::read_to_string(self.path(name)).unwrap()
        }
        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .current_dir(&self.dir)
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap()
        }
        fn repository(&self) {
            self.git(&["init", "-q"]);
            self.git(&["config", "user.email", "test@example.invalid"]);
            self.git(&["config", "user.name", "Test"]);
        }
        fn found(&self, query: &str) -> Vec<(String, usize, usize)> {
            search(&self.ws, query)
                .unwrap()
                .matches
                .into_iter()
                .map(|m| (m.path, m.line, m.column))
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// Paths no service may accept.
    const BAD: &[&str] = &[
        "",
        ".",
        "..",
        "../x",
        "a/../../x",
        "/etc/x",
        "a//x",
        "a/",
        "C:/x",
        "a:stream",
        ".git",
        ".GIT/config",
        "sub/.git/hooks/x",
        "nul",
        "Com1.txt",
        "a.",
        "a ",
        "a\nb",
        "what?",
    ];

    #[test]
    fn every_service_refuses_unsafe_paths() {
        let f = Fixture::new();
        f.write("ok.txt", "ok");
        f.write(".git/config", "x");
        f.write("sub/.git/hooks/x", "x");
        for bad in BAD {
            assert!(create(&f.ws, bad, false).is_err(), "create {bad:?}");
            assert!(create(&f.ws, bad, true).is_err(), "mkdir {bad:?}");
            assert!(rename(&f.ws, bad, "new").is_err(), "rename from {bad:?}");
            assert!(rename(&f.ws, "ok.txt", bad).is_err(), "rename to {bad:?}");
            assert!(trash(&f.ws, bad).is_err(), "trash {bad:?}");
            assert!(image(&f.ws, bad).is_err(), "image {bad:?}");
            assert!(git_stage(&f.ws, bad, true).is_err(), "stage {bad:?}");
            assert!(git_stage(&f.ws, bad, false).is_err(), "unstage {bad:?}");
        }
        assert_eq!(f.text("ok.txt"), "ok");
        assert_eq!(f.text(".git/config"), "x");
        assert!(!f.path(TRASH).exists());
    }

    #[test]
    fn create_never_overwrites_and_needs_a_parent() {
        let f = Fixture::new();
        create(&f.ws, "src", true).unwrap();
        create(&f.ws, "src/a.txt", false).unwrap();
        assert_eq!(f.text("src/a.txt"), "");
        f.write("src/a.txt", "kept");
        for directory in [false, true] {
            let error = create(&f.ws, "src/a.txt", directory).unwrap_err();
            assert!(error.contains("already exists"), "{error}");
            assert!(create(&f.ws, "src", directory).is_err());
        }
        assert_eq!(f.text("src/a.txt"), "kept");
        assert!(create(&f.ws, "missing/a.txt", false).is_err());
        assert!(create(&f.ws, "src/a.txt/b", false).is_err());
        assert!(create(&f.ws, &format!("{TRASH}/x"), false).is_err());
    }

    #[test]
    fn rename_moves_entries_but_never_replaces() {
        let f = Fixture::new();
        f.write("a.txt", "a");
        f.write("b.txt", "b");
        f.write("dir/inner.txt", "inner");
        fs::create_dir(f.path("empty")).unwrap();
        let error = rename(&f.ws, "a.txt", "b.txt").unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        // A plain Unix rename would silently replace an empty directory.
        assert!(rename(&f.ws, "dir", "empty").is_err());
        assert!(rename(&f.ws, "dir", "dir/inside").is_err());
        assert!(rename(&f.ws, "a.txt", "missing/a.txt").is_err());
        assert!(rename(&f.ws, "a.txt", &format!("{TRASH}/a.txt")).is_err());
        assert_eq!((f.text("a.txt"), f.text("b.txt")), ("a".into(), "b".into()));

        rename(&f.ws, "a.txt", "dir/moved.txt").unwrap();
        rename(&f.ws, "dir", "renamed").unwrap();
        assert_eq!(f.text("renamed/moved.txt"), "a");
        assert_eq!(f.text("renamed/inner.txt"), "inner");
        assert!(!f.path("a.txt").exists() && !f.path("dir").exists());
        // Case-only renames work on case-insensitive file systems too.
        rename(&f.ws, "b.txt", "B.txt").unwrap();
        let names: Vec<_> = fs::read_dir(&f.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert!(names.contains(&"B.txt".into()) && !names.contains(&"b.txt".into()));
    }

    #[cfg(unix)]
    #[test]
    fn hard_link_fallback_moves_files_without_replacing() {
        let f = Fixture::new();
        f.write("a", "a");
        f.write("b", "b");
        fs::create_dir(f.path("dir")).unwrap();
        assert!(link_new(&f.path("a"), &f.path("b")).is_err());
        assert!(link_new(&f.path("dir"), &f.path("dir2")).is_err());
        assert_eq!((f.text("a"), f.text("b")), ("a".into(), "b".into()));
        link_new(&f.path("a"), &f.path("c")).unwrap();
        assert_eq!(f.text("c"), "a");
        assert!(!f.path("a").exists());
    }

    #[test]
    fn trashed_items_are_recoverable() {
        let f = Fixture::new();
        f.write("src/a.txt", "first");
        let first = trash(&f.ws, "src/a.txt").unwrap();
        f.write("src/a.txt", "second");
        let second = trash(&f.ws, "src/a.txt").unwrap();
        assert_ne!(first, second);
        assert!(!f.path("src/a.txt").exists());
        assert!(first.starts_with(&format!("{TRASH}/")) && first.ends_with("/a.txt"));
        assert_eq!(
            (f.text(&first), f.text(&second)),
            ("first".into(), "second".into())
        );

        let folder = trash(&f.ws, "src").unwrap();
        assert!(!f.path("src").exists());
        rename(&f.ws, &folder, "src").unwrap();
        rename(&f.ws, &first, "src/a.txt").unwrap();
        assert_eq!(f.text("src/a.txt"), "first");
        assert!(!f.path(&first).parent().unwrap().exists());
        // Recovery does not overwrite either.
        assert!(rename(&f.ws, &second, "src/a.txt").is_err());
        assert_eq!(f.text(&second), "second");
    }

    #[test]
    fn the_trash_itself_is_protected() {
        let f = Fixture::new();
        f.write("a.txt", "a");
        let kept = trash(&f.ws, "a.txt").unwrap();
        let slot = kept.rsplit_once('/').unwrap().0;
        for path in [TRASH, ".LEAN-IDE-TRASH", slot, kept.as_str()] {
            assert!(trash(&f.ws, path).is_err(), "{path}");
        }
        for path in [TRASH, slot] {
            assert!(rename(&f.ws, path, "elsewhere").is_err(), "{path}");
        }
        assert_eq!(f.text(&kept), "a");
        // A file in the trash's place is an error, not something to replace.
        let g = Fixture::new();
        g.write(TRASH, "mine");
        g.write("a.txt", "a");
        assert!(trash(&g.ws, "a.txt").is_err());
        assert_eq!(
            (g.text(TRASH), g.text("a.txt")),
            ("mine".into(), "a".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused_everywhere() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let outside = Fixture::new();
        outside.write("secret.png", b"\x89PNG\r\n\x1a\nneedle");
        f.write("a.txt", "a");
        symlink(&outside.dir, f.path("link")).unwrap();
        symlink(outside.path("secret.png"), f.path("file.png")).unwrap();
        symlink(outside.path("new"), f.path("dangling")).unwrap();
        assert!(create(&f.ws, "link/new", false).is_err());
        assert!(create(&f.ws, "dangling", false).is_err());
        assert!(rename(&f.ws, "a.txt", "link/a.txt").is_err());
        assert!(rename(&f.ws, "link/secret.png", "stolen").is_err());
        assert!(trash(&f.ws, "link/secret.png").is_err());
        assert!(trash(&f.ws, "link").is_err());
        assert!(image(&f.ws, "file.png").is_err());
        assert!(git_stage(&f.ws, "link/secret.png", true).is_err());
        assert!(f.found("needle").is_empty());
        assert_eq!(fs::read_dir(&outside.dir).unwrap().count(), 1);

        symlink(&outside.dir, f.path(TRASH)).unwrap();
        assert!(trash(&f.ws, "a.txt").is_err());
        assert_eq!(f.text("a.txt"), "a");
        assert_eq!(fs::read_dir(&outside.dir).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_refused_everywhere() {
        let f = Fixture::new();
        let outside = Fixture::new();
        outside.write("secret.txt", "needle");
        f.write("a.txt", "a");
        let made = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(f.path("link"))
            .arg(&outside.dir)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(create(&f.ws, "link/new", false).is_err());
        assert!(rename(&f.ws, "a.txt", "link/a.txt").is_err());
        assert!(rename(&f.ws, "link/secret.txt", "stolen").is_err());
        assert!(trash(&f.ws, "link").is_err());
        assert!(git_stage(&f.ws, "link/secret.txt", true).is_err());
        assert!(f.found("needle").is_empty());
        assert_eq!(outside.text("secret.txt"), "needle");
        // Remove the junction itself before the fixture is deleted recursively.
        fs::remove_dir(f.path("link")).unwrap();
    }

    #[test]
    fn search_is_literal_case_insensitive_and_ordered() {
        let f = Fixture::new();
        f.write("b.txt", "x\r\nFoo.* and foo.*\rfoo.*\n");
        f.write("a/z.txt", "\u{feff}FOO.*");
        f.write("a.txt", "fooo\n😀É foo.*");
        let expected = [
            ("a.txt", 2, 5),
            ("b.txt", 2, 1),
            ("b.txt", 2, 11),
            ("b.txt", 3, 1),
            ("a/z.txt", 1, 1),
        ]
        .map(|(p, l, c)| (p.to_string(), l, c));
        assert_eq!(f.found("foo.*"), expected);
        assert_eq!(f.found("é FOO"), [("a.txt".into(), 2, 3)]);
        let results = search(&f.ws, "foo.*").unwrap();
        assert_eq!(results.matches[1].text, "Foo.* and foo.*");
        assert!(!results.truncated);
        assert!(search(&f.ws, "").is_err());
        assert!(search(&f.ws, "a\nb").is_err());
        assert!(search(&f.ws, &"x".repeat(MAX_QUERY + 1)).is_err());
    }

    #[test]
    fn search_skips_generated_binary_and_huge_files() {
        let f = Fixture::new();
        for dir in [
            ".git",
            "node_modules",
            "target",
            ".tools",
            "dist",
            "build",
            TRASH,
        ] {
            f.write(&format!("{dir}/x.txt"), "needle");
            f.write(&format!("sub/{dir}/x.txt"), "needle");
        }
        f.write("binary", b"needle\0");
        f.write("latin1", b"needle \xe9");
        let mut huge = b"needle".to_vec();
        huge.resize(MAX_TEXT + 1, b' ');
        f.write("huge", &huge);
        huge.truncate(MAX_TEXT);
        f.write("limit", &huge);
        // Only directories are generated output; a file may legitimately be called "build".
        f.write("scripts/build", "needle");
        let paths: Vec<_> = f.found("needle").into_iter().map(|m| m.0).collect();
        assert_eq!(paths, ["limit", "scripts/build"]);
    }

    #[test]
    fn search_reports_truncation_exactly_at_each_limit() {
        let f = Fixture::new();
        f.write("a.txt", "x\n".repeat(MAX_MATCHES));
        let full = search(&f.ws, "x").unwrap();
        assert_eq!((full.matches.len(), full.truncated), (MAX_MATCHES, false));
        f.write("b.txt", "x");
        let over = search(&f.ws, "x").unwrap();
        assert_eq!((over.matches.len(), over.truncated), (MAX_MATCHES, true));

        let g = Fixture::new();
        g.write("a.txt", "x");
        g.write("b.txt", "x");
        g.write("c/d.txt", "x");
        let run = |limits| {
            let r = search_within(&g.ws, "x", limits).unwrap();
            (r.matches.len(), r.truncated)
        };
        assert_eq!(run(Limits { files: 3, ..LIMITS }), (3, false));
        assert_eq!(run(Limits { files: 2, ..LIMITS }), (2, true));
        assert_eq!(
            run(Limits {
                directories: 2,
                ..LIMITS
            }),
            (3, false)
        );
        assert_eq!(
            run(Limits {
                directories: 1,
                ..LIMITS
            }),
            (2, true)
        );
        assert_eq!(run(Limits { bytes: 1, ..LIMITS }), (1, true));
    }

    #[test]
    fn long_lines_are_excerpted_around_the_match() {
        let f = Fixture::new();
        f.write(
            "min.js",
            format!("{}needle{}", "é".repeat(5000), "z".repeat(5000)),
        );
        let results = search(&f.ws, "NEEDLE").unwrap();
        let found = &results.matches[0];
        assert_eq!(found.column, 5001);
        assert!(found.text.contains("needle"));
        assert!(found.text.starts_with('…') && found.text.ends_with('…'));
        assert_eq!(found.text.chars().count(), EXCERPT + 2);
    }

    #[test]
    fn images_are_identified_by_content_and_bounded() {
        let f = Fixture::new();
        let mut icon = vec![0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
        icon.extend(4u32.to_le_bytes());
        icon.extend(22u32.to_le_bytes());
        icon.extend(b"data");
        let samples: [(&[u8], &str); 7] = [
            (b"\x89PNG\r\n\x1a\nrest", "image/png"),
            (b"\xff\xd8\xff\xe0rest", "image/jpeg"),
            (b"GIF87a", "image/gif"),
            (b"GIF89a", "image/gif"),
            (b"RIFF\x04\0\0\0WEBPVP8 ", "image/webp"),
            (b"%PDF-1.7\n", "application/pdf"),
            (&icon, "image/x-icon"),
        ];
        for (bytes, mime) in samples {
            f.write("misleading.txt", bytes);
            let data = image(&f.ws, "misleading.txt").unwrap();
            assert_eq!((data.mime.as_str(), data.bytes.as_slice()), (mime, bytes));
        }
        let refused: [&[u8]; 6] = [
            b"",
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            b"<html>",
            b"RIFF\x04\0\0\0WAVEfmt ",
            &icon[..icon.len() - 1],
            &[0, 0, 1, 0],
        ];
        for bytes in refused {
            f.write("fake.png", bytes);
            assert!(image(&f.ws, "fake.png").is_err(), "{bytes:?}");
        }
        let mut large = b"\x89PNG\r\n\x1a\n".to_vec();
        large.resize(MAX_IMAGE, 0);
        f.write("large.png", &large);
        assert_eq!(image(&f.ws, "large.png").unwrap().bytes.len(), MAX_IMAGE);
        large.push(0);
        f.write("large.png", &large);
        assert!(image(&f.ws, "large.png").unwrap_err().contains("10 MiB"));
        assert!(image(&f.ws, "missing.png").is_err());
        fs::create_dir(f.path("dir")).unwrap();
        assert!(image(&f.ws, "dir").is_err());
    }

    #[test]
    fn staging_uses_literal_paths_and_handles_deletions() {
        let f = Fixture::new();
        f.repository();
        f.write("[ab].txt", "1");
        f.write("a.txt", "1");
        // Without an initial commit, staging works and unstaging explains itself.
        git_stage(&f.ws, "a.txt", true).unwrap();
        let error = git_stage(&f.ws, "a.txt", false).unwrap_err();
        assert!(error.contains("initial commit"), "{error}");
        git_stage(&f.ws, "[ab].txt", true).unwrap();
        f.git(&["commit", "-qm", "fixture"]);

        f.write("[ab].txt", "2");
        f.write("a.txt", "2");
        let staged = || f.git(&["diff", "--cached", "--name-status"]);
        git_stage(&f.ws, "[ab].txt", true).unwrap();
        assert_eq!(staged(), "M\t[ab].txt\n");
        git_stage(&f.ws, "[ab].txt", false).unwrap();
        assert_eq!(staged(), "");
        assert_eq!(f.text("[ab].txt"), "2", "unstaging must keep the file");

        trash(&f.ws, "a.txt").unwrap();
        git_stage(&f.ws, "a.txt", true).unwrap();
        assert_eq!(staged(), "D\ta.txt\n");
        git_stage(&f.ws, "a.txt", false).unwrap();
        assert_eq!(staged(), "");
        assert!(!f.git(&["status", "--porcelain", "-uall"]).contains(TRASH));
        assert!(git_stage(&f.ws, "never-existed", true).is_err());
    }

    #[test]
    fn staging_in_a_subfolder_workspace_stays_relative_to_it() {
        let f = Fixture::new();
        f.repository();
        f.write("same.txt", "outer");
        f.write("sub/same.txt", "inner");
        f.write("sub/-dash.txt", "dash");
        let sub = Workspace::open(f.path("sub").to_str().unwrap()).unwrap();
        git_stage(&sub, "same.txt", true).unwrap();
        git_stage(&sub, "-dash.txt", true).unwrap();
        assert_eq!(f.git(&["ls-files"]), "sub/-dash.txt\nsub/same.txt\n");
    }

    fn watched(f: &Fixture) -> (WatchHandle, Receiver<Instant>) {
        let (sender, calls) = mpsc::channel();
        let handle = watch(&f.ws, move || {
            let _ = sender.send(Instant::now());
        })
        .unwrap();
        // Some systems deliver changes made just before the watch started.
        while calls.recv_timeout(Duration::from_millis(500)).is_ok() {}
        (handle, calls)
    }

    const PATIENT: Duration = Duration::from_secs(5);
    const SILENCE: Duration = Duration::from_millis(1200);

    #[test]
    fn watch_combines_a_burst_and_stays_quiet_when_idle() {
        let f = Fixture::new();
        fs::create_dir(f.path("src")).unwrap();
        let (_handle, calls) = watched(&f);
        assert!(calls.recv_timeout(SILENCE).is_err(), "no change, no call");
        for i in 0..50 {
            f.write(&format!("src/{i}.txt"), "x");
        }
        calls.recv_timeout(PATIENT).unwrap();
        let mut extra = 0;
        while calls.recv_timeout(SILENCE).is_ok() {
            extra += 1;
        }
        assert!(extra <= 2, "50 writes gave {} calls", extra + 1);
        // Reading files, as a refresh does, must not look like a change.
        fs::read(f.path("src/1.txt")).unwrap();
        fs::read_dir(f.path("src")).unwrap().count();
        assert!(
            calls.recv_timeout(SILENCE).is_err(),
            "reads are not changes"
        );
        // A directory created after the watch started is covered as well.
        fs::create_dir(f.path("later")).unwrap();
        calls.recv_timeout(PATIENT).unwrap();
        while calls.recv_timeout(SILENCE).is_ok() {}
        f.write("later/deep.txt", "x");
        calls.recv_timeout(PATIENT).unwrap();
    }

    #[test]
    fn watch_reports_during_continuous_writes() {
        let f = Fixture::new();
        let (_handle, calls) = watched(&f);
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(2500) {
            f.write("log.txt", format!("{:?}", started.elapsed()));
            thread::sleep(Duration::from_millis(20));
        }
        let times: Vec<Instant> = calls.try_iter().collect();
        assert!(times.len() >= 2, "only {} calls while writing", times.len());
        let mut previous = started;
        for time in times {
            let gap = time - previous;
            assert!(gap <= Duration::from_millis(1000), "gap of {gap:?}");
            previous = time;
        }
    }

    #[test]
    fn watch_ignores_generated_and_managed_directories() {
        let f = Fixture::new();
        for dir in [".git", "target", "node_modules", TRASH] {
            fs::create_dir(f.path(dir)).unwrap();
        }
        let (_handle, calls) = watched(&f);
        for dir in [".git", "target", "node_modules", TRASH] {
            f.write(&format!("{dir}/deep/x.txt"), "x");
            f.write(&format!("{dir}/x.txt"), "x");
        }
        assert!(calls.recv_timeout(SILENCE).is_err());
        f.write("real.txt", "x");
        calls.recv_timeout(PATIENT).unwrap();
    }

    #[test]
    fn watch_paths_names_what_changed() {
        let f = Fixture::new();
        f.write("src/old name.ts", "x");
        f.write("src/gone.ts", "x");
        f.write("lib/sub/deep.ts", "x");
        let (sender, calls) = mpsc::channel();
        let _handle = watch_paths(&f.ws, move |paths| {
            let _ = sender.send(paths);
        })
        .unwrap();
        while calls.recv_timeout(Duration::from_millis(500)).is_ok() {}
        // Everything reported until the workspace is quiet again.
        let reported = || {
            let mut all = calls.recv_timeout(PATIENT).unwrap();
            while let Ok(more) = calls.recv_timeout(Duration::from_millis(600)) {
                assert!(!more.is_empty(), "lost track of a small change");
                all.extend(more);
            }
            all
        };
        let has = |all: &[String], name: &str| all.iter().any(|p| p == name);

        f.write("src/世界.ts", "x");
        fs::create_dir(f.path("target")).unwrap();
        f.write("target/out.js", "x");
        let all = reported();
        assert!(has(&all, "src/世界.ts"), "{all:?}");
        assert!(!has(&all, "target/out.js"), "{all:?}");

        fs::rename(f.path("src/old name.ts"), f.path("src/new.ts")).unwrap();
        fs::remove_file(f.path("src/gone.ts")).unwrap();
        let all = reported();
        for name in ["src/old name.ts", "src/new.ts", "src/gone.ts"] {
            assert!(has(&all, name), "{name} missing from {all:?}");
        }

        fs::rename(f.path("lib"), f.path("moved")).unwrap();
        let all = reported();
        assert!(has(&all, "lib") && has(&all, "moved"), "{all:?}");
    }

    #[test]
    fn changed_paths_are_bounded_and_admit_what_they_miss() {
        let root = std::env::temp_dir().join("lean-ide-root");
        let created = |path: PathBuf| {
            notify::Event::new(EventKind::Create(notify::event::CreateKind::Any)).add_path(path)
        };
        let mut changed = Changed::default();
        changed.add(&root, &created(root.join("a").join("b.ts")));
        changed.add(&root, &created(root.join("a").join("b.ts")));
        changed.add(&root, &created(root.clone()));
        assert_eq!(Vec::from_iter(changed.paths.clone()), [".", "a/b.ts"]);
        for i in 0..MAX_CHANGED {
            changed.add(&root, &created(root.join(i.to_string())));
        }
        assert!(changed.unknown && changed.paths.is_empty());
        changed.add(&root, &created(root.join("later")));
        assert!(
            changed.paths.is_empty(),
            "a partial list would look complete"
        );

        let mut outside = Changed::default();
        outside.add(&root, &created(std::env::temp_dir().join("elsewhere")));
        assert!(outside.unknown);
        let mut lost = Changed::default();
        lost.add(&root, &notify::Event::new(EventKind::Any));
        assert!(lost.unknown);
    }

    #[test]
    fn dropping_the_handle_stops_callbacks() {
        fn assert_send<T: Send>(_: &T) {}
        let f = Fixture::new();
        let (handle, calls) = watched(&f);
        assert_send(&handle);
        f.write("pending.txt", "x"); // Still inside the quiet period when the handle goes.
        drop(handle);
        f.write("after.txt", "x");
        // The callback owns the sender, so a disconnect proves that the worker ended as well.
        assert_eq!(
            calls.recv_timeout(PATIENT).unwrap_err(),
            RecvTimeoutError::Disconnected
        );
    }
}

#[cfg(test)]
mod revert_tests {
    use super::*;
    fn run(root: &Path, args: &[&str]) {
        assert!(Command::new("git").current_dir(root).args(args).status().unwrap().success());
    }
    fn repository(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ax-revert-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        run(&dir, &["init", "-q"]);
        run(&dir, &["config", "user.email", "test@example.invalid"]);
        run(&dir, &["config", "user.name", "Test"]);
        run(&dir, &["config", "core.autocrlf", "false"]);
        fs::write(dir.join("a [1].txt"), "before\n").unwrap();
        fs::write(dir.join("gone.txt"), "gone\n").unwrap();
        run(&dir, &["add", "."]);
        run(&dir, &["-c", "core.hooksPath=/dev/null", "commit", "-qm", "fixture"]);
        dir
    }
    #[test]
    fn revert_restores_head_and_keeps_the_discarded_version() {
        let dir = repository("basic");
        let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
        fs::write(dir.join("a [1].txt"), "after\n").unwrap();
        run(&dir, &["--literal-pathspecs", "add", "--", "a [1].txt"]);
        let seen = ws.compare("a [1].txt").unwrap();
        assert_eq!((seen.original.as_str(), seen.current.as_str()), ("before\n", "after\n"));
        // A write after the review was opened must stop the revert.
        fs::write(dir.join("a [1].txt"), "newer\n").unwrap();
        assert!(git_revert(&ws, "a [1].txt", &seen.review).is_err());
        assert!(git_accept(&ws, "a [1].txt", &seen.review).is_err());
        assert_eq!(fs::read_to_string(dir.join("a [1].txt")).unwrap(), "newer\n");
        let review = ws.compare("a [1].txt").unwrap().review;
        let kept = git_revert(&ws, "a [1].txt", &review).unwrap().unwrap();
        assert_eq!(fs::read_to_string(dir.join("a [1].txt")).unwrap(), "before\n");
        assert_eq!(fs::read_to_string(dir.join(kept)).unwrap(), "newer\n");
        assert!(ws.changes().unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn revert_keeps_a_staged_version_and_notices_a_new_one() {
        let dir = repository("index");
        let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
        let write = |text: &str| fs::write(dir.join("gone.txt"), text).unwrap();
        let trashed = || -> Vec<String> {
            let mut found: Vec<String> = fs::read_dir(dir.join(TRASH))
                .unwrap()
                .flatten()
                .filter(|e| e.path().is_dir())
                .flat_map(|e| fs::read_dir(e.path()).unwrap().flatten())
                .map(|e| fs::read_to_string(e.path()).unwrap())
                .collect();
            found.sort();
            found
        };
        write("staged\n");
        run(&dir, &["add", "gone.txt"]);
        write("disk\n");
        let review = ws.compare("gone.txt").unwrap().review;
        // Another window stages something else while the text on disk stays the same.
        write("other\n");
        run(&dir, &["add", "gone.txt"]);
        write("disk\n");
        assert!(git_revert(&ws, "gone.txt", &review).is_err());
        let review = ws.compare("gone.txt").unwrap().review;
        git_revert(&ws, "gone.txt", &review).unwrap();
        assert_eq!(trashed(), ["disk\n", "other\n"]);
        assert_eq!(fs::read_to_string(dir.join("gone.txt")).unwrap(), "gone\n");
        // Staged, then deleted from disk: the index held the only copy.
        write("only\n");
        run(&dir, &["add", "gone.txt"]);
        fs::remove_file(dir.join("gone.txt")).unwrap();
        let review = ws.compare("gone.txt").unwrap().review;
        assert!(git_revert(&ws, "gone.txt", &review).unwrap().is_some());
        assert_eq!(trashed(), ["disk\n", "only\n", "other\n"]);
        // Accepting stages exactly the reviewed text.
        write("good\n");
        let review = ws.compare("gone.txt").unwrap().review;
        git_accept(&ws, "gone.txt", &review).unwrap();
        assert_eq!(ws.staged("gone.txt").unwrap().unwrap(), "good\n");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn revert_handles_new_staged_and_deleted_files() {
        let dir = repository("kinds");
        let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
        fs::write(dir.join("new.txt"), "new\n").unwrap();
        fs::write(dir.join("staged.txt"), "staged\n").unwrap();
        run(&dir, &["add", "staged.txt"]);
        fs::remove_file(dir.join("gone.txt")).unwrap();
        assert_eq!(ws.compare("gone.txt").unwrap().original, "gone\n");
        let review = |path: &str| ws.compare(path).unwrap().review;
        assert!(git_revert(&ws, "new.txt", &review("new.txt")).unwrap().is_some());
        assert!(git_revert(&ws, "staged.txt", &review("staged.txt")).unwrap().is_some());
        assert!(git_revert(&ws, "gone.txt", &review("gone.txt")).unwrap().is_none());
        assert!(!dir.join("new.txt").exists() && !dir.join("staged.txt").exists());
        assert_eq!(fs::read_to_string(dir.join("gone.txt")).unwrap(), "gone\n");
        assert!(ws.changes().unwrap().is_empty());
        assert!(git_revert(&ws, "a [1].txt", "").is_err());
        assert!(ws.compare("../outside").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
