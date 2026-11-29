//! Cleanup after the removed browser extension.
//!
//! Older versions registered PassWards as a Native Messaging host for Chrome,
//! Edge and Brave and extracted an unpacked extension into the app data
//! folder. The desktop assistant replaces all of that, so the registration
//! and its files are removed on start. Nothing here touches the vault.
use std::path::Path;

const HOST: &str = "com.passward.bridge";

pub fn remove_browser_bridge(app_data: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteTreeW};
        for browser in ["Google\\Chrome", "Microsoft\\Edge", "BraveSoftware\\Brave-Browser"] {
            let key: Vec<u16> = format!("Software\\{browser}\\NativeMessagingHosts\\{HOST}")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            // SAFETY: a NUL-terminated key path under the current user's hive.
            // A missing key simply returns an error, which is ignored.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
        }
    }
    let browser = app_data.join("browser");
    if browser.is_dir()
        && std::fs::symlink_metadata(&browser).is_ok_and(|m| !m.file_type().is_symlink())
    {
        let _ = std::fs::remove_dir_all(&browser);
    }
    let _ = std::fs::remove_file(app_data.join("browsers.device"));
}

#[cfg(test)]
mod tests {
    #[test]
    fn removes_leftover_extension_files_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("browser").join("extension")).unwrap();
        std::fs::write(dir.path().join("browser").join("com.passward.bridge.json"), b"{}").unwrap();
        std::fs::write(dir.path().join("browsers.device"), b"x").unwrap();
        std::fs::write(dir.path().join("vault.sqlite3"), b"keep").unwrap();
        super::remove_browser_bridge(dir.path());
        assert!(!dir.path().join("browser").exists());
        assert!(!dir.path().join("browsers.device").exists());
        assert!(dir.path().join("vault.sqlite3").exists());
    }
}
