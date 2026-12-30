use crate::memory::LockedKey;
use base64::Engine;
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use rand::{Rng, RngCore, rngs::OsRng, seq::SliceRandom};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub type Result<T> = std::result::Result<T, String>;
const FORMAT: u32 = 1;
const MEMORY_KIB: u32 = 65_536;
const ITERATIONS: u32 = 3;
const IDLE_SECONDS: u64 = 300;
const CLOUD_AAD: &[u8] = b"passwards:cloud-snapshot:v1:sha256";
const CLOUD_MAGIC: &[u8; 8] = b"PWCLD001";
const CLOUD_TRAILER: u64 = 80;

fn snapshot_digest(file: &mut File) -> Result<[u8; 32]> {
    file.rewind().map_err(|_| "storageError")?;
    let mut hash = Sha256::new();
    std::io::copy(file, &mut hash).map_err(|_| "storageError")?;
    Ok(hash.finalize().into())
}

fn db_error(_: rusqlite::Error) -> String {
    "storageError".into()
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    vault_id: String,
    salt: Vec<u8>,
    wrapped_key: Vec<u8>,
    memory: u32,
    iterations: u32,
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct ExtraField {
    pub label: String,
    pub value: String,
    pub hidden: bool,
}

/// An additional username and password stored in the same item, for sites
/// where you keep more than one account. The item's own username/password
/// remain its main login, so older versions and backups keep working.
#[derive(Clone, Default, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct Login {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub history: Vec<String>,
}

impl Login {
    pub fn new(username: &str, password: &str) -> Self {
        let mut login = Self::default();
        login.username = username.to_owned();
        login.password = password.to_owned();
        login
    }
}

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub username: String,
    pub password: String,
    pub url: String,
    #[serde(default)]
    pub favicon: String,
    pub notes: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub favorite: bool,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub fields: Vec<ExtraField>,
    #[serde(default)]
    pub history: Vec<String>,
    #[serde(default)]
    pub logins: Vec<Login>,
}

impl Entry {
    /// Every credential in the item: ("" for the main login or the login id,
    /// label, username, password).
    pub fn credentials(&self) -> Vec<(&str, &str, &str, &str)> {
        let mut all = vec![("", "", self.username.as_str(), self.password.as_str())];
        all.extend(self.logins.iter().map(|l| (l.id.as_str(), l.label.as_str(), l.username.as_str(), l.password.as_str())));
        all
    }
    pub fn index_source(&self) -> crate::assistant::index::Source<'_> {
        crate::assistant::index::Source {
            id: &self.id,
            url: &self.url,
            logins: self.credentials().into_iter().map(|(id, _, username, password)| (id, username, password)).collect(),
        }
    }
}

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct LoginRef {
    pub id: String,
    pub label: String,
    pub username: String,
}

#[derive(Clone, Serialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub title: String,
    pub username: String,
    pub url: String,
    pub favicon: String,
    pub folder: String,
    pub tags: Vec<String>,
    pub favorite: bool,
    pub updated_at: u64,
    pub extra_logins: usize,
    #[serde(skip)]
    pub logins: Vec<LoginRef>,
}
impl From<&Entry> for Summary {
    fn from(e: &Entry) -> Self {
        Self {
            id: e.id.clone(),
            title: e.title.clone(),
            username: e.username.clone(),
            url: e.url.clone(),
            favicon: e.favicon.clone(),
            folder: e.folder.clone(),
            tags: e.tags.clone(),
            favorite: e.favorite,
            updated_at: e.updated_at,
            extra_logins: e.logins.len(),
            logins: e
                .logins
                .iter()
                .map(|l| LoginRef { id: l.id.clone(), label: l.label.clone(), username: l.username.clone() })
                .collect(),
        }
    }
}

/// Side of a sync conflict shown to the user. Never contains secrets.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeItem {
    pub id: String,
    pub title: String,
    pub username: String,
    pub url: String,
    pub favicon: String,
    pub updated_at: u64,
    pub logins: usize,
}
impl From<&Entry> for MergeItem {
    fn from(e: &Entry) -> Self {
        Self {
            id: e.id.clone(),
            title: e.title.clone(),
            username: e.username.clone(),
            url: e.url.clone(),
            favicon: e.favicon.clone(),
            updated_at: e.updated_at,
            logins: 1 + e.logins.len(),
        }
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeConflict {
    pub key: String,
    /// "changed": the same item was edited on both sides.
    /// "sameLogin": a different item for the same site and username.
    pub kind: &'static str,
    pub local: MergeItem,
    pub incoming: MergeItem,
    pub password_differs: bool,
    pub incoming_newer: bool,
    /// "replace", "add", "new" or "skip".
    pub suggested: &'static str,
    pub copy_title: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergePreview {
    pub token: String,
    pub additions: usize,
    pub unchanged: usize,
    pub conflicts: Vec<MergeConflict>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MergeDecision {
    pub key: String,
    pub action: String,
    #[serde(default)]
    pub title: Option<String>,
}
#[derive(Default, Serialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MergeOutcome {
    pub added: usize,
    pub replaced: usize,
    pub combined: usize,
    pub copies: usize,
    pub kept: usize,
}
struct PlannedConflict {
    info: MergeConflict,
    incoming: Entry,
    local_id: String,
}
struct MergePlan {
    token: String,
    revision: u64,
    additions: Vec<Entry>,
    updates: Vec<Entry>,
    conflicts: Vec<PlannedConflict>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub exists: bool,
    pub unlocked: bool,
    pub idle_seconds: u64,
    pub legacy_pin_retired: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryView {
    #[serde(flatten)]
    pub entry: Entry,
    pub protected: bool,
    pub has_password: bool,
    pub has_notes: bool,
    pub grant_expires_at: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListQuery {
    pub search: String,
    pub filter: String,
    pub folder: String,
    pub sort: String,
    pub offset: usize,
    pub limit: usize,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub items: Vec<Summary>,
    pub total: usize,
    pub all_count: usize,
    pub favorite_count: usize,
    pub folders: Vec<String>,
}

struct Session {
    key: LockedKey,
    vault_id: String,
    index: BTreeMap<String, Summary>,
    touched: u64,
    // Dropped (and zeroized) with the session when the vault locks.
    merge: Option<MergePlan>,
}
pub struct Vault {
    conn: Connection,
    pub path: PathBuf,
    session: Option<Session>,
    legacy_pin_retired: bool,
    auth_failures: u8,
    auth_retry_at: Option<std::time::Instant>,
    skip_delete_confirmation: bool,
    backups: crate::backups::Backups,
    writable: bool,
    pub(crate) assistant: crate::assistant::index::SiteIndex,
    inbox_applied: usize,
}
const MAX_LOGINS: usize = 24;
const MAX_INBOX: usize = 500;
fn inbox_aad(vault_id: &str, id: &str) -> String {
    format!("passwards:v1:inbox:{vault_id}:{id}")
}
fn inbox_key_aad(vault_id: &str) -> String {
    format!("passwards:v1:inbox-key:{vault_id}")
}
fn push_history(history: &mut Vec<String>, password: &str) {
    if !password.is_empty() && !history.iter().any(|p| p == password) {
        history.insert(0, password.to_owned());
    }
    history.truncate(5);
}
fn merge_history(target: &mut Vec<String>, current: &str, other: &[String]) -> bool {
    let before = target.len();
    for password in other {
        if target.len() < 5 && password != current && !target.contains(password) {
            target.push(password.clone());
        }
    }
    target.len() != before
}
/// Readable site name for a new item: "accounts.google.com" -> "Google".
pub fn site_title(origin: &str) -> String {
    let host = crate::assistant::index::site_host(origin).unwrap_or_default();
    let labels: Vec<&str> = host.split('.').filter(|l| !l.is_empty()).collect();
    if host.parse::<std::net::IpAddr>().is_ok() || labels.len() < 2 {
        return if host.is_empty() { "Login".into() } else { host };
    }
    let mut name = labels[labels.len() - 2];
    if labels.len() >= 3
        && labels[labels.len() - 1].len() == 2
        && matches!(name, "co" | "com" | "org" | "net" | "gov" | "ac" | "edu")
    {
        name = labels[labels.len() - 3];
    }
    let mut chars = name.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or(host)
}

pub(crate) fn derive(password: &str, salt: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    let params = Params::new(MEMORY_KIB, ITERATIONS, 1, Some(32)).map_err(|_| "cryptoError")?;
    let mut key = Zeroizing::new([0; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, key.as_mut())
        .map_err(|_| "cryptoError")?;
    Ok(key)
}
pub(crate) fn seal(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(key.into());
    let mut nonce = [0u8; 24];
    OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|_| "randomError")?;
    let encrypted = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "cryptoError")?;
    let mut output = nonce.to_vec();
    output.extend_from_slice(&encrypted);
    Ok(output)
}
pub(crate) fn unseal(key: &[u8; 32], data: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    if data.len() < 40 {
        return Err("damagedVault".into());
    }
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(&data[..24]),
            Payload {
                msg: &data[24..],
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| "damagedVault".into())
}
/// "scheme://host[:port]" of an http(s) URL without embedded credentials.
pub fn canonical_origin(input: &str) -> Result<String> {
    if input.len() > 4096 {
        return Err("invalidUrl".into());
    }
    let url = url::Url::parse(input).map_err(|_| "invalidUrl")?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("invalidUrl".into());
    }
    Ok(url.origin().ascii_serialization())
}
fn entry_aad(vault_id: &str, id: &str) -> String {
    format!("nook:v1:entry:{vault_id}:{id}")
}
fn key_aad(id: &str) -> String {
    format!("nook:v1:wrapped-key:{id}")
}
/// Everything except identity and timestamps, as before: identical copies
/// imported on other devices are skipped.
fn full_fingerprint(entry: &Entry) -> Result<[u8; 32]> {
    let mut value = entry.clone();
    value.id.clear();
    value.created_at = 0;
    value.updated_at = 0;
    let bytes = Zeroizing::new(serde_json::to_vec(&value).map_err(|_| "cryptoError")?);
    Ok(Sha256::digest(bytes.as_slice()).into())
}
/// The fields a person edits. Items equal here differ only in password
/// history, favorite state or icon, which can be combined without asking.
fn content_fingerprint(entry: &Entry) -> Result<[u8; 32]> {
    let logins: Vec<(&str, &str, &str)> = entry
        .logins
        .iter()
        .map(|l| (l.label.as_str(), l.username.as_str(), l.password.as_str()))
        .collect();
    let value = serde_json::json!([
        entry.title, entry.username, entry.password, entry.url, entry.notes,
        entry.folder, entry.tags,
        entry.fields.iter().map(|f| (&f.label, &f.value, f.hidden)).collect::<Vec<_>>(),
        logins,
    ]);
    let bytes = Zeroizing::new(serde_json::to_vec(&value).map_err(|_| "cryptoError")?);
    Ok(Sha256::digest(bytes.as_slice()).into())
}
fn login_keys(entry: &Entry) -> Vec<(String, String)> {
    let Some(host) = crate::assistant::index::site_host(&entry.url) else { return Vec::new() };
    entry
        .credentials()
        .into_iter()
        .filter(|(_, _, username, _)| !username.trim().is_empty())
        .map(|(_, _, username, _)| (host.clone(), username.trim().to_lowercase()))
        .collect()
}
fn merge_presentation(target: &mut Entry, other: &Entry) {
    let password = target.password.clone();
    merge_history(&mut target.history, &password, &other.history);
    for login in target.logins.iter_mut() {
        if let Some(theirs) = other.logins.iter().find(|l| l.id == login.id || (l.username == login.username && l.label == login.label)) {
            let current = login.password.clone();
            merge_history(&mut login.history, &current, &theirs.history);
        }
    }
    if target.favicon.is_empty() && !other.favicon.is_empty() {
        target.favicon = other.favicon.clone();
    }
    target.favorite |= other.favorite;
}
fn copy_title(title: &str, taken: &mut BTreeSet<String>) -> String {
    let base: String = title.chars().take(480).collect();
    let mut number = 1;
    loop {
        let candidate = if number == 1 { format!("{base} (cloud copy)") } else { format!("{base} (cloud copy {number})") };
        if taken.insert(candidate.to_lowercase()) {
            return candidate;
        }
        number += 1;
    }
}
/// The incoming item replaces the local one, without losing a credential:
/// replaced passwords move to history, and logins for other usernames stay.
fn replace_with(local: &Entry, incoming: &Entry) -> Option<Entry> {
    let mut next = incoming.clone();
    next.id = local.id.clone();
    next.created_at = local.created_at;
    if next.favicon.is_empty() {
        next.favicon = local.favicon.clone();
    }
    for (login_id, label, username, password) in local.credentials() {
        if username.is_empty() && password.is_empty() {
            continue;
        }
        let same_user = |u: &str| crate::assistant::index::same_user(u, username);
        if same_user(&next.username) || (next.username.is_empty() && login_id.is_empty()) {
            if next.password != password {
                push_history(&mut next.history, password);
            }
            let other = if login_id.is_empty() { local.history.clone() } else {
                local.logins.iter().find(|l| l.id == login_id).map(|l| l.history.clone()).unwrap_or_default()
            };
            let current = next.password.clone();
            merge_history(&mut next.history, &current, &other);
        } else if let Some(login) = next.logins.iter_mut().find(|l| same_user(&l.username)) {
            if login.password != password {
                push_history(&mut login.history, password);
            }
        } else {
            next.logins.push(Login {
                id: Uuid::new_v4().to_string(),
                label: if label.is_empty() { "This device".into() } else { label.to_owned() },
                username: username.to_owned(),
                password: password.to_owned(),
                history: Vec::new(),
            });
        }
    }
    (next.logins.len() <= MAX_LOGINS).then_some(next)
}
/// Add the incoming item's logins to the local item as additional logins.
fn add_logins(local: &Entry, incoming: &Entry) -> Option<Entry> {
    let mut next = local.clone();
    for (_, label, username, password) in incoming.credentials() {
        if username.is_empty() && password.is_empty() {
            continue;
        }
        let exists = next
            .credentials()
            .iter()
            .any(|(_, _, u, p)| crate::assistant::index::same_user(u, username) && *p == password);
        if exists {
            continue;
        }
        if next.username.is_empty() && next.password.is_empty() {
            next.username = username.to_owned();
            next.password = password.to_owned();
            continue;
        }
        next.logins.push(Login {
            id: Uuid::new_v4().to_string(),
            label: if !label.is_empty() { label.to_owned() } else if incoming.title != local.title { truncated(&incoming.title, 128) } else { "From cloud".into() },
            username: username.to_owned(),
            password: password.to_owned(),
            history: Vec::new(),
        });
    }
    (next.logins.len() <= MAX_LOGINS).then_some(next)
}
fn truncated(value: &str, max: usize) -> String {
    let mut end = value.len().min(max);
    while !value.is_char_boundary(end) { end -= 1; }
    value[..end].to_owned()
}
fn valid_password(password: &str) -> Result<()> {
    if password.chars().count() < 12 || password.len() > 1024 {
        Err("masterLength".into())
    } else {
        let lower = Zeroizing::new(password.to_lowercase());
        let common = ["password1234", "password12345", "password123456", "password123456!", "123456789012", "qwerty123456", "qwerty123456!", "letmeinletmein", "passwordpassword"];
        if common.contains(&lower.as_str()) || password.chars().all(|c| password.starts_with(c)) {
            return Err("weakMaster".into());
        }
        Ok(())
    }
}
pub(crate) fn valid_favicon(value: &str) -> bool {
    if value.is_empty() { return true; }
    if value.len() > 12_288 { return false; }
    let Some(encoded) = value.strip_prefix("data:image/png;base64,") else { return false; };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else { return false; };
    bytes.len() >= 45
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        && bytes[16..24] == [0, 0, 0, 32, 0, 0, 0, 32]
        && bytes.ends_with(b"\0\0\0\0IEND\xaeB`\x82")
}
fn validate(e: &Entry) -> Result<()> {
    if !valid_favicon(&e.favicon)
        || e.title.trim().is_empty()
        || e.title.len() > 512
        || e.username.len() > 2048
        || e.password.len() > 4096
        || e.url.len() > 4096
        || e.notes.len() > 131_072
        || e.history.len() > 5
        || e.history.iter().any(|p| p.len() > 4096)
        || e.created_at > 253_402_300_799
        || e.updated_at > 253_402_300_799
        || e.folder.len() > 128
        || e.tags.len() > 24
        || e.tags.iter().any(|t| t.len() > 64)
        || e.fields.len() > 24
        || e.fields
            .iter()
            .any(|f| f.label.len() > 128 || f.value.len() > 8192)
        || e.logins.len() > MAX_LOGINS
        || e.logins.iter().any(|l| {
            l.id.len() > 64
                || l.label.len() > 128
                || l.username.len() > 2048
                || l.password.len() > 4096
                || l.history.len() > 5
                || l.history.iter().any(|p| p.len() > 4096)
        })
    {
        return Err("invalidEntry".into());
    }
    if !e.url.is_empty() {
        let u = url::Url::parse(&e.url).map_err(|_| "invalidUrl")?;
        if !matches!(u.scheme(), "http" | "https")
            || u.host_str().is_none()
            || !u.username().is_empty()
            || u.password().is_some()
        {
            return Err("invalidUrl".into());
        }
    }
    Ok(())
}
impl Vault {
    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "storageError")?;
        }
        let conn = Connection::open(&path).map_err(db_error)?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(db_error)?;
        conn.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA synchronous=FULL; PRAGMA secure_delete=ON; PRAGMA trusted_schema=OFF; CREATE TABLE IF NOT EXISTS meta (id INTEGER PRIMARY KEY CHECK (id=1), header TEXT NOT NULL); CREATE TABLE IF NOT EXISTS entries (id TEXT PRIMARY KEY, sealed BLOB NOT NULL); CREATE TABLE IF NOT EXISTS inbox (id TEXT PRIMARY KEY, sealed BLOB NOT NULL, created_at INTEGER NOT NULL); CREATE TABLE IF NOT EXISTS inbox_key (id INTEGER PRIMARY KEY CHECK (id=1), sealed BLOB NOT NULL);").map_err(db_error)?;
        let assistant = match path.parent() {
            Some(parent) => crate::assistant::index::SiteIndex::open(parent),
            None => crate::assistant::index::SiteIndex::disabled(),
        };
        Ok(Self {
            conn,
            backups: crate::backups::Backups::open(&path),
            writable: true,
            path,
            session: None,
            legacy_pin_retired: false,
            auth_failures: 0,
            auth_retry_at: None,
            skip_delete_confirmation: false,
            assistant,
            inbox_applied: 0,
        })
    }
    fn readonly(path: &Path) -> Result<Self> {
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|_| "damagedVault")?;
        // Backups and cloud snapshots are untrusted until authenticated. Refuse
        // schema tricks (views, triggers) and bound the work any query can do.
        conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
            .map_err(|_| "damagedVault")?;
        conn.execute_batch("PRAGMA trusted_schema=OFF;").map_err(|_| "damagedVault")?;
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        conn.progress_handler(10_000, Some(move || std::time::Instant::now() > deadline))
            .map_err(|_| "damagedVault")?;
        {
            let mut statement = conn
                .prepare("SELECT type, name FROM sqlite_schema")
                .map_err(|_| "damagedVault")?;
            let rows = statement
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|_| "damagedVault")?;
            let mut tables = 0;
            for row in rows {
                let (kind, name) = row.map_err(|_| "damagedVault")?;
                match (kind.as_str(), name.as_str()) {
                    ("table", "meta" | "entries") => tables += 1,
                    ("table" | "index", _) => {}
                    _ => return Err("damagedVault".into()),
                }
            }
            if tables != 2 {
                return Err("damagedVault".into());
            }
        }
        Ok(Self {
            conn,
            backups: crate::backups::Backups::open(path),
            writable: false,
            path: path.to_path_buf(),
            session: None,
            legacy_pin_retired: false,
            auth_failures: 0,
            auth_retry_at: None,
            skip_delete_confirmation: false,
            assistant: crate::assistant::index::SiteIndex::disabled(),
            inbox_applied: 0,
        })
    }
    fn header(&self) -> Result<Option<Header>> {
        let raw: Option<String> = self
            .conn
            .query_row("SELECT header FROM meta WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(db_error)?;
        raw.map(|s| serde_json::from_str(&s).map_err(|_| "damagedVault".into()))
            .transpose()
    }
    pub fn status(&mut self) -> Result<Status> {
        self.expire();
        Ok(Status {
            exists: self.header()?.is_some(),
            unlocked: self.session.is_some(),
            idle_seconds: IDLE_SECONDS,
            legacy_pin_retired: self.legacy_pin_retired,
        })
    }
    pub fn lock(&mut self) -> bool {
        self.session.take().is_some()
    }
    pub fn expire(&mut self) -> bool {
        let expired = self
            .session
            .as_ref()
            .is_some_and(|s| now().saturating_sub(s.touched) >= IDLE_SECONDS || now() < s.touched);
        if expired {
            self.lock();
        }
        expired
    }
    pub fn touch(&mut self) -> Result<()> {
        self.expire();
        let s = self.session.as_mut().ok_or("locked")?;
        s.touched = now();
        Ok(())
    }
    pub fn create(&mut self, password: &str) -> Result<()> {
        valid_password(password)?;
        if self.header()?.is_some() {
            return Err("vaultExists".into());
        }
        let mut salt = vec![0; 16];
        OsRng.try_fill_bytes(&mut salt).map_err(|_| "randomError")?;
        let wrapping = derive(password, &salt)?;
        let mut key = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(key.as_mut())
            .map_err(|_| "randomError")?;
        let key = LockedKey::new(key)?;
        let vault_id = Uuid::new_v4().to_string();
        let header = Header {
            version: FORMAT,
            salt,
            wrapped_key: seal(&wrapping, key.as_ref(), key_aad(&vault_id).as_bytes())?,
            vault_id: vault_id.clone(),
            memory: MEMORY_KIB,
            iterations: ITERATIONS,
        };
        let tx = self.conn.transaction().map_err(db_error)?;
        tx.execute(
            "INSERT INTO meta(id,header) VALUES(1,?1)",
            [serde_json::to_string(&header).map_err(|_| "cryptoError")?],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        self.session = Some(Session {
            key,
            vault_id,
            index: BTreeMap::new(),
            touched: now(),
            merge: None,
        });
        self.after_unlock();
        Ok(())
    }
    pub fn unlock(&mut self, password: &str) -> Result<()> {
        self.lock();
        let (header, key) = self.master_key(password)?;
        // Check filesystem access while the vault is still locked. A failed
        // migration lookup must not leave an authenticated session behind.
        let retire_legacy = self.writable && !self.legacy_pin_files()?.is_empty();
        self.load_session(header, key)?;
        // Retire every old device-PIN file only after a verified master unlock.
        // Rotate first: copying the old file back must never reveal the current key.
        if retire_legacy {
            if let Err(cause) = self.change_password(password, password) {
                self.lock();
                return Err(cause);
            }
            self.legacy_pin_retired = true;
        }
        self.after_unlock();
        Ok(())
    }
    fn master_key(&mut self, password: &str) -> Result<(Header, Zeroizing<[u8; 32]>)> {
        if self.auth_retry_at.is_some_and(|until| std::time::Instant::now() < until) {
            return Err("authCooldown".into());
        }
        if password.len() > 1024 {
            return Err("invalidPassword".into());
        }
        let header = self.header()?.ok_or("noVault")?;
        if header.version != FORMAT
            || header.salt.len() != 16
            || header.wrapped_key.len() != 72
            || header.memory != MEMORY_KIB
            || header.iterations != ITERATIONS
            || Uuid::parse_str(&header.vault_id).is_err()
        {
            return Err("damagedVault".into());
        }
        let wrapping = derive(password, &header.salt)?;
        let raw = unseal(
            &wrapping,
            &header.wrapped_key,
            key_aad(&header.vault_id).as_bytes(),
        )
        .map_err(|_| {
            self.auth_failures = self.auth_failures.saturating_add(1);
            if self.auth_failures >= 5 {
                let delay = (1u64 << (self.auth_failures - 5).min(5)).min(30);
                self.auth_retry_at = Some(std::time::Instant::now() + Duration::from_secs(delay));
            }
            "invalidPassword".to_string()
        })?;
        self.auth_failures = 0;
        self.auth_retry_at = None;
        if raw.len() != 32 {
            return Err("damagedVault".into());
        }
        let mut key = Zeroizing::new([0; 32]);
        key.copy_from_slice(&raw);
        Ok((header, key))
    }
    fn legacy_pin_files(&self) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        let legacy = self.path.with_extension("device-pin");
        if legacy.try_exists().map_err(|_| "storageError")? { files.push(legacy); }
        if let Some(parent) = self.path.parent() {
            for entry in std::fs::read_dir(parent).map_err(|_| "storageError")? {
                let entry = entry.map_err(|_| "storageError")?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if entry.file_type().map_err(|_| "storageError")?.is_file()
                    && name.strip_prefix(".pin-").and_then(|s| s.strip_suffix(".tmp")).is_some_and(|s| Uuid::parse_str(s).is_ok()) {
                    files.push(entry.path());
                }
            }
        }
        Ok(files)
    }
    fn load_session(&mut self, header: Header, key: Zeroizing<[u8; 32]>) -> Result<()> {
        let key = LockedKey::new(key)?;
        let mut index = BTreeMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT id,sealed FROM entries")
            .map_err(db_error)?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
            })
            .map_err(db_error)?;
        for row in rows {
            let (id, sealed) = row.map_err(db_error)?;
            let plain = unseal(&key, &sealed, entry_aad(&header.vault_id, &id).as_bytes())?;
            let entry: Entry = serde_json::from_slice(&plain).map_err(|_| "damagedVault")?;
            if entry.id != id {
                return Err("damagedVault".into());
            }
            validate(&entry).map_err(|_| "damagedVault")?;
            index.insert(id, Summary::from(&entry));
        }
        self.session = Some(Session {
            key,
            vault_id: header.vault_id,
            index,
            touched: now(),
            merge: None,
        });
        Ok(())
    }
    pub fn require_item_access(&mut self, id: &str) -> Result<()> {
        self.touch()?;
        if !self.session.as_ref().ok_or("locked")?.index.contains_key(id) { return Err("notFound".into()); }
        Ok(())
    }
    pub fn authorize_entry(&mut self, id: &str, secret: &str) -> Result<EntryView> {
        self.touch()?;
        if !self
            .session
            .as_ref()
            .ok_or("locked")?
            .index
            .contains_key(id)
        {
            return Err("notFound".into());
        }
        self.master_key(secret)?;
        self.view_entry(id)
    }
    pub fn view_entry(&mut self, id: &str) -> Result<EntryView> {
        let entry = self.get(id)?;
        let has_password = !entry.password.is_empty();
        let has_notes = !entry.notes.is_empty();
        Ok(EntryView {
            entry,
            protected: false,
            has_password,
            has_notes,
            grant_expires_at: 0,
        })
    }
    pub fn sensitive_entry(&mut self, id: &str) -> Result<Entry> {
        self.require_item_access(id)?;
        self.get(id)
    }
    pub fn save_from_ui(&mut self, entry: Entry) -> Result<EntryView> {
        if !entry.id.is_empty() {
            self.require_item_access(&entry.id)?;
        }
        let saved = self.save(entry)?;
        self.view_entry(&saved.id)
    }
    pub fn set_favorite(&mut self, id: &str, favorite: bool) -> Result<EntryView> {
        let mut e = self.get(id)?;
        e.favorite = favorite;
        self.save(e)?;
        self.view_entry(id)
    }

    pub fn list(&mut self, q: ListQuery) -> Result<Page> {
        self.touch()?;
        let s = self.session.as_ref().ok_or("locked")?;
        let search = q.search.to_lowercase();
        let all_count = s.index.len();
        let favorite_count = s
            .index
            .values()
            .filter(|e| e.favorite)
            .count();
        let mut folders: Vec<String> = s
            .index
            .values()
            .filter(|e| !e.folder.is_empty())
            .map(|e| e.folder.clone())
            .collect();
        folders.sort();
        folders.dedup();
        let mut entries: Vec<&Summary> = s
            .index
            .values()
            .filter(|e| {
                (q.filter != "favorites" || e.favorite)
                    && (q.folder.is_empty() || e.folder == q.folder)
                    && (search.is_empty()
                        || format!(
                            "{} {} {} {} {} {}",
                            e.title,
                            e.username,
                            e.url,
                            e.folder,
                            e.tags.join(" "),
                            e.logins.iter().map(|l| format!("{} {}", l.label, l.username)).collect::<Vec<_>>().join(" ")
                        )
                        .to_lowercase()
                        .contains(&search))
            })
            .collect();
        if q.sort == "title" {
            entries.sort_by_cached_key(|e| e.title.to_lowercase());
        } else {
            entries.sort_by(|a, b| {
                b.updated_at
                    .cmp(&a.updated_at)
                    .then_with(|| a.title.cmp(&b.title))
            });
        }
        let total = entries.len();
        let items = entries
            .into_iter()
            .skip(q.offset)
            .take(q.limit.clamp(1, 100))
            .cloned()
            .collect();
        Ok(Page {
            items,
            total,
            all_count,
            favorite_count,
            folders,
        })
    }
    pub fn get(&mut self, id: &str) -> Result<Entry> {
        self.touch()?;
        self.read_entry(id)
    }
    fn read_entry(&self, id: &str) -> Result<Entry> {
        let s = self.session.as_ref().ok_or("locked")?;
        let sealed: Vec<u8> = self
            .conn
            .query_row("SELECT sealed FROM entries WHERE id=?1", [id], |r| r.get(0))
            .optional()
            .map_err(db_error)?
            .ok_or("notFound")?;
        let plain = unseal(&s.key, &sealed, entry_aad(&s.vault_id, id).as_bytes())?;
        let entry: Entry = serde_json::from_slice(&plain).map_err(|_| "damagedVault")?;
        if entry.id != id {
            return Err("damagedVault".into());
        }
        Ok(entry)
    }
    pub fn save(&mut self, entry: Entry) -> Result<Entry> {
        self.touch()?;
        self.store(entry)
    }
    /// Save without refreshing the idle timer (assistant and inbox writes must
    /// never keep an unattended vault open).
    fn store(&mut self, mut entry: Entry) -> Result<Entry> {
        self.expire();
        if self.session.is_none() {
            return Err("locked".into());
        }
        validate(&entry)?;
        entry.logins.retain(|l| !l.username.is_empty() || !l.password.is_empty());
        let mut login_ids = BTreeSet::new();
        for login in entry.logins.iter_mut() {
            login.label = login.label.trim().to_string();
            if Uuid::parse_str(&login.id).is_err() || !login_ids.insert(login.id.clone()) {
                login.id = Uuid::new_v4().to_string();
                login_ids.insert(login.id.clone());
            }
        }
        entry.title = entry.title.trim().to_string();
        entry.folder = entry.folder.trim().to_string();
        entry.tags = entry
            .tags
            .iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        entry.tags.sort();
        entry.tags.dedup();
        if entry.id.is_empty() {
            entry.id = Uuid::new_v4().to_string();
            entry.created_at = now();
            entry.history.clear();
            for login in entry.logins.iter_mut() {
                login.history.clear();
            }
        } else {
            let previous = self.read_entry(&entry.id)?;
            if url::Url::parse(&previous.url).ok().map(|u| u.origin()) != url::Url::parse(&entry.url).ok().map(|u| u.origin()) {
                entry.favicon.clear();
            }
            entry.created_at = previous.created_at;
            entry.history = previous.history.clone();
            if previous.password != entry.password {
                push_history(&mut entry.history, &previous.password);
            }
            // History is never taken from the caller; each login keeps its own.
            for login in entry.logins.iter_mut() {
                match previous.logins.iter().find(|p| p.id == login.id) {
                    Some(old) => {
                        login.history = old.history.clone();
                        if old.password != login.password {
                            push_history(&mut login.history, &old.password);
                        }
                    }
                    None => login.history.clear(),
                }
            }
        }
        self.write(entry)
    }
    /// Seal and store a validated entry exactly as given (apart from its
    /// modification time), and keep the in-memory indexes current.
    fn write(&mut self, mut entry: Entry) -> Result<Entry> {
        entry.updated_at = now();
        validate(&entry)?;
        let s = self.session.as_mut().ok_or("locked")?;
        let plain = Zeroizing::new(serde_json::to_vec(&entry).map_err(|_| "cryptoError")?);
        let sealed = seal(&s.key, &plain, entry_aad(&s.vault_id, &entry.id).as_bytes())?;
        self.conn.execute("INSERT INTO entries(id,sealed) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET sealed=excluded.sealed",params![entry.id,sealed]).map_err(db_error)?;
        s.index.insert(entry.id.clone(), Summary::from(&entry));
        self.backups.dirty = true;
        if self.writable {
            self.assistant.upsert(&entry.index_source());
        }
        Ok(entry)
    }
    pub fn delete_forever(
        &mut self,
        id: &str,
        master: Option<&str>,
        skip_confirmation: bool,
    ) -> Result<bool> {
        self.touch()?;
        if !self.session.as_ref().ok_or("locked")?.index.contains_key(id) {
            return Err("notFound".into());
        }
        if let Some(master) = master {
            self.master_key(master)?;
        } else if !self.skip_delete_confirmation {
            return Err("deletePasswordRequired".into());
        }
        self.conn
            .execute("DELETE FROM entries WHERE id=?1", [id])
            .map_err(db_error)?;
        self.session.as_mut().ok_or("locked")?.index.remove(id);
        self.backups.dirty = true;
        self.assistant.remove(id);
        if master.is_some() {
            self.skip_delete_confirmation = skip_confirmation;
        }
        Ok(self.skip_delete_confirmation)
    }
    pub(crate) fn reset_local(
        &mut self,
        master: &str,
        cleanup: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        self.touch()?;
        self.master_key(master)?;
        let directory = self.path.parent().ok_or("resetCleanupFailed")?;
        let cleanup_result = cleanup(directory);
        self.backups = crate::backups::Backups::open(&self.path);
        cleanup_result?;
        // secure_delete is enabled on this connection. Wipe the wrapped key and
        // every record in one transaction, so an interrupted commit keeps the vault intact.
        let tx = self.conn.transaction().map_err(db_error)?;
        tx.execute_batch("DELETE FROM entries; DELETE FROM meta; DELETE FROM inbox; DELETE FROM inbox_key;").map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        self.assistant.clear();
        self.inbox_applied = 0;
        self.skip_delete_confirmation = false;
        self.lock();
        self.legacy_pin_retired = false;
        Ok(())
    }
    pub fn change_password(&mut self, current: &str, new: &str) -> Result<()> {
        self.touch()?;
        if new != current { valid_password(new)?; }
        let mut header = self.header()?.ok_or("noVault")?;
        self.master_key(current)?;
        let legacy_files = self.legacy_pin_files()?;
        OsRng
            .try_fill_bytes(&mut header.salt)
            .map_err(|_| "randomError")?;
        let wrapping = derive(new, &header.salt)?;
        let s = self.session.as_ref().ok_or("locked")?;
        let mut next_key = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(next_key.as_mut())
            .map_err(|_| "randomError")?;
        let next_key = LockedKey::new(next_key)?;
        header.wrapped_key = seal(
            &wrapping,
            next_key.as_ref(),
            key_aad(&header.vault_id).as_bytes(),
        )?;
        // Rotate the data key too: knowing an old backup's password must not
        // expose records in the current vault after a master-password change.
        // SQLite commits the records and header together, or rolls all of them back.
        let tx = self.conn.transaction().map_err(db_error)?;
        for id in s.index.keys() {
            let sealed: Vec<u8> = tx
                .query_row("SELECT sealed FROM entries WHERE id=?1", [id], |r| r.get(0))
                .map_err(db_error)?;
            let aad = entry_aad(&s.vault_id, id);
            let plain = unseal(&s.key, &sealed, aad.as_bytes())?;
            let encrypted = seal(&next_key, &plain, aad.as_bytes())?;
            tx.execute(
                "UPDATE entries SET sealed=?1 WHERE id=?2",
                params![encrypted, id],
            )
            .map_err(db_error)?;
        }
        let inbox_key: Option<Vec<u8>> = tx
            .query_row("SELECT sealed FROM inbox_key WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(db_error)?;
        if let Some(sealed) = inbox_key {
            let aad = inbox_key_aad(&s.vault_id);
            match unseal(&s.key, &sealed, aad.as_bytes()) {
                Ok(plain) => {
                    let encrypted = seal(&next_key, &plain, aad.as_bytes())?;
                    tx.execute("UPDATE inbox_key SET sealed=?1 WHERE id=1", params![encrypted]).map_err(db_error)?;
                }
                // An unreadable key is replaced at the next unlock.
                Err(_) => {
                    tx.execute("DELETE FROM inbox_key", []).map_err(db_error)?;
                }
            }
        }
        tx.execute(
            "UPDATE meta SET header=?1 WHERE id=1",
            [serde_json::to_string(&header).map_err(|_| "cryptoError")?],
        )
        .map_err(db_error)?;
        tx.commit().map_err(db_error)?;
        self.session.as_mut().ok_or("locked")?.key = next_key;
        self.backups.dirty = true;
        for legacy in legacy_files {
            if std::fs::remove_file(legacy).is_err() { self.lock(); return Err("storageError".into()); }
        }
        Ok(())
    }
    pub fn backup(&mut self, path: &Path) -> Result<()> {
        self.touch()?;
        self.verified_backup(path)
    }
    pub(crate) fn cloud_revision(&self) -> Option<u64> {
        self.session.as_ref().map(|_| self.conn.total_changes())
    }
    pub(crate) fn cloud_snapshot(&mut self, path: &Path) -> Result<u64> {
        self.expire();
        let revision = self.cloud_revision().ok_or("locked")?;
        self.verified_backup(path)?;
        let mut file = OpenOptions::new().read(true).append(true).open(path).map_err(|_| "storageError")?;
        let digest = snapshot_digest(&mut file)?;
        let key = &self.session.as_ref().ok_or("locked")?.key;
        let trailer = seal(key, &digest, CLOUD_AAD)?;
        file.write_all(&trailer).and_then(|_| file.write_all(CLOUD_MAGIC)).map_err(|_| "storageError")?;
        Ok(revision)
    }
    pub(crate) fn restore_cloud_snapshot(&mut self, path: &Path, password: &str) -> Result<()> {
        if self.header()?.is_some() {
            return Err("vaultExists".into());
        }
        let source = Self::open_cloud_snapshot(path, Some(password), None)?;
        let header: String = source.conn.query_row("SELECT header FROM meta WHERE id=1", [], |row| row.get(0)).map_err(db_error)?;
        let mut entries = source.conn.prepare("SELECT id, sealed FROM entries").map_err(db_error)?;
        let mut rows = entries.query([]).map_err(db_error)?;
        let tx = self.conn.transaction().map_err(db_error)?;
        tx.execute("INSERT INTO meta(id, header) VALUES (1, ?1)", [header]).map_err(db_error)?;
        while let Some(row) = rows.next().map_err(db_error)? {
            tx.execute("INSERT INTO entries(id, sealed) VALUES (?1, ?2)", params![row.get::<_, String>(0).map_err(db_error)?, row.get::<_, Vec<u8>>(1).map_err(db_error)?]).map_err(db_error)?;
        }
        tx.commit().map_err(db_error)?;
        self.backups.dirty = true;
        Ok(())
    }
    // The downloaded file is temporary: authenticate its complete SQLite bytes
    // before loading any records, just as for first-device cloud recovery.
    fn open_cloud_snapshot(path: &Path, password: Option<&str>, local: Option<&Session>) -> Result<Self> {
        let mut file = OpenOptions::new().read(true).write(true).open(path).map_err(|_| "storageError")?;
        let size = file.metadata().map_err(|_| "storageError")?.len();
        let snapshot_size = size.checked_sub(CLOUD_TRAILER).filter(|len| *len >= 512).ok_or("backupValidationFailed")?;
        let mut trailer = [0u8; CLOUD_TRAILER as usize];
        file.seek(SeekFrom::Start(snapshot_size)).and_then(|_| file.read_exact(&mut trailer)).map_err(|_| "backupValidationFailed")?;
        if &trailer[72..] != CLOUD_MAGIC {
            return Err("backupValidationFailed".into());
        }
        file.set_len(snapshot_size).map_err(|_| "storageError")?;
        let digest = snapshot_digest(&mut file)?;
        drop(file);

        let mut source = Self::readonly(path)?;
        let (header, key) = if let Some(password) = password {
            source.master_key(password)?
        } else {
            let header = source.header()?.ok_or("backupValidationFailed")?;
            let local = local.filter(|session| session.vault_id == header.vault_id)
                .ok_or("cloudBackupPasswordRequired")?;
            let key = Zeroizing::new(*local.key);
            if unseal(&key, &trailer[..72], CLOUD_AAD).is_err() {
                return Err("cloudBackupPasswordRequired".into());
            }
            (header, key)
        };
        let authenticated = unseal(&key, &trailer[..72], CLOUD_AAD).map_err(|_| "backupValidationFailed")?;
        if authenticated.as_slice() != digest {
            return Err("backupValidationFailed".into());
        }
        source.load_session(header, key)?;
        let integrity: String = source.conn.query_row("PRAGMA quick_check", [], |row| row.get(0)).map_err(db_error)?;
        if integrity != "ok" {
            return Err("backupValidationFailed".into());
        }
        Ok(source)
    }
    /// Compare a downloaded cloud backup with this vault. Identical items are
    /// skipped, history-only differences are combined silently, new items are
    /// queued, and every real conflict is returned for the user to decide. The
    /// plan (with the decrypted incoming items) lives only in this unlocked
    /// session and disappears when the vault locks.
    pub(crate) fn plan_cloud_merge(&mut self, path: &Path, password: Option<&str>) -> Result<MergePreview> {
        self.expire();
        let session = self.session.as_ref().ok_or("locked")?;
        let source = Self::open_cloud_snapshot(path, password, Some(session))?;
        let local: Vec<Entry> = session.index.keys().map(|id| self.read_entry(id)).collect::<Result<_>>()?;
        let mut full = BTreeSet::new();
        let mut by_content = BTreeMap::new();
        let mut by_login = BTreeMap::new();
        let mut by_id = BTreeMap::new();
        for (position, entry) in local.iter().enumerate() {
            full.insert(full_fingerprint(entry)?);
            by_content.entry(content_fingerprint(entry)?).or_insert(position);
            by_id.insert(entry.id.clone(), position);
            for key in login_keys(entry) {
                by_login.entry(key).or_insert(position);
            }
        }
        let mut titles: BTreeSet<String> = local.iter().map(|e| e.title.to_lowercase()).collect();
        let mut ids: BTreeSet<String> = by_id.keys().cloned().collect();
        let mut seen = BTreeSet::new();
        let mut updates: BTreeMap<usize, Entry> = BTreeMap::new();
        let mut additions = Vec::new();
        let mut conflicts = Vec::new();
        let mut unchanged = 0;
        for id in source.session.as_ref().ok_or("locked")?.index.keys() {
            let mut incoming = source.read_entry(id)?;
            let print = full_fingerprint(&incoming)?;
            if !seen.insert(print) {
                continue;
            }
            if full.contains(&print) {
                unchanged += 1;
                continue;
            }
            let content = content_fingerprint(&incoming)?;
            let same_content = by_id
                .get(&incoming.id)
                .copied()
                .filter(|&i| content_fingerprint(&local[i]).is_ok_and(|c| c == content))
                .or_else(|| by_content.get(&content).copied());
            if let Some(position) = same_content {
                // Only history or presentation differ. Combine without asking.
                let target = updates.entry(position).or_insert_with(|| local[position].clone());
                merge_presentation(target, &incoming);
                unchanged += 1;
                continue;
            }
            let matched = by_id
                .get(&incoming.id)
                .map(|&i| (i, "changed"))
                .or_else(|| login_keys(&incoming).iter().find_map(|k| by_login.get(k)).map(|&i| (i, "sameLogin")));
            match matched {
                Some((position, kind)) => {
                    let current = &local[position];
                    let incoming_newer = incoming.updated_at > current.updated_at;
                    let password_differs = current.password != incoming.password
                        || current.logins.len() != incoming.logins.len()
                        || current.logins.iter().zip(&incoming.logins).any(|(a, b)| a.password != b.password);
                    let copy_title = copy_title(&incoming.title, &mut titles);
                    conflicts.push(PlannedConflict {
                        info: MergeConflict {
                            key: Uuid::new_v4().to_string(),
                            kind,
                            local: MergeItem::from(current),
                            incoming: MergeItem::from(&incoming),
                            password_differs,
                            incoming_newer,
                            suggested: if incoming_newer { "replace" } else { "skip" },
                            copy_title,
                        },
                        local_id: current.id.clone(),
                        incoming,
                    });
                }
                None => {
                    while !ids.insert(incoming.id.clone()) {
                        incoming.id = Uuid::new_v4().to_string();
                    }
                    titles.insert(incoming.title.to_lowercase());
                    additions.push(incoming);
                }
            }
        }
        let updates: Vec<Entry> = updates
            .into_iter()
            .filter(|(position, entry)| full_fingerprint(entry).ok() != full_fingerprint(&local[*position]).ok())
            .map(|(_, entry)| entry)
            .collect();
        let token = Uuid::new_v4().to_string();
        let preview = MergePreview {
            token: token.clone(),
            additions: additions.len(),
            unchanged,
            conflicts: conflicts.iter().map(|c| c.info.clone()).collect(),
        };
        let revision = self.cloud_revision().ok_or("locked")?;
        self.session.as_mut().ok_or("locked")?.merge = Some(MergePlan { token, revision, additions, updates, conflicts });
        Ok(preview)
    }
    /// Apply a merge plan with the user's decisions. Nothing is applied when
    /// the vault changed after the plan was made.
    pub(crate) fn apply_cloud_merge(&mut self, token: &str, decisions: &[MergeDecision]) -> Result<MergeOutcome> {
        self.expire();
        let revision = self.cloud_revision().ok_or("locked")?;
        let plan = self.session.as_mut().ok_or("locked")?.merge.take().ok_or("cloudPlanExpired")?;
        if plan.token != token || plan.revision != revision {
            return Err("cloudPlanExpired".into());
        }
        if decisions.len() > plan.conflicts.len()
            || decisions.iter().any(|d| {
                !matches!(d.action.as_str(), "replace" | "add" | "new" | "skip")
                    || d.title.as_ref().is_some_and(|t| t.len() > 512)
                    || !plan.conflicts.iter().any(|c| c.info.key == d.key)
            })
        {
            return Err("invalidEntry".into());
        }
        let mut outcome = MergeOutcome { added: plan.additions.len(), ..MergeOutcome::default() };
        let mut changed: BTreeMap<String, Entry> = plan.updates.iter().map(|e| (e.id.clone(), e.clone())).collect();
        let mut additions = plan.additions.clone();
        let mut ids: BTreeSet<String> = self.session.as_ref().ok_or("locked")?.index.keys().cloned().collect();
        ids.extend(additions.iter().map(|e| e.id.clone()));
        for conflict in &plan.conflicts {
            let decision = decisions.iter().find(|d| d.key == conflict.info.key);
            let action = decision.map(|d| d.action.as_str()).unwrap_or(conflict.info.suggested);
            let current = match changed.remove(&conflict.local_id) {
                Some(entry) => entry,
                None => self.read_entry(&conflict.local_id)?,
            };
            let merged = match action {
                "replace" => replace_with(&current, &conflict.incoming),
                "add" => add_logins(&current, &conflict.incoming),
                _ => None,
            };
            match (action, merged) {
                ("skip", _) => {
                    outcome.kept += 1;
                    changed.insert(current.id.clone(), current);
                }
                ("replace" | "add", Some(next)) => {
                    if action == "replace" { outcome.replaced += 1 } else { outcome.combined += 1 }
                    changed.insert(next.id.clone(), next);
                }
                // "new", or a combination that would exceed the item limits:
                // keep both by storing the incoming item as a renamed copy.
                _ => {
                    let mut copy = conflict.incoming.clone();
                    copy.id = Uuid::new_v4().to_string();
                    while !ids.insert(copy.id.clone()) {
                        copy.id = Uuid::new_v4().to_string();
                    }
                    copy.title = decision
                        .and_then(|d| d.title.as_deref())
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .unwrap_or(&conflict.info.copy_title)
                        .to_owned();
                    outcome.copies += 1;
                    additions.push(copy);
                    changed.insert(current.id.clone(), current);
                }
            }
        }
        // Items only re-read for a "skip" are unchanged; write the rest.
        let originals: BTreeMap<String, [u8; 32]> = changed
            .keys()
            .filter_map(|id| Some((id.clone(), full_fingerprint(&self.read_entry(id).ok()?).ok()?)))
            .collect();
        let writes: Vec<Entry> = changed
            .into_values()
            .filter(|e| originals.get(&e.id).is_none_or(|print| full_fingerprint(e).ok().as_ref() != Some(print)))
            .collect();
        for entry in writes.iter().chain(&additions) {
            validate(entry)?;
        }
        let time = now();
        let session = self.session.as_mut().ok_or("locked")?;
        let tx = self.conn.transaction().map_err(db_error)?;
        let mut stored = Vec::new();
        for (entry, insert) in writes.iter().map(|e| (e, false)).chain(additions.iter().map(|e| (e, true))) {
            let mut entry = entry.clone();
            if !insert {
                entry.updated_at = time;
            }
            let bytes = Zeroizing::new(serde_json::to_vec(&entry).map_err(|_| "cryptoError")?);
            let sealed = seal(&session.key, &bytes, entry_aad(&session.vault_id, &entry.id).as_bytes())?;
            let sql = if insert {
                "INSERT INTO entries(id,sealed) VALUES (?1,?2)"
            } else {
                "UPDATE entries SET sealed=?2 WHERE id=?1"
            };
            tx.execute(sql, params![entry.id, sealed]).map_err(db_error)?;
            stored.push(entry);
        }
        tx.commit().map_err(db_error)?;
        for entry in &stored {
            session.index.insert(entry.id.clone(), Summary::from(entry));
        }
        if !stored.is_empty() {
            self.backups.dirty = true;
            if self.writable {
                for entry in &stored {
                    self.assistant.upsert(&entry.index_source());
                }
                let _ = self.assistant.flush();
            }
        }
        Ok(outcome)
    }
    // ----- Desktop assistant -------------------------------------------------

    fn after_unlock(&mut self) {
        if self.writable {
            // Best effort: the vault must open even if these files cannot be written.
            let _ = self.prepare_assistant();
        }
    }
    fn prepare_assistant(&mut self) -> Result<()> {
        let secret = self.ensure_inbox_key()?;
        let vault_id = self.session.as_ref().ok_or("locked")?.vault_id.clone();
        self.assistant.bind(&vault_id, &crate::assistant::inbox::public_of(&secret))?;
        self.inbox_applied += self.apply_inbox(&secret)?;
        self.rebuild_assistant_index()?;
        self.assistant.flush()
    }
    fn rebuild_assistant_index(&mut self) -> Result<()> {
        let session = self.session.as_ref().ok_or("locked")?;
        let entries: Vec<Entry> = session.index.keys().map(|id| self.read_entry(id)).collect::<Result<_>>()?;
        let sources: Vec<_> = entries.iter().map(Entry::index_source).collect();
        self.assistant.rebuild(&sources);
        Ok(())
    }
    fn ensure_inbox_key(&mut self) -> Result<Zeroizing<[u8; 32]>> {
        let session = self.session.as_ref().ok_or("locked")?;
        let aad = inbox_key_aad(&session.vault_id);
        let sealed: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT sealed FROM inbox_key WHERE id=1", [], |r| r.get(0))
            .optional()
            .map_err(db_error)?;
        if let Some(plain) = sealed.and_then(|s| unseal(&session.key, &s, aad.as_bytes()).ok()).filter(|p| p.len() == 32) {
            let mut secret = Zeroizing::new([0u8; 32]);
            secret.copy_from_slice(&plain);
            return Ok(secret);
        }
        let (secret, _) = crate::assistant::inbox::generate()?;
        let sealed = seal(&session.key, secret.as_ref(), aad.as_bytes())?;
        self.conn
            .execute("INSERT INTO inbox_key(id,sealed) VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET sealed=excluded.sealed", params![sealed])
            .map_err(db_error)?;
        Ok(secret)
    }
    fn apply_inbox(&mut self, secret: &[u8; 32]) -> Result<usize> {
        let vault_id = self.session.as_ref().ok_or("locked")?.vault_id.clone();
        let rows: Vec<(String, Vec<u8>)> = {
            let mut statement = self.conn.prepare("SELECT id,sealed FROM inbox ORDER BY created_at").map_err(db_error)?;
            let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_error)?;
            rows.collect::<std::result::Result<_, _>>().map_err(db_error)?
        };
        let mut applied = 0;
        for (id, sealed) in rows {
            let op = crate::assistant::inbox::open(secret, &sealed, inbox_aad(&vault_id, &id).as_bytes())
                .ok()
                .and_then(|plain| serde_json::from_slice::<crate::assistant::inbox::InboxOp>(&plain).ok())
                .filter(|op| op.validate().is_ok());
            if let Some(op) = op
                && self.apply_capture(&op).is_ok()
            {
                applied += 1;
            }
            // Applied, unreadable or invalid: never retry the same record.
            self.conn.execute("DELETE FROM inbox WHERE id=?1", [&id]).map_err(db_error)?;
        }
        Ok(applied)
    }
    /// Number of logins applied from the locked-state inbox since last asked.
    pub fn take_inbox_applied(&mut self) -> usize {
        std::mem::take(&mut self.inbox_applied)
    }
    pub fn assistant_flush(&mut self) {
        let _ = self.assistant.flush();
    }
    /// Decide what the assistant should offer for a submitted login.
    pub fn assistant_lookup(&mut self, origin: &str, username: &str, password: &str) -> crate::assistant::index::Lookup {
        use crate::assistant::index::{Lookup, same_user, site_host};
        self.expire();
        let Some(session) = self.session.as_ref() else {
            return self.assistant.lookup(origin, username, password);
        };
        let Some(host) = site_host(origin) else { return Lookup::new() };
        let mut candidates: Vec<&Summary> = session
            .index
            .values()
            .filter(|s| site_host(&s.url).as_deref() == Some(host.as_str()))
            .collect();
        candidates.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        let first = candidates.first().map(|s| (s.id.clone(), s.title.clone()));
        if !username.trim().is_empty() {
            for summary in &candidates {
                let Ok(entry) = self.read_entry(&summary.id) else { continue };
                if let Some((login, _, _, stored)) = entry.credentials().into_iter().find(|(_, _, u, _)| same_user(u, username)) {
                    let kind = if stored == password { "unchanged" } else { "update" };
                    return Lookup { kind, item: Some(entry.id.clone()), login: Some(login.to_owned()), title: Some(entry.title.clone()) };
                }
            }
        }
        match first {
            Some((item, title)) => Lookup { kind: "add", item: Some(item), login: None, title: Some(title) },
            None => Lookup::new(),
        }
    }
    /// Apply an assistant decision to the unlocked vault without the master
    /// password. Replaced passwords stay in history. Returns (item id, outcome).
    pub fn apply_capture(&mut self, op: &crate::assistant::inbox::InboxOp) -> Result<(String, &'static str)> {
        op.validate()?;
        let origin = canonical_origin(&op.url)?;
        let target = if op.item.is_empty() { None } else { self.read_entry(&op.item).ok() };
        let Some(mut entry) = target.filter(|_| op.action != "new") else {
            let title = if op.title.trim().is_empty() { site_title(&origin) } else { op.title.trim().to_owned() };
            let saved = self.store(Entry {
                id: String::new(),
                title,
                username: op.username.clone(),
                password: op.password.clone(),
                url: origin,
                favicon: String::new(),
                notes: String::new(),
                folder: String::new(),
                tags: Vec::new(),
                favorite: false,
                created_at: 0,
                updated_at: 0,
                fields: Vec::new(),
                history: Vec::new(),
                logins: Vec::new(),
            })?;
            return Ok((saved.id.clone(), "saved"));
        };
        let same = |u: &str| crate::assistant::index::same_user(u, &op.username);
        let outcome = match op.action.as_str() {
            "update" => {
                if op.login.is_empty() || !entry.logins.iter().any(|l| l.id == op.login) {
                    if same(&entry.username) || op.login.is_empty() {
                        if entry.password == op.password { return Ok((entry.id.clone(), "unchanged")); }
                        entry.password = op.password.clone();
                        if entry.username.is_empty() { entry.username = op.username.clone(); }
                    } else if let Some(login) = entry.logins.iter_mut().find(|l| same(&l.username)) {
                        login.password = op.password.clone();
                    } else {
                        entry.logins.push(Login::new(&op.username, &op.password));
                    }
                } else if let Some(login) = entry.logins.iter_mut().find(|l| l.id == op.login) {
                    if login.password == op.password { return Ok((entry.id.clone(), "unchanged")); }
                    login.password = op.password.clone();
                }
                "updated"
            }
            "replace" => {
                entry.username = op.username.clone();
                entry.password = op.password.clone();
                "replaced"
            }
            _ => {
                if entry.credentials().iter().any(|(_, _, u, p)| same(u) && *p == op.password) {
                    return Ok((entry.id.clone(), "unchanged"));
                }
                if entry.username.is_empty() && entry.password.is_empty() {
                    entry.username = op.username.clone();
                    entry.password = op.password.clone();
                } else {
                    if entry.logins.len() >= MAX_LOGINS {
                        let mut copy = op.clone();
                        copy.action = "new".into();
                        return self.apply_capture(&copy);
                    }
                    entry.logins.push(Login::new(&op.username, &op.password));
                }
                "added"
            }
        };
        let saved = self.store(entry)?;
        Ok((saved.id.clone(), outcome))
    }
    /// Store an assistant decision while locked, sealed to the vault's inbox
    /// key. It is applied, then deleted, at the next unlock.
    pub fn queue_capture(&mut self, op: &crate::assistant::inbox::InboxOp) -> Result<()> {
        op.validate()?;
        if !self.writable {
            return Err("storageError".into());
        }
        let header = self.header()?.ok_or("noVault")?;
        let public = self.assistant.inbox_public(&header.vault_id).ok_or("assistantUnavailable")?;
        let pending: i64 = self.conn.query_row("SELECT COUNT(*) FROM inbox", [], |r| r.get(0)).map_err(db_error)?;
        if pending as usize >= MAX_INBOX {
            return Err("assistantFull".into());
        }
        let id = Uuid::new_v4().to_string();
        let plain = Zeroizing::new(serde_json::to_vec(op).map_err(|_| "cryptoError")?);
        let sealed = crate::assistant::inbox::seal_to(&public, &plain, inbox_aad(&header.vault_id, &id).as_bytes())?;
        self.conn
            .execute("INSERT INTO inbox(id,sealed,created_at) VALUES(?1,?2,?3)", params![id, sealed, now() as i64])
            .map_err(db_error)?;
        let item = if op.item.is_empty() { format!("pending:{id}") } else { op.item.clone() };
        self.assistant.note(&item, &op.login, &op.url, &op.username, &op.password);
        let _ = self.assistant.flush();
        Ok(())
    }
    fn verified_backup(&self, path: &Path) -> Result<()> {
        if path == self.path || path.exists() {
            return Err("chooseNewFile".into());
        }
        // Reserve without overwriting even if another file appears after exists().
        let reserved = std::fs::OpenOptions::new().write(true).create_new(true).open(path).map_err(|_| "chooseNewFile")?;
        drop(reserved);
        let result = (|| {
            let session = self.session.as_ref().ok_or("locked")?;
            {
                let mut destination = Connection::open(path).map_err(db_error)?;
                let backup = rusqlite::backup::Backup::new(&self.conn, &mut destination).map_err(db_error)?;
                backup.run_to_completion(128, Duration::from_millis(5), None).map_err(db_error)?;
            }
            let snapshot = Self::readonly(path)?;
            let integrity: String = snapshot.conn.query_row("PRAGMA quick_check", [], |r| r.get(0)).map_err(db_error)?;
            if integrity != "ok" { return Err("backupValidationFailed".into()); }
            let current: String = self.conn.query_row("SELECT header FROM meta WHERE id=1", [], |r| r.get(0)).map_err(db_error)?;
            let copied: String = snapshot.conn.query_row("SELECT header FROM meta WHERE id=1", [], |r| r.get(0)).map_err(db_error)?;
            if current != copied { return Err("backupValidationFailed".into()); }
            let mut statement = snapshot.conn.prepare("SELECT id,sealed FROM entries").map_err(db_error)?;
            let rows = statement.query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,Vec<u8>>(1)?))).map_err(db_error)?;
            let mut count = 0;
            for row in rows {
                let (id,sealed) = row.map_err(db_error)?;
                if !session.index.contains_key(&id) { return Err("backupValidationFailed".into()); }
                let plain = unseal(&session.key,&sealed,entry_aad(&session.vault_id,&id).as_bytes())?;
                let entry: Entry = serde_json::from_slice(&plain).map_err(|_| "backupValidationFailed")?;
                if entry.id != id { return Err("backupValidationFailed".into()); }
                validate(&entry)?;
                count += 1;
            }
            if count != session.index.len() { return Err("backupValidationFailed".into()); }
            Ok(())
        })();
        if result.is_err() { let _ = std::fs::remove_file(path); }
        result
    }
    pub fn automatic_backup_info(&self) -> crate::backups::Info { self.backups.info() }
    pub fn configure_automatic_backups(&mut self, enabled: bool) -> Result<crate::backups::Info> {
        self.touch()?;
        let previous = self.backups.enabled;
        self.backups.configure(enabled)?;
        if enabled && let Err(cause) = self.automatic_backup_tick(true) {
            let _ = self.backups.configure(previous);
            return Err(cause);
        }
        Ok(self.backups.info())
    }
    pub fn automatic_backup_tick(&mut self, force: bool) -> Result<()> {
        if !self.writable || self.session.is_none() || !self.backups.enabled || (!force && !self.backups.due(now())) { return Ok(()); }
        let time = now();
        let path = self.backups.begin(time)?;
        self.verified_backup(&path)?;
        self.backups.finish(time);
        Ok(())
    }
    pub fn import_backup(&mut self, path: &Path, password: &str) -> Result<usize> {
        self.touch()?;
        if std::fs::canonicalize(path).ok() == std::fs::canonicalize(&self.path).ok() {
            return Err("sameVault".into());
        }
        let mut source = Self::readonly(path)?;
        source.unlock(password)?;
        let integrity: String = source.conn.query_row("PRAGMA quick_check", [], |r| r.get(0)).map_err(|_| "backupValidationFailed")?;
        if integrity != "ok" {
            return Err("backupValidationFailed".into());
        }
        let ids: Vec<String> = source
            .session
            .as_ref()
            .ok_or("locked")?
            .index
            .keys()
            .cloned()
            .collect();
        let s = self.session.as_mut().ok_or("locked")?;
        let tx = self.conn.transaction().map_err(db_error)?;
        let mut summaries = Vec::new();
        for id in ids {
            let mut entry = source.get(&id)?;
            validate(&entry).map_err(|_| "backupValidationFailed")?;
            entry.id = Uuid::new_v4().to_string();
            let plain = Zeroizing::new(serde_json::to_vec(&entry).map_err(|_| "cryptoError")?);
            let sealed = seal(&s.key, &plain, entry_aad(&s.vault_id, &entry.id).as_bytes())?;
            tx.execute(
                "INSERT INTO entries(id,sealed) VALUES(?1,?2)",
                params![entry.id, sealed],
            )
            .map_err(db_error)?;
            summaries.push(Summary::from(&entry));
        }
        tx.commit().map_err(db_error)?;
        let count = summaries.len();
        for e in summaries {
            s.index.insert(e.id.clone(), e);
        }
        self.backups.dirty = true;
        Ok(count)
    }
}

pub fn generate_password(length: usize, symbols: bool) -> Result<String> {
    if !(8..=128).contains(&length) {
        return Err("invalidLength".into());
    }
    let mut groups: Vec<&[u8]> = vec![
        b"abcdefghijkmnopqrstuvwxyz",
        b"ABCDEFGHJKLMNPQRSTUVWXYZ",
        b"23456789",
    ];
    if symbols {
        groups.push(b"!@#$%&*+-=?_");
    }
    let all: Vec<u8> = groups.iter().flat_map(|g| g.iter().copied()).collect();
    let mut rng = OsRng;
    let mut out: Vec<u8> = groups
        .iter()
        .map(|g| g[rng.gen_range(0..g.len())])
        .collect();
    while out.len() < length {
        out.push(all[rng.gen_range(0..all.len())]);
    }
    out.shuffle(&mut rng);
    String::from_utf8(out).map_err(|_| "randomError".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(title: &str) -> Entry {
        Entry {
            id: String::new(),
            title: title.into(),
            username: "test@example.test".into(),
            password: "VerySecret123!".into(),
            url: "https://example.test".into(),
            favicon: String::new(),
            notes: "Private note".into(),
            folder: "Personal".into(),
            tags: vec!["test".into()],
            favorite: false,
            created_at: 0,
            updated_at: 0,
            fields: vec![],
            history: vec![],
            logins: vec![],
        }
    }
    fn query() -> ListQuery {
        ListQuery {
            search: String::new(),
            filter: "all".into(),
            folder: String::new(),
            sort: "title".into(),
            offset: 0,
            limit: 50,
        }
    }
    #[test]
    fn encryption_authenticates_ciphertext_and_record_identity() {
        let key = [7; 32];
        let a = seal(&key, b"secret", b"id-a").unwrap();
        let b = seal(&key, b"secret", b"id-a").unwrap();
        assert_ne!(a, b);
        assert_eq!(&**unseal(&key, &a, b"id-a").unwrap(), b"secret");
        assert!(unseal(&key, &a, b"id-b").is_err());
        let mut broken = a;
        broken[25] ^= 1;
        assert!(unseal(&key, &broken, b"id-a").is_err());
        assert!(unseal(&key, &[1; 4], b"id").is_err());
    }
    #[test]
    fn vault_round_trip_lock_change_password_and_no_plaintext_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("vault.db");
        let mut v = Vault::open(path.clone()).unwrap();
        v.create("a long master passphrase").unwrap();
        let saved = v.save(entry("Private account")).unwrap();
        let disk = std::fs::read(&path).unwrap();
        for secret in [
            "Private account",
            "VerySecret123!",
            "Private note",
            "example.test",
        ] {
            assert!(!disk.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
        v.lock();
        assert!(v.get(&saved.id).is_err());
        assert!(v.unlock("wrong password").is_err());
        assert!(!v.status().unwrap().unlocked);
        v.unlock("a long master passphrase").unwrap();
        assert_eq!(v.get(&saved.id).unwrap().password, "VerySecret123!");
        assert!(
            v.change_password("wrong", "new long master passphrase")
                .is_err()
        );
        let old_key = Zeroizing::new(*v.session.as_ref().unwrap().key);
        v.change_password("a long master passphrase", "new long master passphrase")
            .unwrap();
        let changed_blob: Vec<u8> = v
            .conn
            .query_row("SELECT sealed FROM entries WHERE id=?1", [&saved.id], |r| {
                r.get(0)
            })
            .unwrap();
        let aad = entry_aad(&v.session.as_ref().unwrap().vault_id, &saved.id);
        assert!(unseal(&old_key, &changed_blob, aad.as_bytes()).is_err());
        v.lock();
        assert!(v.unlock("a long master passphrase").is_err());
        v.unlock("new long master passphrase").unwrap();
        assert_eq!(v.list(query()).unwrap().total, 1);
        v.session.as_mut().unwrap().touched = now() - IDLE_SECONDS;
        assert!(v.expire());
        assert!(v.get(&saved.id).is_err());
        drop(v);
        let mut reopened = Vault::open(path).unwrap();
        reopened.unlock("new long master passphrase").unwrap();
        assert_eq!(reopened.get(&saved.id).unwrap().title, "Private account");
    }
    #[test]
    fn cloud_restore_authenticates_whole_snapshot_and_only_fills_an_empty_vault() {
        let temp = tempfile::tempdir().unwrap();
        let master = "fictional cloud restore passphrase";
        let mut original = Vault::open(temp.path().join("original.sqlite")).unwrap();
        original.create(master).unwrap();
        let saved = original.save(entry("Cloud recovery test")).unwrap();
        let snapshot = temp.path().join("backup.pwcloud");
        original.cloud_snapshot(&snapshot).unwrap();

        let tampered = temp.path().join("tampered.pwcloud");
        let mut bytes = std::fs::read(&snapshot).unwrap();
        let trailer = bytes.split_off(bytes.len() - CLOUD_TRAILER as usize);
        std::fs::write(&tampered, &bytes).unwrap();
        {
            let db = Connection::open(&tampered).unwrap();
            db.execute("DELETE FROM entries", []).unwrap();
        }
        OpenOptions::new().append(true).open(&tampered).unwrap().write_all(&trailer).unwrap();
        let mut restored = Vault::open(temp.path().join("restored.sqlite")).unwrap();
        assert_eq!(restored.restore_cloud_snapshot(&tampered, master).unwrap_err(), "backupValidationFailed");
        assert!(!restored.status().unwrap().exists);

        let wrong = temp.path().join("wrong.pwcloud");
        std::fs::copy(&snapshot, &wrong).unwrap();
        assert_eq!(restored.restore_cloud_snapshot(&wrong, "incorrect password").unwrap_err(), "invalidPassword");
        assert!(!restored.status().unwrap().exists);

        restored.restore_cloud_snapshot(&snapshot, master).unwrap();
        assert!(!restored.status().unwrap().unlocked);
        restored.unlock(master).unwrap();
        assert_eq!(restored.get(&saved.id).unwrap().password, saved.password);
        assert_eq!(restored.restore_cloud_snapshot(&snapshot, master).unwrap_err(), "vaultExists");
    }
    #[test]
    fn cloud_merge_asks_about_conflicts_and_applies_each_choice() {
        let temp = tempfile::tempdir().unwrap();
        let mut source = Vault::open(temp.path().join("source.sqlite")).unwrap();
        source.create("fictional source master password").unwrap();
        let original = source.save(entry("Shared account")).unwrap();
        let snapshot = temp.path().join("backup.pwcloud");
        source.cloud_snapshot(&snapshot).unwrap();
        let attempt = || {
            let path = temp.path().join(format!("{}.pwcloud", Uuid::new_v4()));
            std::fs::copy(&snapshot, &path).unwrap();
            path
        };
        let mut local = Vault::open(temp.path().join("local.sqlite")).unwrap();
        local.restore_cloud_snapshot(&attempt(), "fictional source master password").unwrap();
        local.unlock("fictional source master password").unwrap();
        local.change_password("fictional source master password", "fictional local master password").unwrap();
        let mut conflicting = local.get(&original.id).unwrap();
        conflicting.title = "Local version".into();
        conflicting.password = "Local-only-password-456!".into();
        local.save(conflicting).unwrap();

        assert_eq!(local.plan_cloud_merge(&attempt(), None).err().unwrap(), "cloudBackupPasswordRequired");
        assert_eq!(local.plan_cloud_merge(&attempt(), Some("incorrect password")).err().unwrap(), "invalidPassword");
        let plan = local.plan_cloud_merge(&attempt(), Some("fictional source master password")).unwrap();
        assert_eq!((plan.additions, plan.conflicts.len()), (0, 1));
        let conflict = &plan.conflicts[0];
        assert_eq!((conflict.kind, conflict.suggested, conflict.password_differs), ("changed", "skip", true));
        assert_eq!(conflict.copy_title, "Shared account (cloud copy)");
        assert!(!serde_json::to_string(&plan.conflicts).unwrap().contains("VerySecret123!"));

        // A change in between invalidates the plan; nothing is applied.
        let other = local.save(entry("Unrelated")).unwrap();
        let decision = |key: &str, action: &str| MergeDecision { key: key.into(), action: action.into(), title: None };
        assert_eq!(local.apply_cloud_merge(&plan.token, &[decision(&conflict.key, "new")]).unwrap_err(), "cloudPlanExpired");
        local.delete_forever(&other.id, Some("fictional local master password"), false).unwrap();

        // Keep both: the cloud version becomes a renamed copy.
        let plan = local.plan_cloud_merge(&attempt(), Some("fictional source master password")).unwrap();
        let mut named = decision(&plan.conflicts[0].key, "new");
        named.title = Some("Shared account from laptop".into());
        let outcome = local.apply_cloud_merge(&plan.token, &[named]).unwrap();
        assert_eq!(outcome, MergeOutcome { copies: 1, ..MergeOutcome::default() });
        assert_eq!(local.get(&original.id).unwrap().password, "Local-only-password-456!");
        let copy = local.list(query()).unwrap().items.into_iter().find(|i| i.title == "Shared account from laptop").unwrap();
        assert_eq!(local.get(&copy.id).unwrap().password, "VerySecret123!");
        local.delete_forever(&copy.id, Some("fictional local master password"), false).unwrap();

        // Replace: the cloud version wins and the local password moves to history.
        let plan = local.plan_cloud_merge(&attempt(), Some("fictional source master password")).unwrap();
        let outcome = local.apply_cloud_merge(&plan.token, &[decision(&plan.conflicts[0].key, "replace")]).unwrap();
        assert_eq!(outcome.replaced, 1);
        let replaced = local.get(&original.id).unwrap();
        assert_eq!((replaced.title.as_str(), replaced.password.as_str()), ("Shared account", "VerySecret123!"));
        assert_eq!(replaced.history, vec!["Local-only-password-456!"]);
        // Only history differs now: nothing left to ask.
        let plan = local.plan_cloud_merge(&attempt(), Some("fictional source master password")).unwrap();
        assert_eq!((plan.conflicts.len(), plan.additions, plan.unchanged), (0, 0, 1));
        assert_eq!(local.apply_cloud_merge(&plan.token, &[]).unwrap(), MergeOutcome::default());
        assert_eq!(local.list(query()).unwrap().total, 1);
        local.lock();
        local.unlock("fictional local master password").unwrap();
        assert_eq!(local.get(&original.id).unwrap().history, vec!["Local-only-password-456!"]);
    }
    #[test]
    fn cloud_merge_can_add_another_vaults_login_to_the_same_site() {
        let temp = tempfile::tempdir().unwrap();
        let mut laptop = Vault::open(temp.path().join("laptop.sqlite")).unwrap();
        laptop.create("fictional laptop master password").unwrap();
        let mut theirs = entry("Example");
        theirs.password = "Laptop-password-1!".into();
        laptop.save(theirs).unwrap();
        let mut second = entry("Example work");
        second.username = "work@example.test".into();
        laptop.save(second).unwrap();
        let snapshot = temp.path().join("laptop.pwcloud");
        laptop.cloud_snapshot(&snapshot).unwrap();
        let mut desk = Vault::open(temp.path().join("desk.sqlite")).unwrap();
        desk.create("fictional desk master password").unwrap();
        let mine = desk.save(entry("Example")).unwrap();
        let plan = desk.plan_cloud_merge(&snapshot, Some("fictional laptop master password")).unwrap();
        // The work login is new; the same username with another password asks.
        assert_eq!((plan.additions, plan.conflicts.len()), (1, 1));
        assert_eq!(plan.conflicts[0].kind, "sameLogin");
        let decision = MergeDecision { key: plan.conflicts[0].key.clone(), action: "add".into(), title: None };
        let outcome = desk.apply_cloud_merge(&plan.token, &[decision]).unwrap();
        assert_eq!((outcome.added, outcome.combined), (1, 1));
        let combined = desk.get(&mine.id).unwrap();
        assert_eq!(combined.password, "VerySecret123!");
        assert_eq!(combined.logins.len(), 1);
        assert_eq!(combined.logins[0].password, "Laptop-password-1!");
        assert_eq!(desk.list(query()).unwrap().total, 2);
        assert!(desk.apply_cloud_merge(&plan.token, &[]).is_err());
    }
    #[test]
    fn items_hold_several_logins_with_their_own_history() {
        let temp = tempfile::tempdir().unwrap();
        let mut v = Vault::open(temp.path().join("logins.sqlite")).unwrap();
        v.create("fictional multi login passphrase").unwrap();
        let mut item = entry("Shared site");
        item.logins = vec![Login::new("second@example.test", "Second-secret-1!"), Login::new("", "")];
        item.logins[0].label = "  Work ".into();
        item.logins[0].history = vec!["injected".into()];
        let saved = v.save(item).unwrap();
        assert_eq!(saved.logins.len(), 1);
        assert_eq!(saved.logins[0].label, "Work");
        assert!(saved.logins[0].history.is_empty());
        assert!(Uuid::parse_str(&saved.logins[0].id).is_ok());
        let mut changed = saved.clone();
        changed.logins[0].password = "Second-secret-2!".into();
        let changed = v.save(changed).unwrap();
        assert_eq!(changed.logins[0].history, vec!["Second-secret-1!"]);
        assert_eq!(changed.history, Vec::<String>::new());
        assert_eq!(v.list(query()).unwrap().items[0].extra_logins, 1);
        let mut q = query();
        q.search = "second@".into();
        assert_eq!(v.list(q).unwrap().total, 1);
        let mut again = changed.clone();
        again.logins[0].password = "Second-secret-3!".into();
        let after = v.save(again).unwrap();
        assert_eq!(after.logins[0].history, vec!["Second-secret-2!", "Second-secret-1!"]);
        // Removing a login and saving keeps only what the editor sent.
        let mut removed = after.clone();
        removed.logins.clear();
        assert!(v.save(removed).unwrap().logins.is_empty());
        let mut too_many = entry("Too many");
        too_many.logins = (0..25).map(|n| Login::new(&format!("u{n}"), "p")).collect();
        assert_eq!(v.save(too_many).err().unwrap(), "invalidEntry");
        assert_eq!(site_title("https://accounts.google.com"), "Google");
        assert_eq!(site_title("https://www.bbc.co.uk"), "Bbc");
        assert_eq!(site_title("http://192.168.1.1"), "192.168.1.1");
    }
    #[cfg(windows)]
    #[test]
    fn locked_vault_accepts_assistant_saves_it_cannot_read_back() {
        use crate::assistant::inbox::InboxOp;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vault.sqlite");
        let master = "fictional assistant inbox passphrase";
        let mut v = Vault::open(path.clone()).unwrap();
        v.create(master).unwrap();
        let existing = v.save(entry("Example")).unwrap();
        v.lock();
        let op = |action: &str, item: &str, username: &str, password: &str| InboxOp {
            action: action.into(),
            item: item.into(),
            login: String::new(),
            url: "https://example.test".into(),
            username: username.into(),
            password: password.into(),
            title: String::new(),
            captured_at: now(),
        };
        // Locked lookups use only the hashed site index.
        assert_eq!(v.assistant_lookup("https://example.test", "TEST@example.test", "VerySecret123!").kind, "unchanged");
        let update = v.assistant_lookup("https://example.test", "test@example.test", "Captured-new-1!");
        assert_eq!((update.kind, update.item.as_deref()), ("update", Some(existing.id.as_str())));
        assert_eq!(v.assistant_lookup("https://example.test", "other", "x").kind, "add");
        assert_eq!(v.assistant_lookup("https://new.example.test", "a", "b").kind, "new");
        v.queue_capture(&op("update", &existing.id, "test@example.test", "Captured-new-1!")).unwrap();
        v.queue_capture(&op("add", &existing.id, "second@example.test", "Captured-second-1!")).unwrap();
        let mut shop = op("new", "", "buyer", "Captured-shop-1!");
        shop.url = "https://shop.example.test".into();
        v.queue_capture(&shop).unwrap();
        // Not offered again before the next unlock.
        assert_eq!(v.assistant_lookup("https://example.test", "test@example.test", "Captured-new-1!").kind, "unchanged");
        let disk = std::fs::read(&path).unwrap();
        for secret in ["Captured-new-1!", "Captured-second-1!", "buyer", "shop.example"] {
            assert!(!disk.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
        assert!(v.get(&existing.id).is_err());
        drop(v);
        let mut v = Vault::open(path).unwrap();
        v.unlock(master).unwrap();
        assert_eq!(v.take_inbox_applied(), 3);
        assert_eq!(v.take_inbox_applied(), 0);
        let updated = v.get(&existing.id).unwrap();
        assert_eq!(updated.password, "Captured-new-1!");
        assert_eq!(updated.history, vec!["VerySecret123!"]);
        assert_eq!(updated.logins.len(), 1);
        assert_eq!(updated.logins[0].username, "second@example.test");
        let all = v.list(query()).unwrap();
        let shop = all.items.iter().find(|i| i.url == "https://shop.example.test").unwrap();
        assert_eq!(shop.title, "Example");
        assert_eq!(v.get(&shop.id).unwrap().password, "Captured-shop-1!");
        let count: i64 = v.conn.query_row("SELECT COUNT(*) FROM inbox", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0);
        // Unlocked: applied directly, without the master password.
        let (_, outcome) = v.apply_capture(&op("replace", &existing.id, "renamed@example.test", "Captured-new-2!")).unwrap();
        assert_eq!(outcome, "replaced");
        assert_eq!(v.get(&existing.id).unwrap().history[0], "Captured-new-1!");
        let (_, outcome) = v.apply_capture(&op("add", &existing.id, "second@example.test", "Captured-second-1!")).unwrap();
        assert_eq!(outcome, "unchanged");
        // The inbox key follows master-password changes.
        v.change_password(master, "another fictional assistant passphrase").unwrap();
        v.lock();
        v.queue_capture(&op("add", &existing.id, "third", "Captured-third-1!")).unwrap();
        v.unlock("another fictional assistant passphrase").unwrap();
        assert_eq!(v.take_inbox_applied(), 1);
        assert_eq!(v.get(&existing.id).unwrap().logins.len(), 2);
        let mut bad = op("new", "", "a", "b");
        bad.url = "javascript:alert(1)".into();
        assert!(v.apply_capture(&bad).is_err());
        assert!(v.queue_capture(&op("delete", "", "a", "b")).is_err());
    }
    #[test]
    fn untrusted_snapshots_with_views_are_rejected_before_any_query() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("view.passward");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch("CREATE TABLE entries (id TEXT PRIMARY KEY, sealed BLOB NOT NULL); CREATE VIEW meta AS WITH RECURSIVE r(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM r) SELECT x AS id, 'h' AS header FROM r;").unwrap();
        }
        assert_eq!(Vault::readonly(&path).err().unwrap(), "damagedVault");
        let mut v = Vault::open(temp.path().join("main.sqlite")).unwrap();
        v.create("fictional view test passphrase").unwrap();
        assert!(v.import_backup(&path, "fictional view test passphrase").is_err());
    }
    #[test]
    fn favicons_are_bounded_local_pngs_and_survive_encrypted_backups() {
        let icon = format!("data:image/png;base64,{}", base64::engine::general_purpose::STANDARD.encode(include_bytes!("../icons/32x32.png")));
        assert!(valid_favicon(&icon));
        assert!(!valid_favicon("https://example.test/favicon.png"));
        assert!(!valid_favicon("data:image/svg+xml;base64,PHN2Zz4="));
        assert!(!valid_favicon("data:image/png;base64,broken"));
        assert!(!valid_favicon(&"x".repeat(12_289)));
        let mut legacy = serde_json::to_value(entry("Legacy")).unwrap();
        legacy.as_object_mut().unwrap().remove("favicon");
        assert!(serde_json::from_value::<Entry>(legacy).unwrap().favicon.is_empty());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("icons.db");
        let mut vault = Vault::open(path.clone()).unwrap();
        vault.create("A fictional favicon master").unwrap();
        let mut item = entry("Icon account"); item.favicon = icon.clone();
        let saved = vault.save(item).unwrap();
        assert_eq!(vault.list(query()).unwrap().items[0].favicon, icon);
        let backup = dir.path().join("icon.passward"); vault.backup(&backup).unwrap();
        drop(vault);
        assert!(!std::fs::read(&path).unwrap().windows(icon.len()).any(|bytes| bytes == icon.as_bytes()));
        let mut reopened = Vault::open(path).unwrap(); reopened.unlock("A fictional favicon master").unwrap();
        assert_eq!(reopened.get(&saved.id).unwrap().favicon, icon);
        let mut imported = Vault::open(dir.path().join("import.db")).unwrap(); imported.create("Another fictional favicon master").unwrap();
        assert_eq!(imported.import_backup(&backup,"A fictional favicon master").unwrap(),1);
        assert_eq!(imported.list(query()).unwrap().items[0].favicon, icon);
        let mut changed = reopened.get(&saved.id).unwrap(); changed.url = "https://different.example.test".into();
        assert!(reopened.save(changed).unwrap().favicon.is_empty());
    }
    #[test]
    fn history_pagination_and_encrypted_backup_import() {
        let tmp = tempfile::tempdir().unwrap();
        let mut v = Vault::open(tmp.path().join("a.db")).unwrap();
        v.create("a long master passphrase").unwrap();
        let mut e = v.save(entry("First")).unwrap();
        let id = e.id.clone();
        e.password = "UpdatedSecret456!".into();
        v.save(e).unwrap();
        assert_eq!(v.get(&id).unwrap().history, vec!["VerySecret123!"]);
        for n in 0..105 {
            v.save(entry(&format!("Account {n:03}"))).unwrap();
        }
        let mut q = query();
        q.limit = 1000;
        assert_eq!(v.list(q).unwrap().items.len(), 100);
        let mut q = query();
        q.offset = 100;
        assert_eq!(v.list(q).unwrap().items.len(), 6);
        let backup = tmp.path().join("backup.nook");
        v.backup(&backup).unwrap();
        assert!(v.backup(&backup).is_err());
        let mut other = Vault::open(tmp.path().join("b.db")).unwrap();
        other.create("a different long passphrase").unwrap();
        assert!(other.import_backup(&backup, "wrong").is_err());
        assert_eq!(other.list(query()).unwrap().total, 0);
        assert_eq!(
            other
                .import_backup(&backup, "a long master passphrase")
                .unwrap(),
            106
        );
        assert_eq!(other.list(query()).unwrap().total, 106);

    }
    #[test]
    fn legacy_trash_marker_does_not_hide_or_delete_existing_data() {
        let mut payload = serde_json::to_value(entry("Legacy item")).unwrap();
        payload["deleted"] = serde_json::json!(true);
        let restored: Entry = serde_json::from_value(payload).unwrap();
        let serialized = serde_json::to_value(restored).unwrap();
        assert_eq!(serialized["title"], "Legacy item");
        assert!(serialized.get("deleted").is_none());
    }
    #[test]
    fn deletion_grant_requires_master_and_only_lasts_for_this_vault_instance() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("vault.db");
        let master = "a long deletion test passphrase";
        let mut v = Vault::open(path.clone()).unwrap();
        v.create(master).unwrap();
        let first = v.save(entry("Delete A")).unwrap();
        let second = v.save(entry("Delete B")).unwrap();
        let keep = v.save(entry("Keep C")).unwrap();
        let backup = tmp.path().join("backup.passward");
        v.backup(&backup).unwrap();

        assert_eq!(v.delete_forever(&first.id, None, true).unwrap_err(), "deletePasswordRequired");
        assert!(v.delete_forever(&first.id, Some("incorrect master"), true).is_err());
        assert!(v.get(&first.id).is_ok());
        assert!(v.delete_forever(&first.id, Some(master), true).unwrap());
        assert!(v.get(&first.id).is_err());
        v.lock();
        assert_eq!(v.delete_forever(&second.id, None, false).unwrap_err(), "locked");
        v.unlock(master).unwrap();
        assert!(v.delete_forever(&second.id, None, false).unwrap());
        drop(v);

        let mut reopened = Vault::open(path).unwrap();
        reopened.unlock(master).unwrap();
        assert_eq!(reopened.delete_forever(&keep.id, None, false).unwrap_err(), "deletePasswordRequired");
        assert_eq!(reopened.list(query()).unwrap().total, 1);
        let mut snapshot = Vault::readonly(&backup).unwrap();
        snapshot.unlock(master).unwrap();
        assert_eq!(snapshot.list(query()).unwrap().total, 3);
    }
    #[test]
    fn master_attempts_are_throttled_and_common_new_passwords_are_rejected() {
        let tmp=tempfile::tempdir().unwrap(); let mut v=Vault::open(tmp.path().join("vault.db")).unwrap();
        for weak in ["password123456!","aaaaaaaaaaaa","123456789012"] { assert_eq!(v.create(weak).unwrap_err(),"weakMaster"); }
        let master="a uniquely fictional master passphrase"; v.create(master).unwrap(); v.lock();
        for _ in 0..5 { assert_eq!(v.unlock("wrong").unwrap_err(),"invalidPassword"); }
        assert_eq!(v.unlock(master).unwrap_err(),"authCooldown");
        assert!(!v.status().unwrap().unlocked);
        v.auth_retry_at=Some(std::time::Instant::now()-Duration::from_secs(1));
        v.unlock(master).unwrap(); assert_eq!(v.auth_failures,0);
    }
    #[test]
    fn retiring_legacy_pin_rotates_key_before_removing_files() {
        let tmp=tempfile::tempdir().unwrap(); let path=tmp.path().join("vault.db");
        let master="a legacy migration test passphrase";
        let mut v=Vault::open(path.clone()).unwrap(); v.create(master).unwrap();
        let saved=v.save(entry("Keep during migration")).unwrap();
        let old_key=Zeroizing::new(*v.session.as_ref().unwrap().key);
        // Model an older main PIN record and an interrupted temporary write.
        let legacy=path.with_extension("device-pin");
        let orphan=tmp.path().join(format!(".pin-{}.tmp",Uuid::new_v4()));
        std::fs::write(&legacy,b"legacy device-protected record").unwrap();
        std::fs::write(&orphan,b"interrupted legacy record").unwrap();
        v.lock(); assert!(v.unlock("wrong master").is_err()); assert!(legacy.exists());
        v.unlock(master).unwrap();
        assert!(!legacy.exists()); assert!(!orphan.exists());
        assert!(v.status().unwrap().legacy_pin_retired);
        assert_eq!(v.get(&saved.id).unwrap().password,"VerySecret123!");
        let sealed:Vec<u8>=v.conn.query_row("SELECT sealed FROM entries WHERE id=?1",[&saved.id],|r|r.get(0)).unwrap();
        let aad=entry_aad(&v.session.as_ref().unwrap().vault_id,&saved.id);
        assert!(unseal(&old_key,&sealed,aad.as_bytes()).is_err());
        v.lock(); v.unlock(master).unwrap(); assert!(v.get(&saved.id).is_ok());
    }
    #[test]
    fn failed_legacy_lookup_does_not_leave_a_session_unlocked() {
        let temp=tempfile::tempdir().unwrap();
        let path=temp.path().join("vault.db");
        let master="a filesystem failure test passphrase";
        let mut vault=Vault::open(path.clone()).unwrap(); vault.create(master).unwrap();
        let saved=vault.save(entry("Preserve on failure")).unwrap();
        let not_directory=temp.path().join("not-a-directory");
        std::fs::write(&not_directory,b"fixture").unwrap();
        vault.path=not_directory.join("vault.db");
        assert!(vault.unlock(master).is_err());
        assert!(!vault.status().unwrap().unlocked);
        vault.path=path;
        vault.unlock(master).unwrap();
        assert!(vault.get(&saved.id).is_ok());
    }
    #[test]
    fn automatic_snapshots_are_encrypted_verified_and_do_not_extend_idle() {
        let tmp=tempfile::tempdir().unwrap(); let mut v=Vault::open(tmp.path().join("vault.db")).unwrap();
        let master="an automatic backup test passphrase"; v.create(master).unwrap();
        let saved=v.save(entry("Encrypted backup fixture")).unwrap();
        assert!(!v.automatic_backup_info().enabled);
        let info=v.configure_automatic_backups(true).unwrap(); assert_eq!(info.retained,1);
        v.session.as_mut().unwrap().touched=now()-10;
        let touched=v.session.as_ref().unwrap().touched;
        v.automatic_backup_tick(true).unwrap(); assert_eq!(v.session.as_ref().unwrap().touched,touched);
        let folder=tmp.path().join("automatic-backups");
        let files:Vec<_>=std::fs::read_dir(folder).unwrap().map(|e|e.unwrap().path()).collect();
        for file in &files {
            let bytes=std::fs::read(file).unwrap(); assert!(!bytes.windows(14).any(|w|w==b"VerySecret123!"));
            let mut snapshot=Vault::readonly(file).unwrap(); snapshot.unlock(master).unwrap(); assert!(snapshot.get(&saved.id).is_ok());
        }
        v.conn.execute("UPDATE entries SET sealed=?1 WHERE id=?2",params![vec![0u8;40],&saved.id]).unwrap();
        assert!(v.automatic_backup_tick(true).is_err());
        assert_eq!(v.automatic_backup_info().retained,2);
        v.configure_automatic_backups(false).unwrap(); assert!(!v.automatic_backup_info().enabled);
    }
    #[test]
    fn corrupt_records_fail_closed_and_generation_is_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let mut v = Vault::open(tmp.path().join("v.db")).unwrap();
        v.create("a long master passphrase").unwrap();
        v.save(entry("Test")).unwrap();
        v.lock();
        v.conn
            .execute("UPDATE entries SET sealed=?1", [vec![0u8; 80]])
            .unwrap();
        assert!(v.unlock("a long master passphrase").is_err());
        assert!(!v.status().unwrap().unlocked);
        assert!(generate_password(2, true).is_err());
        for _ in 0..30 {
            let p = generate_password(24, true).unwrap();
            assert_eq!(p.len(), 24);
            assert!(p.chars().any(|c| c.is_ascii_uppercase()));
            assert!(p.chars().any(|c| c.is_ascii_lowercase()));
            assert!(p.chars().any(|c| c.is_ascii_digit()));
            assert!(p.chars().any(|c| !c.is_alphanumeric()));
        }
        let mut bad = entry("bad");
        bad.url = "javascript:alert(1)".into();
        assert!(validate(&bad).is_err());
    }

    #[test]
    fn ten_thousand_records_paginate_without_sending_passwords() {
        let tmp = tempfile::tempdir().unwrap();
        let mut v = Vault::open(tmp.path().join("large.db")).unwrap();
        v.create("large test master passphrase").unwrap();
        let session = v.session.as_ref().unwrap();
        let tx = v.conn.transaction().unwrap();
        for n in 0..10_000 {
            let mut e = entry(&format!("Account {n:05}"));
            e.id = Uuid::new_v4().to_string();
            let plain = Zeroizing::new(serde_json::to_vec(&e).unwrap());
            let encrypted = seal(
                &session.key,
                &plain,
                entry_aad(&session.vault_id, &e.id).as_bytes(),
            )
            .unwrap();
            tx.execute(
                "INSERT INTO entries(id,sealed) VALUES(?1,?2)",
                params![e.id, encrypted],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        v.lock();
        v.unlock("large test master passphrase").unwrap();
        let mut q = query();
        q.offset = 9950;
        let page = v.list(q).unwrap();
        assert_eq!(page.total, 10_000);
        assert_eq!(page.items.len(), 50);
        assert_eq!(page.items[0].title, "Account 09950");
        let serialized = serde_json::to_string(&page).unwrap();
        assert!(!serialized.contains("VerySecret123!"));
        assert!(!serialized.contains("password"));
    }

    #[test]
    fn failed_key_rotation_rolls_back_every_record_and_header() {
        let tmp = tempfile::tempdir().unwrap();
        let mut v = Vault::open(tmp.path().join("rotate.db")).unwrap();
        v.create("original master passphrase").unwrap();
        v.save(entry("A")).unwrap();
        v.save(entry("B")).unwrap();
        let ids: Vec<String> = v.session.as_ref().unwrap().index.keys().cloned().collect();
        let header: String = v
            .conn
            .query_row("SELECT header FROM meta", [], |r| r.get(0))
            .unwrap();
        let first: Vec<u8> = v
            .conn
            .query_row("SELECT sealed FROM entries WHERE id=?1", [&ids[0]], |r| {
                r.get(0)
            })
            .unwrap();
        v.conn
            .execute(
                "UPDATE entries SET sealed=?1 WHERE id=?2",
                params![vec![0u8; 80], ids[1]],
            )
            .unwrap();
        assert!(
            v.change_password(
                "original master passphrase",
                "replacement master passphrase"
            )
            .is_err()
        );
        let after_header: String = v
            .conn
            .query_row("SELECT header FROM meta", [], |r| r.get(0))
            .unwrap();
        let after_first: Vec<u8> = v
            .conn
            .query_row("SELECT sealed FROM entries WHERE id=?1", [&ids[0]], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(header, after_header);
        assert_eq!(first, after_first);
        assert!(v.get(&ids[0]).is_ok());
    }

}
