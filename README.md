# Zablind

_A lightweight accessibility tool designed to assist visually impaired users in navigating Zalo PC on Windows._

> ⚠️ **Disclaimer**: This tool modifies internal files of the Zalo desktop app. Use at your own risk. Zablind is delivered completely free for community accessibility use and does not collect or transmit any user data.

---

## ⚡ What It Currently Supports

### 🧭 General & Help
- **Shortcut Help**: Press `Ctrl + Shift + H` to toggle the keyboard shortcuts help panel.
- **Free Navigation Mode**: Press `Ctrl + Shift + X` to toggle free arrow key navigation (NVDA Browse mode) as if Zablind were not installed (automatically resets to OFF on Zalo restart for safety).
- **Language Selection**: Press `Ctrl + Shift + G` to automatically toggle the Zalo app interface language between Vietnamese and English.
- **Check for Updates**: Press `Ctrl + Shift + U` to manually trigger an update check for Zablind.
- **Dismiss/Close**: Press `Escape` to close active menus, dialogs, or media viewers.

### 🔍 Navigation
- **Contact Search**: Press `Ctrl + Shift + F` to focus on the contact search input box.
- **Select first chat**: Press `Ctrl + Shift + 1` to immediately select the first conversation in the list.
- **Contact/Chat List**: Press `Ctrl + Shift + M` to move down to the next conversation/result, or `Ctrl + Shift + N` to move up.
- **Focus Message Input**: Press `Ctrl + Shift + E` to focus on the chat input text box.
- **Switch Tabs**: Press `Ctrl + Shift + T` to toggle between the **Focus** (Ưu tiên) and **Other** (Khác) chat tabs.

### ✉️ Messaging
- **Read Messages**: Press `Ctrl + Shift + K` to read the previous message and `Ctrl + Shift + L` to read the next message.
- **Jump to Latest**: Press `Ctrl + Shift + R` to immediately read the latest message.
- **Voice & Media Messages**: Press `Tab` when focused on a message to play a voice message or open a photo/video.
- **Link Messages**: Use `ArrowDown` to focus on links inside a message, `ArrowUp` to focus back on the message text, and `Enter` to open the focused link.
- **Message Options**: Press the `ContextMenu` (or Application) key to open the options menu for the focused message.

### 🛠️ Actions
- **Add Friend**: Press `Ctrl + Shift + B` to open the "Add Friend by phone number" dialog.
- **Sync Messages**: Press `Ctrl + Shift + S` to synchronize messages from your mobile device.
- **Restart / Log Out Zalo**: Press `Ctrl + Shift + Q` to open the logout dialog with a one-click button to restart Zalo.
- **QR Code Fullscreen**: Press `Ctrl + Shift + D` on the login screen to open the Zalo login QR code full-screen in your default browser.
- **Send Attachments**: Press `Ctrl + Shift + O` to open the file/folder attachment menu.

### 📞 Calls & Call Management
- **Start a Call**: Press `Ctrl + Shift + C` to focus the audio call button, press `Tab` to switch to the video call button, and `Enter` to place the call.
- **Incoming Call (focused call window)**:
  - Press `A` to Accept the call.
  - Press `Ctrl + A` or `Ctrl + Shift + A` to Accept the video call without turning on your camera.
  - Press `D` to Deny/decline the call.
- **Active Call**:
  - Press `C` to toggle camera/video on/off.
  - Press `M` to toggle microphone/mute on/off.
  - Press `E` to end/hang up the call.

---

## 🛠️ Developer Guide: Configuration & Auto-Updates

Zablind now features fully automated installation, updating, and health-checking routines running natively on Python inside `ZablindCallHandler.exe`. You no longer need Node.js or NPM installed on user machines.

### 1. Configuration (`config.js`)
All global settings are defined in [zablind_main/zablind/config.js](file:///c:/Projects/zablind/zablind_main/zablind/config.js):
- `version`: The current version string (e.g. `"2.0"`).
- `year`: The copyright or current year string (e.g. `"2026"`).
- `enableDevTools`: Set to `true` to automatically open detached Chrome DevTools on Zalo start (keep `false` in production).
- `showCallHandlerConsole`: Set to `true` to show the background handler's console window (keep `false` in production).

### 2. Compilation (Native Rust)
Both `ZablindCallHandler.exe` and `ZablindInstaller.exe` are built in native Rust under [zablind_native/](file:///c:/Projects/zablind/zablind_native/Cargo.toml) (`stable-x86_64-pc-windows-gnu`):

```powershell
cd zablind_native
cargo test --workspace
cargo build --release -p zablind-call
```
Then copy `target\release\zablind-call.exe` to `zablind_call\ZablindCallHandler.exe` and `zablind_main\zablind\bin\ZablindCallHandler.exe`, then build `zablind-installer`:
```powershell
cargo build --release -p zablind-installer
```

### 3. Creating a Release
To test and package everything into a release (`ZablindInstaller_vX.Y.Z.exe` + `zablind_release.zip`):
1. Update the `version` and `year` in [zablind_main/zablind/config.js](file:///c:/Projects/zablind/zablind_main/zablind/config.js).
2. Run the PowerShell packaging script in the root directory:
   ```powershell
   .\pack_release.ps1
   ```
   This automatically runs workspace tests, builds both native Rust executables, and bundles `zablind_release.zip`.
3. Publish a new Release on GitHub (`oceanondawave/zablind`) with a matching tag (e.g., `v2.1.6`) and upload both `ZablindInstaller_vX.Y.Z.exe` and `zablind_release.zip`.


### 4. Background Installer, Updater, & Watchdog
- **Auto-Installation**: The running service scans for new Zalo directories (`AppData/Local/Programs/Zalo/Zalo-*`). When Zalo installs a new version folder, the service kills Zalo, automatically applies the ASAR patch, deletes old version folders to save space, and restarts Zalo.
- **GitHub Updater**: The background thread checks your repository's latest release tag on startup. If a new version is found, it downloads the zip, renames the running executable to bypass Windows locks, extracts the new assets, and restarts the service.
- **Compatibility Watchdog**: Monitors Zalo processes. If Zalo launches but Zablind fails to start or encounters a critical JS crash, the watchdog logs telemetry to `zablind_crash.log` and alerts the user via TTS: *"Cảnh báo: Zablind không tương thích với phiên bản Zalo này. Đang ghi lại nhật ký lỗi."*

## 🛑 Community Purpose & Communication Policy

> **For community purposes, delivered to community for free.**
> Please report if someone steals, copies, or monetizes this project via author's email: **minh.ngntri@gmail.com**.
> 
> **Important Note**: The author does not and will never support any feedback, assist in using the software, or develop requested features. Please understand that the author will reject all methods of communication, messages, or emails regarding usage, support, or feature requests, and **only accepts reports of scamming or unauthorized monetization of the project**.

---

## 📄 License

This software is governed by the **Zablind Proprietary Community License (All Rights Reserved)**.
- **Strictly prohibited**: Forking, cloning, mirroring, re-uploading, redistributing, modifying, commercializing, or claiming ownership of this project.
- **Permitted**: Free personal end-user use strictly by visually impaired individuals.
- See the full terms in [LICENSE](file:///c:/Projects/zablind/LICENSE).
