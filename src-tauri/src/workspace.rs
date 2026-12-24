use serde::Serialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub(crate) const MAX_TEXT: usize = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 1000;

#[derive(Clone)]
pub struct Workspace {
    root: PathBuf,
}

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub directory: bool,
}

#[derive(Serialize)]
pub struct Directory {
    pub entries: Vec<Entry>,
    pub truncated: bool,
}

#[derive(Serialize)]
pub struct Change {
    pub status: String,
    pub path: String,
}

#[derive(Debug, serde::Serialize)]
pub struct Comparison {
    pub original: String,
    pub current: String,
    pub status: String,
    /// Identifies exactly what was reviewed: HEAD, the staged entry and the text on disk.
    pub review: String,
}

impl Workspace {
    pub fn open(path: &str) -> Result<Self, String> {
        let root = fs::canonicalize(path).map_err(|e| e.to_string())?;
        if !root.is_dir() {
            return Err("Choose a workspace directory.".into());
        }
        #[cfg(windows)]
        if dunce::simplified(&root)
            .to_string_lossy()
            .starts_with("\\\\")
        {
            return Err("This prototype requires a local Windows drive; UNC/WSL workspaces need a separate filesystem bridge.".into());
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn resolve(&self, relative: &str) -> Result<PathBuf, String> {
        if Path::new(relative).components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return Err("Use a path relative to the selected workspace.".into());
        }
        let path = fs::canonicalize(self.root.join(relative)).map_err(|e| e.to_string())?;
        if !path.starts_with(&self.root) {
            return Err("Path leaves the selected workspace.".into());
        }
        Ok(path)
    }

    pub fn list(&self, relative: &str) -> Result<Directory, String> {
        let directory = self.resolve(relative)?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for item in fs::read_dir(directory).map_err(|e| e.to_string())? {
            let item = item.map_err(|e| e.to_string())?;
            let kind = item.file_type().map_err(|e| e.to_string())?;
            let name = item.file_name().to_string_lossy().into_owned();
            if kind.is_symlink()
                || matches!(name.as_str(), ".git" | "node_modules" | "target" | ".tools")
            {
                continue;
            }
            if entries.len() == MAX_ENTRIES {
                truncated = true;
                break;
            }
            let path = item
                .path()
                .strip_prefix(&self.root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned();
            entries.push(Entry {
                name,
                path,
                directory: kind.is_dir(),
            });
        }
        entries.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(Directory { entries, truncated })
    }

    pub fn document(&self, relative: &str) -> Result<(String, String), String> {
        let path = self.resolve(relative)?;
        let relative = path
            .strip_prefix(&self.root)
            .map_err(|e| e.to_string())?
            .to_str()
            .ok_or("File path is not UTF-8")?
            .replace('\\', "/");
        let text = self.read(&relative)?;
        Ok((relative, text))
    }

    pub fn read(&self, relative: &str) -> Result<String, String> {
        let path = self.resolve(relative)?;
        if !path.is_file() {
            return Err("Choose a regular file.".into());
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .map_err(|e| e.to_string())?
            .take((MAX_TEXT + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > MAX_TEXT {
            return Err("File exceeds the prototype's 2 MiB limit.".into());
        }
        if bytes.contains(&0) {
            return Err("Binary files are not supported in this source viewer.".into());
        }
        String::from_utf8(bytes).map_err(|_| "This prototype opens UTF-8 text only.".into())
    }

    pub fn changes(&self) -> Result<Vec<Change>, String> {
        let prefix = self.git(&["rev-parse", "--show-prefix"])?;
        let prefix = prefix.trim_end_matches('\n');
        let text = self.git(&[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
            ".",
        ])?;
        text.split('\0')
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.len() < 4 || !s.is_char_boundary(3) {
                    return Err("Unexpected Git status output.".into());
                }
                let path = s[3..]
                    .strip_prefix(prefix)
                    .ok_or("Git returned a path outside this workspace")?;
                Ok(Change {
                    status: s[..2].into(),
                    path: path.into(),
                })
            })
            .collect()
    }

    pub fn diff(&self, relative: &str) -> Result<String, String> {
        // Deleted paths cannot be canonicalized; reject absolute and parent components instead.
        let path = Path::new(relative);
        if path.components().any(|c| {
            !matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        }) {
            return Err("Diff requires a workspace-relative path.".into());
        }
        let status = self
            .changes()?
            .into_iter()
            .find(|c| c.path == relative.replace('\\', "/"))
            .map(|c| c.status);
        if matches!(status.as_deref(), Some("??" | "A " | "AM")) {
            let text = self.read(relative)?;
            let added = text
                .split_inclusive('\n')
                .map(|line| format!("+{line}"))
                .collect::<String>();
            return Ok(format!("New file (all current content shown as added)\n--- /dev/null\n+++ {relative}\n{added}"));
        }
        self.git(&[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "HEAD",
            "--",
            relative,
        ])
    }

    /// The checked-out branch, or a short commit id when HEAD is detached.
    pub fn branch(&self) -> Result<String, String> {
        self.git(&["symbolic-ref", "--short", "-q", "HEAD"])
            .or_else(|_| self.git(&["rev-parse", "--short", "HEAD"]))
            .map(|s| s.trim().to_owned())
    }

    /// The staged text of a file, or `None` when it is not in the index.
    pub fn staged(&self, literal: &str) -> Result<Option<String>, String> {
        if self.git(&["ls-files", "--stage", "--", literal])?.is_empty() {
            return Ok(None);
        }
        self.git(&["show", "--no-ext-diff", "--no-textconv", &format!(":./{literal}")])
            .map(Some)
    }

    /// Both sides of a change: the text at HEAD and the text on disk. A missing side is empty.
    pub fn compare(&self, relative: &str) -> Result<Comparison, String> {
        let literal = relative.replace('\\', "/");
        let status = self
            .changes()?
            .into_iter()
            .find(|c| c.path == literal)
            .map(|c| c.status)
            .unwrap_or_else(|| "  ".into());
        let added = status == "??" || status.starts_with('A');
        let deleted = status.contains('D');
        // `changes` returned this exact path, or Git resolves it inside this folder only.
        if Path::new(relative)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err("Compare requires a workspace-relative path.".into());
        }
        let original = if added {
            String::new()
        } else {
            self.git(&["show", "--no-ext-diff", "--no-textconv", &format!("HEAD:./{literal}")])?
        };
        if original.contains('\0') {
            return Err("Binary files cannot be compared.".into());
        }
        let current = if deleted && !self.root.join(relative).exists() {
            String::new()
        } else {
            self.read(relative)?
        };
        // Unlike `original`, these also change when only the staged entry or its mode does.
        let staged = self.git(&["ls-files", "--stage", "--", &literal])?;
        let mut hash = <sha2::Sha256 as sha2::Digest>::new();
        for part in [&status, &original, &staged, &current] {
            sha2::Digest::update(&mut hash, (part.len() as u64).to_le_bytes());
            sha2::Digest::update(&mut hash, part.as_bytes());
        }
        let review = sha2::Digest::finalize(hash)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Ok(Comparison {
            original,
            current,
            status,
            review,
        })
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new("git");
        cmd.current_dir(dunce::simplified(&self.root))
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Could not start Git: {e}"))?;
        let output = child.stdout.take().ok_or("Git stdout unavailable")?;
        let exceeded = Arc::new(AtomicBool::new(false));
        let flag = exceeded.clone();
        let reader = thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = output.take((MAX_TEXT + 1) as u64).read_to_end(&mut bytes);
            flag.store(bytes.len() > MAX_TEXT, Ordering::Release);
            result.map(|_| bytes)
        });
        let started = Instant::now();
        let status = loop {
            if exceeded.load(Ordering::Acquire) || started.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err("Git output exceeded 2 MiB or the 10-second time limit.".into());
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(e.to_string());
                }
            }
        };
        let bytes = reader
            .join()
            .map_err(|_| "Git output reader failed")?
            .map_err(|e| e.to_string())?;
        if bytes.len() > MAX_TEXT {
            return Err("Git output exceeds 2 MiB.".into());
        }
        if !status.success() {
            return Err("Git command failed. Check that this is a repository; HEAD diffs require an initial commit.".into());
        }
        String::from_utf8(bytes).map_err(|_| "Git returned a non-UTF-8 filename or diff.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lean-ide-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        dir
    }
    #[test]
    fn text_limits_and_outside_paths() {
        let dir = fixture();
        fs::write(dir.join("text.txt"), "hello\r\n世界").unwrap();
        fs::write(dir.join("binary"), [1, 0, 3]).unwrap();
        fs::write(dir.join("large"), vec![b'x'; MAX_TEXT + 1]).unwrap();
        let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
        assert_eq!(ws.read("text.txt").unwrap(), "hello\r\n世界");
        assert!(ws.read("binary").is_err());
        assert!(ws.read("large").is_err());
        assert!(ws.list("..").is_err());
        assert!(ws.diff("../outside").is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn symlink_cannot_escape_workspace() {
        let dir = fixture();
        let outside = fixture();
        fs::write(outside.join("secret"), "outside").unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), dir.join("link")).unwrap();
        let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
        assert!(ws.read("link").is_err());
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(outside).unwrap();
    }
    #[test]
    fn git_status_and_diff_preserve_literal_names() {
        let dir = fixture();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["config", "user.name", "Test"],
        ] {
            assert!(Command::new("git")
                .current_dir(&dir)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        fs::write(dir.join("a [1].txt"), "before\n").unwrap();
        assert!(Command::new("git")
            .current_dir(&dir)
            .args(["add", "--", "a [1].txt"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&dir)
            .args(["-c", "core.hooksPath=/dev/null", "commit", "-qm", "fixture"])
            .status()
            .unwrap()
            .success());
        fs::write(dir.join("a [1].txt"), "after\n").unwrap();
        fs::write(dir.join("new.txt"), "new").unwrap();
        let ws = Workspace::open(dir.to_str().unwrap()).unwrap();
        assert_eq!(ws.changes().unwrap().len(), 2);
        assert!(ws.diff("a [1].txt").unwrap().contains("+after"));
        assert!(ws.diff("new.txt").unwrap().contains("+new"));
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("sub/nested.txt"), "nested\n").unwrap();
        let sub = Workspace::open(dir.join("sub").to_str().unwrap()).unwrap();
        let changes = sub.changes().unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].path, "nested.txt");
        assert!(sub.diff("nested.txt").unwrap().contains("+nested"));
        assert!(Command::new("git")
            .current_dir(&dir)
            .args(["add", "--", "sub"])
            .status()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .current_dir(&dir)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                "nested fixture"
            ])
            .status()
            .unwrap()
            .success());
        fs::write(dir.join("sub/nested.txt"), "nested changed\n").unwrap();
        assert!(sub.diff("nested.txt").unwrap().contains("+nested changed"));
        fs::remove_dir_all(dir).unwrap();
    }
}
