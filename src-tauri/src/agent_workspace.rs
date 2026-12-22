//! Bounded isolated copies and guarded, journalled application. Like Workspace's existing
//! operations, path checks are not an OS sandbox against concurrent directory replacement.
use crate::workspace::Workspace;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const TOTAL_LIMIT: u64 = 128 * 1024 * 1024;
const COUNT: usize = 5000;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub source: PathBuf,
    pub isolated: PathBuf,
    pub directory: PathBuf,
    pub baseline: BTreeMap<String, String>,
    #[serde(default)]
    pub omissions: Vec<Omission>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Omission {
    pub path: String,
    pub reason: String,
}
#[derive(PartialEq, Eq)]
struct Inventory {
    files: BTreeMap<String, String>,
    omissions: Vec<Omission>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub kind: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub binary: bool,
    #[serde(default)]
    pub before_mode: Option<u32>,
    #[serde(default)]
    pub after_mode: Option<u32>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ApplyReport {
    pub changed: usize,
    pub warnings: Vec<String>,
    pub receipt: PathBuf,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyFailure {
    pub message: String,
    #[serde(default)]
    pub phase: ApplyPhase,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApplyPhase {
    Refused,
    RolledBack,
    #[default]
    Unknown,
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn generated(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "node_modules"
            | "target"
            | "dist"
            | "build"
            | "coverage"
            | ".venv"
            | ".mypy_cache"
            | ".next"
            | "__pycache__"
            | ".pytest_cache"
    ) || name.ends_with(".pyc")
        || name.ends_with(".pyo")
}
fn mode(root: &Path, path: &str) -> Result<Option<u32>, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(checked(root, path)?) {
            Ok(m) => Ok(Some(m.permissions().mode() & 0o777)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (root, path);
        Ok(None)
    }
}
fn set_mode(path: &Path, mode: Option<u32>) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(mode) = mode {
            fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))
                .map_err(|e| e.to_string())?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
    }
    Ok(())
}
fn excluded(s: &str) -> bool {
    let n = s.to_ascii_lowercase();
    matches!(
        n.as_str(),
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | ".next"
            | ".tools"
            | ".lean-ide-trash"
            | ".ax"
    ) || generated(s)
        || n == ".env"
        || (n.starts_with(".env.") && !matches!(n.as_str(), ".env.example" | ".env.template"))
}
fn link(m: &fs::Metadata) -> bool {
    if m.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        return m.file_attributes() & 0x400 != 0;
    }
    #[cfg(not(windows))]
    {
        false
    }
}
fn checked(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let mut p = root.to_path_buf();
    if relative.is_empty() {
        return Err("Empty path".into());
    }
    for part in relative.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || excluded(part)
            || part.contains(['\\', ':'])
        {
            return Err("Unsafe workspace path".into());
        }
        p.push(part);
        match fs::symlink_metadata(&p) {
            Ok(m) if link(&m) => return Err("Workspace links are refused".into()),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(p)
}
fn bytes(root: &Path, path: &str) -> Result<Option<Vec<u8>>, String> {
    let p = checked(root, path)?;
    match fs::File::open(p) {
        Ok(f) => {
            let mut b = Vec::new();
            f.take(FILE_LIMIT + 1)
                .read_to_end(&mut b)
                .map_err(|e| e.to_string())?;
            if b.len() as u64 > FILE_LIMIT {
                return Err(format!("File exceeds 2 MiB: {path}"));
            }
            Ok(Some(b))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
fn scan(root: &Path) -> Result<Inventory, String> {
    let mut omissions = Vec::new();
    let mut result = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    let mut total = 0u64;
    let mut dirs = 0;
    while let Some((dir, depth)) = stack.pop() {
        dirs += 1;
        if depth > 64 || dirs > 10000 {
            return Err("Workspace directory limit exceeded".into());
        }
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "Non-UTF8 path")?;
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let m = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if link(&m) {
                omissions.push(Omission {
                    path: relative,
                    reason: "Symbolic link or reparse point; not followed or copied".into(),
                });
                continue;
            }
            if excluded(&name) {
                omissions.push(Omission {
                    path: relative,
                    reason: if generated(&name) {
                        "Generated subtree; this path and all descendants are excluded from copying and application"
                    } else {
                        "Excluded directory or private/configuration file; contents not copied"
                    }
                    .into(),
                });
                continue;
            }
            if m.is_dir() {
                stack.push((path, depth + 1));
                continue;
            }
            if !m.is_file() {
                omissions.push(Omission {
                    path: relative,
                    reason: "Special filesystem entry; not followed or copied".into(),
                });
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            if m.len() > FILE_LIMIT {
                omissions.push(Omission {
                    path: relative,
                    reason: "File exceeds 2 MiB; not copied".into(),
                });
                continue;
            }
            let b = bytes(root, &relative)?.ok_or("Source changed during copy")?;
            total += b.len() as u64;
            if total > TOTAL_LIMIT || result.len() >= COUNT {
                return Err(
                    "Workspace copy exceeds 5000 files or 128 MiB; exclude generated files".into(),
                );
            }
            result.insert(relative, hash(&b));
        }
    }
    omissions.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Inventory {
        files: result,
        omissions,
    })
}
fn put_new(root: &Path, path: &str, b: &[u8]) -> Result<(), String> {
    let p = checked(root, path)?;
    fs::create_dir_all(p.parent().ok_or("Missing parent")?).map_err(|e| e.to_string())?;
    let p = checked(root, path)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
        .map_err(|e| e.to_string())?;
    let written = f.write_all(b).and_then(|_| f.sync_all());
    if let Err(error) = written {
        drop(f);
        // This file was created exclusively here; retain explicit repair information on failure.
        return match fs::remove_file(&p) {
            Ok(()) => Err(error.to_string()),
            Err(cleanup) => Err(format!(
                "{error}; partial new file needs repair at {}: {cleanup}",
                p.display()
            )),
        };
    }
    Ok(())
}
pub fn prepare(source: &Path, run_dir: &Path) -> Result<Snapshot, String> {
    let source = fs::canonicalize(source).map_err(|e| e.to_string())?;
    let parent = fs::canonicalize(run_dir.parent().ok_or("Run directory needs a parent")?)
        .map_err(|e| e.to_string())?;
    if parent.starts_with(&source) {
        return Err("Isolated workspace must be outside project".into());
    }
    fs::create_dir(run_dir).map_err(|e| e.to_string())?;
    let directory = fs::canonicalize(run_dir).map_err(|e| e.to_string())?;
    let isolated = directory.join("work");
    let base = directory.join("base");
    fs::create_dir(&isolated)
        .and_then(|_| fs::create_dir(&base))
        .map_err(|e| e.to_string())?;
    let inventory = scan(&source)?;
    let baseline = &inventory.files;
    for (path, digest) in baseline {
        let b = bytes(&source, path)?.ok_or("Source changed during copy")?;
        if hash(&b) != *digest {
            return Err("Source changed during copy; create another run".into());
        }
        put_new(&base, path, &b)?;
        put_new(&isolated, path, &b)?;
        let permissions = fs::metadata(checked(&source, path)?)
            .map_err(|e| e.to_string())?
            .permissions();
        fs::set_permissions(checked(&base, path)?, permissions.clone())
            .map_err(|e| e.to_string())?;
        fs::set_permissions(checked(&isolated, path)?, permissions).map_err(|e| e.to_string())?;
    }
    if scan(&source)? != inventory {
        return Err("Source changed during copy; create another run".into());
    }
    let snapshot = Snapshot {
        source,
        isolated,
        directory,
        baseline: inventory.files,
        omissions: inventory.omissions,
    };
    fs::write(
        snapshot.directory.join("snapshot.json"),
        serde_json::to_vec(&snapshot).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    Ok(snapshot)
}
/// Original paths not available to agents. No excluded file contents are read.
pub fn omissions(s: &Snapshot) -> &[Omission] {
    &s.omissions
}
fn overlapping_paths(a: &str, b: &str) -> bool {
    #[cfg(windows)]
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}
fn omitted_path(path: &str, omissions: &[Omission]) -> bool {
    omissions.iter().any(|o| {
        #[cfg(windows)]
        let (path, parent) = (path.to_lowercase(), o.path.to_lowercase());
        #[cfg(not(windows))]
        let parent = &o.path;
        path == parent.as_str() || path.starts_with(&format!("{parent}/"))
    })
}
fn binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}
/// Resolve aliases through the stable baseline first, independently of unrelated original edits.
/// Source lookup additionally covers a case-insensitive source with a case-sensitive isolated copy.
fn filesystem_alias_omissions(s: &Snapshot, inventory: &mut Inventory) {
    let roots = [s.directory.join("base"), s.source.clone()];
    let mut originals: [Option<BTreeMap<PathBuf, String>>; 2] = [None, None];
    let candidates: BTreeSet<_> = inventory
        .files
        .keys()
        .chain(inventory.omissions.iter().map(|o| &o.path))
        .filter(|path| !s.baseline.contains_key(*path))
        .cloned()
        .collect();
    for path in candidates {
        for (index, root) in roots.iter().enumerate() {
            let Some(identity) = checked(root, &path)
                .ok()
                .and_then(|p| fs::canonicalize(p).ok())
                .filter(|p| p.is_file())
            else {
                continue;
            };
            let originals = originals[index].get_or_insert_with(|| {
                s.baseline
                    .keys()
                    .filter_map(|before| {
                        checked(root, before)
                            .ok()
                            .and_then(|p| fs::canonicalize(p).ok())
                            .map(|identity| (identity, before.clone()))
                    })
                    .collect()
            });
            if let Some(before) = originals.get(&identity) {
                let reason = format!("Agent renamed filesystem-equivalent path {before} to {path}; rename and edits excluded, original name and content kept");
                inventory.omissions.push(Omission {
                    path: path.clone(),
                    reason: reason.clone(),
                });
                inventory.omissions.push(Omission {
                    path: before.clone(),
                    reason,
                });
                break;
            }
        }
    }
}
fn reviewed_inventory(s: &Snapshot) -> Result<Inventory, String> {
    let mut inventory = scan(&s.isolated)?;
    for omission in &mut inventory.omissions {
        omission.reason = format!("Agent created or changed this excluded path; nothing here is applied and any original is kept. {}",omission.reason);
    }
    // Detect structural replacements before opening any nested baseline path.
    for path in s.baseline.keys() {
        if !omitted_path(path, &inventory.omissions)
            && fs::symlink_metadata(s.isolated.join(path)).is_ok_and(|m| m.is_dir())
        {
            inventory.omissions.push(Omission {path:path.clone(),reason:"Agent replaced an original file with a directory; entire replacement subtree excluded, original file kept".into()});
        }
    }
    filesystem_alias_omissions(s, &mut inventory);
    for (path, digest) in &inventory.files {
        if omitted_path(path, &inventory.omissions) {
            continue;
        }
        if s.baseline
            .keys()
            .any(|p| p.starts_with(&format!("{path}/")))
        {
            inventory.omissions.push(Omission {path:path.clone(),reason:"Agent replaced an original directory with a file; entire replacement excluded, original directory and descendants kept".into()});
            continue;
        }
        if s.omissions.iter().any(|o| overlapping_paths(path, &o.path)) {
            inventory.omissions.push(Omission {path:path.clone(),reason:"Agent wrote an originally omitted path; excluded from application, original kept".into()});
            continue;
        }
        // Do not turn an unsupported replacement of an existing file into a deletion.
        let changed = s.baseline.get(path) != Some(digest)
            || mode(&s.directory.join("base"), path)? != mode(&s.isolated, path)?;
        if changed {
            let before = bytes(&s.directory.join("base"), path)?;
            let after = bytes(&s.isolated, path)?.ok_or("Isolated file changed during review")?;
            if binary(&after) || before.as_ref().is_some_and(|b| binary(b)) {
                inventory.omissions.push(Omission {path:path.clone(),reason:if before.is_some() {"Agent changed a binary or non-UTF8 file; excluded from application, original kept"} else {"Agent created a binary or non-UTF8 file; excluded from application"}.into()});
            }
        }
    }
    for path in s.baseline.keys() {
        if inventory.files.contains_key(path) || omitted_path(path, &inventory.omissions) {
            continue;
        }
        if fs::symlink_metadata(s.isolated.join(path)).is_ok_and(|m| m.is_dir()) {
            inventory.omissions.push(Omission {path:path.clone(),reason:"Agent replaced an original file with a directory; entire replacement subtree excluded, original file kept".into()});
        } else if bytes(&s.directory.join("base"), path)?
            .as_ref()
            .is_some_and(|b| binary(b))
        {
            inventory.omissions.push(Omission {
                path: path.clone(),
                reason: "Agent deleted a binary or non-UTF8 file; deletion excluded, original kept"
                    .into(),
            });
        }
    }
    inventory
        .files
        .retain(|path, _| !omitted_path(path, &inventory.omissions));
    inventory
        .omissions
        .sort_by(|a, b| a.path.cmp(&b.path).then(a.reason.cmp(&b.reason)));
    Ok(inventory)
}
pub fn review_omissions(s: &Snapshot) -> Result<Vec<Omission>, String> {
    let mut result = s.omissions.clone();
    result.extend(reviewed_inventory(s)?.omissions);
    Ok(result)
}
fn fingerprint(
    s: &Snapshot,
    current: &BTreeMap<String, String>,
    omissions: &[Omission],
) -> Result<String, String> {
    let modes: BTreeMap<_, _> = current
        .keys()
        .map(|p| Ok((p.clone(), mode(&s.isolated, p)?)))
        .collect::<Result<_, String>>()?;
    Ok(hash(
        &serde_json::to_vec(&(current, modes, omissions)).map_err(|e| e.to_string())?,
    ))
}
pub fn changes(s: &Snapshot) -> Result<Vec<Change>, String> {
    let inventory = reviewed_inventory(s)?;
    let current = inventory.files;
    let paths: BTreeSet<_> = current.keys().chain(s.baseline.keys()).collect();
    let mut out = Vec::new();
    for p in paths {
        if omitted_path(p, &inventory.omissions) {
            continue;
        }
        let before_mode = mode(&s.directory.join("base"), p)?;
        let after_mode = mode(&s.isolated, p)?;
        if current.get(p) == s.baseline.get(p) && before_mode == after_mode {
            continue;
        }
        let before = bytes(&s.directory.join("base"), p)?;
        if before.as_ref().map(|b| hash(b)) != s.baseline.get(p).cloned() {
            return Err("Baseline backup changed".into());
        }
        let after = bytes(&s.isolated, p)?;
        let binary = before
            .as_ref()
            .into_iter()
            .chain(after.as_ref())
            .any(|b| b.contains(&0) || std::str::from_utf8(b).is_err());
        out.push(Change {
            path: p.clone(),
            kind: if before.is_none() {
                "added"
            } else if after.is_none() {
                "deleted"
            } else {
                "modified"
            }
            .into(),
            before: before.and_then(|b| String::from_utf8(b).ok()),
            after: after.and_then(|b| String::from_utf8(b).ok()),
            binary,
            before_mode,
            after_mode,
        });
    }
    Ok(out)
}
pub fn review_fingerprint(s: &Snapshot) -> Result<String, String> {
    let inventory = reviewed_inventory(s)?;
    fingerprint(s, &inventory.files, &inventory.omissions)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyReceipt {
    version: u32,
    review_hash: String,
    delta: Vec<Change>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyEvent {
    phase: String,
    path: Option<String>,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryReport {
    pub status: String,
    pub restored: Vec<String>,
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    pub receipt: PathBuf,
}
static APPLYING: std::sync::Mutex<()> = std::sync::Mutex::new(());
static ATTEMPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn sync_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    fs::File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
fn safe_receipt(path: &Path) -> Result<(), String> {
    if let Ok(m) = fs::symlink_metadata(path) {
        if link(&m) || !m.is_file() {
            return Err("Apply receipt must be a regular file.".into());
        }
    }
    Ok(())
}
fn append_event(log: &mut fs::File, phase: &str, path: Option<&str>) -> Result<(), String> {
    let event = ApplyEvent {
        phase: phase.into(),
        path: path.map(str::to_owned),
    };
    let mut line = serde_json::to_vec(&event).map_err(|e| e.to_string())?;
    line.push(b'\n');
    log.write_all(&line)
        .and_then(|_| log.sync_all())
        .map_err(|e| e.to_string())
}
// New files are fully flushed before a create-only hard-link publishes their name. The destination
// is never visible half-written. Both paths are siblings, so no cross-volume rename is involved.
fn atomic_new(
    root: &Path,
    path: &str,
    data: &[u8],
    permissions: Option<u32>,
    ledger: &Path,
) -> Result<(), String> {
    let target = checked(root, path)?;
    let parent = target.parent().ok_or("Missing parent")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let target = checked(root, path)?;
    let serial = format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let stage = parent.join(format!(".ax-stage-{serial}.tmp"));
    fs::create_dir_all(ledger).map_err(|e| e.to_string())?;
    let metadata = fs::symlink_metadata(ledger).map_err(|e| e.to_string())?;
    if link(&metadata) || !metadata.is_dir() {
        return Err("Invalid apply staging ledger.".into());
    }
    let relative = stage
        .strip_prefix(root)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    let record = serde_json::to_vec(&StageRecord {
        path: relative,
        hash: hash(data),
    })
    .map_err(|e| e.to_string())?;
    let mut note = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(ledger.join(format!("{serial}.json")))
        .map_err(|e| e.to_string())?;
    note.write_all(&record)
        .and_then(|_| note.sync_all())
        .map_err(|e| e.to_string())?;
    drop(note);
    sync_directory(ledger)?;
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage)
            .map_err(|e| e.to_string())?;
        file.write_all(data)
            .and_then(|_| file.sync_all())
            .map_err(|e| e.to_string())?;
        set_mode(&stage, permissions)?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        fs::hard_link(&stage, &target).map_err(|e| e.to_string())?;
        sync_directory(parent)
    })();
    let _ = fs::remove_file(stage);
    result
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StageRecord {
    path: String,
    hash: String,
}
fn clean_stages(s: &Snapshot, warnings: &mut Vec<String>) -> Result<Vec<String>, String> {
    let ledger = s.directory.join("apply-stages");
    if !ledger.exists() {
        return Ok(vec![]);
    }
    let m = fs::symlink_metadata(&ledger).map_err(|e| e.to_string())?;
    if link(&m) || !m.is_dir() {
        return Err("Invalid staging ledger; manual repair required.".into());
    }
    let mut conflicts = Vec::new();
    let mut count = 0;
    for entry in fs::read_dir(&ledger).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        count += 1;
        if count > COUNT * 2 {
            return Err("Staging recovery limit exceeded.".into());
        }
        safe_receipt(&entry.path())?;
        let mut encoded = Vec::new();
        fs::File::open(entry.path())
            .map_err(|e| e.to_string())?
            .take(16385)
            .read_to_end(&mut encoded)
            .map_err(|e| e.to_string())?;
        if encoded.len() > 16384 {
            return Err("Staging recovery record exceeds limit.".into());
        }
        let record: StageRecord = match serde_json::from_slice(&encoded) {
            Ok(record) => record,
            Err(_) => {
                // A stage is created only after its note has been fully written and synced.
                warnings.push(format!("Skipped torn stage note {}; preserved in the recovery archive. No stage could have been created from this incomplete note.",entry.file_name().to_string_lossy()));
                continue;
            }
        };
        if !record
            .path
            .rsplit('/')
            .next()
            .unwrap_or("")
            .starts_with(".ax-stage-")
        {
            return Err("Invalid staging recovery path.".into());
        }
        match bytes(&s.source, &record.path) {
            Ok(None) => {}
            Ok(Some(b)) if hash(&b) == record.hash => {
                if fs::remove_file(checked(&s.source, &record.path)?).is_err() {
                    conflicts.push(record.path);
                }
            }
            _ => conflicts.push(record.path),
        }
    }
    Ok(conflicts)
}
fn sealed_delta(s: &Snapshot, expected: &str) -> Result<Vec<Change>, String> {
    let inventory = reviewed_inventory(s)?;
    let current = inventory.files;
    if fingerprint(s, &current, &inventory.omissions)? != expected {
        return Err("Isolated files changed since review; review again".into());
    }
    let paths: BTreeSet<_> = current.keys().chain(s.baseline.keys()).collect();
    let mut delta = Vec::new();
    for path in paths {
        if omitted_path(path, &inventory.omissions) {
            continue;
        }
        let before_mode = mode(&s.directory.join("base"), path)?;
        let after_mode = mode(&s.isolated, path)?;
        if current.get(path) == s.baseline.get(path) && before_mode == after_mode {
            continue;
        }
        let before = bytes(&s.directory.join("base"), path)?;
        let after = bytes(&s.isolated, path)?;
        if before.as_ref().map(|b| hash(b)) != s.baseline.get(path).cloned() {
            return Err("Baseline backup changed".into());
        }
        if after.as_ref().map(|b| hash(b)) != current.get(path).cloned() {
            return Err(
                "Isolated files changed while sealing the approved bytes; review again".into(),
            );
        }
        let text = |b: Option<Vec<u8>>| -> Result<Option<String>, String> {
            b.map(|b| {
                if b.contains(&0) {
                    return Err("Binary changes require manual application; nothing applied".into());
                }
                String::from_utf8(b).map_err(|_| {
                    "Binary changes require manual application; nothing applied".into()
                })
            })
            .transpose()
        };
        let kind = if before.is_none() {
            "added"
        } else if after.is_none() {
            "deleted"
        } else {
            "modified"
        };
        delta.push(Change {
            path: path.clone(),
            kind: kind.into(),
            before: text(before)?,
            after: text(after)?,
            binary: false,
            before_mode,
            after_mode,
        });
    }
    // Modes and file set may change while text is being read; never seal an unseen version.
    if review_fingerprint(s)? != expected
        || delta
            .iter()
            .any(|c| mode(&s.isolated, &c.path).ok() != Some(c.after_mode))
    {
        return Err("Isolated files or permissions changed while sealing; review again".into());
    }
    // Unrelated user edits remain untouched; only the approved paths must still match.
    for c in &delta {
        if bytes(&s.source, &c.path)?.as_ref().map(|b| hash(b)) != s.baseline.get(&c.path).cloned()
            || (c.before_mode.is_some() && mode(&s.source, &c.path)? != c.before_mode)
        {
            return Err(format!("Project changed: {}; nothing applied", c.path));
        }
    }
    Ok(delta)
}
fn run_lock(s: &Snapshot) -> Result<fs::File, String> {
    lock_run(&s.directory)
}
/// Stable sibling lock also protects deletion. Keep this empty lock file after deleting the run;
/// unlinking it would allow another process to acquire a different lock for the same run name.
pub fn lock_run(directory: &Path) -> Result<fs::File, String> {
    let parent = fs::canonicalize(directory.parent().ok_or("Run directory has no parent")?)
        .map_err(|e| e.to_string())?;
    let name = directory
        .file_name()
        .ok_or("Invalid run directory")?
        .to_string_lossy();
    let path = parent.join(format!(".{name}.apply.lock"));
    safe_receipt(&path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| e.to_string())?;
    fs2::FileExt::try_lock_exclusive(&file).map_err(|_| {
        "Another process is applying, recovering or deleting this run; wait for it to finish."
            .to_string()
    })?;
    Ok(file)
}
fn apply_warnings(s: &Snapshot, delta: &[Change]) -> Vec<String> {
    let mut warnings: Vec<String> = review_omissions(s)
        .unwrap_or_else(|_| s.omissions.clone())
        .into_iter()
        .map(|o| format!("Not applied: {} ({})", o.path, o.reason))
        .collect();
    for (path, expected) in &s.baseline {
        if delta.iter().any(|c| &c.path == path) {
            continue;
        }
        let unchanged = bytes(&s.source, path)
            .ok()
            .flatten()
            .as_ref()
            .map(|b| hash(b))
            .as_ref()
            == Some(expected)
            && mode(&s.source, path).ok() == mode(&s.directory.join("base"), path).ok();
        if !unchanged {
            warnings.push(format!(
                "Original file changed outside this run and was left untouched: {path}"
            ));
        }
    }
    warnings
}
/// Check an approval without writing original files or an apply receipt. Apply rechecks under lock.
pub fn preflight_apply(s: &Snapshot, expected: &str) -> Result<Vec<String>, String> {
    let _lock = run_lock(s)?;
    if s.directory.join("apply-receipt.json").exists()
        || s.directory.join("apply-events.jsonl").exists()
    {
        return Err("Application already attempted; recover its receipt before retrying.".into());
    }
    let delta = sealed_delta(s, expected)?;
    Ok(apply_warnings(s, &delta))
}
// Check every destination volume before a deletion could require an unsupported restore.
fn probe_hard_links(s: &Snapshot, delta: &[Change]) -> Result<(), String> {
    let mut parents = BTreeSet::new();
    for c in delta
        .iter()
        .filter(|c| c.before.is_none() || c.after.is_none())
    {
        let path = checked(&s.source, &c.path)?;
        let mut parent = path.parent().ok_or("Missing parent")?;
        while !parent.exists() {
            parent = parent.parent().ok_or("Missing destination parent")?;
        }
        parents.insert(parent.to_path_buf());
    }
    for parent in parents {
        let serial = format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let file = parent.join(format!(".ax-link-probe-{serial}"));
        let alias = parent.join(format!(".ax-link-probe-{serial}-link"));
        let handle = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&file)
            .map_err(|e| format!("Cannot check drive support before applying: {e}"))?;
        drop(handle);
        let result = fs::hard_link(&file, &alias);
        if result.is_ok() {
            let _ = fs::remove_file(&alias);
        }
        let _ = fs::remove_file(&file);
        result.map_err(|_|format!("This drive does not support the hard links needed for safe added/deleted file recovery ({}). Nothing was applied; use a supported filesystem.",parent.display()))?;
    }
    Ok(())
}
fn archive_unused(s: &Snapshot, receipt: &Path) -> Result<PathBuf, String> {
    let unique = format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let archived = s.directory.join(format!("apply-unused-{unique}.json"));
    fs::rename(receipt, &archived).map_err(|e| e.to_string())?;
    sync_directory(&s.directory)?;
    Ok(archived)
}
/// Explicit recovery only. It never reads live isolated files and never overwrites an external edit.
/// A committed receipt is retained and reported, so an interrupted caller cannot apply twice.
pub fn recover(s: &Snapshot) -> Result<RecoveryReport, String> {
    let _guard = APPLYING.lock().unwrap_or_else(|e| e.into_inner());
    let _lock = run_lock(s)?;
    recover_inner(s)
}
fn recover_inner(s: &Snapshot) -> Result<RecoveryReport, String> {
    let mut warnings = Vec::new();
    let receipt = s.directory.join("apply-receipt.json");
    let log_path = s.directory.join("apply-events.jsonl");
    if !receipt.exists() {
        return Ok(RecoveryReport {
            status: "none".into(),
            restored: vec![],
            conflicts: vec![],
            warnings,
            receipt,
        });
    }
    safe_receipt(&receipt)?;
    safe_receipt(&log_path)?;
    let mut encoded = Vec::new();
    fs::File::open(&receipt)
        .map_err(|e| e.to_string())?
        .take(32 * 1024 * 1024 + 1)
        .read_to_end(&mut encoded)
        .map_err(|e| e.to_string())?;
    if encoded.len() > 32 * 1024 * 1024 {
        return Err("Apply receipt exceeds its limit; manual repair required.".into());
    }
    let record: ApplyReceipt = match serde_json::from_slice(&encoded) {
        Ok(record) => record,
        Err(_) if !log_path.exists() => {
            // Receipt is synced before the event log exists; no mutation can have started.
            let receipt = archive_unused(s, &receipt)?;
            return Ok(RecoveryReport {status:"rolledBack".into(),restored:vec![],conflicts:vec![],warnings:vec!["Archived incomplete receipt: no apply event log existed and no project mutation could have started.".into()],receipt});
        }
        Err(_) => {
            return Err(
                "Incomplete apply receipt with an event log; preserved for manual repair.".into(),
            )
        }
    };
    if record.version != 1 || record.delta.len() > COUNT {
        return Err("Invalid apply receipt; manual repair required.".into());
    }
    let mut log = Vec::new();
    match fs::File::open(&log_path) {
        Ok(f) => {
            f.take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut log)
                .map_err(|e| e.to_string())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    };
    if log.len() > 4 * 1024 * 1024 {
        return Err("Apply event log exceeds its limit.".into());
    }
    let mut started = BTreeSet::new();
    let mut committed = false;
    for line in log.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            break;
        }
        let e: ApplyEvent = serde_json::from_slice(line)
            .map_err(|_| "Apply event log is invalid; manual repair required.")?;
        match e.phase.as_str() {
            "begin" => {
                started.insert(e.path.ok_or("Invalid apply intent.")?);
            }
            "done" => {}
            "committed" => committed = true,
            _ => return Err("Unknown apply event; manual repair required.".into()),
        }
    }
    if committed {
        let conflicts = clean_stages(s, &mut warnings)?;
        return Ok(RecoveryReport {
            status: "committed".into(),
            restored: vec![],
            conflicts,
            warnings,
            receipt,
        });
    }
    let ws = Workspace::open(&s.source.to_string_lossy())?;
    let mut restored = Vec::new();
    let mut conflicts = Vec::new();
    for c in record
        .delta
        .iter()
        .rev()
        .filter(|c| started.contains(&c.path))
    {
        let outcome = (|| {
            if c.before.as_ref().map(|v| hash(v.as_bytes())) != s.baseline.get(&c.path).cloned() {
                return Err("Receipt baseline does not match snapshot.".into());
            }
            let current = bytes(&s.source, &c.path)?;
            let current_mode = mode(&s.source, &c.path)?;
            if current.as_deref() == c.before.as_ref().map(|v| v.as_bytes())
                && (c.before_mode.is_none() || current_mode == c.before_mode)
            {
                return Ok(());
            }
            if current.as_deref() != c.after.as_ref().map(|v| v.as_bytes())
                || (c.after_mode.is_some()
                    && current_mode != c.after_mode
                    && current_mode != c.before_mode)
            {
                return Err("File changed after application.".into());
            }
            match (&c.before, &c.after) {
                (Some(before), Some(after)) => {
                    ws.save(&c.path, after, before)?;
                }
                (None, Some(_)) => {
                    fs::remove_file(checked(&s.source, &c.path)?).map_err(|e| e.to_string())?;
                }
                (Some(before), None) => {
                    atomic_new(
                        &s.source,
                        &c.path,
                        before.as_bytes(),
                        c.before_mode,
                        &s.directory.join("apply-stages"),
                    )?;
                    let permissions = fs::metadata(checked(&s.directory.join("base"), &c.path)?)
                        .map_err(|e| e.to_string())?
                        .permissions();
                    fs::set_permissions(checked(&s.source, &c.path)?, permissions)
                        .map_err(|e| e.to_string())?;
                }
                _ => {}
            };
            if c.before.is_some() {
                set_mode(&checked(&s.source, &c.path)?, c.before_mode)?;
            }
            let parent = checked(&s.source, &c.path)?;
            sync_directory(parent.parent().ok_or("Missing parent")?)?;
            Ok::<(), String>(())
        })();
        if outcome.is_ok() {
            restored.push(c.path.clone());
        } else {
            conflicts.push(c.path.clone());
        }
    }
    if started
        .iter()
        .any(|path| !record.delta.iter().any(|c| &c.path == path))
    {
        return Err("Apply event has no matching sealed change; manual repair required.".into());
    }
    conflicts.extend(clean_stages(s, &mut warnings)?);
    if conflicts.is_empty() {
        let unique = format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            ATTEMPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let archived = s.directory.join(format!("apply-rolled-back-{unique}.json"));
        // Remove the log before releasing the receipt guard. A crash here leaves the receipt blocking retry.
        if log_path.exists() {
            let archived_log = s
                .directory
                .join(format!("apply-rolled-back-{unique}.jsonl"));
            fs::rename(&log_path, &archived_log).map_err(|e| e.to_string())?;
        }
        let ledger = s.directory.join("apply-stages");
        if ledger.exists() {
            fs::rename(
                &ledger,
                s.directory
                    .join(format!("apply-rolled-back-{unique}-stages")),
            )
            .map_err(|e| e.to_string())?;
        }
        fs::rename(&receipt, &archived).map_err(|e| e.to_string())?;
        sync_directory(&s.directory)?;
        return Ok(RecoveryReport {
            status: "rolledBack".into(),
            restored,
            conflicts,
            warnings,
            receipt: archived,
        });
    }
    Ok(RecoveryReport {
        status: "conflicts".into(),
        restored,
        conflicts,
        warnings,
        receipt,
    })
}
pub fn apply(s: &Snapshot, expected: &str) -> Result<ApplyReport, String> {
    apply_classified(s, expected).map_err(|failure| failure.message)
}
/// The refusal flag records the actual phase, never guesses from a missing receipt after recovery.
pub fn apply_classified(s: &Snapshot, expected: &str) -> Result<ApplyReport, ApplyFailure> {
    let _guard = APPLYING.lock().unwrap_or_else(|e| e.into_inner());
    let mut phase = ApplyPhase::Refused;
    apply_attempt(s, expected, |_| Ok(()), &mut phase)
        .map_err(|message| ApplyFailure { message, phase })
}
#[cfg(test)]
fn apply_inner(
    s: &Snapshot,
    expected: &str,
    observe: impl FnMut(usize) -> Result<(), String>,
) -> Result<ApplyReport, String> {
    apply_attempt(s, expected, observe, &mut ApplyPhase::Refused)
}
fn apply_attempt(
    s: &Snapshot,
    expected: &str,
    mut observe: impl FnMut(usize) -> Result<(), String>,
    phase: &mut ApplyPhase,
) -> Result<ApplyReport, String> {
    let _lock = run_lock(s)?;
    let receipt = s.directory.join("apply-receipt.json");
    let log_path = s.directory.join("apply-events.jsonl");
    if receipt.exists() || log_path.exists() {
        *phase = ApplyPhase::Unknown; // A previous attempt must be recovered, not treated as a new refusal.
        return Err(
            "Application already attempted. Inspect or recover its receipt before retrying.".into(),
        );
    }
    let delta = sealed_delta(s, expected)?;
    probe_hard_links(s, &delta)?;
    let encoded = serde_json::to_vec(&ApplyReceipt {
        version: 1,
        review_hash: expected.into(),
        delta: delta.clone(),
    })
    .map_err(|e| e.to_string())?;
    if encoded.len() > 32 * 1024 * 1024 {
        return Err("Changes exceed the 32 MiB apply receipt limit; apply manually.".into());
    }
    *phase = ApplyPhase::Unknown;
    let mut journal = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&receipt)
        .map_err(|e| e.to_string())?;
    journal
        .write_all(&encoded)
        .and_then(|_| journal.sync_all())
        .map_err(|e| e.to_string())?;
    drop(journal);
    let mut log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&log_path)
        .map_err(|e| e.to_string())?;
    sync_directory(&s.directory)?;
    let ws = Workspace::open(&s.source.to_string_lossy())?;
    let mut warnings = apply_warnings(s, &delta);
    let result = (|| {
        for (i, c) in delta.iter().enumerate() {
            observe(i)?;
            if c.before_mode.is_some() && mode(&s.source, &c.path)? != c.before_mode {
                return Err(format!("Project permissions changed: {}", c.path));
            }
            append_event(&mut log, "begin", Some(&c.path))?;
            match (&c.before, &c.after) {
                (Some(before), Some(after)) => {
                    if let Some(warning) = ws.save(&c.path, before, after)? {
                        warnings.push(warning);
                    }
                }
                (None, Some(after)) => atomic_new(
                    &s.source,
                    &c.path,
                    after.as_bytes(),
                    c.after_mode,
                    &s.directory.join("apply-stages"),
                )?,
                (Some(before), None) => {
                    if bytes(&s.source, &c.path)?.as_deref() != Some(before.as_bytes()) {
                        return Err("Deletion target changed.".into());
                    }
                    fs::remove_file(checked(&s.source, &c.path)?).map_err(|e| e.to_string())?;
                }
                _ => {}
            }
            if c.after.is_some() {
                set_mode(&checked(&s.source, &c.path)?, c.after_mode)?;
            }
            let target = checked(&s.source, &c.path)?;
            sync_directory(target.parent().ok_or("Missing parent")?)?;
            append_event(&mut log, "done", Some(&c.path))?;
        }
        append_event(&mut log, "committed", None)?;
        Ok::<(), String>(())
    })();
    drop(log);
    if let Err(error) = result {
        let report = recover_inner(s)?;
        if report.status == "committed" {
            return Err(format!("Apply reported an error after its commit record: {error}. Inspect {} before any retry; changes may already be applied.",report.receipt.display()));
        }
        if report.status == "rolledBack" && report.conflicts.is_empty() {
            *phase = ApplyPhase::RolledBack;
            return Err(format!(
                "Apply failed: {error}. Fully rolled back; safe to retry."
            ));
        }
        return Err(format!(
            "Apply failed: {error}. Manual repair required; conflicts: {:?}. Receipt: {}",
            report.conflicts,
            report.receipt.display()
        ));
    }
    Ok(ApplyReport {
        changed: delta.len(),
        warnings,
        receipt,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    fn fixture() -> (PathBuf, Snapshot) {
        let p = std::env::temp_dir().join(format!(
            "ax-copy-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(p.join("project")).unwrap();
        fs::write(p.join("project/a.txt"), "original").unwrap();
        fs::write(p.join("project/.env"), "SECRET").unwrap();
        let s = prepare(&p.join("project"), &p.join("run")).unwrap();
        (p, s)
    }
    #[test]
    fn sealed_apply_never_rereads_changed_isolated_files() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "reviewed").unwrap();
        let h = review_fingerprint(&s).unwrap();
        apply_inner(&s, &h, |_| {
            fs::write(s.isolated.join("a.txt"), "unreviewed").unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "reviewed"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn unedited_original_change_is_preserved_and_reported() {
        let (p, first) = fixture();
        fs::write(first.source.join("other.txt"), "original other").unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        fs::write(s.isolated.join("a.txt"), "changed").unwrap();
        fs::write(s.source.join("other.txt"), "external").unwrap();
        let hash = review_fingerprint(&s).unwrap();
        let warnings = preflight_apply(&s, &hash).unwrap();
        assert!(warnings.iter().any(|w| w.contains("other.txt")));
        assert!(!s.directory.join("apply-receipt.json").exists());
        let report = apply(&s, &hash).unwrap();
        assert!(report.warnings.iter().any(|w| w.contains("other.txt")));
        assert_eq!(
            fs::read_to_string(s.source.join("other.txt")).unwrap(),
            "external"
        );
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "changed"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    #[ignore]
    fn crash_worker() {
        let path = std::env::var("AX_TEST_SNAPSHOT").unwrap();
        let s: Snapshot = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let _ = apply_inner(&s, &review_fingerprint(&s).unwrap(), |i| {
            if i == 1 {
                std::process::exit(73);
            }
            Ok(())
        });
        panic!("crash point not reached");
    }
    fn crash_after_first(s: &Snapshot) {
        let path = s.directory.join("test-snapshot.json");
        fs::write(&path, serde_json::to_vec(s).unwrap()).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agent_workspace::tests::crash_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("AX_TEST_SNAPSHOT", path)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(73));
    }
    #[test]
    fn process_crash_is_recovered_and_completed_apply_is_not_undone() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "changed").unwrap();
        fs::write(s.isolated.join("z.txt"), "added").unwrap();
        crash_after_first(&s);
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "changed"
        );
        let report = recover(&s).unwrap();
        assert_eq!(report.status, "rolledBack");
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        apply(&s, &review_fingerprint(&s).unwrap()).unwrap();
        assert_eq!(recover(&s).unwrap().status, "committed");
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "changed"
        );
        assert!(apply(&s, &review_fingerprint(&s).unwrap()).is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn process_crash_preserves_external_edit_with_repair_receipt() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "changed").unwrap();
        fs::write(s.isolated.join("z.txt"), "added").unwrap();
        crash_after_first(&s);
        fs::write(s.source.join("a.txt"), "external").unwrap();
        let report = recover(&s).unwrap();
        assert_eq!(report.status, "conflicts");
        assert_eq!(report.conflicts, vec!["a.txt"]);
        assert!(report.receipt.exists());
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "external"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn incomplete_staging_bytes_are_preserved_and_named_in_repair_receipt() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "changed").unwrap();
        fs::write(s.isolated.join("z.txt"), "added").unwrap();
        crash_after_first(&s);
        let ledger = s.directory.join("apply-stages");
        fs::create_dir_all(&ledger).unwrap();
        let staged = ".ax-stage-test.tmp";
        fs::write(s.source.join(staged), "partial").unwrap();
        fs::write(
            ledger.join("fixture.json"),
            serde_json::to_vec(&StageRecord {
                path: staged.into(),
                hash: hash(b"complete"),
            })
            .unwrap(),
        )
        .unwrap();
        let report = recover(&s).unwrap();
        assert_eq!(report.status, "conflicts");
        assert!(report.conflicts.contains(&staged.into()));
        assert_eq!(
            fs::read_to_string(s.source.join(staged)).unwrap(),
            "partial"
        );
        assert!(report.receipt.exists());
        fs::remove_file(s.source.join(staged)).unwrap();
        assert_eq!(recover(&s).unwrap().status, "rolledBack");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn process_crash_after_new_file_publishes_complete_bytes_then_rolls_back() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("0-new.txt"), "complete new").unwrap();
        fs::write(s.isolated.join("z.txt"), "added").unwrap();
        crash_after_first(&s);
        assert_eq!(
            fs::read_to_string(s.source.join("0-new.txt")).unwrap(),
            "complete new"
        );
        assert_eq!(recover(&s).unwrap().status, "rolledBack");
        assert!(!s.source.join("0-new.txt").exists());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn isolated_then_apply() {
        let (p, s) = fixture();
        assert!(!s.isolated.join(".env").exists());
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        apply(&s, &review_fingerprint(&s).unwrap()).unwrap();
        assert_eq!(fs::read_to_string(s.source.join("a.txt")).unwrap(), "new");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn original_conflict_blocks() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        fs::write(s.source.join("a.txt"), "external").unwrap();
        assert!(apply(&s, &review_fingerprint(&s).unwrap()).is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn review_changed_blocks() {
        let (p, s) = fixture();
        let h = review_fingerprint(&s).unwrap();
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        assert!(apply(&s, &h).is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn partial_failure_rolls_back() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        fs::write(s.isolated.join("b.txt"), "added").unwrap();
        assert!(
            apply_inner(&s, &review_fingerprint(&s).unwrap(), |i| if i == 1 {
                Err("injected".into())
            } else {
                Ok(())
            })
            .is_err()
        );
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn existing_generated_subtree_stays_excluded_when_agent_writes_it() {
        let (p, first) = fixture();
        fs::create_dir_all(first.source.join("src/target")).unwrap();
        fs::write(
            first.source.join("src/target/original.rs"),
            "source omitted by policy",
        )
        .unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        assert!(s.omissions.iter().any(|o| o.path == ".env"));
        fs::create_dir_all(s.isolated.join("src/target")).unwrap();
        fs::write(s.isolated.join("src/target/new.rs"), "new").unwrap();
        fs::write(s.isolated.join("a.txt"), "approved text").unwrap();
        let omissions = review_omissions(&s).unwrap();
        assert!(omissions
            .iter()
            .any(|o| o.path == "src/target" && o.reason.contains("Agent")));
        assert_eq!(
            apply(&s, &review_fingerprint(&s).unwrap()).unwrap().changed,
            1
        );
        assert_eq!(
            fs::read_to_string(s.source.join("src/target/original.rs")).unwrap(),
            "source omitted by policy"
        );
        assert!(!s.source.join("src/target/new.rs").exists());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn oversized_asset_is_explicitly_omitted() {
        let (p, s) = fixture();
        fs::write(s.source.join("asset.png"), vec![1; FILE_LIMIT as usize + 1]).unwrap();
        let s = prepare(&s.source, &p.join("second")).unwrap();
        assert!(s.omissions.iter().any(|o| o.path == "asset.png"));
        assert!(s.isolated.join("a.txt").exists());
        assert!(!s.isolated.join("asset.png").exists());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn mixed_newlines_apply_exactly_and_retry_after_rollback() {
        let (p, initial) = fixture();
        fs::write(initial.source.join("a.txt"), "a\r\nb\r\n").unwrap();
        let s = prepare(&initial.source, &p.join("second")).unwrap();
        fs::write(s.isolated.join("a.txt"), "a\r\nb\nc\r\n").unwrap();
        fs::write(s.isolated.join("z.txt"), "new").unwrap();
        let h = review_fingerprint(&s).unwrap();
        let e = apply_inner(&s, &h, |i| {
            if i == 1 {
                Err("injected".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(e.contains("safe to retry"), "{e}");
        apply(&s, &h).unwrap();
        assert_eq!(fs::read(s.source.join("a.txt")).unwrap(), b"a\r\nb\nc\r\n");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn rollback_conflict_preserves_external_edit_and_receipt() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "changed").unwrap();
        fs::write(s.isolated.join("z.txt"), "new").unwrap();
        let h = review_fingerprint(&s).unwrap();
        let e = apply_inner(&s, &h, |i| {
            if i == 1 {
                fs::write(s.source.join("a.txt"), "external").unwrap();
                Err("injected".into())
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(e.contains("Manual repair required"), "{e}");
        assert!(s.directory.join("apply-receipt.json").exists());
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "external"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn executable_mode_survives_copy_and_delete_rollback() {
        use std::os::unix::fs::PermissionsExt;
        let (p, first) = fixture();
        fs::set_permissions(
            first.source.join("a.txt"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        assert_eq!(
            fs::metadata(s.isolated.join("a.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        fs::remove_file(s.isolated.join("a.txt")).unwrap();
        fs::write(s.isolated.join("z.txt"), "new").unwrap();
        assert!(
            apply_inner(&s, &review_fingerprint(&s).unwrap(), |i| if i == 1 {
                Err("injected".into())
            } else {
                Ok(())
            })
            .is_err()
        );
        assert_eq!(
            fs::metadata(s.source.join("a.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn deletion_across_volumes_uses_recoverable_copy() {
        let (p, first) = fixture();
        let remote = PathBuf::from("/dev/shm").join(format!(
            "ax-copy-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let s = prepare(&first.source, &remote).unwrap();
        fs::remove_file(s.isolated.join("a.txt")).unwrap();
        assert_eq!(
            apply(&s, &review_fingerprint(&s).unwrap()).unwrap().changed,
            1
        );
        assert!(!s.source.join("a.txt").exists());
        assert_eq!(
            fs::read_to_string(s.directory.join("base/a.txt")).unwrap(),
            "original"
        );
        fs::remove_dir_all(remote).unwrap();
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn generated_outputs_are_listed_but_not_applied() {
        let (p, s) = fixture();
        for folder in ["target", "node_modules", "dist", "__pycache__"] {
            fs::create_dir_all(s.isolated.join(folder)).unwrap();
            fs::write(s.isolated.join(folder).join("generated.bin"), [0, 1, 2]).unwrap();
        }
        fs::write(s.isolated.join("orphan.pyc"), [0, 1, 2]).unwrap();
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        let omissions = review_omissions(&s).unwrap();
        assert!(omissions.iter().any(|o| o.path == "__pycache__"));
        let h = review_fingerprint(&s).unwrap();
        fs::write(s.isolated.join("target/generated.bin"), [4, 5, 6]).unwrap();
        assert_eq!(h, review_fingerprint(&s).unwrap());
        let r = apply(&s, &h).unwrap();
        assert_eq!(r.changed, 1);
        assert!(r.warnings.iter().any(|w| w.contains("orphan.pyc")));
        assert!(!s.source.join("target").exists());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn preflight_conflict_leaves_no_receipt_and_project_untouched() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "agent").unwrap();
        fs::write(s.source.join("a.txt"), "user").unwrap();
        assert!(preflight_apply(&s, &review_fingerprint(&s).unwrap()).is_err());
        assert!(!s.directory.join("apply-receipt.json").exists());
        assert_eq!(fs::read_to_string(s.source.join("a.txt")).unwrap(), "user");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn torn_receipt_without_log_is_archived_without_project_writes() {
        let (p, s) = fixture();
        fs::write(s.directory.join("apply-receipt.json"), b"{\"version\":1,").unwrap();
        let r = recover(&s).unwrap();
        assert_eq!(r.status, "rolledBack");
        assert!(!r.warnings.is_empty());
        assert!(r.receipt.exists());
        assert!(!s.directory.join("apply-receipt.json").exists());
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        assert_eq!(recover(&s).unwrap().status, "none");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn torn_stage_note_does_not_block_recovery() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        fs::write(s.isolated.join("z.txt"), "new").unwrap();
        crash_after_first(&s);
        fs::create_dir_all(s.directory.join("apply-stages")).unwrap();
        fs::write(s.directory.join("apply-stages/torn.json"), b"{\"pa").unwrap();
        let r = recover(&s).unwrap();
        assert_eq!(r.status, "rolledBack");
        assert!(!r.warnings.is_empty());
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        assert_eq!(recover(&s).unwrap().status, "none");
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn source_symlinks_are_listed_without_following() {
        let (p, first) = fixture();
        std::os::unix::fs::symlink("missing-secret", first.source.join("CLAUDE.md")).unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        assert!(s.omissions.iter().any(|o| o.path == "CLAUDE.md"));
        assert!(!s.isolated.join("CLAUDE.md").exists());
        fs::write(s.isolated.join("CLAUDE.md"), "replacement").unwrap();
        // Replacing an omitted link with a regular file also must not overwrite its target.
        assert_eq!(
            apply(&s, &review_fingerprint(&s).unwrap()).unwrap().changed,
            0
        );
        assert!(fs::symlink_metadata(s.source.join("CLAUDE.md"))
            .unwrap()
            .file_type()
            .is_symlink());
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn new_and_mode_only_scripts_preserve_reviewed_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (p, s) = fixture();
        fs::write(s.isolated.join("go.sh"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(s.isolated.join("go.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let h = review_fingerprint(&s).unwrap();
        fs::set_permissions(s.isolated.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_ne!(h, review_fingerprint(&s).unwrap());
        assert_eq!(changes(&s).unwrap().len(), 2);
        apply(&s, &review_fingerprint(&s).unwrap()).unwrap();
        for path in ["go.sh", "a.txt"] {
            assert_eq!(
                fs::metadata(s.source.join(path))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    #[ignore]
    fn lock_worker() {
        let path = std::env::var("AX_LOCK_SNAPSHOT").unwrap();
        let s: Snapshot = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        let _lock = run_lock(&s).unwrap();
        fs::write(s.directory.join("lock-ready"), b"ready").unwrap();
        for _ in 0..1000 {
            if s.directory.join("lock-release").exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("Lock test timed out");
    }
    #[test]
    fn cross_process_lock_prevents_apply_and_recover_race() {
        let (p, s) = fixture();
        let path = s.directory.join("test-snapshot.json");
        fs::write(&path, serde_json::to_vec(&s).unwrap()).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "agent_workspace::tests::lock_worker",
                "--ignored",
                "--nocapture",
            ])
            .env("AX_LOCK_SNAPSHOT", &path)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..500 {
            if s.directory.join("lock-ready").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(s.directory.join("lock-ready").exists());
        assert!(recover(&s).unwrap_err().contains("Another process"));
        assert!(apply(&s, &review_fingerprint(&s).unwrap())
            .unwrap_err()
            .contains("Another process"));
        fs::write(s.directory.join("lock-release"), b"release").unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(recover(&s).unwrap().status, "none");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn typed_apply_refusal_tracks_phase_not_receipt_absence_after_rollback() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("a.txt"), "new").unwrap();
        let h = review_fingerprint(&s).unwrap();
        fs::write(s.source.join("a.txt"), "external").unwrap();
        let refusal = apply_classified(&s, &h).unwrap_err();
        assert_eq!(refusal.phase, ApplyPhase::Refused);
        fs::write(s.source.join("a.txt"), "original").unwrap();
        fs::write(s.isolated.join("z.txt"), "new").unwrap();
        let mut phase = ApplyPhase::Refused;
        assert!(apply_attempt(
            &s,
            &review_fingerprint(&s).unwrap(),
            |i| if i == 1 {
                Err("injected".into())
            } else {
                Ok(())
            },
            &mut phase
        )
        .is_err());
        assert_eq!(phase, ApplyPhase::RolledBack);
        assert!(!s.directory.join("apply-receipt.json").exists());
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        fs::write(s.directory.join("apply-receipt.json"), b"unfinished").unwrap();
        assert_eq!(
            apply_classified(&s, "stale hash").unwrap_err().phase,
            ApplyPhase::Unknown
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn mode_only_change_rolls_back_after_process_exit() {
        use std::os::unix::fs::PermissionsExt;
        let (p, s) = fixture();
        let original = mode(&s.source, "a.txt").unwrap();
        fs::set_permissions(s.isolated.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(s.isolated.join("z.txt"), "new").unwrap();
        crash_after_first(&s);
        assert_eq!(mode(&s.source, "a.txt").unwrap(), Some(0o755));
        assert_eq!(recover(&s).unwrap().status, "rolledBack");
        assert_eq!(mode(&s.source, "a.txt").unwrap(), original);
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn all_known_generated_directories_ignore_existing_and_agent_outputs() {
        let (p, first) = fixture();
        let generated = [
            "target",
            "node_modules",
            "dist",
            "build",
            "coverage",
            ".venv",
            ".mypy_cache",
        ];
        for path in generated {
            fs::create_dir_all(first.source.join(path)).unwrap();
            fs::write(first.source.join(path).join("old"), "original").unwrap();
        }
        let s = prepare(&first.source, &p.join("second")).unwrap();
        for path in generated {
            fs::create_dir_all(s.isolated.join(path)).unwrap();
            fs::write(s.isolated.join(path).join("new"), [0, 1]).unwrap();
        }
        fs::write(s.isolated.join("a.txt"), "approved").unwrap();
        assert_eq!(changes(&s).unwrap().len(), 1);
        assert_eq!(
            apply(&s, &review_fingerprint(&s).unwrap()).unwrap().changed,
            1
        );
        for path in generated {
            assert_eq!(
                fs::read_to_string(s.source.join(path).join("old")).unwrap(),
                "original"
            );
            assert!(!s.source.join(path).join("new").exists());
        }
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn unsupported_changes_keep_originals_without_hiding_ordinary_deletion() {
        let (p, first) = fixture();
        for path in ["large.txt", "delete.txt", "changed.txt"] {
            fs::write(first.source.join(path), "original").unwrap();
        }
        fs::write(first.source.join("binary.bin"), [0, 1, 2]).unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        fs::write(s.isolated.join("a.txt"), [0, 3, 4]).unwrap();
        fs::write(
            s.isolated.join("large.txt"),
            vec![b'x'; FILE_LIMIT as usize + 1],
        )
        .unwrap();
        fs::write(
            s.isolated.join("large-new.txt"),
            vec![b'x'; FILE_LIMIT as usize + 1],
        )
        .unwrap();
        fs::write(s.isolated.join("new.bin"), [0, 7, 8]).unwrap();
        fs::write(s.isolated.join(".env"), "AGENT_VALUE").unwrap();
        fs::write(s.isolated.join("changed.txt"), "approved").unwrap();
        fs::remove_file(s.isolated.join("binary.bin")).unwrap();
        fs::remove_file(s.isolated.join("delete.txt")).unwrap();
        let omissions = review_omissions(&s).unwrap();
        for path in [
            "a.txt",
            "large.txt",
            "large-new.txt",
            "binary.bin",
            "new.bin",
            ".env",
        ] {
            assert!(
                omissions
                    .iter()
                    .any(|o| o.path == path && o.reason.contains("Agent")),
                "{path}"
            );
        }
        let delta = changes(&s).unwrap();
        assert_eq!(delta.len(), 2);
        assert!(delta
            .iter()
            .any(|c| c.path == "delete.txt" && c.kind == "deleted"));
        let reviewed = review_fingerprint(&s).unwrap();
        fs::write(s.isolated.join("new.bin"), [0, 9, 10]).unwrap();
        assert_eq!(reviewed, review_fingerprint(&s).unwrap());
        apply(&s, &reviewed).unwrap();
        for path in ["a.txt", "large.txt"] {
            assert_eq!(fs::read_to_string(s.source.join(path)).unwrap(), "original");
        }
        assert_eq!(fs::read(s.source.join("binary.bin")).unwrap(), [0, 1, 2]);
        assert_eq!(fs::read_to_string(s.source.join(".env")).unwrap(), "SECRET");
        assert_eq!(
            fs::read_to_string(s.source.join("changed.txt")).unwrap(),
            "approved"
        );
        assert!(!s.source.join("delete.txt").exists());
        assert!(!s.source.join("new.bin").exists());
        assert!(!s.source.join("large-new.txt").exists());
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn symlink_replacing_baseline_is_omitted_without_deleting_original() {
        let (p, s) = fixture();
        let outside = p.join("outside.txt");
        fs::write(&outside, "untouched").unwrap();
        fs::remove_file(s.isolated.join("a.txt")).unwrap();
        std::os::unix::fs::symlink(&outside, s.isolated.join("a.txt")).unwrap();
        fs::write(s.isolated.join("good.txt"), "approved").unwrap();
        assert_eq!(changes(&s).unwrap().len(), 1);
        let reviewed = review_fingerprint(&s).unwrap();
        apply(&s, &reviewed).unwrap();
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn omitted_output_becoming_supported_invalidates_review_binding() {
        let (p, s) = fixture();
        fs::write(s.isolated.join("new.bin"), [0, 1]).unwrap();
        let reviewed = review_fingerprint(&s).unwrap();
        fs::write(s.isolated.join("new.bin"), "now text").unwrap();
        assert_ne!(reviewed, review_fingerprint(&s).unwrap());
        assert!(preflight_apply(&s, &reviewed).is_err());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn sibling_lock_survives_removal_of_private_run_directory() {
        let (p, s) = fixture();
        let guard = lock_run(&s.directory).unwrap();
        fs::remove_dir_all(&s.directory).unwrap();
        assert!(lock_run(&s.directory).is_err());
        drop(guard);
        assert!(lock_run(&s.directory).is_ok());
        fs::remove_dir_all(p).unwrap();
    }
    #[test]
    fn structural_replacements_are_explicit_subtree_omissions() {
        let (p, first) = fixture();
        fs::create_dir(first.source.join("src")).unwrap();
        fs::write(first.source.join("src/child.txt"), "keep child").unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        fs::remove_file(s.isolated.join("a.txt")).unwrap();
        fs::create_dir(s.isolated.join("a.txt")).unwrap();
        fs::write(s.isolated.join("a.txt/new.txt"), "not applied").unwrap();
        fs::remove_dir_all(s.isolated.join("src")).unwrap();
        fs::write(s.isolated.join("src"), "not applied").unwrap();
        fs::write(s.isolated.join("good.txt"), "approved").unwrap();
        assert_eq!(changes(&s).unwrap().len(), 1);
        apply(&s, &review_fingerprint(&s).unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(s.source.join("a.txt")).unwrap(),
            "original"
        );
        assert_eq!(
            fs::read_to_string(s.source.join("src/child.txt")).unwrap(),
            "keep child"
        );
        fs::remove_dir_all(p).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn windows_case_alias_rename_is_excluded_and_original_spelling_kept() {
        for (before, after) in [("Readme.md", "README.md"), ("Résumé.md", "RÉSUMÉ.md")] {
            let (p, first) = fixture();
            fs::write(first.source.join(before), "original spelling and contents").unwrap();
            let s = prepare(&first.source, &p.join("second")).unwrap();
            fs::rename(
                s.isolated.join(before),
                s.isolated.join("rename-in-progress.tmp"),
            )
            .unwrap();
            fs::rename(
                s.isolated.join("rename-in-progress.tmp"),
                s.isolated.join(after),
            )
            .unwrap();
            fs::write(s.isolated.join(after), "agent changed contents too").unwrap();
            fs::write(s.isolated.join("approved.txt"), "approved text").unwrap();
            let omissions = review_omissions(&s).unwrap();
            for path in [before, after] {
                assert!(
                    omissions
                        .iter()
                        .any(|o| o.path == path && o.reason.contains("filesystem-equivalent")),
                    "{path}: {omissions:?}"
                );
            }
            let delta = changes(&s).unwrap();
            assert_eq!(delta.len(), 1);
            assert_eq!(delta[0].path, "approved.txt");
            apply(&s, &review_fingerprint(&s).unwrap()).unwrap();
            let names: Vec<_> = fs::read_dir(&s.source)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(names.iter().any(|p| p == before));
            assert!(!names.iter().any(|p| p == after));
            assert_eq!(
                fs::read_to_string(s.source.join(before)).unwrap(),
                "original spelling and contents"
            );
            // Alias exclusion remains resolvable from the immutable base after an external deletion.
            fs::remove_file(s.source.join(before)).unwrap();
            assert!(review_omissions(&s)
                .unwrap()
                .iter()
                .any(|o| o.path == before && o.reason.contains("filesystem-equivalent")));
            assert!(changes(&s).is_ok());
            fs::remove_dir_all(p).unwrap();
        }
    }
    #[cfg(unix)]
    #[test]
    fn distinct_case_sensitive_paths_remain_a_supported_rename() {
        let (p, first) = fixture();
        fs::write(first.source.join("Readme.md"), "original").unwrap();
        let s = prepare(&first.source, &p.join("second")).unwrap();
        fs::rename(s.isolated.join("Readme.md"), s.isolated.join("README.md")).unwrap();
        assert_eq!(changes(&s).unwrap().len(), 2);
        apply(&s, &review_fingerprint(&s).unwrap()).unwrap();
        assert!(!s.source.join("Readme.md").exists());
        assert_eq!(
            fs::read_to_string(s.source.join("README.md")).unwrap(),
            "original"
        );
        fs::remove_dir_all(p).unwrap();
    }
}
