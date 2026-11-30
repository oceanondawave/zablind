# Zablind Call Handler (Native Rust)

**Native Windows call shortcut & auto-patcher service for Zalo.**

Source code lives in [../zablind_native/zablind-call/](file:///c:/Projects/zablind/zablind_native/zablind-call/Cargo.toml) (replacing the legacy Python/PyInstaller implementation).

## Features
- Automatically detects incoming & active `ZaloCall.exe` calls via Windows UI Automation (`IUIAutomation`).
- Native 64-bit `WH_KEYBOARD_LL` keyboard hook scoped strictly to the focused **Zalo Call** window (`Alt + Tab` to Zalo Call during a call so typing elsewhere is never blocked).
- Screen reader announcements via NVDA, JAWS, Vietnamese gTTS, or SAPI5.
- Automatic `app.asar` patching (`patch-once` CLI or background loop), `ELECTRONASAR` integrity guard, background RAM Working Set optimization, watchdog heartbeat, and self-updater.

## Keyboard Shortcuts (in Zalo Call window)
- **`A`** — Accept incoming call
- **`Ctrl + A` / `Ctrl + Shift + A`** — Accept incoming video call without camera
- **`D`** — Deny incoming call
- **`C`** — Toggle camera (during active call)
- **`M`** — Toggle microphone (during active call)
- **`E`** — End call

## Build
Run `.\pack_release.ps1` from the repository root, or inside `zablind_native`:
```powershell
cargo build --release -p zablind-call
```
The compiled binary (`~0.96 MB`) is copied to `zablind_call\ZablindCallHandler.exe` and `zablind_main\zablind\bin\ZablindCallHandler.exe`.
