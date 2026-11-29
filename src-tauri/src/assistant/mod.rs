//! Desktop assistant: a small always-on-top card that offers to save logins
//! entered in any browser, without a browser extension.
//!
//! Saving never needs the master password. While the vault is unlocked the
//! login is saved directly; while it is locked the decision is sealed to the
//! vault's inbox key and applied at the next unlock. Viewing, copying and
//! deleting still require an unlocked vault (and deletion the master password).
#[cfg(windows)]
pub mod capture;
pub mod inbox;
pub mod index;

use crate::VaultState;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, Emitter, Manager, State};
use zeroize::Zeroizing;

pub const LABEL: &str = "assistant";
const WIDTH: f64 = 344.0;
const OFFER_SECONDS: u64 = 120;

/// A login submitted on a web page.
pub struct Capture {
    pub origin: String,
    pub username: String,
    pub password: Zeroizing<String>,
    /// False when the typed password could not be reconstructed reliably.
    pub verified: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferView {
    pub id: String,
    pub host: String,
    pub username: String,
    /// "new", "update" or "add".
    pub kind: &'static str,
    pub item_title: Option<String>,
    pub locked: bool,
    pub needs_password: bool,
    pub demo: bool,
    pub expires_at: u64,
}

struct Offer {
    view: OfferView,
    origin: String,
    password: Zeroizing<String>,
    item: Option<String>,
    login: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    #[serde(default = "enabled_default")]
    enabled: bool,
    #[serde(default)]
    position: Option<(i32, i32)>,
}
fn enabled_default() -> bool {
    true
}
impl Default for Settings {
    fn default() -> Self {
        Self { enabled: true, position: None }
    }
}

pub struct Assistant {
    path: Option<PathBuf>,
    settings: Settings,
    settings_dirty: bool,
    offer: Option<Offer>,
    // Our own placement and resizing also produce move events.
    quiet_until: std::time::Instant,
}

#[derive(Clone)]
pub struct AssistantState(pub Arc<Mutex<Assistant>>);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    enabled: bool,
    available: bool,
}

impl Assistant {
    pub fn open(path: PathBuf) -> Self {
        let settings = std::fs::read(&path)
            .ok()
            .filter(|bytes| bytes.len() <= 4096)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { path: Some(path), settings, settings_dirty: false, offer: None, quiet_until: std::time::Instant::now() }
    }
    pub fn enabled(&self) -> bool {
        self.settings.enabled && cfg!(windows)
    }
    fn info(&self) -> Info {
        Info { enabled: self.enabled(), available: cfg!(windows) }
    }
    fn save_settings(&mut self) {
        if let Some(path) = &self.path
            && let Ok(bytes) = serde_json::to_vec(&self.settings)
            && std::fs::write(path, bytes).is_ok()
        {
            self.settings_dirty = false;
        }
    }
    fn quiet(&mut self) {
        self.quiet_until = std::time::Instant::now() + std::time::Duration::from_millis(400);
    }
    pub fn moved(&mut self, x: i32, y: i32) {
        if std::time::Instant::now() >= self.quiet_until && self.settings.position != Some((x, y)) {
            self.settings.position = Some((x, y));
            self.settings_dirty = true;
        }
    }
    /// Periodic work: persist the widget position, drop an expired offer.
    /// Returns true when the widget should hide.
    pub fn tick(&mut self) -> bool {
        if self.settings_dirty {
            self.save_settings();
        }
        let expired = self.offer.as_ref().is_some_and(|o| o.view.expires_at <= crate::vault::now());
        if expired {
            self.offer = None;
        }
        expired
    }
    /// Forget any pending offer (and its password), e.g. on a Windows lock.
    pub fn clear(&mut self) -> bool {
        self.offer.take().is_some()
    }
    pub fn reset(&mut self) {
        self.offer = None;
        self.settings = Settings::default();
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn host_of(origin: &str) -> String {
    index::site_host(origin).unwrap_or_else(|| origin.to_owned())
}

/// Called by the capture worker when a login was submitted.
pub fn offer(app: &AppHandle, capture: Capture) {
    let Some(assistant) = app.try_state::<AssistantState>() else { return };
    let Some(vault) = app.try_state::<VaultState>() else { return };
    if !assistant.0.lock().is_ok_and(|a| a.enabled()) || capture.password.is_empty() {
        return;
    }
    let (lookup, locked) = {
        let Ok(mut vault) = vault.0.lock() else { return };
        let lookup = vault.assistant_lookup(&capture.origin, &capture.username, &capture.password);
        let locked = !vault.status().is_ok_and(|s| s.unlocked);
        (lookup, locked)
    };
    if lookup.kind == "unchanged" {
        return;
    }
    let offer = Offer {
        view: OfferView {
            id: uuid::Uuid::new_v4().to_string(),
            host: host_of(&capture.origin),
            username: capture.username.clone(),
            kind: lookup.kind,
            item_title: lookup.title.clone(),
            locked,
            needs_password: !capture.verified,
            demo: false,
            expires_at: crate::vault::now() + OFFER_SECONDS,
        },
        origin: capture.origin,
        password: capture.password,
        item: lookup.item,
        login: lookup.login,
    };
    if let Ok(mut assistant) = assistant.0.lock() {
        assistant.offer = Some(offer);
    }
    show(app);
}

/// Show the widget without taking focus away from the browser.
pub fn show(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(window) = handle.get_webview_window(LABEL) else { return };
        let position = handle.state::<AssistantState>().0.lock().ok().and_then(|mut a| {
            a.quiet();
            a.settings.position
        });
        // Start from the default card size; the card then fits itself.
        let _ = window.set_size(tauri::LogicalSize { width: WIDTH, height: 160.0 });
        place(&window, position);
        #[cfg(windows)]
        if let Ok(hwnd) = window.hwnd() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                HWND_TOPMOST, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos, ShowWindow,
            };
            // SAFETY: a live window handle owned by this process.
            unsafe {
                ShowWindow(hwnd.0 as _, SW_SHOWNOACTIVATE);
                SetWindowPos(hwnd.0 as _, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        #[cfg(not(windows))]
        let _ = window.show();
        let _ = handle.emit_to(LABEL, "assistant-offer", ());
    });
}

pub fn hide(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(LABEL) {
        // show() bypasses the window library to avoid taking focus, so its
        // own state may still say "hidden" and ignore hide(): hide natively.
        #[cfg(windows)]
        if let Ok(hwnd) = window.hwnd() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
            // SAFETY: a live window handle owned by this process.
            unsafe { ShowWindow(hwnd.0 as _, SW_HIDE) };
            return;
        }
        let _ = window.hide();
    }
}

#[cfg(windows)]
fn work_area() -> (i32, i32, i32, i32) {
    use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::{SPI_GETWORKAREA, SystemParametersInfoW}};
    let mut rect = RECT { left: 0, top: 0, right: 1280, bottom: 720 };
    // SAFETY: rect is a valid out pointer for SPI_GETWORKAREA.
    unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rect as *mut RECT).cast(), 0) };
    (rect.left, rect.top, rect.right, rect.bottom)
}
#[cfg(not(windows))]
fn work_area() -> (i32, i32, i32, i32) {
    (0, 0, 1280, 720)
}

#[cfg(windows)]
fn visible_point(x: i32, y: i32) -> bool {
    use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint}};
    // SAFETY: pure query.
    !unsafe { MonitorFromPoint(POINT { x: x + 24, y: y + 24 }, MONITOR_DEFAULTTONULL) }.is_null()
}
#[cfg(not(windows))]
fn visible_point(_: i32, _: i32) -> bool {
    true
}

/// Place the widget at its saved position, or above the taskbar at the right.
fn place(window: &tauri::WebviewWindow, position: Option<(i32, i32)>) {
    let size = window.outer_size().unwrap_or(tauri::PhysicalSize { width: 344, height: 160 });
    let (x, y) = match position.filter(|(x, y)| visible_point(*x, *y)) {
        Some(point) => point,
        None => {
            let (_, _, right, bottom) = work_area();
            let margin = (16.0 * window.scale_factor().unwrap_or(1.0)) as i32;
            (right - size.width as i32 - margin, bottom - size.height as i32 - margin)
        }
    };
    let _ = window.set_position(tauri::PhysicalPosition { x, y });
}

pub fn create_window(app: &tauri::App) -> tauri::Result<()> {
    let window = tauri::WebviewWindowBuilder::new(app, LABEL, tauri::WebviewUrl::App("assistant.html".into()))
        .title("PassWards assistant")
        .inner_size(WIDTH, 160.0)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .build()?;
    // Some window options can make the hidden window visible on creation:
    // an empty transparent window must never sit on screen catching clicks.
    let _ = window.hide();
    let handle = app.handle().clone();
    window.on_window_event(move |event| match event {
        tauri::WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            hide(&handle);
        }
        tauri::WindowEvent::Moved(position) => {
            if let Some(window) = handle.get_webview_window(LABEL)
                && window.is_visible().unwrap_or(false)
                && let Ok(mut assistant) = handle.state::<AssistantState>().0.lock()
            {
                assistant.moved(position.x, position.y);
            }
        }
        _ => {}
    });
    Ok(())
}

#[cfg(windows)]
pub fn start_capture(app: &AppHandle, enabled: bool) {
    let handle = app.clone();
    capture::start(Arc::new(move |captured| offer(&handle, captured)));
    capture::set_enabled(enabled);
}

fn set_enabled(app: &AppHandle, enabled: bool) -> crate::vault::Result<Info> {
    let state = app.state::<AssistantState>();
    let mut assistant = state.0.lock().map_err(|_| "storageError")?;
    assistant.settings.enabled = enabled;
    assistant.save_settings();
    if !enabled {
        assistant.offer = None;
    }
    #[cfg(windows)]
    capture::set_enabled(assistant.enabled());
    let info = assistant.info();
    drop(assistant);
    if !enabled {
        hide(app);
    }
    if let Some(tray) = app.try_state::<crate::TrayToggle>() {
        let _ = tray.0.set_checked(enabled);
    }
    Ok(info)
}

pub fn toggle(app: &AppHandle) {
    let enabled = app.state::<AssistantState>().0.lock().is_ok_and(|a| a.settings.enabled);
    let _ = set_enabled(app, !enabled);
    let _ = app.emit("assistant-settings-changed", ());
}

// ----- Commands for the main window -------------------------------------------

#[tauri::command]
pub fn assistant_settings(state: State<'_, AssistantState>) -> crate::vault::Result<Info> {
    Ok(state.0.lock().map_err(|_| "storageError")?.info())
}

#[tauri::command]
pub fn assistant_configure(app: AppHandle, enabled: bool) -> crate::vault::Result<Info> {
    set_enabled(&app, enabled)
}

/// Show a sample card so the person can see and place the widget.
#[tauri::command]
pub fn assistant_demo(app: AppHandle, state: State<'_, AssistantState>) -> crate::vault::Result<()> {
    {
        let mut assistant = state.0.lock().map_err(|_| "storageError")?;
        if !assistant.enabled() {
            return Err("assistantDisabled".into());
        }
        assistant.offer = Some(Offer {
            view: OfferView {
                id: uuid::Uuid::new_v4().to_string(),
                host: "example.com".into(),
                username: "you@example.com".into(),
                kind: "new",
                item_title: None,
                locked: false,
                needs_password: false,
                demo: true,
                expires_at: crate::vault::now() + OFFER_SECONDS,
            },
            origin: "https://example.com".into(),
            password: Zeroizing::new(String::new()),
            item: None,
            login: None,
        });
    }
    show(&app);
    Ok(())
}

// ----- Commands for the assistant window --------------------------------------

#[tauri::command]
pub fn assistant_offer(state: State<'_, AssistantState>) -> crate::vault::Result<Option<OfferView>> {
    let mut assistant = state.0.lock().map_err(|_| "storageError")?;
    assistant.tick();
    Ok(assistant.offer.as_ref().map(|o| o.view.clone()))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    outcome: &'static str,
    title: String,
}

#[tauri::command]
pub async fn assistant_decide(
    app: AppHandle,
    id: String,
    action: String,
    password: Option<String>,
    title: Option<String>,
) -> crate::vault::Result<Decision> {
    let password = password.map(Zeroizing::new);
    tauri::async_runtime::spawn_blocking(move || decide(&app, &id, &action, password, title))
        .await
        .map_err(|_| "storageError")?
}

fn decide(app: &AppHandle, id: &str, action: &str, password: Option<Zeroizing<String>>, title: Option<String>) -> crate::vault::Result<Decision> {
    let state = app.state::<AssistantState>();
    let offer = {
        let mut assistant = state.0.lock().map_err(|_| "storageError")?;
        assistant.tick();
        match assistant.offer.take() {
            Some(offer) if offer.view.id == id => offer,
            other => {
                assistant.offer = other;
                return Err("assistantExpired".into());
            }
        }
    };
    if action == "dismiss" {
        return Ok(Decision { outcome: "dismissed", title: String::new() });
    }
    let display = offer.view.item_title.clone().unwrap_or_else(|| offer.view.host.clone());
    if offer.view.demo {
        return Ok(Decision { outcome: if action == "new" { "saved" } else { "added" }, title: display });
    }
    let secret = if offer.view.needs_password {
        match password.filter(|p| !p.is_empty() && p.len() <= 4096) {
            Some(value) => value,
            None => {
                if let Ok(mut assistant) = state.0.lock() {
                    assistant.offer = Some(offer);
                }
                return Err("assistantPasswordRequired".into());
            }
        }
    } else {
        offer.password.clone()
    };
    let item = offer.item.clone().unwrap_or_default();
    let (op_action, item) = match (action, offer.view.kind) {
        ("replace", "update") => ("update", item),
        ("replace", "add") => ("replace", item),
        ("add", "update" | "add") => ("add", item),
        ("replace" | "add" | "new", _) => ("new", String::new()),
        _ => return Err("invalidEntry".into()),
    };
    let op = inbox::InboxOp {
        action: op_action.into(),
        item,
        login: offer.login.clone().unwrap_or_default(),
        url: offer.origin.clone(),
        username: offer.view.username.clone(),
        password: secret.to_string(),
        title: title.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty() && t.len() <= 512).unwrap_or_default(),
        captured_at: crate::vault::now(),
    };
    let result = {
        let vault = app.state::<VaultState>();
        let mut vault = vault.0.lock().map_err(|_| "storageError")?;
        let unlocked = vault.status().is_ok_and(|s| s.unlocked);
        if unlocked {
            vault.apply_capture(&op).map(|(_, outcome)| (outcome, true))
        } else {
            vault.queue_capture(&op).map(|_| ("queued", false))
        }
    };
    match result {
        Ok((outcome, changed)) => {
            if changed {
                let _ = app.emit_to("main", "vault-changed", ());
            }
            let title = if op_action == "new" && op.title.is_empty() { crate::vault::site_title(&offer.origin) } else if op_action == "new" { op.title.clone() } else { display };
            Ok(Decision { outcome, title })
        }
        Err(cause) => {
            if let Ok(mut assistant) = state.0.lock() {
                assistant.offer = Some(offer);
            }
            Err(cause)
        }
    }
}

#[tauri::command]
pub fn assistant_hide(app: AppHandle) {
    hide(&app);
}

/// Resize to the card's height, keeping the bottom edge when the widget sits
/// at its default place above the taskbar.
#[tauri::command]
pub fn assistant_fit(app: AppHandle, state: State<'_, AssistantState>, height: f64) -> crate::vault::Result<()> {
    let window = app.get_webview_window(LABEL).ok_or("storageError")?;
    if !window.is_visible().unwrap_or(false) {
        return Ok(());
    }
    let height = height.clamp(80.0, 420.0);
    state.0.lock().map_err(|_| "storageError")?.quiet();
    let scale = window.scale_factor().unwrap_or(1.0);
    let before = window.outer_size().map_err(|_| "storageError")?;
    let position = window.outer_position().map_err(|_| "storageError")?;
    window
        .set_size(tauri::LogicalSize { width: WIDTH, height })
        .map_err(|_| "storageError")?;
    let custom = {
        let mut assistant = state.0.lock().map_err(|_| "storageError")?;
        assistant.quiet();
        assistant.settings.position.is_some()
    };
    if !custom {
        let after = (height * scale) as i32;
        let _ = window.set_position(tauri::PhysicalPosition { x: position.x, y: position.y + before.height as i32 - after });
    }
    Ok(())
}
