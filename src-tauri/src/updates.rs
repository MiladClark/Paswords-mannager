//! In-app updates, ported from the siq desktop updater.
//!
//! The app reads `passwards-update.json` from the latest GitHub Release, and
//! offers the update in a small corner card. With approval it downloads the
//! portable EXE in the background (pause, resume, cancel), verifies it, and
//! replaces itself in place: the running EXE is renamed to `<exe>.old`, the
//! verified one takes its place, and PassWards restarts.
//!
//! On top of siq's SHA-256 check, every update must carry a minisign signature
//! from the PassWards release key compiled into this build, and that signature
//! must name the announced version. A tampered release or manifest therefore
//! cannot install anything.
use base64::Engine;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::{io::AsyncWriteExt, sync::watch};

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "MiladClark/Paswords-mannager";
const MANIFEST_ASSET: &str = "passwards-update.json";
const PUBLIC_KEY: Option<&str> = option_env!("PASSWARDS_UPDATE_PUBKEY");
const MAX_MANIFEST: u64 = 64 * 1024;
const MAX_UPDATE: u64 = 256 * 1024 * 1024;
const EVENT_AVAILABLE: &str = "passwards://update-available";
const EVENT_PROGRESS: &str = "passwards://update-progress";
/// Set on the relaunched process: wait for this PID to exit before starting.
pub const RESTART_WAIT_ENV: &str = "PASSWARDS_RESTART_AFTER_PID";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelReason {
    None,
    Pause,
    Cancel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub percent: u8,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_received: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_per_sec: Option<u64>,
}

impl UpdateProgress {
    fn new(phase: &str, percent: u8, message: &str, version: Option<String>) -> Self {
        Self {
            phase: phase.into(),
            percent,
            message: message.into(),
            version,
            error: None,
            bytes_received: None,
            bytes_total: None,
            bytes_per_sec: None,
        }
    }
    fn failed(message: &str, version: Option<String>, error: String) -> Self {
        Self { error: Some(error), ..Self::new("error", 0, message, version) }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAvailablePayload {
    pub version: String,
    pub required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLatestRelease {
    pub version: String,
    pub download_url: String,
    pub fallback_url: Option<String>,
    pub checksum: String,
    pub size_bytes: Option<u64>,
    pub release_notes: Option<String>,
    pub released_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<UpdateLatestRelease>,
    /// Kept out of the webview: only the backend needs it.
    #[serde(skip)]
    signature: Option<String>,
}

impl UpdateCheckResult {
    fn failure(error: String) -> Self {
        Self {
            ok: false,
            error: Some(error),
            current_version: CURRENT_VERSION.into(),
            update_available: None,
            required: None,
            latest: None,
            signature: None,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateActionResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl UpdateActionResult {
    fn ok() -> Self {
        Self { ok: true, error: None }
    }
    fn err(error: impl Into<String>) -> Self {
        Self { ok: false, error: Some(error.into()) }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFetchResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<UpdateAvailablePayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<UpdateCheckResult>,
}

impl UpdateFetchResult {
    fn err(error: String, result: Option<UpdateCheckResult>) -> Self {
        Self { ok: false, error: Some(error), pending: None, result }
    }
}

/// `passwards-update.json`, published next to the portable EXE.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    version: String,
    file_name: String,
    sha256: String,
    size_bytes: u64,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    release_notes: Option<String>,
    #[serde(default)]
    released_at: Option<String>,
    download_url: String,
    #[serde(default)]
    fallback_url: Option<String>,
    signature: String,
}

#[derive(Clone, Debug)]
struct PendingUpdate {
    version: String,
    required: bool,
    download_url: String,
    fallback_url: Option<String>,
    checksum: String,
    signature: String,
    size_bytes: Option<u64>,
    release_notes: Option<String>,
}

impl PendingUpdate {
    fn payload(&self) -> UpdateAvailablePayload {
        UpdateAvailablePayload {
            version: self.version.clone(),
            required: self.required,
            release_notes: self.release_notes.clone(),
            size_bytes: self.size_bytes,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstallAttempt {
    from_version: String,
    target_version: String,
    attempted_at: u64,
}

struct UpdaterState {
    pending: Option<PendingUpdate>,
    staged_path: Option<PathBuf>,
    ready_to_install: bool,
    active: bool,
    cancel_tx: Option<watch::Sender<CancelReason>>,
    last_progress: UpdateProgress,
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            pending: None,
            staged_path: None,
            ready_to_install: false,
            active: false,
            cancel_tx: None,
            last_progress: UpdateProgress::new("idle", 0, "", None),
        }
    }
}

static STATE: OnceLock<Mutex<UpdaterState>> = OnceLock::new();

fn state() -> &'static Mutex<UpdaterState> {
    STATE.get_or_init(|| Mutex::new(UpdaterState::default()))
}

fn normalize_version(v: &str) -> String {
    v.trim().trim_start_matches(['v', 'V']).to_string()
}

/// Stable X.Y.Z only; pre-releases are never offered.
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = normalize_version(v).split('.').map(|p| {
        (!p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse().ok()).flatten()
    }).collect::<Vec<Option<u64>>>().into_iter();
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

fn is_newer(candidate: &str, current: &str) -> bool {
    matches!((parse_version(candidate), parse_version(current)), (Some(a), Some(b)) if a > b)
}

fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn validate_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("Only the PassWards window can run updates.".into());
    }
    Ok(())
}

fn is_allowed_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("github.com") || host.to_ascii_lowercase().ends_with(".githubusercontent.com")
}

fn is_allowed_download_url(raw: &str) -> bool {
    url::Url::parse(raw).is_ok_and(|u| {
        u.scheme() == "https"
            && u.username().is_empty()
            && u.password().is_none()
            && u.port().is_none()
            && u.host_str().is_some_and(is_allowed_host)
    })
}

fn expected_file_name(version: &str) -> String {
    format!("PassWards-{}-windows-x64.exe", normalize_version(version))
}

fn expected_download_url(version: &str) -> String {
    let version = normalize_version(version);
    format!("https://github.com/{REPO}/releases/download/v{version}/{}", expected_file_name(&version))
}

fn http_client(timeout: Option<Duration>) -> Result<reqwest::Client, String> {
    // Follow GitHub's redirects to its download CDN, and nowhere else.
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        let allowed = attempt.url().scheme() == "https" && attempt.url().host_str().is_some_and(is_allowed_host);
        if attempt.previous().len() >= 5 || !allowed {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .redirect(policy)
        .user_agent(format!("passwards-desktop/{CURRENT_VERSION}"));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder.build().map_err(|e| format!("HTTP client error: {e}"))
}

fn local_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_local_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("com.parag.nook"))
}

fn updates_dir(app: &AppHandle) -> PathBuf {
    let dir = local_dir(app).join("updates");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn install_attempt_path(app: &AppHandle) -> PathBuf {
    let base = local_dir(app);
    let _ = fs::create_dir_all(&base);
    base.join("pending-update-install.json")
}

fn append_log(app: &AppHandle, level: &str, message: &str) {
    let log_dir = local_dir(app).join("logs");
    if fs::create_dir_all(&log_dir).is_ok()
        && let Ok(mut file) = OpenOptions::new().create(true).append(true).open(log_dir.join("updater.log"))
    {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(file, "{ts} [{level}] {message}");
    }
}

fn emit_progress(app: &AppHandle, progress: UpdateProgress) {
    if let Ok(mut guard) = state().lock() {
        guard.last_progress = progress.clone();
    }
    let _ = app.emit_to("main", EVENT_PROGRESS, progress);
}

fn safe_version(version: &str) -> String {
    normalize_version(version)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .collect()
}

fn part_file_path(app: &AppHandle, version: &str) -> PathBuf {
    updates_dir(app).join(format!("passwards-{}.exe.part", safe_version(version)))
}

fn staged_file_path(app: &AppHandle, version: &str) -> PathBuf {
    updates_dir(app).join(format!("passwards-{}.exe", safe_version(version)))
}

fn compute_sha256_sync(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("Could not open downloaded file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|e| format!("Failed reading file for checksum: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// SHA-256 from the manifest, then the release-key signature over the same
/// bytes, whose signed comment must name this version's file.
fn verify_update_sync(path: &Path, pending: &PendingUpdate) -> Result<(), String> {
    let actual = compute_sha256_sync(path)?;
    if !actual.eq_ignore_ascii_case(&pending.checksum) {
        return Err(format!(
            "Checksum mismatch (expected {}…, got {}…). Download removed for safety.",
            &pending.checksum[..10],
            &actual[..10.min(actual.len())]
        ));
    }
    verify_signature_sync(path, &pending.signature, &pending.version)
}

fn verify_signature_sync(path: &Path, signature: &str, version: &str) -> Result<(), String> {
    verify_signature_with(PUBLIC_KEY, path, signature, version)
}

fn verify_signature_with(key: Option<&str>, path: &Path, signature: &str, version: &str) -> Result<(), String> {
    use minisign_verify::{PublicKey, Signature};
    let key = key
        .filter(|k| !k.is_empty())
        .ok_or("This build has no release key, so it cannot verify updates. Download PassWards from its release page.")?;
    let decode = |value: &str| {
        base64::engine::general_purpose::STANDARD
            .decode(value.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
    };
    let key = decode(key).and_then(|text| PublicKey::decode(&text).ok()).ok_or("The release key in this build is invalid.")?;
    let signature = decode(signature)
        .and_then(|text| Signature::decode(&text).ok())
        .ok_or("The update signature is missing or malformed.")?;
    let metadata = fs::metadata(path).map_err(|e| format!("Could not read the downloaded file: {e}"))?;
    if metadata.len() > MAX_UPDATE {
        return Err("The update is larger than allowed.".into());
    }
    let bytes = fs::read(path).map_err(|e| format!("Could not read the downloaded file: {e}"))?;
    key.verify(&bytes, &signature, true)
        .map_err(|_| "The update is not signed by the PassWards release key. Download removed for safety.".to_string())?;
    // The trusted comment is covered by the signature verified above.
    let comment = signature.trusted_comment();
    let file = expected_file_name(version);
    let names_this_release = comment.split('\t').any(|field| {
        field.strip_prefix("file:").is_some_and(|name| name.rsplit(['/', '\\']).next() == Some(file.as_str()))
            || field.strip_prefix("version:").is_some_and(|v| normalize_version(v) == normalize_version(version))
    });
    if !names_this_release {
        return Err("The update signature belongs to a different release.".into());
    }
    Ok(())
}

fn consume_previous_install_attempt(app: &AppHandle) -> Option<UpdateProgress> {
    let marker = install_attempt_path(app);
    if !marker.exists() {
        return None;
    }
    let content = fs::read_to_string(&marker).ok();
    let _ = fs::remove_file(&marker);
    let attempt: InstallAttempt = serde_json::from_str(&content?).ok()?;
    if normalize_version(&attempt.target_version) == normalize_version(CURRENT_VERSION) {
        append_log(app, "INFO", &format!("Update completed successfully: {} -> {}", attempt.from_version, attempt.target_version));
        return None;
    }
    let err = format!(
        "The previous update to v{} did not finish. PassWards is still running v{}. Try again or download the latest version from the release page.",
        attempt.target_version, CURRENT_VERSION
    );
    append_log(app, "ERROR", &err);
    Some(UpdateProgress::failed("Previous update did not complete", Some(attempt.target_version), err))
}

/// Remove any leftover `<exe>.old` binary from a prior successful in-place update.
pub fn cleanup_previous_binary(app: &AppHandle) {
    if let Ok(exe) = std::env::current_exe() {
        let old = PathBuf::from(format!("{}.old", exe.display()));
        if old.exists() && fs::remove_file(&old).is_ok() {
            append_log(app, "INFO", "Cleaned up previous PassWards executable backup.");
        }
    }
}

async fn query_updates(force_refresh: bool) -> Result<UpdateCheckResult, String> {
    let mut url = url::Url::parse(&format!("https://github.com/{REPO}/releases/latest/download/{MANIFEST_ASSET}"))
        .map_err(|_| "Could not build update check URL.")?;
    if force_refresh {
        url.query_pairs_mut().append_pair("t", &SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).to_string());
    }
    let resp = http_client(Some(Duration::from_secs(15)))?
        .get(url)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() || e.is_connect() {
                "Could not reach the PassWards update server.".to_string()
            } else {
                "Update check failed. Check your connection and try again.".to_string()
            }
        })?;
    if resp.status().as_u16() == 404 {
        // No release publishes the new manifest yet.
        return Ok(UpdateCheckResult {
            ok: true,
            error: None,
            current_version: CURRENT_VERSION.into(),
            update_available: Some(false),
            required: Some(false),
            latest: None,
            signature: None,
        });
    }
    if !resp.status().is_success() {
        return Err(format!("Update server returned HTTP {}", resp.status().as_u16()));
    }
    if resp.content_length().is_some_and(|len| len > MAX_MANIFEST) {
        return Err("Invalid update manifest.".into());
    }
    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "Update check was interrupted.")?;
        body.extend_from_slice(&chunk);
        if body.len() as u64 > MAX_MANIFEST {
            return Err("Invalid update manifest.".into());
        }
    }
    let manifest: Manifest = serde_json::from_slice(&body).map_err(|_| "Invalid update manifest.")?;
    validate_manifest(manifest)
}

fn validate_manifest(manifest: Manifest) -> Result<UpdateCheckResult, String> {
    let version = normalize_version(&manifest.version);
    if parse_version(&version).is_none()
        || manifest.file_name != expected_file_name(&version)
        || !is_valid_sha256(&manifest.sha256)
        || manifest.size_bytes == 0
        || manifest.size_bytes > MAX_UPDATE
        || manifest.download_url != expected_download_url(&version)
        || manifest.signature.trim().is_empty()
        || manifest.signature.len() > 4096
    {
        return Err("Invalid update manifest.".into());
    }
    let update_available = is_newer(&version, CURRENT_VERSION);
    let notes = manifest.release_notes.map(|n| n.chars().take(4000).collect());
    Ok(UpdateCheckResult {
        ok: true,
        error: None,
        current_version: CURRENT_VERSION.into(),
        update_available: Some(update_available),
        required: Some(update_available && manifest.required),
        latest: Some(UpdateLatestRelease {
            version,
            download_url: manifest.download_url,
            fallback_url: manifest.fallback_url.filter(|u| is_allowed_download_url(u)),
            checksum: manifest.sha256.to_ascii_lowercase(),
            size_bytes: Some(manifest.size_bytes),
            release_notes: notes,
            released_at: manifest.released_at,
        }),
        signature: Some(manifest.signature),
    })
}

#[tauri::command]
pub async fn desktop_check_updates(window: WebviewWindow, refresh: Option<bool>) -> UpdateCheckResult {
    if let Err(err) = validate_window(&window) {
        return UpdateCheckResult::failure(err);
    }
    match query_updates(refresh.unwrap_or(false)).await {
        Ok(res) => res,
        Err(err) => UpdateCheckResult::failure(err),
    }
}

#[tauri::command]
pub async fn desktop_fetch_update(app: AppHandle, window: WebviewWindow, refresh: Option<bool>) -> UpdateFetchResult {
    if let Err(err) = validate_window(&window) {
        return UpdateFetchResult::err(err, None);
    }
    if let Some(prev_failure) = consume_previous_install_attempt(&app) {
        let err = prev_failure.error.clone().unwrap_or_default();
        emit_progress(&app, prev_failure);
        return UpdateFetchResult::err(err, None);
    }
    let result = match query_updates(refresh.unwrap_or(false)).await {
        Ok(r) => r,
        Err(err) => return UpdateFetchResult::err(err, None),
    };
    if !result.ok || !result.update_available.unwrap_or(false) {
        let error = result.error.clone().unwrap_or_else(|| "No update available".into());
        return UpdateFetchResult::err(error, Some(result));
    }
    let (Some(latest), Some(signature)) = (result.latest.clone(), result.signature.clone()) else {
        return UpdateFetchResult::err("Release metadata is missing.".into(), Some(result));
    };
    if !is_allowed_download_url(&latest.download_url) {
        return UpdateFetchResult::err("Untrusted update download URL.".into(), Some(result));
    }
    let pending = PendingUpdate {
        version: latest.version.clone(),
        required: result.required.unwrap_or(false),
        download_url: latest.download_url.clone(),
        fallback_url: latest.fallback_url.clone(),
        checksum: latest.checksum.clone(),
        signature,
        size_bytes: latest.size_bytes,
        release_notes: latest.release_notes.clone(),
    };
    let payload = pending.payload();
    {
        let guard = state().lock();
        if guard.as_ref().is_ok_and(|g| g.active) {
            // A download is running: keep it, just report what is pending.
            return UpdateFetchResult { ok: true, error: None, pending: Some(payload), result: Some(result) };
        }
    }
    let staged = staged_file_path(&app, &latest.version);
    let check = pending.clone();
    let check_path = staged.clone();
    let already_staged = staged.exists()
        && tokio::task::spawn_blocking(move || verify_update_sync(&check_path, &check).is_ok())
            .await
            .unwrap_or(false);
    if let Ok(mut guard) = state().lock() {
        guard.pending = Some(pending);
        guard.staged_path = already_staged.then_some(staged);
        guard.ready_to_install = already_staged;
    }
    let _ = app.emit_to("main", EVENT_AVAILABLE, payload.clone());
    if already_staged {
        emit_progress(
            &app,
            UpdateProgress {
                bytes_received: latest.size_bytes,
                bytes_total: latest.size_bytes,
                ..UpdateProgress::new("ready", 100, "Update verified and ready", Some(latest.version))
            },
        );
    }
    UpdateFetchResult { ok: true, error: None, pending: Some(payload), result: Some(result) }
}

#[tauri::command]
pub fn desktop_get_update_state(window: WebviewWindow) -> Result<(Option<UpdateAvailablePayload>, UpdateProgress), String> {
    validate_window(&window)?;
    let guard = state().lock().map_err(|_| "Updater lock poisoned.")?;
    Ok((guard.pending.as_ref().map(PendingUpdate::payload), guard.last_progress.clone()))
}

async fn try_stream_download(
    app: &AppHandle,
    url: &str,
    part_path: &Path,
    version: &str,
    expected_total: Option<u64>,
    cancel_rx: &mut watch::Receiver<CancelReason>,
) -> Result<u64, (CancelReason, String)> {
    let existing_bytes = fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    let client = http_client(None).map_err(|e| (CancelReason::None, e))?;
    let mut req = client.get(url);
    if existing_bytes > 0 {
        req = req.header(reqwest::header::RANGE, format!("bytes={existing_bytes}-"));
    }
    let resp = req.send().await.map_err(|_| (CancelReason::None, "Download request failed.".to_string()))?;
    let status = resp.status();
    let (mut file, mut downloaded, total_bytes) = if status == reqwest::StatusCode::PARTIAL_CONTENT {
        let remaining = resp.content_length().unwrap_or(0);
        let total = if remaining > 0 { existing_bytes + remaining } else { expected_total.unwrap_or(0) };
        let f = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(part_path)
            .await
            .map_err(|e| (CancelReason::None, format!("Could not open partial file: {e}")))?;
        (f, existing_bytes, total)
    } else if status.is_success() {
        let total = resp.content_length().or(expected_total).unwrap_or(0);
        let f = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(part_path)
            .await
            .map_err(|e| (CancelReason::None, format!("Could not create download file: {e}")))?;
        (f, 0u64, total)
    } else if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && existing_bytes > 0 {
        // Stale or complete .part file — truncate and retry clean
        let _ = fs::remove_file(part_path);
        return Err((CancelReason::None, "Range reset required; retrying download.".into()));
    } else {
        return Err((CancelReason::None, format!("Server returned HTTP {} while downloading update.", status.as_u16())));
    };
    let limit = expected_total.unwrap_or(MAX_UPDATE).min(MAX_UPDATE);
    let mut stream = resp.bytes_stream();
    let mut last_emit = Instant::now();
    let mut speed_window_start = Instant::now();
    let mut speed_window_bytes: u64 = 0;
    let mut current_bps: u64 = 0;
    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                let reason = *cancel_rx.borrow();
                let _ = file.flush().await;
                if reason == CancelReason::Pause {
                    return Err((CancelReason::Pause, "paused".into()));
                }
                if reason == CancelReason::Cancel {
                    return Err((CancelReason::Cancel, "Update cancelled".into()));
                }
            }
            next_chunk = stream.next() => {
                match next_chunk {
                    Some(Ok(chunk)) => {
                        let n = chunk.len() as u64;
                        if downloaded + n > limit {
                            let _ = fs::remove_file(part_path);
                            return Err((CancelReason::None, "The download is larger than announced. Download removed for safety.".into()));
                        }
                        file.write_all(&chunk)
                            .await
                            .map_err(|e| (CancelReason::None, format!("Disk write failed: {e}")))?;
                        downloaded += n;
                        speed_window_bytes += n;
                        let elapsed_speed = speed_window_start.elapsed().as_secs_f64();
                        if elapsed_speed >= 0.45 {
                            current_bps = (speed_window_bytes as f64 / elapsed_speed) as u64;
                            speed_window_start = Instant::now();
                            speed_window_bytes = 0;
                        }
                        if last_emit.elapsed() >= Duration::from_millis(110) {
                            let pct = if total_bytes > 0 {
                                ((downloaded as f64 / total_bytes as f64) * 100.0).round().clamp(0.0, 99.0) as u8
                            } else {
                                0
                            };
                            emit_progress(app, UpdateProgress {
                                bytes_received: Some(downloaded),
                                bytes_total: (total_bytes > 0).then_some(total_bytes),
                                bytes_per_sec: (current_bps > 0).then_some(current_bps),
                                ..UpdateProgress::new("downloading", pct, "Downloading verified update…", Some(version.to_string()))
                            });
                            last_emit = Instant::now();
                        }
                    }
                    Some(Err(_)) => {
                        let _ = file.flush().await;
                        return Err((CancelReason::None, "Network stream interrupted.".into()));
                    }
                    None => {
                        file.flush()
                            .await
                            .map_err(|e| (CancelReason::None, format!("Could not flush download: {e}")))?;
                        return Ok(downloaded);
                    }
                }
            }
        }
    }
}

fn settle(app: &AppHandle, progress: UpdateProgress, clear: impl FnOnce(&mut UpdaterState)) {
    if let Ok(mut g) = state().lock() {
        g.active = false;
        g.cancel_tx = None;
        clear(&mut g);
    }
    emit_progress(app, progress);
}

async fn run_download(app: AppHandle) -> UpdateActionResult {
    let (pending, mut cancel_rx) = {
        let mut guard = match state().lock() {
            Ok(g) => g,
            Err(_) => return UpdateActionResult::err("Updater state lock error."),
        };
        if guard.active {
            return UpdateActionResult::err("Update already in progress");
        }
        if guard.ready_to_install
            && let Some(p) = guard.pending.clone()
        {
            drop(guard);
            emit_progress(
                &app,
                UpdateProgress {
                    bytes_received: p.size_bytes,
                    bytes_total: p.size_bytes,
                    ..UpdateProgress::new("ready", 100, "Update verified and ready", Some(p.version))
                },
            );
            return UpdateActionResult::ok();
        }
        let Some(p) = guard.pending.clone() else {
            return UpdateActionResult::err("No update available");
        };
        let (tx, rx) = watch::channel(CancelReason::None);
        guard.active = true;
        guard.ready_to_install = false;
        guard.cancel_tx = Some(tx);
        (p, rx)
    };
    let part_path = part_file_path(&app, &pending.version);
    let staged_path = staged_file_path(&app, &pending.version);
    let existing = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let init_pct = pending
        .size_bytes
        .filter(|&t| t > 0)
        .map(|t| ((existing as f64 / t as f64) * 100.0).round().clamp(0.0, 99.0) as u8)
        .unwrap_or(0);
    emit_progress(
        &app,
        UpdateProgress {
            bytes_received: (existing > 0).then_some(existing),
            bytes_total: pending.size_bytes,
            ..UpdateProgress::new(
                "downloading",
                init_pct,
                if existing > 0 { "Resuming download…" } else { "Starting download…" },
                Some(pending.version.clone()),
            )
        },
    );
    let mut urls = vec![pending.download_url.clone()];
    if let Some(fb) = pending.fallback_url.clone()
        && fb != pending.download_url
    {
        urls.push(fb);
    }
    let mut download_result: Result<u64, (CancelReason, String)> = Err((CancelReason::None, "No valid download URL.".into()));
    for url in &urls {
        append_log(&app, "INFO", &format!("Downloading v{} from {url}", pending.version));
        match try_stream_download(&app, url, &part_path, &pending.version, pending.size_bytes, &mut cancel_rx).await {
            Ok(bytes) => {
                download_result = Ok(bytes);
                break;
            }
            Err((reason @ (CancelReason::Pause | CancelReason::Cancel), msg)) => {
                download_result = Err((reason, msg));
                break;
            }
            Err((CancelReason::None, err)) => {
                append_log(&app, "WARN", &format!("Mirror failed ({url}): {err}"));
                download_result = Err((CancelReason::None, err));
            }
        }
    }
    let version = Some(pending.version.clone());
    match download_result {
        Ok(final_bytes) => {
            emit_progress(
                &app,
                UpdateProgress {
                    bytes_received: Some(final_bytes),
                    bytes_total: Some(final_bytes),
                    ..UpdateProgress::new("verifying", 100, "Verifying checksum and signature…", version.clone())
                },
            );
            let check_path = part_path.clone();
            let check = pending.clone();
            let verified = tokio::task::spawn_blocking(move || verify_update_sync(&check_path, &check))
                .await
                .map_err(|e| format!("Verification task failed: {e}"))
                .and_then(|r| r);
            match verified {
                Ok(()) => {
                    let _ = fs::remove_file(&staged_path);
                    if let Err(e) = fs::rename(&part_path, &staged_path) {
                        let msg = format!("Could not stage verified update: {e}");
                        settle(&app, UpdateProgress::failed("Update failed", version, msg.clone()), |_| {});
                        return UpdateActionResult::err(msg);
                    }
                    append_log(&app, "INFO", &format!("Verified checksum and signature for v{}", pending.version));
                    settle(
                        &app,
                        UpdateProgress {
                            bytes_received: Some(final_bytes),
                            bytes_total: Some(final_bytes),
                            ..UpdateProgress::new("ready", 100, "Update verified and ready", version)
                        },
                        |g| {
                            g.staged_path = Some(staged_path);
                            g.ready_to_install = true;
                        },
                    );
                    UpdateActionResult::ok()
                }
                Err(msg) => {
                    let _ = fs::remove_file(&part_path);
                    append_log(&app, "ERROR", &msg);
                    settle(&app, UpdateProgress::failed("Verification failed", version, msg.clone()), |g| g.ready_to_install = false);
                    UpdateActionResult::err(msg)
                }
            }
        }
        Err((CancelReason::Pause, _)) => {
            let received = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
            let total = pending.size_bytes;
            let pct = total
                .filter(|&t| t > 0)
                .map(|t| ((received as f64 / t as f64) * 100.0).round().clamp(0.0, 99.0) as u8)
                .unwrap_or(0);
            settle(
                &app,
                UpdateProgress {
                    bytes_received: Some(received),
                    bytes_total: total,
                    ..UpdateProgress::new("paused", pct, "Update paused", version)
                },
                |_| {},
            );
            UpdateActionResult::err("paused")
        }
        Err((CancelReason::Cancel, _)) => {
            let _ = fs::remove_file(&part_path);
            let _ = fs::remove_file(&staged_path);
            settle(&app, UpdateProgress::new("cancelled", 0, "Update cancelled", version), |g| {
                g.pending = None;
                g.staged_path = None;
                g.ready_to_install = false;
            });
            UpdateActionResult::err("Update cancelled")
        }
        Err((CancelReason::None, msg)) => {
            settle(&app, UpdateProgress::failed("Update failed", version, msg.clone()), |g| g.ready_to_install = false);
            UpdateActionResult::err(msg)
        }
    }
}

#[tauri::command]
pub async fn desktop_start_update(
    app: AppHandle,
    window: WebviewWindow,
    version: Option<String>,
    required: Option<bool>,
) -> UpdateActionResult {
    if let Err(err) = validate_window(&window) {
        return UpdateActionResult::err(err);
    }
    let has_pending = state().lock().map(|g| g.pending.is_some()).unwrap_or(false);
    if !has_pending {
        let fetched = desktop_fetch_update(app.clone(), window.clone(), Some(false)).await;
        if !fetched.ok || fetched.pending.is_none() {
            let err = fetched.error.unwrap_or_else(|| "No update available".into());
            emit_progress(&app, UpdateProgress::failed("Update failed", version, err.clone()));
            return UpdateActionResult::err(err);
        }
    }
    if let Ok(mut g) = state().lock()
        && let Some(p) = g.pending.as_mut()
    {
        if let Some(expected) = version.as_deref()
            && normalize_version(&p.version) != normalize_version(expected)
        {
            return UpdateActionResult::err(format!("Update version mismatch: expected {}, got {}.", expected, p.version));
        }
        // The webview may raise "required", never lower it.
        if required == Some(true) {
            p.required = true;
        }
    }
    run_download(app).await
}

#[tauri::command]
pub fn desktop_pause_update(window: WebviewWindow) -> UpdateActionResult {
    if let Err(err) = validate_window(&window) {
        return UpdateActionResult::err(err);
    }
    if let Ok(g) = state().lock()
        && g.active
        && let Some(tx) = &g.cancel_tx
    {
        let _ = tx.send(CancelReason::Pause);
        return UpdateActionResult::ok();
    }
    UpdateActionResult::err("No active download")
}

#[tauri::command]
pub async fn desktop_resume_update(app: AppHandle, window: WebviewWindow) -> UpdateActionResult {
    if let Err(err) = validate_window(&window) {
        return UpdateActionResult::err(err);
    }
    run_download(app).await
}

#[tauri::command]
pub fn desktop_cancel_update(app: AppHandle, window: WebviewWindow) -> UpdateActionResult {
    if let Err(err) = validate_window(&window) {
        return UpdateActionResult::err(err);
    }
    let cleanup_ver = {
        let mut g = match state().lock() {
            Ok(g) => g,
            Err(_) => return UpdateActionResult::err("Updater state error."),
        };
        if g.active
            && let Some(tx) = &g.cancel_tx
        {
            let _ = tx.send(CancelReason::Cancel);
            return UpdateActionResult::ok();
        }
        let ver = g.pending.as_ref().map(|p| p.version.clone());
        g.pending = None;
        g.staged_path = None;
        g.ready_to_install = false;
        ver
    };
    if let Some(ver) = cleanup_ver {
        let _ = fs::remove_file(part_file_path(&app, &ver));
        let _ = fs::remove_file(staged_file_path(&app, &ver));
    }
    emit_progress(&app, UpdateProgress::new("cancelled", 0, "Update cancelled", None));
    UpdateActionResult::ok()
}

fn move_file_cross_volume(src: &Path, dst: &Path) -> Result<(), String> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst).map_err(|e| format!("Could not copy update binary: {e}"))?;
    let _ = fs::remove_file(src);
    Ok(())
}

/// Start the new EXE. It waits for this process to exit before opening, so the
/// single-instance check does not hand it back to the closing copy.
fn spawn_relaunch(exe_path: &Path) -> Result<(), String> {
    std::process::Command::new(exe_path)
        .env(RESTART_WAIT_ENV, std::process::id().to_string())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not restart PassWards: {e}"))
}

/// Called first thing in `main` by a relaunched copy.
pub fn wait_for_previous_instance() {
    let Some(pid) = std::env::var(RESTART_WAIT_ENV).ok().and_then(|v| v.parse::<u32>().ok()) else {
        return;
    };
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
        };
        // SAFETY: the handle is closed after the bounded wait.
        unsafe {
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !process.is_null() {
                WaitForSingleObject(process, 15_000);
                CloseHandle(process);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        std::thread::sleep(Duration::from_millis(900));
    }
}

#[tauri::command]
pub async fn desktop_install_update(app: AppHandle, window: WebviewWindow) -> UpdateActionResult {
    if let Err(err) = validate_window(&window) {
        return UpdateActionResult::err(err);
    }
    let (pending, staged_path) = {
        let g = match state().lock() {
            Ok(g) => g,
            Err(_) => return UpdateActionResult::err("Updater state error."),
        };
        if !g.ready_to_install || g.active {
            return UpdateActionResult::err("No verified update is ready to install.");
        }
        let Some(p) = g.pending.clone() else {
            return UpdateActionResult::err("No pending update.");
        };
        let Some(s) = g.staged_path.clone() else {
            return UpdateActionResult::err("Staged update file not found.");
        };
        (p, s)
    };
    let version = Some(pending.version.clone());
    emit_progress(&app, UpdateProgress::new("applying", 100, "Applying verified update…", version.clone()));
    // Re-verify checksum and signature right before swapping executables.
    let verify_path = staged_path.clone();
    let check = pending.clone();
    let verified = tokio::task::spawn_blocking(move || verify_update_sync(&verify_path, &check))
        .await
        .map_err(|_| "Verification task failed.".to_string())
        .and_then(|r| r);
    if let Err(msg) = verified {
        let _ = fs::remove_file(&staged_path);
        if let Ok(mut g) = state().lock() {
            g.ready_to_install = false;
            g.staged_path = None;
        }
        let msg = format!("Staged update failed its integrity check before install. {msg}");
        emit_progress(&app, UpdateProgress::failed("Verification failed", version, msg.clone()));
        return UpdateActionResult::err(msg);
    }
    let current_exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("Could not locate the running PassWards executable: {e}");
            emit_progress(&app, UpdateProgress::failed("Install failed", version, msg.clone()));
            return UpdateActionResult::err(msg);
        }
    };
    // Lock the vault and clear secrets before the window closes.
    let handle = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || crate::lock_everything(&handle)).await;
    let backup_exe = PathBuf::from(format!("{}.old", current_exe.display()));
    let _ = fs::remove_file(&backup_exe);
    if let Err(e) = fs::rename(&current_exe, &backup_exe) {
        let msg = format!(
            "Could not replace PassWards in {}. Make sure the folder is writable ({e}).",
            current_exe.parent().map(|p| p.display().to_string()).unwrap_or_default()
        );
        append_log(&app, "ERROR", &msg);
        emit_progress(&app, UpdateProgress::failed("Install failed", version, msg.clone()));
        return UpdateActionResult::err(msg);
    }
    if let Err(msg) = move_file_cross_volume(&staged_path, &current_exe) {
        // Restore the original binary immediately on failure.
        let _ = fs::rename(&backup_exe, &current_exe);
        append_log(&app, "ERROR", &msg);
        emit_progress(&app, UpdateProgress::failed("Install failed", version, msg.clone()));
        return UpdateActionResult::err(msg);
    }
    // Write an install attempt marker so the next start confirms the upgrade.
    let attempt = InstallAttempt {
        from_version: CURRENT_VERSION.into(),
        target_version: pending.version.clone(),
        attempted_at: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    };
    if let Ok(json) = serde_json::to_string_pretty(&attempt) {
        let _ = fs::write(install_attempt_path(&app), json);
    }
    emit_progress(&app, UpdateProgress::new("restarting", 100, "Restarting PassWards…", version.clone()));
    if let Err(msg) = spawn_relaunch(&current_exe) {
        let _ = fs::remove_file(install_attempt_path(&app));
        append_log(&app, "ERROR", &msg);
        emit_progress(&app, UpdateProgress::failed("Restart failed", version, msg.clone()));
        return UpdateActionResult::err(msg);
    }
    append_log(&app, "INFO", &format!("Swapped executable v{} -> v{}; restarting PassWards.", CURRENT_VERSION, pending.version));
    // Give the webview a moment to render the "Restarting…" phase before exiting.
    let app_for_exit = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(180)).await;
        app_for_exit.exit(0);
    });
    UpdateActionResult::ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(version: &str) -> Manifest {
        Manifest {
            version: version.into(),
            file_name: expected_file_name(version),
            sha256: "a".repeat(64),
            size_bytes: 1024,
            required: false,
            release_notes: Some("Notes".into()),
            released_at: None,
            download_url: expected_download_url(version),
            fallback_url: Some("https://evil.example/passwards.exe".into()),
            signature: "c2ln".into(),
        }
    }

    /// Checks a manifest made by `scripts/prepare-updater.mjs portable` from a
    /// file signed with `tauri signer sign`. Run explicitly with
    /// PASSWARDS_TEST_RELEASE_DIR (holding release/ and test.key.pub).
    #[test]
    #[ignore = "Needs a locally signed release directory"]
    fn release_pipeline_manifest_verifies() {
        let dir = PathBuf::from(std::env::var("PASSWARDS_TEST_RELEASE_DIR").unwrap());
        let key = fs::read_to_string(dir.join("test.key.pub")).unwrap();
        let manifest: Manifest = serde_json::from_slice(&fs::read(dir.join("release/passwards-update.json")).unwrap()).unwrap();
        let signature = manifest.signature.clone();
        let checksum = manifest.sha256.clone();
        let version = manifest.version.clone();
        let file = dir.join("release").join(&manifest.file_name);
        assert!(validate_manifest(manifest).is_ok());
        assert_eq!(compute_sha256_sync(&file).unwrap(), checksum);
        verify_signature_with(Some(key.trim()), &file, &signature, &version).unwrap();
        assert!(verify_signature_with(Some(key.trim()), &file, &signature, "9.9.9").is_err());
    }

    /// Reads the live latest release. Run explicitly; needs network access.
    #[test]
    #[ignore = "Network: reads the public latest GitHub release"]
    fn live_update_check_reads_the_latest_release() {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(query_updates(false))
            .unwrap();
        println!("ok={} available={:?} latest={:?}", result.ok, result.update_available, result.latest.as_ref().map(|l| &l.version));
        assert!(result.ok);
    }

    #[test]
    fn versions_compare_as_stable_semver_only() {
        assert!(is_newer("1.0.10", "1.0.9"));
        assert!(is_newer("v2.0.0", "1.9.9"));
        assert!(!is_newer("1.0.3", "1.0.3"));
        assert!(!is_newer("1.0.2", "1.0.3"));
        assert!(!is_newer("1.1.0-beta", "1.0.0"));
        assert!(!is_newer("1.1", "1.0.0"));
        assert!(!is_newer("1.1.0.1", "1.0.0"));
    }

    #[test]
    fn manifests_must_point_at_this_repository_release_asset() {
        let ok = validate_manifest(manifest("99.0.0")).unwrap();
        assert_eq!(ok.update_available, Some(true));
        let latest = ok.latest.unwrap();
        assert_eq!(latest.download_url, "https://github.com/MiladClark/Paswords-mannager/releases/download/v99.0.0/PassWards-99.0.0-windows-x64.exe");
        assert!(latest.fallback_url.is_none(), "fallbacks must be on GitHub");
        assert!(!serde_json::to_string(&validate_manifest(manifest("99.0.0")).unwrap()).unwrap().contains("c2ln"));
        assert_eq!(validate_manifest(manifest("0.0.1")).unwrap().update_available, Some(false));
        let mut other = manifest("99.0.0");
        other.download_url = "https://github.com/someone/else/releases/download/v99.0.0/PassWards-99.0.0-windows-x64.exe".into();
        assert!(validate_manifest(other).is_err());
        let mut name = manifest("99.0.0");
        name.file_name = "PassWards.exe".into();
        assert!(validate_manifest(name).is_err());
        let mut checksum = manifest("99.0.0");
        checksum.sha256 = "zz".into();
        assert!(validate_manifest(checksum).is_err());
        let mut huge = manifest("99.0.0");
        huge.size_bytes = MAX_UPDATE + 1;
        assert!(validate_manifest(huge).is_err());
        assert!(validate_manifest(manifest("99.0.0-rc.1")).is_err());
    }

    #[test]
    fn downloads_and_redirects_stay_on_github() {
        assert!(is_allowed_download_url("https://github.com/MiladClark/Paswords-mannager/releases/download/v1.0.0/a.exe"));
        assert!(is_allowed_download_url("https://release-assets.githubusercontent.com/x"));
        assert!(!is_allowed_download_url("http://github.com/x"));
        assert!(!is_allowed_download_url("https://github.com.evil.example/x"));
        assert!(!is_allowed_download_url("https://user:pass@github.com/x"));
        assert!(!is_allowed_download_url("https://evilgithubusercontent.com/x"));
    }

    #[test]
    fn signatures_must_come_from_the_release_key_and_name_the_release() {
        use base64::Engine;
        let b64 = |text: String| base64::engine::general_purpose::STANDARD.encode(text);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("update.exe");
        fs::write(&file, b"fictional update payload").unwrap();
        // The same encoding Tauri uses: base64 of the minisign text files.
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let other = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let key = b64(pair.pk.to_box().unwrap().into_string());
        let sign = |kp: &minisign::KeyPair, comment: &str, data: &[u8]| {
            b64(minisign::sign(Some(&kp.pk), &kp.sk, std::io::Cursor::new(data), Some(comment), Some("signature")).unwrap().into_string())
        };
        let payload = fs::read(&file).unwrap();
        let good = sign(&pair, "timestamp:1\tfile:PassWards-1.2.3-windows-x64.exe", &payload);
        assert!(verify_signature_with(Some(&key), &file, &good, "1.2.3").is_ok());
        assert!(verify_signature_with(Some(&key), &file, &sign(&pair, "timestamp:1\tversion:1.2.3", &payload), "v1.2.3").is_ok());
        // An older release's genuine signature cannot be replayed as a newer version.
        assert!(verify_signature_with(Some(&key), &file, &good, "1.2.4").is_err());
        assert!(verify_signature_with(Some(&key), &file, &sign(&pair, "timestamp:1\tfile:PassWards.exe", &payload), "1.2.3").is_err());
        // Another key, or changed bytes, never verify.
        assert!(verify_signature_with(Some(&key), &file, &sign(&other, "timestamp:1\tfile:PassWards-1.2.3-windows-x64.exe", &payload), "1.2.3").is_err());
        fs::write(&file, b"fictional update payload, tampered").unwrap();
        assert!(verify_signature_with(Some(&key), &file, &good, "1.2.3").is_err());
        // Without a compiled-in key (development builds) nothing verifies.
        assert!(verify_signature_with(None, &file, &good, "1.2.3").is_err());
        assert!(verify_signature_with(Some(&key), &file, "not base64!", "1.2.3").is_err());
    }
}
