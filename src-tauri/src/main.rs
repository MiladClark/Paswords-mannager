// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // The browser extension was removed. If an old copy is still installed and
    // its browser launches PassWards as a native host, exit quietly instead of
    // opening the app.
    if std::env::args().nth(1).is_some_and(|s| s.starts_with("chrome-extension://")) {
        return;
    }
    // After an in-place update, wait for the previous copy to close first.
    tauri_smoke_test_lib::wait_for_previous_instance();
    tauri_smoke_test_lib::run()
}
