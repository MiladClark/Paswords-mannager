<h1 align="center"><img src="assets/branding/readme.svg" width="100%" alt="PassWards"></h1>

<p align="center">
  <strong>English</strong> · <a href="README.fa.md" lang="fa" dir="rtl">راهنمای فارسی</a>
</p>

<p align="center">
  <strong>A local password manager for Windows.</strong><br>
  Save logins from your browser, keep several accounts together and review changes before syncing.
</p>

<p align="center">
  <a href="https://devtune.app/download/passwards"><strong>Download for Windows x64</strong></a> ·
  <a href="https://github.com/MiladClark/Paswords-mannager/releases/latest">Release files &amp; checksums</a> ·
  <a href="https://devtune.app/docs/passwards">User guide</a> ·
  <a href="SECURITY.md">Security model</a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/screenshots/vault-light.png">
    <img src="assets/screenshots/vault-dark.png" width="88%" alt="PassWards showing fictional personal and work logins with masked passwords">
  </picture>
  <br><sub>Desktop vault with fictional accounts. The app currently uses English.</sub>
</p>

[Get started](#get-started) · [Desktop assistant](#desktop-assistant) · [Sync](#sync-with-devtune) · [Backups](#backups-and-recovery) · [Security](#security-and-storage) · [Development](#development)

> [!IMPORTANT]
> PassWards has not had an independent security audit. Start with test credentials. **There is no master password reset.** A DevTune account alone cannot unlock your vault or its backups.

## Get started

You'll need **Windows 10 or 11 x64** and the **Microsoft Edge WebView2 Runtime**. The vault works offline without an account. DevTune sign-in is optional for cloud backups and sync.

Choose a download from [GitHub Releases](https://github.com/MiladClark/Paswords-mannager/releases/latest).

- **Installer** (`*-setup.exe`) installs for your Windows user.
- **Portable** (`*-windows-x64.exe` or `.zip`) runs directly. If you chose the ZIP, extract it and open `PassWards.exe`.

Both builds use the same vault in your Windows profile. **Copying the portable EXE does not move your passwords.** To switch PCs, use an [encrypted backup](#backups-and-recovery).

1. Select **Create a local vault**. Set and confirm a unique master passphrase of at least 12 characters.
2. Choose **New item** and enter a name, username and test password. In **Website**, enter the full login address, such as `https://accounts.example.com`.
3. Choose **Save item**. Try searching by name, username, website or tag. Star frequent logins, organize them into folders or add hidden custom fields. Use **Add another login** for a second account on the same site. Each login has separate copy controls and keeps up to five previous passwords.
4. Open **Settings → Sync & backups → Save encrypted backup**. Choose a new filename and keep a copy off this PC.

From [v1.1.0](docs/releases/v1.1.0.md), both builds update in place. PassWards checks GitHub Releases on startup and every 30 minutes. For a manual check, open **Settings → App → Check now**. For an optional update, choose **Download**, then **Install & restart** after the app verifies the checksum and release signature. Required updates run automatically after prompting about unsaved edits.

### Everyday shortcuts

| Shortcut | Action |
| --- | --- |
| `Ctrl + N` | Add an item |
| `Ctrl + K` | Search the vault |
| `Ctrl + S` | Save edits |
| `Ctrl + Shift + L` | Lock the vault |

> [!WARNING]
> **Lock** when you step away. Confirming **Settings → Security → Sign out → Erase data and sign out** removes the local vault, automatic local backups, settings and local assistant data. Cloud backups and files exported outside the app data folder remain available.

## Desktop assistant

The assistant is on by default. It offers to save logins from Chrome, Edge, Brave, Firefox, Opera and Vivaldi. If you upgraded from an older version, you can remove the old unpacked extension from your browser.

**What the assistant reads.** While a web password field has focus in a supported browser, PassWards reads the keystrokes in that field to reconstruct the password. If it can't determine the password reliably, the card asks you to enter it. Disable **Settings → Browsers → Offer to save logins** or use the tray menu to turn this off.

<p align="center">
  <img src="assets/screenshots/assistant.png" width="364" alt="PassWards offering to add a second fictional login while the vault is locked">
</p>

- **Save** creates the first item for a site. For a known site, choose **Replace** to update a password, **Add** to keep another login in the same item, or **New item** to keep it separate.
- Saving does not require the master password. While locked, PassWards encrypts approved logins and queues them until you unlock. You must unlock to view or copy them.
- **Show sample** in **Settings → Browsers** lets you position the card. Closing the main window locks the vault and leaves the assistant running in the system tray. Select **Quit** in the tray to exit fully.

## Sync with DevTune

Select **Connect** in the toolbar, sign in to DevTune, then choose **Sync**. If a cloud backup exists, review the prompt before choosing **Merge and sync**. A backup from a different vault may require its original master password. Your local master password stays the same.

<p align="center">
  <img src="assets/screenshots/sync-review.png" width="88%" alt="Sync review comparing the local email login with a different cloud version">
</p>

| If a login differs | What happens |
| --- | --- |
| **Replace** | Use the cloud version and keep the old password in history. |
| **Add login** | Add the cloud login to the existing item. |
| **Keep both** | Save the cloud version as a separate item with a name you choose. |
| **Keep mine** | Keep the local version unchanged. |

PassWards skips identical items and uploads an encrypted backup of the combined vault. If the upload fails, the merged items stay on this device. Retry **Sync** to finish. Automatic backups wait for review when another device has uploaded new data.

## Backups and recovery

### Move to another PC

Use **Save encrypted backup** to export a new `.passward` file. Transfer it to the new PC. Create or unlock a vault and choose **Settings → Sync & backups → Import encrypted backup**. Legacy `.nook` files also work.

### Recover from a local snapshot

Automatic local backups are off by default. Enabling creates a snapshot immediately. After changes, up to seven verified snapshots are kept, at most one every 15 minutes while unlocked.

Import a snapshot from `%APPDATA%\com.parag.nook\automatic-backups\`. Disabling automatic backups leaves existing files in place.

### Restore from DevTune

Connect a DevTune account in setup or settings. Use **Sync** or enable automatic uploads after changes under **Settings → Sync & backups**. Check **Last cloud backup** for the last successful upload.

On a fresh setup, sign in to the same account, select one of the seven latest backups and enter its master password. The verified vault opens in a locked state.

**File imports add separate copies.** Importing twice can create duplicates. Use **Sync** to merge changes between devices, or restore during setup to start from a single backup.

Always use the master password from **when the backup was made**. Changing it re-encrypts the current vault only. Older backups can still contain deleted items and their password histories.

## Security and storage

- **On disk** — The Rust backend uses Argon2id to derive a key from your master passphrase. It protects a separate data key, which encrypts and authenticates each record with XChaCha20-Poly1305. The SQLite database normally lives at `%APPDATA%\com.parag.nook\vault.sqlite3`. The older identifier is intentional.
- **While unlocked** — Search metadata stays in memory. PassWards locks after five idle minutes, on minimize, on Windows session lock and on suspend or resume. Save edits first. Locking discards unfinished changes.
- **Clipboard** — PassWards tries to clear copied values after about 30 seconds if unchanged. Other clipboard managers may keep their own copies.
- **Deletion** — Deleting an item permanently removes it and its history from the live vault. **Don’t ask again** skips further deletion prompts until you quit the app.
- **Cloud** — With Cloud Backup enabled, DevTune receives encrypted snapshots and metadata such as file size and upload time. The master password is still required for recovery.

A compromised computer can expose passwords while in use. Read the [security model and limitations](SECURITY.md) for details on key handling, the desktop assistant and what backups protect.

## Development

The desktop app uses **Tauri 2**, **Rust**, **React 19**, **TypeScript** and **Vite**. On Windows, install the stable Rust MSVC toolchain, Microsoft C++ Build Tools with the Windows SDK, WebView2, Node.js and pnpm. Release CI uses Node.js 24 and pnpm 12.5.1.

```powershell
git clone https://github.com/MiladClark/Paswords-mannager.git
Set-Location Paswords-mannager
pnpm install --frozen-lockfile
pnpm tauri dev
```

For UI work with fictional data, run `pnpm dev` and visit `http://localhost:1420/?preview=1`. The preview runs in memory and is excluded from production builds. The native app is required to access the actual vault.

<details>
<summary>Run checks and build Windows packages</summary>

Stop the dev server before running UI tests. Playwright starts its own server on port 1420 and uses an isolated Microsoft Edge profile. Run native tests under a normal Windows user profile for DPAPI support.

```powershell
pnpm check:version
pnpm typecheck
pnpm build
pnpm test:core
pnpm check:core
pnpm test:ui
```

Dependency checks run separately with `pnpm check:security` and require `cargo-audit`.

```powershell
pnpm build:app
pnpm package:release
```

The native executable is `src-tauri/target/release/passward.exe`. Packaging writes the portable EXE, ZIP and SHA-256 checksums to `release/`.

</details>

<details>
<summary>Publish a release</summary>

1. Align the version in `package.json`, `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`. Add `docs/releases/vX.Y.Z.md`.
2. For the first signed release, generate a dedicated updater key pair with `pnpm tauri signer generate --write-keys <private-key-path>`. Keep the private key outside the repository and retain the same pair for future updates.
3. Configure the GitHub Actions variable `PASSWARDS_UPDATE_PUBKEY` and secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`.
4. Run the checks, commit and push the matching `vX.Y.Z` tag. The [release workflow](.github/workflows/release.yml) validates the tag, runs core tests and publishes the installer, portable downloads, `passwards-update.json` for in-place updates, `latest.json` for older clients and SHA-256 checksums.

</details>

### Repository map

| Path | Contents |
| --- | --- |
| [src/](src/) | Desktop UI, settings, translations and preview fixtures |
| [src-tauri/](src-tauri/) | Vault, backups, Windows integration, desktop assistant and updater |
| [tests/](tests/) · [scripts/](scripts/) | Playwright tests, integration harness, checks and packaging |
| [docs/releases/](docs/releases/) · [.github/workflows/](.github/workflows/) | Release notes, security checks and publishing |

[Roadmap](ROADMAP.md) · [Security model](SECURITY.md) · [راهنمای فارسی](README.fa.md)
