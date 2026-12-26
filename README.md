# Vault Stickies

Desktop sticky notes for Windows, macOS and Linux. Each note is a Markdown file in a folder:
`Documents\Stickies` by default, or any folder you choose, such as an Obsidian
vault's `Sticky/` folder. Point it at a vault and every note also shows up in
Obsidian and syncs wherever your vault syncs. Obsidian is optional.

## Download

Get the latest build from [Releases](https://github.com/apoorvnema/vault-stickies-desktop/releases/latest):

- **`Vault.Stickies_<version>_x64-setup.exe`**: installer (recommended). It installs for your user only, without admin rights, and updates itself.
- **`Vault-Stickies_<version>_x64_portable.exe`**: portable. Run it from any folder, including a USB stick. When a new version is out it tells you and opens the download page.

- **`Vault-Stickies_<version>_macOS.dmg`**: Mac (Apple silicon and Intel, macOS 11 or later). See [Install on a Mac](#install-on-a-mac) below. When a new version is out it tells you and opens the download page.

- **`Vault-Stickies_<version>_linux_x64.deb`**, **`.rpm`** or **`.AppImage`**: Linux. See [Install on Linux](#install-on-linux) below. When a new version is out it tells you and opens the download page.

The app checks for updates shortly after it starts. You can also check from **Settings → Check for updates**.

### Install on a Mac

The Mac build isn't notarized by Apple (notarizing needs a paid developer account), so macOS asks you to confirm once:

1. Open the `.dmg` and drag **Vault Stickies** to **Applications**.
2. Open it from Applications. macOS says it can't verify the app. Click **Done** (or **OK**).
3. Open **System Settings › Privacy & Security**. Scroll down to "Vault Stickies was blocked…" and click **Open Anyway**. Confirm with your password.

That's needed only the first time. If macOS says the app "is damaged", run this once in Terminal, then open it again:

```sh
xattr -cr "/Applications/Vault Stickies.app"
```

Not on a tagged release yet? Every push builds the Mac app: open the newest green [CI run](https://github.com/apoorvnema/vault-stickies-desktop/actions/workflows/ci.yml) and download `Vault-Stickies-macOS` from the bottom of the page.

On a Mac, the default notes folder is `~/Documents/Stickies`. Phone pairing, cloud sync and the Obsidian turn-taking work as on Windows.

### Install on Linux

- **Debian, Ubuntu, Mint** (22.04 or later): `sudo apt install ./Vault-Stickies_<version>_linux_x64.deb`
- **Fedora, openSUSE**: `sudo dnf install ./Vault-Stickies_<version>_linux_x64.rpm` (or `zypper install`)
- **Anything else**: `chmod +x Vault-Stickies_<version>_linux_x64.AppImage`, then run it.

Sync passwords are kept by your desktop's keyring (GNOME Keyring or KWallet). On Wayland the app runs through XWayland, because Wayland doesn't let an app keep its windows on top; set `GDK_BACKEND=wayland` to turn that off. GNOME shows the tray icon only with the AppIndicator extension; without it, start the app again to get the board back.

## Related

- [vault-stickies-obsidian](https://github.com/apoorvnema/vault-stickies-obsidian): an Obsidian plugin (desktop and mobile). It opens the app from Obsidian and marks the folder the app manages.
- [vault-stickies-mobile](https://github.com/apoorvnema/vault-stickies-mobile): an Android app with a Keep-style home screen widget, and an iPhone/iPad app in its `ios/` folder. Both use the same note files.

Built with [Tauri 2](https://tauri.app) (Rust + the system WebView), so the app is small.

## What it does

**Notes board** (like Google Keep)
- Masonry grid of colored cards, with search (Ctrl+F) and a "Take a note…" box.
- Pin notes to a Pinned section. Drag cards to reorder, or drag one between sections to pin or unpin it.
- A note you edit jumps back to the top, like Keep.
- Link-only lines show as preview cards (title, description, image).
- Trash: deleted notes can be restored. After 30 days they move to the system's own trash (the Recycle Bin on Windows).

**Desktop stickies** (like Microsoft Sticky Notes)
- Borderless windows that stay on top of other windows. Drag them by the top bar.
- Top bar buttons: **+** new note, pin, **–** roll up to the title bar (double-clicking the bar does the same), **⋯** colors and menu, **×** close.
- Each sticky's position and size are remembered, and open stickies reopen at startup.
- Rich editing:
  - Real checkboxes. Enter continues a list, Enter on an empty item ends it, Backspace removes the checkbox or bullet, Tab indents.
  - Live Markdown: `# `, `## `, `- `, `[] `, `---`, `**bold**`, `*italic*`, `~~strike~~`, `==highlight==`, `` `code` ``.
  - `/` at the start of a line opens a menu: text, headings, lists, checklist, divider, Markdown source.
  - Paste a link on its own to get a preview card.
  - A **#** button (or Ctrl+M) switches to raw Markdown and back.
- Shortcuts:

  | Shortcut | Action |
  |---|---|
  | Ctrl+B | Bold |
  | Ctrl+I | Italic |
  | Ctrl+T | Strikethrough |
  | Ctrl+H | Highlight |
  | Ctrl+L | Checklist |
  | Ctrl+N | New note |
  | Ctrl+W | Close sticky |

**Sync** (with or without Obsidian): the Sync button in the top bar shows when the last sync finished ("Synced 2 min ago"). Click it, or the tray's **Sync now**, to sync right away.
- **Built-in sync** (Settings → Sync): WebDAV (Nextcloud, Koofr, Synology…) or S3-compatible storage (AWS, Cloudflare R2, MinIO…). No Obsidian needed.
  - **When it syncs:** about 2 s after you edit a note. It also checks for changes from other devices every 30 s, which costs one small request.
  - **Same layout as Remotely Save and Remotely Sync:** the app writes the server in the same layout and encryption as the [Remotely Save](https://github.com/remotely-save/remotely-save) plugin (including its default RClone encryption) and the [Remotely Sync](https://github.com/sboesen/remotely-sync) fork. Point both at the same server, folder and password, and Obsidian keeps syncing the vault alongside the app. **Import from Remotely Save or Sync…** fills the form from the plugin's export links: Remotely Save exports in parts, so import the "Basic And Advanced" part and your service's part (for example "S3"), one after the other.
  - **Takes turns with Obsidian:** when Obsidian syncs the same vault on this computer, the app and Obsidian never sync at the same moment (with bridge plugin 1.3.0 or later). The app writes `.stickies-app-sync.json` while it syncs and waits while the bridge's `.stickies-sync.json` says Obsidian is syncing; if both start at once, the app gives way. Before Obsidian syncs, the bridge asks the app to sync first, so edits made on two devices are merged by the app; Remotely Sync, which keeps only the newest copy, then finds nothing left to decide.
  - **Edits on two devices:** they are merged, checklists item by item. If the same lines changed, both versions are kept, one as `Title (conflict <device> <time>).md`. An open sticky merges in the same way with edits made in Obsidian.
  - **Deletes:** a note deleted on another device goes to Trash here.
  - **Passwords:** stored in the Windows Credential Manager, the Mac's Keychain, or the Linux desktop's keyring.
  - **Notes outside a vault:** they sync to `Vault Stickies/Sticky/` on the server.
- **Phones on the same Wi-Fi** (Settings → Phones): the [Android app](https://github.com/apoorvnema/vault-stickies-mobile) syncs straight with this computer, with no server or account. Turn it on, click **Pair a phone…**, and scan the QR code with the phone's camera. Edits reach the computer about 2 s after you make them, and reach the open phone app within a second or two. This works alongside built-in sync: what a phone changes here goes on to your server too.
  - **Security:** the connection is encrypted (TLS). The phone accepts only this computer's certificate, by its fingerprint from the QR code, and every request carries a key made for that phone. **Unpair** revokes it. A pairing code that no phone uses expires after 15 minutes.
  - **Network:** the app listens on port 47321 (or another free port) and announces itself on the network (mDNS), so the phone finds it again when its address changes. Windows may ask once to allow Vault Stickies on private networks.
- **Through Obsidian** (when built-in sync is off): needs the [bridge plugin](https://github.com/apoorvnema/vault-stickies-obsidian) and Remotely Save or Remotely Sync. The button starts a sync in Obsidian. It stays hidden when neither kind of sync is set up.

**Links**: `vaultstickies://board`, `vaultstickies://new`, `vaultstickies://show` and `vaultstickies://open?note=<file name>` open the app from Obsidian or anywhere else.

**Tray icon**: open the board, create a new sticky, show or hide stickies, sync now, quit.
Settings let you choose the notes folder, choose whether stickies stay on top, and start the app when you sign in.

## File format

Each note is `<title>.md` with frontmatter:

```yaml
---
color: yellow        # yellow, green, pink, purple, blue, gray, charcoal
cssclasses: [sticky, sticky-yellow]
created: 2026-12-17 18:02
updated: 2026-12-17 18:05
pinned: true         # only when pinned
tags: [sticky]
---
```

Saving preserves any other frontmatter keys. It also keeps a trailing
`%% auto-links:start %% … %% auto-links:end %%` block (used for Obsidian links) untouched.

## Develop

```powershell
npm install
npm run dev      # run with hot reload of the UI
npm run build    # installer in src-tauri/target/release/bundle/nsis
cd src-tauri; cargo test
```

### Releasing

Push a version tag. GitHub Actions then builds the installer, the portable exe, the Mac `.dmg` and the Linux packages, signs the update, and publishes a release with `latest.json`. Installed copies read that file to update themselves.

```powershell
git tag v0.2.0
git push origin v0.2.0
```

Update signing needs two repository secrets: `TAURI_SIGNING_PRIVATE_KEY` (the content of the key file from `npx tauri signer generate`) and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Keep the private key safe. If you lose it, installed copies can't verify new updates.

## License

MIT
