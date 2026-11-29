//! Locked-state site index for the desktop assistant.
//!
//! While the vault is locked the assistant still has to decide whether a login
//! is new, a changed password, or another account for a site you already have.
//! This index answers those questions without readable metadata: hosts and
//! usernames are stored only as keyed hashes, and passwords only as a 32-bit
//! keyed fingerprint (enough to avoid asking twice, too short to confirm a
//! guess). The keys are protected with Windows DPAPI for the current user, the
//! body is sealed with XChaCha20-Poly1305, and nothing here can decrypt an item.
use crate::device_protection::{platform_protect, platform_unprotect};
use crate::vault::{self, Result};
use hmac::{Hmac, Mac};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const KEY_FILE: &str = "assistant.device";
const BODY_FILE: &str = "assistant-index.bin";
const MAX_BODY: u64 = 64 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
struct Keys {
    v: u8,
    vault_id: String,
    index_key: Vec<u8>,
    file_key: Vec<u8>,
    inbox_public: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Item {
    /// Keyed hash of the normalized host.
    s: String,
    logins: Vec<LoginHash>,
}

#[derive(Clone, Serialize, Deserialize)]
struct LoginHash {
    /// Login id inside the item, empty for its main login.
    i: String,
    /// Keyed hash of host and lowercase username.
    u: String,
    /// 32-bit keyed fingerprint of host, username and password.
    p: String,
}

/// A credential to index: login id ("" for the main login), username, password.
pub struct Source<'a> {
    pub id: &'a str,
    pub url: &'a str,
    pub logins: Vec<(&'a str, &'a str, &'a str)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lookup {
    /// "new", "update", "add" or "unchanged".
    pub kind: &'static str,
    pub item: Option<String>,
    pub login: Option<String>,
    pub title: Option<String>,
}

impl Lookup {
    pub fn new() -> Self {
        Self { kind: "new", item: None, login: None, title: None }
    }
}

pub struct SiteIndex {
    dir: Option<PathBuf>,
    keys: Option<Keys>,
    items: BTreeMap<String, Item>,
    dirty: bool,
}

/// Lowercase host without a leading "www.", for http(s) URLs only.
pub fn site_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    Some(host.strip_prefix("www.").map(str::to_owned).unwrap_or(host))
}

pub fn same_user(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn random_key() -> Result<Vec<u8>> {
    let mut key = vec![0u8; 32];
    OsRng.try_fill_bytes(&mut key).map_err(|_| "randomError")?;
    Ok(key)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl SiteIndex {
    pub fn disabled() -> Self {
        Self { dir: None, keys: None, items: BTreeMap::new(), dirty: false }
    }

    pub fn open(dir: &Path) -> Self {
        let mut index = Self { dir: Some(dir.to_path_buf()), ..Self::disabled() };
        let keys = std::fs::read(dir.join(KEY_FILE))
            .ok()
            .filter(|bytes| bytes.len() <= 16 * 1024)
            .and_then(|bytes| platform_unprotect(&bytes).ok())
            .and_then(|plain| serde_json::from_slice::<Keys>(&plain).ok())
            .filter(|keys| keys.v == 1 && keys.index_key.len() == 32 && keys.file_key.len() == 32 && keys.inbox_public.len() == 32);
        if let Some(keys) = keys {
            let body = std::fs::metadata(dir.join(BODY_FILE))
                .ok()
                .filter(|meta| meta.len() <= MAX_BODY)
                .and_then(|_| std::fs::read(dir.join(BODY_FILE)).ok())
                .and_then(|sealed| {
                    let key: [u8; 32] = keys.file_key.as_slice().try_into().ok()?;
                    vault::unseal(&key, &sealed, Self::aad(&keys.vault_id).as_bytes()).ok()
                })
                .and_then(|plain| serde_json::from_slice::<BTreeMap<String, Item>>(&plain).ok());
            index.items = body.unwrap_or_default();
            index.keys = Some(keys);
        }
        index
    }

    fn aad(vault_id: &str) -> String {
        format!("passwards:v1:assistant-index:{vault_id}")
    }

    /// Bind the index to a vault and its inbox key. A different vault or key
    /// starts a new index with fresh keys, so stale hashes never carry over.
    pub fn bind(&mut self, vault_id: &str, inbox_public: &[u8; 32]) -> Result<()> {
        if self.dir.is_none() {
            return Ok(());
        }
        let current = self.keys.as_ref().is_some_and(|keys| keys.vault_id == vault_id && keys.inbox_public == inbox_public);
        if !current {
            self.keys = Some(Keys {
                v: 1,
                vault_id: vault_id.to_owned(),
                index_key: random_key()?,
                file_key: random_key()?,
                inbox_public: inbox_public.to_vec(),
            });
            self.items.clear();
            self.dirty = true;
        }
        Ok(())
    }

    pub fn inbox_public(&self, vault_id: &str) -> Option<[u8; 32]> {
        self.keys
            .as_ref()
            .filter(|keys| keys.vault_id == vault_id)
            .and_then(|keys| keys.inbox_public.as_slice().try_into().ok())
    }

    fn mac(&self, parts: &[&[u8]], length: usize) -> Option<String> {
        let keys = self.keys.as_ref()?;
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&keys.index_key).ok()?;
        for part in parts {
            mac.update(&(part.len() as u32).to_le_bytes());
            mac.update(part);
        }
        Some(hex(&mac.finalize().into_bytes()[..length]))
    }

    fn site(&self, host: &str) -> Option<String> {
        self.mac(&[b"site", host.as_bytes()], 16)
    }

    fn user(&self, host: &str, username: &str) -> Option<String> {
        let username = Zeroizing::new(username.trim().to_lowercase());
        self.mac(&[b"user", host.as_bytes(), username.as_bytes()], 16)
    }

    fn fingerprint(&self, host: &str, username: &str, password: &str) -> Option<String> {
        let username = Zeroizing::new(username.trim().to_lowercase());
        self.mac(&[b"pass", host.as_bytes(), username.as_bytes(), password.as_bytes()], 4)
    }

    fn item(&self, source: &Source) -> Option<Item> {
        let host = site_host(source.url)?;
        let logins = source
            .logins
            .iter()
            .filter(|(_, username, password)| !username.is_empty() || !password.is_empty())
            .filter_map(|(id, username, password)| {
                Some(LoginHash {
                    i: (*id).to_owned(),
                    u: self.user(&host, username)?,
                    p: self.fingerprint(&host, username, password)?,
                })
            })
            .collect();
        Some(Item { s: self.site(&host)?, logins })
    }

    pub fn rebuild(&mut self, sources: &[Source]) {
        if self.keys.is_none() {
            return;
        }
        let items: BTreeMap<String, Item> = sources
            .iter()
            .filter_map(|source| Some((source.id.to_owned(), self.item(source)?)))
            .collect();
        self.items = items;
        self.dirty = true;
    }

    pub fn upsert(&mut self, source: &Source) {
        if self.keys.is_none() {
            return;
        }
        match self.item(source) {
            Some(item) => {
                self.items.insert(source.id.to_owned(), item);
            }
            None => {
                self.items.remove(source.id);
            }
        }
        self.dirty = true;
    }

    pub fn remove(&mut self, id: &str) {
        if self.items.remove(id).is_some() {
            self.dirty = true;
        }
    }

    pub fn lookup(&self, origin: &str, username: &str, password: &str) -> Lookup {
        let (Some(host), Some(_)) = (site_host(origin), self.keys.as_ref()) else {
            return Lookup::new();
        };
        let (Some(site), Some(user), Some(print)) = (
            self.site(&host),
            self.user(&host, username),
            self.fingerprint(&host, username, password),
        ) else {
            return Lookup::new();
        };
        let mut first = None;
        for (id, item) in self.items.iter().filter(|(_, item)| item.s == site) {
            first.get_or_insert_with(|| id.clone());
            if !username.trim().is_empty()
                && let Some(login) = item.logins.iter().find(|login| login.u == user)
            {
                let kind = if login.p == print { "unchanged" } else { "update" };
                return Lookup { kind, item: Some(id.clone()), login: Some(login.i.clone()), title: None };
            }
        }
        match first {
            Some(item) => Lookup { kind: "add", item: Some(item), login: None, title: None },
            None => Lookup::new(),
        }
    }

    /// Record a queued capture so the same login is not offered again before
    /// the next unlock rebuilds the index from the real items.
    pub fn note(&mut self, item: &str, login: &str, origin: &str, username: &str, password: &str) {
        let Some(host) = site_host(origin) else { return };
        let (Some(site), Some(user), Some(print)) = (
            self.site(&host),
            self.user(&host, username),
            self.fingerprint(&host, username, password),
        ) else {
            return;
        };
        let entry = self.items.entry(item.to_owned()).or_insert_with(|| Item { s: site, logins: Vec::new() });
        match entry.logins.iter_mut().find(|value| value.u == user) {
            Some(value) => value.p = print,
            None => entry.logins.push(LoginHash { i: login.to_owned(), u: user, p: print }),
        }
        self.dirty = true;
    }

    pub fn flush(&mut self) -> Result<()> {
        let (Some(dir), Some(keys)) = (self.dir.as_ref(), self.keys.as_ref()) else {
            return Ok(());
        };
        if !self.dirty {
            return Ok(());
        }
        let key_plain = Zeroizing::new(serde_json::to_vec(keys).map_err(|_| "storageError")?);
        let protected = platform_protect(&key_plain)?;
        let body = Zeroizing::new(serde_json::to_vec(&self.items).map_err(|_| "storageError")?);
        let file_key: [u8; 32] = keys.file_key.as_slice().try_into().map_err(|_| "storageError")?;
        let sealed = vault::seal(&file_key, &body, Self::aad(&keys.vault_id).as_bytes())?;
        write_atomic(dir, KEY_FILE, &protected)?;
        write_atomic(dir, BODY_FILE, &sealed)?;
        self.dirty = false;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.keys = None;
        self.items.clear();
        self.dirty = false;
        if let Some(dir) = &self.dir {
            let _ = std::fs::remove_file(dir.join(KEY_FILE));
            let _ = std::fs::remove_file(dir.join(BODY_FILE));
        }
    }
}

fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let temp = dir.join(format!(".assistant-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|_| "storageError")?;
        file.write_all(bytes).map_err(|_| "storageError")?;
        file.sync_all().map_err(|_| "storageError")?;
        drop(file);
        std::fs::rename(&temp, dir.join(name)).map_err(|_| "storageError".to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn index_finds_sites_without_storing_readable_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let mut index = SiteIndex::open(dir.path());
        index.bind("vault-a", &[9; 32]).unwrap();
        index.rebuild(&[Source {
            id: "item-1",
            url: "https://www.example.test/login",
            logins: vec![("", "Person@Example.test", "Fictional-1!"), ("second", "other", "Fictional-2!")],
        }]);
        index.flush().unwrap();
        for file in [KEY_FILE, BODY_FILE] {
            let bytes = std::fs::read(dir.path().join(file)).unwrap();
            for secret in ["example.test", "person@example.test", "Fictional-1!", "other"] {
                assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
            }
        }
        let reopened = SiteIndex::open(dir.path());
        assert_eq!(reopened.inbox_public("vault-a"), Some([9; 32]));
        assert_eq!(reopened.inbox_public("vault-b"), None);
        let same = reopened.lookup("https://example.test", "person@example.test", "Fictional-1!");
        assert_eq!(same.kind, "unchanged");
        let changed = reopened.lookup("https://example.test", "PERSON@example.test", "Changed!");
        assert_eq!((changed.kind, changed.item.as_deref(), changed.login.as_deref()), ("update", Some("item-1"), Some("")));
        let second = reopened.lookup("http://www.example.test", "other", "New!");
        assert_eq!((second.kind, second.login.as_deref()), ("update", Some("second")));
        assert_eq!(reopened.lookup("https://example.test", "new-user", "x").kind, "add");
        assert_eq!(reopened.lookup("https://unknown.test", "person@example.test", "x").kind, "new");
        let mut index = reopened;
        index.note("pending", "", "https://unknown.test", "a", "b");
        assert_eq!(index.lookup("https://unknown.test", "a", "b").kind, "unchanged");
        index.bind("vault-b", &[9; 32]).unwrap();
        assert_eq!(index.lookup("https://example.test", "other", "x").kind, "new");
    }
}
