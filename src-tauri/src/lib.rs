mod assistant;
mod device_protection;
mod memory;
mod reset;
mod host_security;
mod backups;
mod cloud;
mod updates;
mod vault;
mod legacy;
pub use updates::wait_for_previous_instance;

use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Manager, State};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use vault::{Entry, EntryView, ListQuery, Page, Status, Vault};
use zeroize::Zeroizing;

#[derive(Clone)]
struct VaultState(Arc<Mutex<Vault>>);
/// The tray menu's assistant switch, kept in sync with Settings.
pub(crate) struct TrayToggle(pub tauri::menu::CheckMenuItem<tauri::Wry>);
struct ClipboardLease {
    expires: u64,
    text: Zeroizing<String>,
}
#[derive(Default)]
struct ClipboardState {
    lease: Mutex<Option<ClipboardLease>>,
}

fn write_clipboard(_app: &tauri::AppHandle, text: &str) -> vault::Result<()> {
    #[cfg(windows)]
    {
        use arboard::SetExtWindows;
        arboard::Clipboard::new()
            .map_err(|_| "clipboardError")?
            .set()
            .exclude_from_monitoring()
            .text(text)
            .map_err(|_| "clipboardError".into())
    }
    #[cfg(not(windows))]
    {
        _app.clipboard()
            .write_text(text.to_owned())
            .map_err(|_| "clipboardError".into())
    }
}

fn clear_clipboard(app: &tauri::AppHandle, expired_only: bool) {
    let state = app.state::<ClipboardState>();
    if let Ok(mut lease) = state.lease.lock() {
        let Some(owned) = lease.as_mut() else {
            return;
        };
        if !expired_only {
            owned.expires = 0;
        }
        if vault::now() < owned.expires {
            return;
        }
        // If another process temporarily owns the clipboard, retry on the next tick.
        let Ok(text) = app.clipboard().read_text() else {
            return;
        };
        let text = Zeroizing::new(text);
        if *text != *owned.text || write_clipboard(app, "").is_ok() {
            *lease = None;
        }
    }
}
async fn access<T: Send + 'static>(
    state: State<'_, VaultState>,
    f: impl FnOnce(&mut Vault) -> vault::Result<T> + Send + 'static,
) -> vault::Result<T> {
    access_shared(state.0.clone(), f).await
}
async fn access_shared<T: Send + 'static>(
    shared: Arc<Mutex<Vault>>,
    f: impl FnOnce(&mut Vault) -> vault::Result<T> + Send + 'static,
) -> vault::Result<T> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut vault = shared.lock().map_err(|_| "storageError")?;
        f(&mut vault)
    })
    .await
    .map_err(|_| "storageError".to_string())?
}
#[tauri::command]
async fn vault_status(state: State<'_, VaultState>) -> vault::Result<Status> {
    access(state, |v| v.status()).await
}
#[tauri::command]
async fn automatic_backup_info(state: State<'_, VaultState>) -> vault::Result<backups::Info> {
    access(state, |v| { v.touch()?; Ok(v.automatic_backup_info()) }).await
}
#[tauri::command]
async fn configure_automatic_backups(state: State<'_, VaultState>, enabled: bool) -> vault::Result<backups::Info> {
    access(state, move |v| v.configure_automatic_backups(enabled)).await
}
#[tauri::command]
async fn create_vault(state: State<'_, VaultState>, password: String) -> vault::Result<()> {
    let password = Zeroizing::new(password);
    access(state, move |v| v.create(&password)).await
}
/// Returns how many logins saved by the desktop assistant while the vault was
/// locked have now been applied.
#[tauri::command]
async fn unlock_vault(state: State<'_, VaultState>, password: String) -> vault::Result<usize> {
    let password = Zeroizing::new(password);
    access(state, move |v| {
        v.unlock(&password)?;
        Ok(v.take_inbox_applied())
    })
    .await
}
fn lock_everything(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<VaultState>()
        && let Ok(mut vault) = state.0.lock()
    {
        vault.lock();
    }
    clear_clipboard(app, false);
    let _ = app.emit("vault-locked", ());
}
fn show_main(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}
/// Close button: lock and keep running in the tray for the desktop assistant.
#[tauri::command]
async fn hide_main_window(app: tauri::AppHandle) -> vault::Result<()> {
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || lock_everything(&handle))
        .await
        .map_err(|_| "storageError")?;
    if let Some(window) = app.get_webview_window("main") {
        window.hide().map_err(|_| "storageError")?;
    }
    Ok(())
}
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    lock_everything(&app);
    app.exit(0);
}
fn build_tray(app: &tauri::App, assistant_enabled: bool) -> tauri::Result<()> {
    use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    let open = MenuItem::with_id(app, "open", "Open PassWards", true, None::<&str>)?;
    let toggle = CheckMenuItem::with_id(app, "assistant", "Desktop assistant", cfg!(windows), assistant_enabled, None::<&str>)?;
    let lock = MenuItem::with_id(app, "lock", "Lock", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit PassWards", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &toggle, &lock, &separator, &quit])?;
    app.manage(TrayToggle(toggle));
    let mut tray = TrayIconBuilder::with_id("passwards")
        .tooltip("PassWards")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "assistant" => assistant::toggle(app),
            "lock" => lock_everything(app),
            "quit" => {
                lock_everything(app);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}
#[tauri::command]
async fn lock_vault(app: tauri::AppHandle, state: State<'_, VaultState>) -> vault::Result<()> {
    access(state, |v| {
        v.lock();
        Ok(())
    })
    .await?;
    clear_clipboard(&app, false);
    app.emit("vault-locked", ())
        .map_err(|_| "storageError".to_string())?;
    Ok(())
}
#[tauri::command]
async fn touch_session(state: State<'_, VaultState>) -> vault::Result<()> {
    access(state, |v| v.touch()).await
}
#[tauri::command]
async fn list_entries(state: State<'_, VaultState>, query: ListQuery) -> vault::Result<Page> {
    access(state, move |v| v.list(query)).await
}
#[tauri::command]
async fn get_entry(state: State<'_, VaultState>, id: String) -> vault::Result<EntryView> {
    access(state, move |v| v.view_entry(&id)).await
}
#[tauri::command]
async fn save_entry(state: State<'_, VaultState>, entry: Entry) -> vault::Result<EntryView> {
    access(state, move |v| v.save_from_ui(entry)).await
}
#[tauri::command]
async fn set_favorite(
    state: State<'_, VaultState>,
    id: String,
    favorite: bool,
) -> vault::Result<EntryView> {
    access(state, move |v| v.set_favorite(&id, favorite)).await
}
#[tauri::command]
async fn authorize_entry(
    state: State<'_, VaultState>,
    id: String,
    secret: String,
) -> vault::Result<EntryView> {
    let secret = Zeroizing::new(secret);
    access(state, move |v| v.authorize_entry(&id, &secret)).await
}
#[tauri::command]
async fn delete_entry(
    state: State<'_, VaultState>,
    id: String,
    master: Option<String>,
    skip_confirmation: bool,
) -> vault::Result<bool> {
    let master = master.map(Zeroizing::new);
    access(state, move |v| {
        v.delete_forever(&id, master.as_ref().map(|value| value.as_str()), skip_confirmation)
    }).await
}
#[tauri::command]
async fn change_master(
    state: State<'_, VaultState>,
    current: String,
    password: String,
) -> vault::Result<()> {
    let current = Zeroizing::new(current);
    let password = Zeroizing::new(password);
    access(state, move |v| v.change_password(&current, &password)).await
}
#[tauri::command]
async fn generate_password(
    state: State<'_, VaultState>,
    length: usize,
    symbols: bool,
) -> vault::Result<String> {
    access(state, move |v| {
        v.touch()?;
        vault::generate_password(length, symbols)
    })
    .await
}
#[tauri::command]
async fn copy_field(
    app: tauri::AppHandle,
    state: State<'_, VaultState>,
    id: String,
    field: String,
) -> vault::Result<()> {
    let shared = state.0.clone();
    let protected_id = id.clone();
    let sensitive = !(matches!(field.as_str(), "username" | "url") || (field.starts_with("login:") && field.ends_with(":username")));
    let text = access(state, move |v| {
        let entry = if sensitive {
            v.sensitive_entry(&id)?
        } else {
            v.get(&id)?
        };
        let text = match field.as_str() {
            "username" => entry.username.clone(),
            "password" => entry.password.clone(),
            "url" => entry.url.clone(),
            _ => {
                let parts: Vec<&str> = field.split(':').collect();
                let number = |value: &str| value.parse::<usize>().map_err(|_| "invalidEntry".to_string());
                match parts.as_slice() {
                    ["extra", index] => entry.fields.get(number(index)?).ok_or("invalidEntry")?.value.clone(),
                    ["history", index] => entry.history.get(number(index)?).ok_or("invalidEntry")?.clone(),
                    ["login", index, which] => {
                        let login = entry.logins.get(number(index)?).ok_or("invalidEntry")?;
                        match *which {
                            "username" => login.username.clone(),
                            "password" => login.password.clone(),
                            _ => return Err("invalidEntry".into()),
                        }
                    }
                    ["loginHistory", index, version] => entry
                        .logins
                        .get(number(index)?)
                        .and_then(|l| l.history.get(number(version).ok()?))
                        .ok_or("invalidEntry")?
                        .clone(),
                    _ => return Err("invalidEntry".into()),
                }
            }
        };
        Ok(Zeroizing::new(text))
    })
    .await?;
    // Serialize the final authorization check and write with vault locking.
    let mut vault = shared.lock().map_err(|_| "storageError")?;
    vault.touch()?;
    if sensitive {
        vault.require_item_access(&protected_id)?;
    }
    let clipboard = app.state::<ClipboardState>();
    let mut lease = clipboard.lease.lock().map_err(|_| "clipboardError")?;
    write_clipboard(&app, &text)?;
    *lease = Some(ClipboardLease {
        expires: vault::now() + 30,
        text,
    });
    drop(lease);
    drop(vault);
    Ok(())
}
#[tauri::command]
async fn open_website(
    app: tauri::AppHandle,
    state: State<'_, VaultState>,
    id: String,
) -> vault::Result<()> {
    let url = access(state, move |v| Ok(v.get(&id)?.url.clone())).await?;
    let parsed = url::Url::parse(&url).map_err(|_| "invalidUrl")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err("invalidUrl".into());
    }
    app.opener()
        .open_url(parsed.as_str(), None::<&str>)
        .map_err(|_| "openError".into())
}
#[tauri::command]
async fn export_backup(
    app: tauri::AppHandle,
    state: State<'_, VaultState>,
    language: String,
) -> vault::Result<bool> {
    let shared = state.0.clone();
    access(state, |v| v.touch()).await?;
    let file = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(if language == "fa" {
                "ذخیرهٔ بکاپ رمز‌شدهٔ پس‌وارد"
            } else {
                "Save encrypted PassWards backup"
            })
            .add_filter("PassWards encrypted vault", &["passward", "nook"])
            .set_file_name("PassWards-backup.passward")
            .blocking_save_file()
    })
    .await
    .map_err(|_| "storageError")?;
    let Some(file) = file else {
        return Ok(false);
    };
    let path = file.into_path().map_err(|_| "storageError")?;
    access_shared(shared, move |v| {
        v.backup(&path)?;
        Ok(true)
    })
    .await
}
#[tauri::command]
async fn import_backup(
    app: tauri::AppHandle,
    state: State<'_, VaultState>,
    password: String,
    language: String,
) -> vault::Result<Option<usize>> {
    let shared = state.0.clone();
    let password = Zeroizing::new(password);
    access(state, |v| v.touch()).await?;
    let file = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title(if language == "fa" {
                "وارد کردن بکاپ رمز‌شدهٔ پس‌وارد"
            } else {
                "Import encrypted PassWards backup"
            })
            .add_filter("PassWards encrypted vault", &["passward", "nook"])
            .blocking_pick_file()
    })
    .await
    .map_err(|_| "storageError")?;
    let Some(file) = file else {
        return Ok(None);
    };
    let path = file.into_path().map_err(|_| "storageError")?;
    access_shared(shared, move |v| v.import_backup(&path, &password).map(Some)).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show_main(app)))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .manage(ClipboardState::default())
        .setup(|app| {
            let path = app.path().app_data_dir()?.join("vault.sqlite3");
            let vault = Vault::open(path).map_err(std::io::Error::other)?;
            let state = VaultState(Arc::new(Mutex::new(vault)));
            app.manage(state.clone());
            let cloud = cloud::Cloud::open(app.path().app_data_dir()?.join("cloud-backup.device"));
            app.manage(cloud.clone());
            cloud.start_worker(state.clone(), app.handle().clone());
            // The browser extension is gone: remove its leftover registration
            // so an old installed copy can no longer start PassWards.
            legacy::remove_browser_bridge(&app.path().app_data_dir()?);
            updates::cleanup_previous_binary(app.handle());
            let helper = assistant::AssistantState(Arc::new(Mutex::new(assistant::Assistant::open(
                app.path().app_data_dir()?.join("assistant-settings.json"),
            ))));
            app.manage(helper.clone());
            let helper_enabled = helper.0.lock().is_ok_and(|a| a.enabled());
            assistant::create_window(app)?;
            build_tray(app, helper_enabled)?;
            #[cfg(windows)]
            assistant::start_capture(app.handle(), helper_enabled);
            #[cfg(windows)]
            {
                let handle = app.handle().clone();
                let shared = state.0.clone();
                let window = app.get_webview_window("main").ok_or_else(|| std::io::Error::other("main window unavailable"))?;
                let helper = helper.clone();
                host_security::install(&window, Arc::new(move || {
                    if let Ok(mut vault) = shared.lock() { vault.lock(); }
                    // A pending offer holds a typed password: drop it too.
                    if helper.0.lock().is_ok_and(|mut a| a.clear()) { assistant::hide(&handle); }
                    clear_clipboard(&handle, false);
                    let _ = handle.emit("vault-locked", ());
                })).map_err(std::io::Error::other)?;
            }
            let handle = app.handle().clone();
            let helper = app.state::<assistant::AssistantState>().inner().clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let minimized = handle
                        .get_webview_window("main")
                        .and_then(|w| w.is_minimized().ok())
                        .unwrap_or(false);
                    let expired = state
                        .0
                        .lock()
                        .map(|mut v| {
                            let locked = if minimized { v.lock() } else { v.expire() };
                            // Backups never touch the idle clock or keep a vault open.
                            let _ = v.automatic_backup_tick(false);
                            v.assistant_flush();
                            locked
                        })
                        .unwrap_or(false);
                    if expired {
                        clear_clipboard(&handle, false);
                        let _ = handle.emit("vault-locked", ());
                    }
                    if helper.0.lock().is_ok_and(|mut a| a.tick()) { assistant::hide(&handle); }
                    clear_clipboard(&handle, true);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            vault_status,
            automatic_backup_info,
            configure_automatic_backups,
            cloud::cloud_info,
            cloud::cloud_connect,
            cloud::reset_local,
            cloud::cloud_enable,
            cloud::cloud_backup_now,
            cloud::cloud_sync_prepare,
            cloud::cloud_sync,
            cloud::cloud_list,
            cloud::cloud_restore,
            updates::desktop_check_updates,
            updates::desktop_fetch_update,
            updates::desktop_get_update_state,
            updates::desktop_start_update,
            updates::desktop_pause_update,
            updates::desktop_resume_update,
            updates::desktop_cancel_update,
            updates::desktop_install_update,
            create_vault,
            unlock_vault,
            lock_vault,
            touch_session,
            list_entries,
            get_entry,
            save_entry,
            delete_entry,
            change_master,
            generate_password,
            copy_field,
            open_website,
            export_backup,
            import_backup,
            set_favorite,
            authorize_entry,
            hide_main_window,
            quit_app,
            assistant::assistant_settings,
            assistant::assistant_configure,
            assistant::assistant_demo,
            assistant::assistant_offer,
            assistant::assistant_decide,
            assistant::assistant_hide,
            assistant::assistant_fit
        ])
        .build(tauri::generate_context!())
        .expect("Could not start PassWards");
    app.run(|handle, event| {
        if matches!(
            event,
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
        ) {
            if let Some(state) = handle.try_state::<VaultState>()
                && let Ok(mut v) = state.0.lock()
            {
                v.lock();
            }
            clear_clipboard(handle, false);
        }
    });
}
