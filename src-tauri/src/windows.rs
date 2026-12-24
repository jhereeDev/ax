//! One process per TX window. Slots keep the files that windows must not share apart.
use fs2::FileExt;
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

const MAX_WINDOWS: usize = 16;
/// Shared by every window. The least recently updated records leave first.
const MAX_RECORDS: usize = 128;
const MAX_CHECKPOINTS: usize = 8 * 1024 * 1024;

/// Holds an exclusive lock for the life of the window. Slot 0 uses the original storage location,
/// so drafts and workflow history written by earlier versions are found again.
pub struct Slot {
    index: usize,
    directory: PathBuf,
    _lock: File,
}
impl Slot {
    pub fn acquire(base: &Path) -> Result<Self, String> {
        Self::pick(base, None)
    }
    /// For a window that was asked to show one project: avoid storage holding another one's drafts.
    pub fn acquire_clean(base: &Path) -> Result<Self, String> {
        Self::pick(base, Some(false)).or_else(|_| Self::pick(base, None))
    }
    /// Take over the storage of a window that ended with unsaved drafts, or any free slot.
    pub fn recover(base: &Path) -> Result<Self, String> {
        Self::pick(base, Some(true)).or_else(|_| Self::pick(base, None))
    }
    fn pick(base: &Path, drafts: Option<bool>) -> Result<Self, String> {
        let windows = base.join("windows");
        fs::create_dir_all(&windows).map_err(|e| format!("Cannot create window storage: {e}"))?;
        for index in 0..MAX_WINDOWS {
            let lock = open_lock(&windows.join(format!("{index}.lock")))?;
            if lock.try_lock_exclusive().is_err() {
                continue;
            }
            let directory = slot_directory(base, index);
            if drafts.is_some_and(|wanted| wanted != has_drafts(&directory)) {
                continue;
            }
            fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
            return Ok(Self {
                index,
                directory,
                _lock: lock,
            });
        }
        Err(format!("TX supports {MAX_WINDOWS} open windows."))
    }
    pub fn index(&self) -> usize {
        self.index
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
}

/// Accounts used by this window. A shared lock lets several windows use one account, and stops any
/// of them from editing or deleting it meanwhile. The system drops the locks if a window crashes.
pub struct AccountUses {
    directory: PathBuf,
    held: std::collections::HashMap<String, File>,
}
impl AccountUses {
    pub fn open(base: &Path) -> Result<Self, String> {
        let directory = base.join("windows").join("accounts");
        fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        Ok(Self {
            directory,
            held: Default::default(),
        })
    }
    fn file(&self, id: &str) -> Result<File, String> {
        use sha2::Digest;
        // Ids are user text, so they never become file names directly.
        let name: String = sha2::Sha256::digest(id.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        open_lock(&self.directory.join(format!("{name}.lock")))
    }
    pub fn hold(&mut self, id: &str) -> Result<(), String> {
        if !self.held.contains_key(id) {
            let file = self.file(id)?;
            FileExt::try_lock_shared(&file)
                .map_err(|_| "This account is being changed in another TX window. Try again.")?;
            self.held.insert(id.into(), file);
        }
        Ok(())
    }
    pub fn keep(&mut self, used: &std::collections::HashSet<String>) {
        self.held.retain(|id, _| used.contains(id));
    }
    /// Call after checking that this window no longer uses the account. Hold the result while editing.
    pub fn change(&mut self, id: &str) -> Result<File, String> {
        self.held.remove(id);
        let file = self.file(id)?;
        FileExt::try_lock_exclusive(&file).map_err(|_| {
            "Another TX window is using this account. Close its AI terminals and workflows first."
        })?;
        Ok(file)
    }
}

fn slot_directory(base: &Path, index: usize) -> PathBuf {
    if index == 0 {
        base.to_path_buf()
    } else {
        base.join("windows").join(index.to_string())
    }
}

/// An unreadable snapshot counts too: the user should decide what happens to it.
fn has_drafts(directory: &Path) -> bool {
    match crate::settings::read_recovery(directory) {
        Err(_) => true,
        Ok(saved) if saved.text.is_empty() => false,
        Ok(saved) => serde_json::from_str::<Value>(&saved.text).map_or(true, |value| {
            value["tabs"]
                .as_array()
                .is_none_or(|tabs| tabs.iter().any(|t| t["dirty"] == true))
        }),
    }
}

/// Windows that are no longer open but still hold unsaved drafts.
pub fn abandoned_drafts(base: &Path, own: usize) -> usize {
    (0..MAX_WINDOWS)
        .filter(|index| *index != own && has_drafts(&slot_directory(base, *index)))
        .filter(|index| {
            open_lock(&base.join("windows").join(format!("{index}.lock")))
                .is_ok_and(|lock| lock.try_lock_exclusive().is_ok())
        })
        .count()
}

fn open_lock(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("Cannot open lock file: {e}"))
}

/// The folder passed as `--open <path>`. `--new` asks for an empty window and gives an empty string.
pub fn requested_folder(args: impl IntoIterator<Item = String>) -> Option<String> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--new" {
            return Some(String::new());
        }
        if arg == "--open" {
            return args.next().filter(|p| !p.is_empty() && p.len() <= 4096);
        }
    }
    None
}

fn key(record: &Value) -> Option<(u64, String)> {
    Some((
        record["id"].as_u64()?,
        record["workspace"].as_str()?.to_owned(),
    ))
}

/// Combine this window's checkpoints with those other windows stored since it last read the file.
/// Only `touched` ids are taken from `ours`; anything else there may be a stale copy.
pub fn merge_checkpoints(
    stored: &str,
    ours: &str,
    touched: &[u64],
    removed: &[u64],
) -> Result<String, String> {
    let parse = |text: &str| -> Result<Vec<Value>, String> {
        if text.trim().is_empty() {
            return Ok(vec![]);
        }
        serde_json::from_str(text).map_err(|_| "Saved checkpoints are not valid JSON.".to_string())
    };
    let ours: Vec<Value> = parse(ours)?
        .into_iter()
        .filter(|r| key(r).is_some_and(|(id, _)| touched.contains(&id)))
        .collect();
    let mine: Vec<_> = ours.iter().filter_map(key).collect();
    let mut all: Vec<Value> = parse(stored)?
        .into_iter()
        .filter(|r| key(r).is_some_and(|k| !removed.contains(&k.0) && !mine.contains(&k)))
        .chain(ours)
        .filter(|r| key(r).is_some_and(|k| !removed.contains(&k.0)))
        .collect();
    all.sort_by_key(|r| std::cmp::Reverse(r["updated"].as_f64().unwrap_or(0.0) as u64));
    all.truncate(MAX_RECORDS);
    loop {
        let text = serde_json::to_string(&all).map_err(|e| e.to_string())?;
        if text.len() <= MAX_CHECKPOINTS {
            return Ok(text);
        }
        if all.len() <= 1 {
            return Err("Terminal checkpoint exceeds the storage limit.".into());
        }
        all.pop();
    }
}

/// Read, merge and write while no other window can do the same.
pub fn write_checkpoints(
    directory: &Path,
    ours: &str,
    touched: &[u64],
    removed: &[u64],
) -> Result<(), String> {
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let lock = open_lock(&directory.join("write.lock"))?;
    lock.lock_exclusive().map_err(|e| e.to_string())?;
    let stored = crate::settings::read_recovery(directory)?.text;
    let merged = merge_checkpoints(&stored, ours, touched, removed)?;
    crate::settings::write_recovery(directory, &merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ax-windows-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
    fn record(id: u64, updated: u64, screen: &str) -> Value {
        json!({"id":id,"workspace":"w","updated":updated,"screen":screen})
    }
    #[test]
    fn windows_get_separate_storage_and_reuse_a_released_slot() {
        let base = fixture("slots");
        let first = Slot::acquire(&base).unwrap();
        let second = Slot::acquire(&base).unwrap();
        assert_eq!(first.directory(), base);
        assert_eq!((first.index(), second.index()), (0, 1));
        assert_ne!(first.directory(), second.directory());
        drop(first);
        assert_eq!(Slot::acquire(&base).unwrap().index(), 0);
        drop(second);
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn drafts_of_a_crashed_window_are_found_and_taken_over() {
        let base = fixture("abandoned");
        let first = Slot::acquire(&base).unwrap();
        let _second = Slot::acquire(&base).unwrap();
        let third = Slot::acquire(&base).unwrap();
        let draft = |dirty: bool| json!({"version":1,"tabs":[{"dirty":dirty}]}).to_string();
        crate::settings::write_recovery(third.directory(), &draft(true)).unwrap();
        assert_eq!(abandoned_drafts(&base, first.index()), 0, "still open");
        drop(third);
        assert_eq!(abandoned_drafts(&base, first.index()), 1);
        assert_eq!(Slot::acquire_clean(&base).unwrap().index(), 3);
        let recovered = Slot::recover(&base).unwrap();
        assert_eq!(recovered.index(), 2);
        crate::settings::write_recovery(recovered.directory(), &draft(false)).unwrap();
        drop(recovered);
        assert_eq!(abandoned_drafts(&base, first.index()), 0);
        assert_eq!(Slot::recover(&base).unwrap().index(), 2, "any free slot otherwise");
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn an_account_in_use_by_another_window_cannot_be_changed() {
        let base = fixture("accounts");
        let mut one = AccountUses::open(&base).unwrap();
        let mut two = AccountUses::open(&base).unwrap();
        one.hold("../a").unwrap();
        two.hold("../a").unwrap();
        assert!(two.change("../a").is_err());
        one.keep(&Default::default());
        let change = two.change("../a").unwrap();
        assert!(one.hold("../a").is_err());
        one.hold("b").unwrap();
        drop(change);
        one.hold("../a").unwrap();
        drop((one, two));
        fs::remove_dir_all(base).unwrap();
    }
    #[test]
    fn open_argument_is_read_exactly() {
        let args = |v: &[&str]| requested_folder(v.iter().map(|s| s.to_string()));
        assert_eq!(args(&["ax", "--open", "C:\\a b"]), Some("C:\\a b".into()));
        assert_eq!(args(&["ax", "--open"]), None);
        assert_eq!(args(&["ax", "--new"]), Some(String::new()));
        assert_eq!(args(&["ax", "C:\\a"]), None);
    }
    #[test]
    fn another_windows_checkpoints_survive_a_write_and_deletions_stick() {
        let dir = fixture("merge");
        let write = |ours: Value, touched: &[u64], removed: &[u64]| {
            write_checkpoints(&dir, &ours.to_string(), touched, removed).unwrap()
        };
        write(json!([record(1, 10, "one")]), &[1], &[]);
        write(json!([record(2, 20, "two")]), &[2], &[]);
        // Window one still holds an old copy of record two; it must not overwrite the newer one.
        write(
            json!([record(1, 30, "one again"), record(2, 5, "stale")]),
            &[1],
            &[],
        );
        let read = || -> Vec<Value> {
            serde_json::from_str(&crate::settings::read_recovery(&dir).unwrap().text).unwrap()
        };
        assert_eq!(
            read(),
            vec![record(1, 30, "one again"), record(2, 20, "two")]
        );
        write(json!([record(2, 20, "two")]), &[], &[2]);
        assert_eq!(read(), vec![record(1, 30, "one again")]);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn unreadable_checkpoints_are_never_overwritten() {
        let dir = fixture("damaged");
        crate::settings::write_recovery(&dir, "{broken").unwrap_or(());
        let before = fs::read_dir(&dir).unwrap().count();
        assert!(merge_checkpoints("{broken", "[]", &[], &[]).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), before);
        fs::remove_dir_all(dir).unwrap();
    }
}
