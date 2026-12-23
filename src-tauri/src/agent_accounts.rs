//! App-private account metadata. Provider logins remain owned by their CLIs.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
static WRITES: Mutex<()> = Mutex::new(());
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub endpoint: Option<String>,
    pub auth_mode: String,
    #[serde(default)]
    pub env_key: Option<String>,
    #[serde(default)]
    pub config_dir: Option<String>,
    #[serde(default = "native")]
    pub runtime: String,
}
fn native() -> String {
    "native".into()
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountView {
    #[serde(flatten)]
    pub account: Account,
    pub has_secret: bool,
    pub credential_generation: u64,
}
#[derive(Serialize)]
pub struct AccountList {
    pub revision: u64,
    pub accounts: Vec<AccountView>,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    revision: u64,
    accounts: Vec<Account>,
    #[serde(default)]
    generations: std::collections::BTreeMap<String, u64>,
}
pub struct Registry {
    directory: PathBuf,
    secrets: Mutex<HashMap<String, String>>,
}
fn distro_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}
fn cli_path(a: &Account) -> Option<String> {
    let raw = a.config_dir.as_ref()?;
    let native = a.runtime == "native";
    let path = if native {
        fs::canonicalize(raw)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| raw.clone())
    } else {
        raw.clone()
    };
    let windows = native && (cfg!(windows) || path.as_bytes().get(1) == Some(&b':'));
    let path = if windows {
        path.replace('\\', "/").to_lowercase()
    } else {
        path
    };
    let normalized = path
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .map(|p| {
            if windows {
                p.trim_end_matches([' ', '.'])
            } else {
                p
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    Some(normalized)
}
fn check_aliases(accounts: &[Account], a: &Account) -> Result<(), String> {
    if !matches!(a.provider.as_str(), "codex" | "claude") {
        return Ok(());
    }
    for b in accounts.iter().filter(|b| {
        b.id != a.id && b.provider == a.provider && b.runtime.eq_ignore_ascii_case(&a.runtime)
    }) {
        if a.auth_mode == "cli-current" || b.auth_mode == "cli-current" {
            return Err("Current CLI login must be the only account for this provider and runtime; use distinct isolated configurations instead".into());
        }
        if cli_path(a) == cli_path(b) {
            return Err("CLI configuration is already assigned to another account".into());
        }
    }
    Ok(())
}
fn destination_changed(a: &Account, b: &Account) -> bool {
    a.provider != b.provider
        || a.endpoint != b.endpoint
        || a.auth_mode != b.auth_mode
        || a.env_key != b.env_key
        || a.runtime != b.runtime
}
fn id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
fn check_id(id: &str) -> Result<(), String> {
    if id_ok(id) {
        Ok(())
    } else {
        Err("Invalid account ID".into())
    }
}
fn regular(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err("Cannot inspect account storage".into()),
        Ok(m) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if m.file_attributes() & 0x400 != 0 {
                    return Err("Account storage cannot contain reparse points".into());
                }
            }
            if !m.is_file() {
                return Err("Account storage must be a regular file".into());
            }
            Ok(true)
        }
    }
}
fn validate(a: &Account) -> Result<(), String> {
    check_id(&a.id)?;
    if a.name.trim().is_empty() || a.name.len() > 128 || a.name.chars().any(char::is_control) {
        return Err("Invalid account name".into());
    }
    let cli = matches!(a.provider.as_str(), "codex" | "claude");
    if !cli
        && !matches!(
            a.provider.as_str(),
            "openai" | "anthropic" | "openai-compatible"
        )
    {
        return Err("Unknown provider".into());
    }
    if a.model.len() > 256
        || a.model.chars().any(char::is_control)
        || (!cli && a.model.trim().is_empty())
    {
        return Err("API accounts require a model".into());
    }
    if a.runtime != "native" && !(a.runtime.starts_with("wsl:") && distro_ok(&a.runtime[4..])) {
        return Err("Invalid account runtime".into());
    }
    if cli {
        if !matches!(a.auth_mode.as_str(), "cli-current" | "cli-isolated")
            || a.endpoint.is_some()
            || a.env_key.is_some()
        {
            return Err("CLI accounts require CLI authentication".into());
        }
        if a.auth_mode == "cli-isolated" && a.config_dir.is_none() {
            return Err("Isolated CLI accounts require a config directory".into());
        }
        if a.auth_mode == "cli-current" && a.config_dir.is_some() {
            return Err("Current CLI accounts cannot override configuration".into());
        }
    } else {
        if !matches!(a.auth_mode.as_str(), "api-key" | "env") || a.config_dir.is_some() {
            return Err("Invalid API authentication".into());
        }
        if a.auth_mode == "env" {
            let key = a.env_key.as_deref().unwrap_or("");
            if key.is_empty()
                || key.len() > 128
                || !key.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit())
                })
            {
                return Err("Invalid environment variable name".into());
            }
        } else if a.env_key.is_some() {
            return Err("API key accounts cannot also select an environment variable".into());
        }
        if a.provider == "openai-compatible" && a.endpoint.is_none() {
            return Err("Compatible accounts require an endpoint".into());
        }
    }
    if let Some(path) = &a.config_dir {
        let windows = path.as_bytes().get(1) == Some(&b':')
            && path
                .as_bytes()
                .get(2)
                .is_some_and(|b| *b == b'\\' || *b == b'/');
        if path.len() > 4096
            || path.chars().any(char::is_control)
            || (!path.starts_with('/') && !windows)
            || path.split(['/', '\\']).any(|p| p == "..")
        {
            return Err(
                "Config directory must be an absolute runtime path without parent traversal".into(),
            );
        }
        if a.runtime.starts_with("wsl:") && !path.starts_with('/') {
            return Err("WSL config directory must be a Linux path".into());
        }
    }
    if let Some(endpoint) = &a.endpoint {
        if endpoint.len() > 2048 {
            return Err("Endpoint is too long".into());
        }
        let u = url::Url::parse(endpoint).map_err(|_| "Invalid endpoint URL")?;
        let loopback = u.host_str().is_some_and(|h| {
            h == "localhost"
                || h == "[::1]"
                || h.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        if !(u.scheme() == "https" || (u.scheme() == "http" && loopback))
            || u.host_str().is_none()
            || !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
        {
            return Err(
                "Endpoint requires HTTPS or loopback HTTP, without credentials, query or fragment"
                    .into(),
            );
        }
    }
    Ok(())
}
impl Registry {
    pub fn open(directory: PathBuf) -> Result<Self, String> {
        if !directory.is_absolute() {
            return Err("Account directory must be absolute".into());
        }
        let mut path = directory.as_path();
        loop {
            let m = match fs::symlink_metadata(path) {
                Ok(m) => Some(m),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(_) => return Err("Cannot inspect account directory".into()),
            };
            if let Some(m) = m {
                if m.file_type().is_symlink() {
                    return Err("Account directory cannot contain links".into());
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if m.file_attributes() & 0x400 != 0 {
                        return Err("Account directory cannot contain reparse points".into());
                    }
                }
            }
            match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => path = p,
                _ => break,
            }
        }
        fs::create_dir_all(&directory).map_err(|_| "Cannot create account storage")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                .map_err(|_| "Cannot protect account storage")?;
        }
        Ok(Self {
            directory,
            secrets: Mutex::new(HashMap::new()),
        })
    }
    /// Serializes threads and, through the lock file, other AX windows.
    fn guard(&self) -> Result<(std::sync::MutexGuard<'static, ()>, fs::File), String> {
        let guard = WRITES.lock().map_err(|_| "Account lock failed")?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.directory.join("accounts.lock"))
            .map_err(|_| "Cannot open the account lock")?;
        fs2::FileExt::lock_exclusive(&file).map_err(|_| "Account lock failed")?;
        Ok((guard, file))
    }
    fn read(&self) -> Result<Stored, String> {
        let path = self.directory.join("accounts.json");
        if !regular(&path)? {
            return Ok(Stored {
                version: 1,
                ..Default::default()
            });
        }
        if fs::metadata(&path)
            .map_err(|_| "Cannot inspect accounts")?
            .len()
            > 256 * 1024
        {
            return Err("Account registry too large".into());
        }
        let data = fs::read(path).map_err(|_| "Cannot read accounts")?;
        let stored: Stored = serde_json::from_slice(&data)
            .map_err(|_| "Invalid account registry; original file retained")?;
        if stored.version != 1 || stored.accounts.len() > 64 {
            return Err("Unsupported account registry".into());
        }
        let mut ids = std::collections::HashSet::new();
        for a in &stored.accounts {
            validate(a)?;
            check_aliases(&stored.accounts, a)?;
            if !ids.insert(&a.id) {
                return Err("Duplicate account ID".into());
            }
        }
        Ok(stored)
    }
    fn view(&self, s: Stored) -> Result<AccountList, String> {
        let mut accounts = Vec::new();
        for account in s.accounts {
            let has_secret = self.has_secret(&account.id)?;
            accounts.push(AccountView {
                credential_generation: s.generations.get(&account.id).copied().unwrap_or(0),
                account,
                has_secret,
            });
        }
        Ok(AccountList {
            revision: s.revision,
            accounts,
        })
    }
    pub fn list(&self) -> Result<AccountList, String> {
        let _guard = self.guard()?;
        self.view(self.read()?)
    }
    pub fn save(&self, account: Account, expected_revision: u64) -> Result<AccountList, String> {
        validate(&account)?;
        let _guard = self.guard()?;
        let mut s = self.read()?;
        if s.revision != expected_revision {
            return Err("Accounts changed; reload before saving".into());
        }
        check_aliases(&s.accounts, &account)?;
        let account_id = account.id.clone();
        if let Some(old) = s.accounts.iter_mut().find(|a| a.id == account.id) {
            // Remove first: a crash may lose the key, but can never forward it to a new destination.
            if destination_changed(old, &account) {
                self.remove_secret(&account.id)?;
            }
            *old = account;
        } else {
            if s.accounts.len() >= 64 {
                return Err("Account limit reached".into());
            }
            s.accounts.push(account);
        }
        s.revision = s.revision.checked_add(1).ok_or("Revision limit reached")?;
        s.generations.insert(account_id, s.revision);
        self.write(
            "accounts.json",
            &serde_json::to_vec_pretty(&s).map_err(|_| "Cannot serialize accounts")?,
        )?;
        self.view(s)
    }
    pub fn delete(&self, id: &str, expected_revision: u64) -> Result<AccountList, String> {
        check_id(id)?;
        let _guard = self.guard()?;
        let mut s = self.read()?;
        if s.revision != expected_revision {
            return Err("Accounts changed; reload before deleting".into());
        }
        s.accounts.retain(|a| a.id != id);
        s.revision = s.revision.checked_add(1).ok_or("Revision limit reached")?;
        s.generations.remove(id);
        self.write(
            "accounts.json",
            &serde_json::to_vec_pretty(&s).map_err(|_| "Cannot serialize accounts")?,
        )?;
        self.remove_secret(id)?;
        self.view(s)
    }
    fn write(&self, name: &str, data: &[u8]) -> Result<(), String> {
        if data.len() > 256 * 1024 {
            return Err("Account registry too large".into());
        }
        use std::io::Write;
        let path = self.directory.join(name);
        regular(&path)?;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "Invalid system time")?
            .as_nanos();
        let tmp = self.directory.join(format!(
            ".{name}.{}.{stamp}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options
            .open(&tmp)
            .map_err(|_| "Cannot create account transaction; retain existing data")?;
        let result = (|| {
            f.write_all(data)
                .map_err(|_| "Cannot write account transaction")?;
            f.sync_all()
                .map_err(|_| "Cannot flush account transaction")?;
            drop(f);
            #[cfg(windows)]
            {
                use std::os::windows::ffi::OsStrExt;
                use windows_sys::Win32::Storage::FileSystem::{
                    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
                };
                let a: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
                let b: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                if unsafe {
                    MoveFileExW(
                        a.as_ptr(),
                        b.as_ptr(),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                } == 0
                {
                    return Err("Cannot replace account file".into());
                }
            }
            #[cfg(not(windows))]
            fs::rename(&tmp, &path).map_err(|_| "Cannot replace account file")?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
    fn has_secret(&self, id: &str) -> Result<bool, String> {
        #[cfg(windows)]
        {
            regular(&self.directory.join(format!("{id}.dpapi")))
        }
        #[cfg(not(windows))]
        {
            Ok(self
                .secrets
                .lock()
                .map_err(|_| "Secret lock failed")?
                .contains_key(id))
        }
    }
    pub fn put_secret(&self, id: &str, secret: &str) -> Result<(), String> {
        check_id(id)?;
        if secret.is_empty() || secret.len() > 16384 || secret.chars().any(char::is_control) {
            return Err("Invalid API key".into());
        }
        let _guard = self.guard()?;
        if !self
            .read()?
            .accounts
            .iter()
            .any(|a| a.id == id && a.auth_mode == "api-key")
        {
            return Err("Select a saved API-key account first".into());
        }
        self.bump_revision(id)?;
        #[cfg(windows)]
        {
            self.write(&format!("{id}.dpapi"), &protect(secret.as_bytes(), true)?)
        }
        #[cfg(not(windows))]
        {
            self.secrets
                .lock()
                .map_err(|_| "Secret lock failed")?
                .insert(id.into(), secret.into());
            Ok(())
        }
    }
    pub fn get_secret(&self, id: &str) -> Result<Option<String>, String> {
        check_id(id)?;
        let _guard = self.guard()?;
        if !self
            .read()?
            .accounts
            .iter()
            .any(|a| a.id == id && a.auth_mode == "api-key")
        {
            return Ok(None);
        }
        #[cfg(windows)]
        {
            let p = self.directory.join(format!("{id}.dpapi"));
            if !regular(&p)? {
                return Ok(None);
            }
            if fs::metadata(&p).map_err(|_| "Cannot inspect secret")?.len() > 65536 {
                return Err("Invalid secret storage".into());
            }
            let data = fs::read(p).map_err(|_| "Cannot read secret")?;
            String::from_utf8(protect(&data, false)?)
                .map(Some)
                .map_err(|_| "Invalid secret encoding".into())
        }
        #[cfg(not(windows))]
        {
            Ok(self
                .secrets
                .lock()
                .map_err(|_| "Secret lock failed")?
                .get(id)
                .cloned())
        }
    }
    pub fn delete_secret(&self, id: &str) -> Result<(), String> {
        check_id(id)?;
        let _guard = self.guard()?;
        self.bump_revision(id)?;
        self.remove_secret(id)
    }
    fn bump_revision(&self, id: &str) -> Result<(), String> {
        let mut stored = self.read()?;
        stored.revision = stored
            .revision
            .checked_add(1)
            .ok_or("Revision limit reached")?;
        if stored.accounts.iter().any(|account| account.id == id) {
            stored.generations.insert(id.into(), stored.revision);
        }
        self.write(
            "accounts.json",
            &serde_json::to_vec_pretty(&stored).map_err(|_| "Cannot serialize accounts")?,
        )
    }
    fn remove_secret(&self, id: &str) -> Result<(), String> {
        #[cfg(windows)]
        {
            let p = self.directory.join(format!("{id}.dpapi"));
            if regular(&p)? {
                fs::remove_file(p).map_err(|_| "Cannot remove secret")?;
            }
        }
        self.secrets
            .lock()
            .map_err(|_| "Secret lock failed")?
            .remove(id);
        Ok(())
    }
}
#[cfg(windows)]
fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        },
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err("Windows could not access the account secret".into());
    }
    let data =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        std::ptr::write_bytes(output.pbData, 0, output.cbData as usize);
        LocalFree(output.pbData as _);
    }
    Ok(data)
}
#[cfg(test)]
mod tests {
    use super::*;
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    fn fixture() -> Registry {
        Registry::open(std::env::temp_dir().join(format!(
            "lean-accounts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )))
        .unwrap()
    }
    fn account() -> Account {
        Account {
            id: "personal".into(),
            name: "Personal".into(),
            provider: "openai".into(),
            model: "example-model".into(),
            endpoint: None,
            auth_mode: "api-key".into(),
            env_key: None,
            config_dir: None,
            runtime: native(),
        }
    }
    #[test]
    fn changed_destination_invalidates_key_but_label_keeps_it() {
        let r = fixture();
        r.save(account(), 0).unwrap();
        r.put_secret("personal", "original-key").unwrap();
        let mut a = account();
        a.name = "Renamed".into();
        r.save(a.clone(), r.list().unwrap().revision).unwrap();
        assert!(r.get_secret("personal").unwrap().is_some());
        a.endpoint = Some("https://different.example/v1".into());
        r.save(a.clone(), r.list().unwrap().revision).unwrap();
        assert!(r.get_secret("personal").unwrap().is_none());
        assert!(!r.list().unwrap().accounts[0].has_secret);
        r.put_secret("personal", "replacement-key").unwrap();
        a.provider = "anthropic".into();
        r.save(a.clone(), r.list().unwrap().revision).unwrap();
        assert!(r.get_secret("personal").unwrap().is_none());
        r.put_secret("personal", "third-key").unwrap();
        a.auth_mode = "env".into();
        a.env_key = Some("API_KEY".into());
        r.save(a, r.list().unwrap().revision).unwrap();
        assert!(!r.list().unwrap().accounts[0].has_secret);
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[test]
    fn crash_left_temp_does_not_block_next_save() {
        let r = fixture();
        fs::write(r.directory.join(".accounts.json.tmp"), "old partial data").unwrap();
        r.save(account(), 0).unwrap();
        assert_eq!(r.list().unwrap().revision, 1);
        assert_eq!(
            fs::read_to_string(r.directory.join(".accounts.json.tmp")).unwrap(),
            "old partial data"
        );
        fs::remove_dir_all(r.directory).unwrap();
    }
    fn cli(id: &str, path: &str) -> Account {
        let mut a = account();
        a.id = id.into();
        a.provider = "codex".into();
        a.auth_mode = "cli-isolated".into();
        a.config_dir = Some(path.into());
        a
    }
    #[test]
    fn distro_names_and_profile_aliases() {
        let r = fixture();
        let mut a = cli("one", "/home/user/codex");
        a.runtime = "wsl:Ubuntu-22.04".into();
        r.save(a.clone(), 0).unwrap();
        let mut b = a.clone();
        b.id = "two".into();
        b.config_dir = Some("/home//user/./codex/".into());
        assert!(r.save(b.clone(), 1).is_err());
        b.config_dir = Some("/home/user/second".into());
        r.save(b.clone(), 1).unwrap();
        b.id = "current".into();
        b.auth_mode = "cli-current".into();
        b.config_dir = None;
        assert!(r.save(b, 2).is_err());
        a.runtime = "wsl:-bad".into();
        assert!(validate(&a).is_err());
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[test]
    fn windows_lexical_aliases_and_current_login_aliases() {
        let r = fixture();
        r.save(cli("first", "C:\\Profiles\\Codex"), 0).unwrap();
        assert!(r.save(cli("second", "c:/profiles/./codex/"), 1).is_err());
        let mut a = cli("current", "/unused");
        a.auth_mode = "cli-current".into();
        a.config_dir = None;
        a.provider = "claude".into();
        r.save(a.clone(), 1).unwrap();
        a.id = "another".into();
        assert!(r.save(a, 2).is_err());
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn native_profile_symlink_alias_rejected() {
        let r = fixture();
        let actual = r.directory.join("profile");
        fs::create_dir(&actual).unwrap();
        let alias = r.directory.join("alias");
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        r.save(cli("first", actual.to_str().unwrap()), 0).unwrap();
        assert!(r.save(cli("second", alias.to_str().unwrap()), 1).is_err());
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[test]
    fn secret_rotation_invalidates_registry_revision() {
        let r = fixture();
        r.save(account(), 0).unwrap();
        let first = r.list().unwrap().revision;
        r.put_secret("personal", "one").unwrap();
        let second = r.list().unwrap().revision;
        assert!(second > first);
        r.put_secret("personal", "two").unwrap();
        let third = r.list().unwrap().revision;
        assert!(third > second);
        r.delete_secret("personal").unwrap();
        assert!(r.list().unwrap().revision > third);
        assert!(r.save(account(), first).is_err());
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[test]
    fn cas_rejects_lost_update() {
        let r = fixture();
        r.save(account(), 0).unwrap();
        let mut a = account();
        a.name = "Other".into();
        assert!(r.save(a, 0).is_err());
        assert_eq!(r.list().unwrap().accounts[0].account.name, "Personal");
        assert!(r.delete("personal", 0).is_err());
        r.delete("personal", 1).unwrap();
        assert!(r.list().unwrap().accounts.is_empty());
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[test]
    fn rejects_bad_configuration() {
        let mut a = account();
        a.model.clear();
        assert!(validate(&a).is_err());
        a = account();
        a.id = "../escape".into();
        assert!(validate(&a).is_err());
        for endpoint in [
            "http://example.com",
            "https://user:password@example.com",
            "https://example.com?key=secret",
            "file:///tmp/a",
        ] {
            a = account();
            a.endpoint = Some(endpoint.into());
            assert!(validate(&a).is_err());
        }
        for endpoint in [
            "https://example.com/v1",
            "http://127.0.0.1:8080/v1",
            "http://[::1]:8080",
        ] {
            a = account();
            a.endpoint = Some(endpoint.into());
            assert!(validate(&a).is_ok());
        }
    }
    #[test]
    fn secret_not_in_metadata_and_removed() {
        let r = fixture();
        r.save(account(), 0).unwrap();
        r.put_secret("personal", "test-secret-not-a-real-key")
            .unwrap();
        assert!(r.list().unwrap().accounts[0].has_secret);
        assert_eq!(
            r.get_secret("personal").unwrap().as_deref(),
            Some("test-secret-not-a-real-key")
        );
        assert!(
            !String::from_utf8(fs::read(r.directory.join("accounts.json")).unwrap())
                .unwrap()
                .contains("test-secret")
        );
        assert!(r.put_secret("../escape", "value").is_err());
        r.delete_secret("personal").unwrap();
        assert!(r.get_secret("personal").unwrap().is_none());
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[cfg(not(windows))]
    #[test]
    fn unix_secrets_are_session_only() {
        let r = fixture();
        r.save(account(), 0).unwrap();
        r.put_secret("personal", "session-only").unwrap();
        let reopened = Registry::open(r.directory.clone()).unwrap();
        assert!(reopened.get_secret("personal").unwrap().is_none());
        for entry in fs::read_dir(&r.directory).unwrap() {
            let entry = entry.unwrap();
            assert!(["accounts.json", "accounts.lock"]
                .contains(&entry.file_name().to_str().unwrap()));
            assert!(!String::from_utf8_lossy(&fs::read(entry.path()).unwrap())
                .contains("session-only"));
        }
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[test]
    fn corrupt_metadata_retained() {
        let r = fixture();
        fs::write(r.directory.join("accounts.json"), b"broken").unwrap();
        assert!(r.save(account(), 0).is_err());
        assert_eq!(
            fs::read(r.directory.join("accounts.json")).unwrap(),
            b"broken"
        );
        fs::remove_dir_all(r.directory).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn refuses_metadata_symlink() {
        let r = fixture();
        let outside = r.directory.join("target");
        fs::write(&outside, b"untouched").unwrap();
        std::os::unix::fs::symlink(&outside, r.directory.join("accounts.json")).unwrap();
        assert!(r.save(account(), 0).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"untouched");
        fs::remove_dir_all(r.directory).unwrap();
    }
}
