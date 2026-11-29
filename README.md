# PassWards

[Download for Windows](https://github.com/MiladClark/Paswords-mannager/releases/latest) · [Documentation](https://devtune.app/docs/passwards) · [Security model](SECURITY.md)

![PassWards showing an unlocked vault with fictional sample accounts](assets/screenshots/vault.webp)

*Actual app interface. The accounts shown are fictional demonstration data.*

A small, offline desktop password vault. English-only for this release; Persian translations and RTL code are preserved behind a disabled feature flag. The default window is a compact 900 × 640. Neutral light and dark themes start from the system preference and can be switched in the header. The native title bar is replaced with integrated drag space and minimize, maximize/restore and close controls.

**Early version, not independently audited. Start with test data. There is no promise of being impenetrable.**

## Use the app

Download PassWards for Windows x64 from [DevTune](https://devtune.app/download/passwards). Choose the installer to get in-app updates, or run the portable EXE directly. Both use the same local vault. No browser extension is needed: the desktop assistant offers to save logins from any browser. Windows 10/11 x64 and Microsoft Edge WebView2 Runtime are required.

PassWards checks GitHub Releases for updates shortly after it starts and every 30 minutes; **Settings → App** has **Check now** and **Update now**. When a new version exists, a small card appears in the bottom-right corner with the release notes and size. **Download** fetches it in the background with pause, resume and cancel, showing progress and speed; **Later** hides it. The download is checked against its SHA-256 and its signature from the PassWards release key before **Install & restart** is offered. Installing locks the vault, replaces the running EXE in place (portable and installed copies alike), and reopens PassWards. A release can be marked required; it then downloads and installs on its own, after asking about any unsaved edits.

For maintainers: before cutting the first release with an installer, generate a dedicated Tauri updater key pair with `pnpm tauri signer generate --write-keys <private-key-path>`. Keep a secure copy of the private key. Add the public key as the GitHub Actions repository variable `PASSWARDS_UPDATE_PUBKEY`, and set the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Keep this same key pair for subsequent releases so installed copies can verify updates. A matching `vX.Y.Z` tag builds both distributions and publishes the installer, signed update manifest, portable files and checksums together. DevTune picks up the latest stable release automatically.

1. Create a vault with a unique master passphrase of at least 12 characters. There is no password reset or recovery backdoor.
2. Add an item with a name, username/email, password, website, folder, tags and notes. Use **Add another login** to keep several usernames and passwords for the same site in one item; each login has its own copy buttons and password history. Additional fields can be visible or hidden.
3. Use the header button to switch themes. The app always starts in English, including when an older Persian preference exists. Only non-secret language/theme preferences are saved in localStorage.
4. Use Settings to save an encrypted `.passward` backup, import a `.passward` or legacy `.nook` backup, or change the master password. Import adds separate copies; it never overwrites existing items. Use a new filename when exporting.
5. Keep an encrypted backup off the device. On a new device, create a vault, then import the backup using the master password that applied when that backup was made. Older backups keep their original passwords and contents, including deleted items.

Use **Connect** in the top bar to connect your DevTune account. Once connected, **Sync** checks the latest cloud backup and asks before merging it into this device. Identical contents are skipped, and differences only in password history are combined. When an item differs, **Review sync changes** shows this device's version next to the cloud one and asks what to do with each: **Replace** (the old password moves to history), **Add login** (keep the item and add the cloud login to it), **Keep both** (save the cloud version under a new name you can edit) or **Keep mine**. Nothing is deleted. After merging, the app uploads an encrypted backup of the combined vault. A backup from a separately created vault may require its original master password; this does not change your local master password. If uploading fails, merged items remain local and retrying does not duplicate them. Automatic backups wait for a manual sync when another device has uploaded new cloud data.

Items can be starred, searched, sorted and grouped by folder. The trash icon deletes the item and its password history permanently. Confirm with your master password. You can choose **Don’t ask again** to skip the dialog for further item deletions until you close PassWards. Legacy trash markers are ignored so existing records remain accessible in the ordinary list. Up to five previous passwords are retained per item. Those versions are encrypted too.

The app locks on minimization, Windows session lock/disconnect/user changes, suspend/resume, and after five minutes of inactivity. Returning to Windows never automatically unlocks the vault. Locking discards unsaved edits. Closing with unsaved edits asks before discarding. Copied fields are cleared after about 30 seconds if the clipboard still contains that value; PassWards never clears an unrelated replacement. Windows clipboard exclusion hints are used to keep copies out of system history/cloud processing. Third-party clipboard managers may not honor these hints.

## Master password only

PIN setup, storage, unlock and item prompts are removed. Unlocking the app uses only the master password; reading and editing inside an unlocked vault do not ask for another credential. Sign out, deletion, backup import and master-password change require the appropriate master password. Saving a login from the desktop assistant never asks for it.

Five consecutive incorrect master-password checks start a progressive 1–30 second cooldown across verification actions in the running process. Restarting the app or attacking a stolen file offline bypasses this software limiter. New master passphrases must have at least 12 characters; a small local check rejects obvious common/repeated passwords. No password is sent to a breach-check service.

On a successful master unlock, a legacy device-PIN file or recognized interrupted PIN temporary file triggers an atomic data-key rotation before those old files are removed. No old PIN is requested or supported. Migration preserves records. Copies of old vaults/backups cannot be remotely revoked; keep the master password that applied to each backup.

Automatic backups are **off by default**. Settings can enable verified encrypted snapshots in the app-data automatic-backups/ directory. On changes, up to seven recent snapshots are kept, at most every 15 minutes while unlocked; enabling it creates one immediately. Verification authenticates every record and checks SQLite integrity. Backup work never refreshes the inactivity timer. Old snapshots may retain deleted items; local backups do not protect against loss of the whole device. Disabling automatic snapshots leaves existing ones intact. Use Import backup to recover a snapshot with the master password that applied when it was created.

**Cloud Backup** is optional. During setup, choose **Sign in or sign up with
DevTune** to continue in your browser, then set a master password for a new
vault or choose an existing backup. **Create a local vault** skips account setup.
Settings → Backups offers **Back up now** and
automatic uploads after saved changes. PassWards retries an interrupted
automatic upload while it is running. Check the last successful upload to
see when this device's data reached DevTune.

To restore on a fresh installation, sign in to the same DevTune account from
the setup page and choose one of its seven most recent backups. Use the master
password that applied when the backup was made. Restoring verifies the file
before writing the vault, then leaves the vault locked.

Keyboard shortcuts: `Ctrl N` new item, `Ctrl K` search, `Ctrl S` save edits, `Ctrl Shift L` lock. Every shortcut also has a visible control.

There is no artificial item-count limit. Available storage, memory and hardware set the practical limit. Lists return 50 items per page; names and other search metadata are indexed in Rust memory while unlocked. Unlocking authenticates and indexes every record, and search scans that in-memory index. The core tests exercise a 10,000-item vault; this is not a claim of infinite scale.

The live database is in the per-user Tauri application-data directory, normally `%APPDATA%\com.parag.nook\vault.sqlite3` on Windows. The identifier and encryption format retain their old name for compatibility. Do not edit it by hand or replace an active database. The app enforces a single running instance.

## Desktop assistant

PassWards saves logins from Chrome, Edge, Brave, Firefox, Opera, Vivaldi and other browsers without an extension. Keep it running: closing the window locks the vault and leaves PassWards in the system tray (**Quit** in the tray menu exits).

When you sign in on a website, a small card appears in the corner of the screen without taking focus. Drag it anywhere; it remembers the place. It offers:

- **Save** for a site you don't have yet.
- **Replace**, **Add** or **New item** when you already have a login for that site. Replace updates the password and keeps the old one in history. Add stores it as another login in the same item. New item creates a separate item.

Saving never asks for the master password. If the vault is locked, the login is encrypted to the vault right away and added the next time you unlock; viewing, copying and deleting still need an unlocked vault. Turn the assistant on or off in Settings → Browsers or from the tray menu; **Show sample** displays the card so you can place it.

How it works: Windows UI Automation tells PassWards when a web password field in a browser has focus and which site it belongs to. Browsers never expose the typed password itself, so only while such a field has focus does PassWards read the keys typed there to rebuild it. When it cannot be sure it read the password correctly (pasted text it could not verify, cursor moves, accents), the card asks you to type the password instead of saving a guess. See [SECURITY.md](SECURITY.md) for details and limits.

## Develop

Prerequisites: Rust stable MSVC, Microsoft C++ Build Tools with Windows SDK, Node.js, pnpm and WebView2. Open a new terminal after installing Rust so Cargo is on PATH.

Run development commands from the repository root, where `package.json` lives. Frontend source is in `src/`, native Rust code in `src-tauri/`. Dependencies, compiled outputs, test artifacts and release EXEs/ZIPs are ignored by Git. Downloads belong to GitHub Releases, not the source tree.

```powershell
pnpm install
pnpm tauri dev
```

The native app is required for the real vault. Opening `http://localhost:1420` in a normal browser does not expose the Rust bridge. An explicit development-only `?preview=1` route uses fictional in-memory UI fixtures. It never opens the real vault; those fixtures and their adapter are removed from the production bundle.

```powershell
pnpm typecheck
pnpm build
pnpm test:core
pnpm check:core
pnpm test:ui
pnpm tauri build --no-bundle
```

UI tests launch an isolated headless Microsoft Edge context with fictional data. They exercise CRUD, permanent deletion with a temporary skip option, keyboard actions, unsaved changes, lock-state cleanup, English-only behavior with preserved Persian source, light/dark accessibility, narrow layouts and master-password reauthentication. Core tests cover authenticated encryption, wrong passwords, tampering, persistence, key rotation, rollback, backups, history, pagination, 10,000 records, locked key memory, Windows lock-event handling, legacy PIN retirement, master-password cooldowns and fresh-master deletion. Assistant tests cover the sealed locked-vault inbox, the hashed site index, key translation for US and Persian layouts, and sync conflict choices; DPAPI tests must run under a normal Windows user profile. `cargo test --manifest-path src-tauri/Cargo.toml --lib --no-default-features live_edge -- --ignored` opens a temporary Edge window on a local page to check what UI Automation exposes.

The local build produces a standalone Windows executable. Run `pnpm package:release` after building to prepare the versioned EXE, portable ZIP and SHA-256 checksums under `release/`. Tagged releases also build an installer and a cryptographically signed update manifest using the configured Tauri updater key. The executables do not have Windows Authenticode signatures. Development dependency audits run separately from the app: `scripts/check-security.ps1` (requires pnpm, Cargo and cargo-audit); CI runs the same checks on pushes and pull requests.

See [SECURITY.md](SECURITY.md) for the security model and its limits, and [ROADMAP.md](ROADMAP.md) for the product development plan.

## Repository layout

```text
src/                 React app interface
src-tauri/           Rust vault, Windows integration, desktop assistant
scripts/             Build, checks, and release packaging
tests/               Browser UI tests
assets/              Brand assets and sample screenshot
docs/releases/       Notes for each tagged release
.github/workflows/   Security checks and Windows release pipeline
```

## Publish a version

Update the versions in `package.json`, `src-tauri/tauri.conf.json`, `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`. Add matching notes in `docs/releases/vX.Y.Z.md`, run the checks, commit, then push the matching `vX.Y.Z` tag. The Release workflow validates the tag, tests the vault, and publishes the portable EXE and ZIP, signed update installer, `latest.json` (for 1.0.3 and older, which update through the installer), `passwards-update.json` and SHA-256 checksums together. `passwards-update.json` is the in-app update manifest: the portable EXE's version, size, SHA-256, download URL, release notes (from `docs/releases/vX.Y.Z.md`) and its `tauri signer` signature. Set `PASSWARDS_REQUIRED_UPDATE=1` on the signing step to mark a release as required. DevTune discovers the latest published stable release through its existing five-minute caches; keep the `PassWards-X.Y.Z-windows-x64` asset names and installer manifest format consistent.
