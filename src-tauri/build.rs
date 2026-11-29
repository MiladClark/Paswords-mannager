const MAIN: &[&str] = &["vault_status", "automatic_backup_info", "configure_automatic_backups", "cloud_info", "cloud_connect", "reset_local", "cloud_enable", "cloud_backup_now", "cloud_sync_prepare", "cloud_sync", "cloud_list", "cloud_restore", "desktop_check_updates", "desktop_fetch_update", "desktop_get_update_state", "desktop_start_update", "desktop_pause_update", "desktop_resume_update", "desktop_cancel_update", "desktop_install_update", "create_vault", "unlock_vault", "lock_vault", "touch_session", "list_entries", "get_entry", "save_entry", "delete_entry", "change_master", "generate_password", "copy_field", "open_website", "export_backup", "import_backup", "set_favorite", "authorize_entry", "hide_main_window", "quit_app", "assistant_settings", "assistant_configure", "assistant_demo"];
const ASSISTANT: &[&str] = &["assistant_offer", "assistant_decide", "assistant_hide", "assistant_fit"];

fn main() {
    println!("cargo:rerun-if-env-changed=PASSWARDS_UPDATE_PUBKEY");
    println!("cargo:rerun-if-env-changed=PASSWARDS_INSTALLER_BUILD");
    // Every app command needs an explicit permission: the main window and the
    // assistant widget each get only the commands they use.
    let commands: Vec<&'static str> = MAIN.iter().chain(ASSISTANT).copied().collect();
    tauri_build::try_build(
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(Box::leak(commands.into_boxed_slice()))),
    )
    .expect("failed to run tauri-build");
}
