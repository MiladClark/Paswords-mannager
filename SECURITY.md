# Security model — PassWards

This is an early implementation, not an independently audited password manager. Use test credentials until the design and implementation have received independent security review. The security boundary assumes the OS, application binary and bundled frontend are trusted while the vault is unlocked.

## Cryptography and storage

- RustCrypto Argon2id v1.3 derives a 32-byte key from the master passphrase, using a fresh 16-byte OS-random salt, 64 MiB of memory, three passes and one lane. Format 1 accepts only these fixed parameters, avoiding attacker-controlled excessive KDF costs.
- A separate OS-random 256-bit data key is wrapped using XChaCha20-Poly1305. The master passphrase and derived wrapping key are not persisted.
- Each record is encrypted and authenticated with XChaCha20-Poly1305 and a fresh 24-byte OS-random nonce. Associated data binds the format, vault identifier and record identifier. Record swaps between identifiers or vaults fail authentication.
- Record payloads include name, username, password, website, notes, folder, tags, favorite state, timestamps, custom fields, password history and any additional logins (each with its own history). SQLite contains only opaque identifiers, encrypted record blobs and a public key-wrapping header. File size, row count and ciphertext lengths remain observable. The header contains the salt, version, KDF parameters, vault identifier and wrapped key.
- SQLite runs with full synchronous commits and a rollback journal. Plaintext record values never enter SQL queries, logs, SQLite indexes or journal pages. Save operations commit before updating the in-memory index.
- Changing the master password verifies the current passphrase, generates a new data key and salt, re-encrypts every record and updates the header in a single transaction. A failure rolls back all records and the header; the in-memory key is changed only after commit. Copies of old backups remain decryptable with their old password; they cannot decrypt newly rotated vault ciphertext.
- Backup uses SQLite's consistent backup API and never writes a decrypted export. A backup import is authenticated in full first, then merged under fresh record IDs and the destination key in one transaction. Invalid or corrupt backups leave the destination unchanged.
- Backup files and cloud snapshots are untrusted until authenticated. They are opened read-only with SQLite's defensive mode, `trusted_schema=OFF` and a 20-second query deadline. Files whose schema contains views or triggers are rejected before any query runs. Imported records are validated and the file must pass an integrity check.
- Cloud sync never overwrites silently. Identical items are skipped, and items that differ only in password history are combined. Every real conflict is shown for a decision: replace (the previous password moves to history and logins for other usernames are kept), add as another login, keep both under a new name, or keep this device's version. The plan holds decrypted incoming items only in the unlocked session. It is discarded on lock, and it is refused if the vault changed after it was made.
- Keys, decrypted Rust JSON buffers and Rust record structures use `zeroize` on drop. List responses omit passwords, notes, custom values and password history; the selected record is decrypted on demand.

## Master-only authentication and legacy migration

The PIN feature and its native commands are removed. A locked vault opens only with the master password. Sign out and deletion verify that master again. Saving a login from the desktop assistant does not, by design (see below). Reading and editing inside an already unlocked vault needs no extra credential.

No PIN-wrapped vault key is written. After a verified master unlock, recognized legacy device-PIN files and interrupted PIN writes trigger full data-key rotation in the existing transaction-based rotation path. The old files are removed only after the new ciphertext/header commit. If cleanup fails, the current session is locked and the error is surfaced. Read-only backup imports do not perform device-file cleanup. Old snapshots necessarily retain their historical keys and credentials.

Five consecutive incorrect master checks begin a monotonic-clock cooldown, progressively 1–30 seconds, shared by verification actions for that vault in the running process. A successful check resets it. This is a UI/backend abuse limiter, not hardware protection: restart, local process tampering and offline attacks bypass it. A small offline common/repeated-password check applies to new passwords; it is not a comprehensive entropy estimator or breached-password database. Existing passwords are not silently rejected by stronger creation rules.

The live data key is held in an owned page-aligned allocation. On Windows, VirtualLock must succeed before a new session/key is committed. Drop zeroizes the full page before VirtualUnlock. This reduces pagefile exposure for that allocation only; derived keys, JS/IPC strings, cryptographic-library temporaries, screenshots, hibernation and crash dumps are not guaranteed to be scrubbed.

## Application boundaries

There is no trash command or soft-delete state. Permanent deletion requires an unlocked vault and a fresh master-password check by default. Choosing **Don’t ask again** on a successful deletion authorizes further deletions in memory until the app closes. Signing out also clears this authorization and always verifies the master password. Removing a record deletes its encrypted row and current-session metadata; it does not modify old backups or promise physical erasure. Legacy `deleted` fields are ignored during deserialization, keeping old records accessible without silently deleting them.

The bundled webview has no generic filesystem, clipboard or opener plugin permissions. Narrow Rust commands validate records, website schemes, sizes and session state. Only `http` and `https` websites can be opened; embedded URL credentials are rejected. File pickers run in Rust, so frontend callers cannot provide arbitrary backup paths. A backup export refuses to overwrite an existing file.

The production webview CSP blocks remote scripts, fonts, frames and connections. The optional cloud backup connection runs through specific native commands. Websites open in the external browser. A single-instance plugin prevents competing PassWards instances. Window permissions permit dragging, minimize, maximize/restore and close for the integrated title bar. Every app command needs an explicit per-window permission: the main window gets the vault commands, and the assistant widget gets only its own four. Neither webview has a general IPC, registry or filesystem API.

## Desktop assistant (extension-free saving)

The desktop assistant offers to save logins entered in any browser without an extension. It can be turned off in Settings → Browsers or from the tray menu; turning it off removes the keyboard hook entirely.

- **Detection.** Windows UI Automation reports the focused control. Only processes whose executable is a known browser (Chrome, Edge, Brave, Firefox, Opera, Vivaldi and similar) are inspected. A login is considered only when the focused control is a password field inside a web document whose address is `http`/`https`. The page origin comes from the browser's document element, not from page content.
- **Keystrokes.** Browsers never expose typed passwords through accessibility APIs, only bullets. A low-level keyboard hook therefore forwards key events only while the foreground window is a browser. The worker refreshes focus before handling each event and discards every event unless a web password field has focus; nothing typed elsewhere is translated or stored. Characters are produced with `ToUnicodeEx` in the browser's keyboard layout without changing its keyboard state. The rebuilt password lives in a zeroizing buffer. Caret movement, dead keys, injected input, pre-filled values or a length that disagrees with the field's masked length mark it untrusted; the card then asks the person to type the password instead of saving a guess.
- **Offer.** After Enter, a click on a button, or the field disappearing or the page navigating, a small always-on-top card appears without taking focus. Its webview is a separate page with no vault code, and its capability allows only four commands: read the current offer, decide, hide and resize. It cannot list, read, copy or delete items. Offers expire after two minutes. Windows lock, sign-out and suspend discard them.
- **No master password to save.** While the vault is unlocked, a decision is applied directly. Replacing a password keeps the previous one in that login's history, so no decision can destroy a credential. While the vault is locked, the decision is encrypted to the vault's X25519 inbox key (ephemeral ECDH, HMAC-SHA256 key derivation, XChaCha20-Poly1305, with the vault and record IDs as associated data) and stored in the vault database. The inbox private key is stored encrypted under the vault data key and rotated with it, so queued logins cannot be read without the master password. They are applied and deleted at the next unlock. At most 500 can wait.
- **Locked-state site index.** To offer Replace, Add or New while locked, the app keeps an index of keyed hashes: the host (128 bits), host plus lowercase username (128 bits), and a deliberately short 32-bit fingerprint of the password, enough to avoid asking twice. The index key and the inbox public key are protected with DPAPI for the current Windows user, and the index body is sealed with XChaCha20-Poly1305. Someone who can run code as you can read the index key and test guesses against these hashes, or simply watch you type. The index reveals no readable hosts, usernames or passwords, and nothing in it decrypts an item.
- **Closing.** Closing the window locks the vault and keeps PassWards in the system tray so the assistant keeps working. Quit from the tray menu to exit.

The backend independently enforces a five-minute idle timeout and locks on minimization. A Win32 subclass registered for the current session locks the vault, discards any pending assistant offer and clears the clipboard on session changes and suspend/resume notifications; it never unlocks it automatically. Failure to install this guard prevents app startup. The UI also clears its selected record, drafts, search index results and dialogs when it receives a lock event. Async responses from an earlier session cannot repopulate a locked UI. Native file pickers do not hold the vault mutex, so they cannot suspend timeout enforcement.

Copy operations are authorized again immediately before writing to the clipboard and serialized with vault locking. Windows receives an `ExcludeClipboardContentFromMonitorProcessing` hint. One backend worker expires the current clipboard lease after approximately 30 seconds, preserving values subsequently copied by another application and retrying when the clipboard is temporarily busy. Lock and exit also attempt to clear PassWards-owned content.

## Important limits

- Malware, administrators, debuggers, keyloggers, screen capture and a compromised webview or OS can access secrets while they are in use. This app cannot make a compromised computer trustworthy.
- JavaScript strings, IPC serialization, UI controls, OS clipboard memory, paging, hibernation and crash dumps cannot be guaranteed to be zeroized. Rust zeroization is best effort, not a claim that plaintext never exists in RAM.
- Third-party clipboard managers and remote-access software can ignore exclusion hints or capture values before cleanup. Abrupt process termination can prevent cleanup.
- Per-record AEAD detects changed ciphertext and record swaps. It does not prove database completeness or stop deletion, replay of older records, or rollback of the entire vault/backup. There is no trusted external monotonic state.
- Permanent deletion affects the current database only. Backups, filesystem snapshots, SSD wear leveling and external copies can retain previous ciphertext. Secure physical erasure is not promised.
- DPAPI-protected files (cloud token, assistant index keys) assume the current Windows user and OS are trusted.
- The desktop assistant rebuilds passwords from key presses while a browser password field has focus. Software that can run as you can do the same, and could also read the assistant's in-memory offer. A website can still read what you type into it; the assistant does not prove the site accepted the login. No PIN is supported and there is no password-reset/recovery backdoor. Forgetting the master password can make data unrecoverable.
- Unlock and search are O(n) in record count, with decrypted search metadata held in Rust memory while open. There is no artificial record-count quota, and no infinite-capacity guarantee.
- Distribution includes a portable EXE and a per-user installer. The in-app updater reads `passwards-update.json` from this repository's latest GitHub Release and accepts only a newer stable X.Y.Z version whose download URL is this repository's own release asset. Requests and redirects stay on GitHub hosts over HTTPS, and the manifest and download sizes are bounded. Before an update is offered, and again right before installing, the file must match the manifest's SHA-256. It must also carry a minisign signature from the release key compiled into the build, and the signed comment must name that exact release file or version. A genuine older release therefore cannot be replayed as a newer one. Builds without a release key cannot install updates. Downloading needs approval unless a release is marked required. Installing locks the vault and clears the clipboard, renames the running EXE to `<exe>.old`, moves the verified file into place and relaunches; a failed swap restores the original. GitHub (or whoever controls the release account) sees the download, and anyone holding the release signing key can ship an update. Update requests contain no vault data. The webview retains its IPC-only network policy. Dependency auditing runs in development and CI. Independent penetration/cryptographic review is still pending.

## Validation scope

Core tests use temporary directories and fictional secrets; they include a 10,000-record fixture, database persistence, ciphertext authentication, key rotation, transaction rollback under corruption, DPAPI-protected assistant index persistence, the sealed locked-vault inbox (including key rotation), sync conflict decisions, hostile snapshot schemas, keyboard-layout translation, master-only deletion, legacy-PIN key retirement, cooldowns, protected key allocation, backup retention/verification and Windows lock-event classification. Browser tests use only the development preview and fresh isolated browser contexts. Browser checks do not establish that the native OS clipboard, native file dialogs or integrated window controls work under every desktop configuration. The release is compiled separately; this version's native window controls still need an interactive check in the user's session. No real user vault is initialized or populated by automated tests.

## Verified local snapshots

Automatic snapshots are opt-in and default off. They contain the encrypted database only and are generated in a fixed app-data directory. Export reserves a new path without overwriting, uses SQLite backup, runs quick_check, compares the header and authenticates every record against the current session before reporting success. Failed outputs are removed. At most seven recognized regular snapshot files are pruned after successful backups; unrelated files and disabled backups are not deleted. The worker does not touch the idle timestamp. Local snapshots are not a replacement for an off-device backup and may retain permanently deleted records.

Cloud backup is separately opt-in. The native app sends authenticated encrypted
snapshots to private Vercel Blob with links scoped to an operation and file.
It seals the SHA-256 digest of the complete snapshot with the vault key and a
dedicated associated-data label. Restore authenticates the digest and records
before writing to an empty vault in one transaction. DevTune receives the
encrypted file and metadata, including its size and upload time. A stolen
snapshot can be used to guess the historical master password offline.

The DevTune account authorizes access to cloud snapshots. The app uses an
external browser, a loopback callback bound to a random state and an S256
challenge, and a cloud-only desktop token protected by Windows DPAPI. The
cloud token is scoped to the account and never decrypts snapshots. Pausing
automatic cloud backup or disconnecting a device leaves previous versions
available to that account.

## Dependency review

JavaScript dependencies (including development dependencies) and the Rust lockfile were checked against package advisories during this change. No vulnerability entries were reported. The Rust lockfile also contains five warnings for proc-macro-error, zbus_names, zvariant, zvariant_derive and glib; these crates are absent from the Windows target dependency tree. They must be reviewed before enabling other desktop targets. CI reports advisories and blocks vulnerabilities or unsound dependencies in the Windows graph; it does not constitute an independent security audit.
