use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use zablind_core::asar::{
    backup_original_asar, has_asar_integrity_protection, is_valid_clean_asar, read_file_from_asar,
    stream_patch_asar, FilePayload,
};
use zablind_core::http::{download_file_with_progress, get_text};
use zablind_core::paths::{
    copy_dir_recursive, extract_config_version, get_clean_env, get_local_appdata,
    get_system_temp_dir, get_zablind_dir, is_new_version, parse_ver_tuple, remove_readonly_and_delete,
    robust_copy_file, robust_copy_tree,
};
use zablind_core::process::{
    find_pids_by_name, get_process_cmdline, get_process_image_path, is_process_running,
    kill_zalo_processes, list_processes, remove_legacy_startup_reg, start_zalo_unelevated,
    trim_working_set,
};
use zablind_core::zip_util::extract_zip_to_dir;

use crate::call_handler::CallHandler;

pub static PATCHING_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
pub static LAST_PATCH_BLOCKED_BY_INTEGRITY: AtomicBool = AtomicBool::new(false);
static PATCH_LOCK: Mutex<()> = Mutex::new(());

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn is_file_stable(path: &Path, wait_ms: u64) -> bool {
    let Ok(m1) = fs::metadata(path) else {
        return false;
    };
    let s1 = m1.len();
    if s1 == 0 {
        return false;
    }
    thread::sleep(Duration::from_millis(wait_ms));
    let Ok(m2) = fs::metadata(path) else {
        return false;
    };
    m2.len() == s1
}

pub fn find_zablind_assets() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.to_path_buf());
            candidates.push(exe_dir.join("zablind_main"));
            let mut cur = exe_dir.to_path_buf();
            for _ in 0..4 {
                if let Some(p) = cur.parent() {
                    candidates.push(p.to_path_buf());
                    candidates.push(p.join("zablind_main"));
                    cur = p.to_path_buf();
                } else {
                    break;
                }
            }
        }
    }
    let local_z = get_local_appdata().join("Zablind");
    candidates.push(local_z.join("zablind_main"));
    candidates.push(local_z);

    for cand in candidates {
        let cfg = cand.join("zablind").join("config.js");
        let wrapper = cand.join("preload-wrapper.js");
        if cfg.is_file() && wrapper.is_file() {
            return Some(cand);
        }
    }
    None
}

pub fn get_local_version(asset_source: &Path) -> Option<String> {
    let cfg_path = asset_source.join("zablind").join("config.js");
    let text = fs::read_to_string(cfg_path).ok()?;
    extract_config_version(&text)
}

fn collect_recursive(
    root: &Path,
    base: &Path,
    out: &mut HashMap<String, FilePayload>,
) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "__pycache__" || name.ends_with(".pyc") || name.ends_with(".tmp") {
            continue;
        }
        if p.is_dir() {
            collect_recursive(&p, base, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(base) {
                let rel_unix = rel.to_string_lossy().replace('\\', "/");
                out.insert(
                    format!("main-dist/zablind/{rel_unix}"),
                    FilePayload::FilePath(p),
                );
            }
        }
    }
}

pub fn collect_zablind_assets(asset_source: &Path) -> HashMap<String, FilePayload> {
    let mut files = HashMap::new();
    let wrapper = asset_source.join("preload-wrapper.js");
    if wrapper.is_file() {
        files.insert(
            "main-dist/preload-wrapper.js".to_string(),
            FilePayload::FilePath(wrapper),
        );
    }
    let popup = asset_source.join("html").join("popup-viewer.html");
    if popup.is_file() {
        files.insert(
            "main-dist/html/popup-viewer.html".to_string(),
            FilePayload::FilePath(popup),
        );
    }
    let zablind_sub = asset_source.join("zablind");
    if zablind_sub.is_dir() {
        collect_recursive(&zablind_sub, &zablind_sub, &mut files);
    }
    files
}

pub fn is_updater_running(zalo_dir: Option<&Path>, latest_version_dir: Option<&Path>) -> bool {
    let target_names = [
        "update.exe",
        "squirrel.exe",
        "installer.exe",
        "__installer.exe",
        "elevate.exe",
    ];
    for p in list_processes() {
        if p.name_lower.starts_with("zalosetup") {
            return true;
        }
        if !target_names.contains(&p.name_lower.as_str()) {
            continue;
        }
        let exe = get_process_image_path(p.pid)
            .unwrap_or_default()
            .to_lowercase();
        let cmd = get_process_cmdline(p.pid)
            .unwrap_or_default()
            .to_lowercase();
        if matches!(p.name_lower.as_str(), "update.exe" | "squirrel.exe")
            && (exe.contains("zalo")
                || (cmd.contains("--meta-file")
                    && cmd.contains("update_meta.json")
                    && cmd.contains("zalo")))
        {
            return true;
        }
        if matches!(
            p.name_lower.as_str(),
            "installer.exe" | "__installer.exe" | "elevate.exe"
        ) && (exe.contains("zalo-updater")
            || exe.contains("zalo")
            || cmd.contains("zalo-updater")
            || (cmd.contains("--updated") && cmd.contains("zalo"))
            || (cmd.contains("--meta-file")
                && cmd.contains("update_meta.json")
                && cmd.contains("zalo")))
        {
            return true;
        }
    }

    let zdir = zalo_dir
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| get_local_appdata().join("Programs").join("Zalo"));
    if let Ok(entries) = fs::read_dir(&zdir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.ends_with(".tmp") && entry.path().is_dir() {
                return true;
            }
        }
    }
    if let Some(lv) = latest_version_dir {
        if lv.join("resources").join("app.asar_safe").exists() {
            return true;
        }
    }
    false
}

fn find_latest_zalo_version_dir(zalo_dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(zalo_dir).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|s| s.starts_with("Zalo-"))
        })
        .collect();
    if dirs.is_empty() {
        return None;
    }
    dirs.sort_by(|a, b| {
        let va = parse_ver_tuple(a.file_name().unwrap_or_default().to_str().unwrap_or(""));
        let vb = parse_ver_tuple(b.file_name().unwrap_or_default().to_str().unwrap_or(""));
        va.cmp(&vb)
    });
    dirs.pop()
}

pub fn run_zalo_patch(handler: Option<&Arc<CallHandler>>, is_patch_once: bool) -> bool {
    let _guard = if is_patch_once {
        match PATCH_LOCK.lock() {
            Ok(g) => g,
            Err(_) => return false,
        }
    } else {
        match PATCH_LOCK.try_lock() {
            Ok(g) => g,
            Err(_) => {
                println!("[PATCHER] Another patch run already in progress. Skipping.");
                return false;
            }
        }
    };

    LAST_PATCH_BLOCKED_BY_INTEGRITY.store(false, Ordering::Release);
    let local_appdata = get_local_appdata();
    let zalo_dir = local_appdata.join("Programs").join("Zalo");

    if is_updater_running(Some(&zalo_dir), None) {
        println!("[PATCHER] Zalo updater running. Postponing patch.");
        return false;
    }
    if !zalo_dir.is_dir() {
        return false;
    }
    let Some(latest_version_dir) = find_latest_zalo_version_dir(&zalo_dir) else {
        return false;
    };
    if is_updater_running(Some(&zalo_dir), Some(&latest_version_dir)) {
        println!("[PATCHER] Zalo staging detected. Postponing patch.");
        return false;
    }

    let zalo_binary = latest_version_dir.join("Zalo.exe");
    let bin_ok = fs::metadata(&zalo_binary).map(|m| m.len() > 0).unwrap_or(false);
    if !bin_ok {
        println!("[PATCHER] Missing Zalo.exe in latest version dir. Postponing.");
        return false;
    }

    let resources_dir = latest_version_dir.join("resources");
    let active_asar = resources_dir.join("app.asar");
    let backup_asar = resources_dir.join("app.asar.bak");

    if has_asar_integrity_protection(&zalo_binary) {
        LAST_PATCH_BLOCKED_BY_INTEGRITY.store(true, Ordering::Release);
        println!("[PATCHER] Detected ELECTRONASAR integrity protection in Zalo.exe.");
        if backup_asar.is_file() && is_valid_clean_asar(&backup_asar) {
            kill_zalo_processes();
            let _ = remove_readonly_and_delete(&active_asar);
            let _ = robust_copy_file(&backup_asar, &active_asar);
            let backup_unpacked = resources_dir.join("app.asar.bak.unpacked");
            let active_unpacked = resources_dir.join("app.asar.unpacked");
            if backup_unpacked.is_dir() {
                let _ = remove_readonly_and_delete(&active_unpacked);
                let _ = copy_dir_recursive(&backup_unpacked, &active_unpacked);
            }
        }
        if let Some(h) = handler {
            h.speak(
                "Phiên bản Zalo mới đã khóa kiểm tra toàn vẹn nên Zablind không thể cài đè. Vui lòng hạ về bản Zalo cũ hơn để sử dụng.",
                Some("vi"),
                true,
            );
        }
        return false;
    }

    if !active_asar.is_file() {
        return false;
    }
    if !is_file_stable(&active_asar, 500) {
        println!("[PATCHER] app.asar still being written. Postponing.");
        return false;
    }

    let Some(assets_source) = find_zablind_assets() else {
        println!("[PATCHER] Zablind assets not found!");
        return false;
    };

    let mut should_patch = false;
    if !backup_asar.is_file() {
        if is_valid_clean_asar(&active_asar) {
            should_patch = true;
        } else {
            return false;
        }
    } else {
        let local_v = get_local_version(&assets_source);
        let patched_config = read_file_from_asar(&active_asar, "main-dist/zablind/config.js");
        let active_main_js = read_file_from_asar(&active_asar, "main-dist/main.js");
        let is_active_patched = patched_config.is_some()
            || active_main_js
                .as_ref()
                .is_some_and(|b| b.windows(18).any(|w| w == b"preload-wrapper.js"));

        if !is_active_patched {
            if !is_valid_clean_asar(&active_asar) {
                return false;
            }
            println!("[PATCHER] Fresh clean app.asar detected; refreshing backup.");
            let _ = remove_readonly_and_delete(&backup_asar);
            let _ = remove_readonly_and_delete(&resources_dir.join("app.asar.bak.unpacked"));
            should_patch = true;
        } else {
            let patched_v = patched_config.as_ref().and_then(|bytes| {
                let s = String::from_utf8_lossy(bytes);
                extract_config_version(&s)
            });
            if is_patch_once || patched_v.is_none() || patched_v != local_v {
                println!(
                    "[PATCHER] Re-patching required (patched={:?}, local={:?}, force={}).",
                    patched_v, local_v, is_patch_once
                );
                should_patch = true;
            }
        }
    }

    if should_patch {
        if !backup_asar.is_file() {
            if !is_valid_clean_asar(&active_asar) {
                return false;
            }
            if let Err(e) = backup_original_asar(&resources_dir) {
                println!("[PATCHER] Backup failed: {e}");
                return false;
            }
        }

        let source_clean = if backup_asar.is_file() {
            &backup_asar
        } else {
            &active_asar
        };
        if !is_valid_clean_asar(source_clean) {
            println!("[PATCHER] Source clean ASAR invalid.");
            return false;
        }

        let files_to_add = collect_zablind_assets(&assets_source);
        let mut files_to_patch: HashMap<String, Vec<u8>> = HashMap::new();

        if let Some(orig_main) = read_file_from_asar(source_clean, "main-dist/main.js") {
            let s = String::from_utf8_lossy(&orig_main);
            let patched = if s.contains("preload-render.js") {
                s.replace("preload-render.js", "preload-wrapper.js")
            } else {
                s.to_string()
            };
            files_to_patch.insert("main-dist/main.js".to_string(), patched.into_bytes());
        }

        if let Some(orig_boot) = read_file_from_asar(source_clean, "bootstrap.js") {
            let s = String::from_utf8_lossy(&orig_boot);
            let patched = if !s.contains("zablind/modules/call-service.js") {
                let patch_block = "function bootstrap() {\n  try {\n    require('./main-dist/zablind/modules/call-service.js');\n  } catch (e) {\n    console.error('Failed to load Zablind Call Service in main process:', e);\n  }";
                s.replacen("function bootstrap() {", patch_block, 1)
            } else {
                s.to_string()
            };
            files_to_patch.insert("bootstrap.js".to_string(), patched.into_bytes());
        }

        let temp_asar =
            get_system_temp_dir().join(format!("app.asar.patched_{}", std::process::id()));
        let temp_unpacked =
            get_system_temp_dir().join(format!("app.asar.patched_{}.unpacked", std::process::id()));
        let _ = remove_readonly_and_delete(&temp_asar);
        let _ = remove_readonly_and_delete(&temp_unpacked);

        if let Err(e) = stream_patch_asar(source_clean, &temp_asar, &files_to_patch, &files_to_add) {
            println!("[PATCHER] stream_patch_asar failed: {e}");
            let _ = remove_readonly_and_delete(&temp_asar);
            let _ = remove_readonly_and_delete(&temp_unpacked);
            return false;
        }

        if !is_valid_clean_asar(&temp_asar) {
            println!("[PATCHER] Generated ASAR failed integrity check!");
            let _ = remove_readonly_and_delete(&temp_asar);
            let _ = remove_readonly_and_delete(&temp_unpacked);
            return false;
        }

        if is_updater_running(Some(&zalo_dir), Some(&latest_version_dir)) {
            let _ = remove_readonly_and_delete(&temp_asar);
            let _ = remove_readonly_and_delete(&temp_unpacked);
            return false;
        }

        PATCHING_IN_PROGRESS.store(true, Ordering::Release);
        if let Some(h) = handler {
            h.speak(
                "Zablind đang nâng cấp và vá Zalo. Vui lòng chờ trong giây lát.",
                Some("vi"),
                true,
            );
        }

        kill_zalo_processes();

        let active_unpacked = resources_dir.join("app.asar.unpacked");
        let backup_unpacked = resources_dir.join("app.asar.bak.unpacked");

        let swap_res: Result<(), String> = (|| {
            robust_copy_file(&temp_asar, &active_asar).map_err(|e| e.to_string())?;
            if temp_unpacked.is_dir() {
                robust_copy_tree(&temp_unpacked, &active_unpacked).map_err(|e| e.to_string())?;
            }
            Ok(())
        })();

        let _ = remove_readonly_and_delete(&temp_asar);
        let _ = remove_readonly_and_delete(&temp_unpacked);

        if let Err(e) = swap_res {
            println!("[PATCHER] Error swapping ASAR: {e}. Restoring backup...");
            if backup_asar.is_file() {
                let _ = robust_copy_file(&backup_asar, &active_asar);
            }
            if backup_unpacked.is_dir() {
                let _ = robust_copy_tree(&backup_unpacked, &active_unpacked);
            }
            PATCHING_IN_PROGRESS.store(false, Ordering::Release);
            return false;
        }

        if let Some(h) = handler {
            h.speak(
                "Đã vá Zalo thành công. Đang khởi động lại Zalo.",
                Some("vi"),
                true,
            );
        }

        // Remove cached auto-updater installers so Zalo stays pinned on 26.11.12
        let updater_cache = local_appdata.join("zalo-updater");
        if let Ok(entries) = fs::read_dir(updater_cache) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
                {
                    let _ = fs::remove_file(&p);
                }
            }
        }

        relaunch_zalo(&zalo_dir, &latest_version_dir);
        PATCHING_IN_PROGRESS.store(false, Ordering::Release);
        return true;
    } else {
        println!("[PATCHER] Zalo is already patched and up to date.");
        if is_patch_once {
            PATCHING_IN_PROGRESS.store(true, Ordering::Release);
            kill_zalo_processes();
            relaunch_zalo(&zalo_dir, &latest_version_dir);
            PATCHING_IN_PROGRESS.store(false, Ordering::Release);
        }
        return true;
    }
}

fn relaunch_zalo(zalo_dir: &Path, latest_version_dir: &Path) {
    let root_zalo = zalo_dir.join("Zalo.exe");
    let ver_zalo = latest_version_dir.join("Zalo.exe");
    let (exe, cwd) = if root_zalo.is_file() {
        (root_zalo, zalo_dir.to_path_buf())
    } else if ver_zalo.is_file() {
        (ver_zalo, latest_version_dir.to_path_buf())
    } else {
        return;
    };
    let _ = start_zalo_unelevated(&exe, &cwd);
}

pub fn cleanup_old_executable() {
    if let Ok(cur) = std::env::current_exe() {
        let mut s = cur.into_os_string();
        s.push(".old");
        let old = PathBuf::from(s);
        if old.is_file() {
            let _ = fs::remove_file(old);
        }
    }
}

pub fn register_startup() {
    remove_legacy_startup_reg();
}

pub fn get_latest_github_release() -> Option<(String, String)> {
    let cb = now_secs();
    let proxy_url = format!(
        "https://ghfast.top/https://raw.githubusercontent.com/oceanondawave/zablind/main/docs/version.json?cb={cb}"
    );
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) ZablindUpdater";
    if let Ok(text) = get_text(&proxy_url, ua, None, 10) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
            let raw_ver = val.get("version").and_then(|v| v.as_str()).unwrap_or("");
            let zip_url = val.get("zipUrl").and_then(|v| v.as_str()).unwrap_or("");
            if !raw_ver.is_empty() && !zip_url.is_empty() {
                let tag = if raw_ver.starts_with('v') || raw_ver.starts_with('V') {
                    raw_ver.to_string()
                } else {
                    format!("v{raw_ver}")
                };
                let rdate = val
                    .get("releaseDate")
                    .and_then(|v| v.as_str())
                    .unwrap_or("N/A");
                write_latest_release_cache(&tag, rdate);
                return Some((tag, zip_url.to_string()));
            }
        }
    }

    let api_url = "https://api.github.com/repos/oceanondawave/zablind/releases/latest";
    if let Ok(text) = get_text(api_url, ua, None, 10) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
            let tag = val.get("tag_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut zip_url = String::new();
            if let Some(assets) = val.get("assets").and_then(|v| v.as_array()) {
                for a in assets {
                    if let Some(name) = a.get("name").and_then(|v| v.as_str()) {
                        if name.ends_with(".zip") {
                            if let Some(u) = a.get("browser_download_url").and_then(|v| v.as_str()) {
                                zip_url = u.to_string();
                                break;
                            }
                        }
                    }
                }
            }
            if zip_url.is_empty() {
                if let Some(u) = val.get("zipball_url").and_then(|v| v.as_str()) {
                    zip_url = u.to_string();
                }
            }
            if !tag.is_empty() && !zip_url.is_empty() {
                write_latest_release_cache(&tag, "N/A");
                return Some((tag, zip_url));
            }
        }
    }
    None
}

fn write_latest_release_cache(tag: &str, release_date: &str) {
    let dir = get_local_appdata().join("Zablind");
    let _ = fs::create_dir_all(&dir);
    let info_path = dir.join("zablind_latest_release.json");
    let obj = serde_json::json!({
        "version": tag,
        "releaseDate": release_date,
        "checkedAt": now_secs().to_string(),
    });
    if let Ok(s) = serde_json::to_string_pretty(&obj) {
        let _ = fs::write(info_path, s);
    }
}

pub fn perform_self_update(zip_url: &str, handler: &Arc<CallHandler>, close_mutex_cb: impl FnOnce()) {
    PATCHING_IN_PROGRESS.store(true, Ordering::Release);
    handler.speak("Zablind đang tải bản cập nhật mới...", Some("vi"), true);

    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) ZablindUpdater";
    let zip_path = get_system_temp_dir().join("zablind_update.zip");
    let proxy_url = format!("https://ghfast.top/{zip_url}?cb={}", now_secs());

    let mut downloaded = download_file_with_progress(&proxy_url, ua, None, &zip_path, 5, |_, _| {}).is_ok();
    if !downloaded {
        downloaded = download_file_with_progress(zip_url, ua, None, &zip_path, 15, |_, _| {}).is_ok();
    }
    if !downloaded {
        PATCHING_IN_PROGRESS.store(false, Ordering::Release);
        return;
    }

    let extract_dir = get_system_temp_dir().join("zablind_extract");
    let _ = remove_readonly_and_delete(&extract_dir);
    if extract_zip_to_dir(&zip_path, &extract_dir).is_err() {
        PATCHING_IN_PROGRESS.store(false, Ordering::Release);
        return;
    }

    let mut source_dir = extract_dir.clone();
    if let Ok(entries) = fs::read_dir(&extract_dir) {
        let items: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        if items.len() == 1 && items[0].is_dir() {
            source_dir = items[0].clone();
        }
    }

    let has_binary = source_dir.join("ZablindCallHandler.exe").is_file();
    if has_binary {
        if let Ok(cur_exe) = std::env::current_exe() {
            let exe_dir = cur_exe.parent().unwrap_or(Path::new(".")).to_path_buf();
            let mut old_s = cur_exe.clone().into_os_string();
            old_s.push(".old");
            let old_exe = PathBuf::from(old_s);
            let _ = fs::remove_file(&old_exe);
            if fs::rename(&cur_exe, &old_exe).is_ok() {
                if let Ok(entries) = fs::read_dir(&source_dir) {
                    for e in entries.flatten() {
                        let sp = e.path();
                        let dp = exe_dir.join(e.file_name());
                        if sp.is_dir() {
                            let _ = robust_copy_tree(&sp, &dp);
                        } else {
                            let _ = robust_copy_file(&sp, &dp);
                        }
                    }
                }
                handler.speak("Cập nhật hoàn tất. Đang khởi động lại dịch vụ.", Some("vi"), false);
                close_mutex_cb();
                let new_exe = exe_dir.join("ZablindCallHandler.exe");
                if new_exe.is_file() {
                    let mut cmd = Command::new(&new_exe);
                    cmd.current_dir(&exe_dir);
                    cmd.env_clear();
                    for (k, v) in get_clean_env() {
                        cmd.env(k, v);
                    }
                    let _ = cmd.spawn();
                    std::process::exit(0);
                }
            }
        }
    } else {
        if let Some(assets_dir) = find_zablind_assets() {
            let _ = copy_dir_recursive(&source_dir, &assets_dir);
        }
        run_zalo_patch(Some(handler), false);
    }

    PATCHING_IN_PROGRESS.store(false, Ordering::Release);
}

pub fn check_for_updates_manually(handler: Arc<CallHandler>) {
    thread::spawn(move || {
        handler.speak("Đang kiểm tra cập nhật Zablind...", Some("vi"), true);
        let Some(assets) = find_zablind_assets() else {
            handler.speak("Không tìm thấy các tệp tin Zablind trên máy tính này.", Some("vi"), false);
            return;
        };
        let local_v = get_local_version(&assets).unwrap_or_else(|| "0.0.0".to_string());
        if let Some((remote_tag, zip_url)) = get_latest_github_release() {
            if is_new_version(&local_v, &remote_tag) {
                handler.speak(
                    &format!("Có phiên bản mới {remote_tag}. Bắt đầu cập nhật."),
                    Some("vi"),
                    false,
                );
                perform_self_update(&zip_url, &handler, || {});
            } else {
                handler.speak("Zablind đã được cập nhật phiên bản mới nhất.", Some("vi"), false);
            }
        } else {
            handler.speak("Không thể kết nối tới máy chủ cập nhật.", Some("vi"), false);
        }
    });
}

pub fn start_updater_thread(handler: Arc<CallHandler>) {
    thread::Builder::new()
        .name("AutoUpdater".to_string())
        .spawn(move || {
            thread::sleep(Duration::from_secs(10));
            let Some(assets) = find_zablind_assets() else {
                return;
            };
            let local_v = get_local_version(&assets).unwrap_or_else(|| "0.0.0".to_string());
            if let Some((remote_tag, zip_url)) = get_latest_github_release() {
                if is_new_version(&local_v, &remote_tag) {
                    perform_self_update(&zip_url, &handler, || {});
                }
            }
        })
        .ok();
}

pub fn start_update_request_checker(handler: Arc<CallHandler>) {
    thread::Builder::new()
        .name("UpdateReqChecker".to_string())
        .spawn(move || {
            let req_file = get_zablind_dir().join("zablind_update_request.json");
            loop {
                if req_file.is_file() {
                    let _ = fs::remove_file(&req_file);
                    check_for_updates_manually(Arc::clone(&handler));
                }
                thread::sleep(Duration::from_secs(1));
            }
        })
        .ok();
}

pub fn start_zalo_patcher_thread(handler: Arc<CallHandler>) {
    thread::Builder::new()
        .name("ZaloPatcher".to_string())
        .spawn(move || {
            thread::sleep(Duration::from_secs(3));
            let _ = run_zalo_patch(Some(&handler), false);
        })
        .ok();
}

pub fn start_ram_optimizer_thread(handler: Arc<CallHandler>) {
    thread::Builder::new()
        .name("RamOptimizer".to_string())
        .spawn(move || {
            let trim_all = |only_if_bg: bool| {
                if handler.call_active_flag.load(Ordering::Relaxed)
                    || handler.incoming_flag.load(Ordering::Relaxed)
                {
                    return;
                }
                let self_pid = std::process::id();
                let mut pids = find_pids_by_name("zalo.exe");
                pids.extend(find_pids_by_name("zaloexecutable.exe"));
                pids.extend(find_pids_by_name("zablindcallhandler.exe"));
                pids.push(self_pid);

                if only_if_bg {
                    unsafe {
                        let fg: HWND = GetForegroundWindow();
                        if !fg.0.is_null() {
                            let mut fg_pid = 0u32;
                            GetWindowThreadProcessId(fg, Some(&mut fg_pid));
                            if fg_pid != self_pid && pids.contains(&fg_pid) {
                                return;
                            }
                        }
                    }
                }
                trim_working_set(&pids);
            };

            thread::sleep(Duration::from_secs(14));
            trim_all(false);
            loop {
                thread::sleep(Duration::from_secs(25));
                trim_all(true);
            }
        })
        .ok();
}

pub fn start_watchdog_thread(handler: Arc<CallHandler>) {
    thread::Builder::new()
        .name("Watchdog".to_string())
        .spawn(move || {
            let mut zalo_was_running = false;
            let heartbeat_file = get_zablind_dir().join("zablind_heartbeat.json");
            let mut candidates = vec![heartbeat_file.clone()];
            let local_sibling = get_local_appdata().join("Zablind").join("zablind_heartbeat.json");
            if local_sibling != heartbeat_file {
                candidates.push(local_sibling);
            }

            let crash_log = if Path::new("C:/Projects/zablind").exists() {
                PathBuf::from("C:/Projects/zablind/zablind_crash.log")
            } else {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.join("zablind_crash.log")))
                    .unwrap_or_else(|| get_zablind_dir().join("zablind_crash.log"))
            };

            loop {
                let zalo_is_running = is_process_running(&["zalo.exe", "zaloexecutable.exe"]);
                if zalo_is_running && !zalo_was_running {
                    let mut handshake_ok = false;
                    let mut error_msg: Option<String> = None;

                    if let Ok(raw) = fs::read_to_string(&heartbeat_file) {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                            let ts_s = v.get("timestamp").and_then(|x| x.as_f64()).unwrap_or(0.0) / 1000.0;
                            if v.get("status").and_then(|x| x.as_str()) == Some("ok")
                                && (now_secs() as f64 - ts_s) < 60.0
                            {
                                handshake_ok = true;
                            }
                        }
                        if !handshake_ok {
                            let _ = fs::remove_file(&heartbeat_file);
                        }
                    }

                    let start = std::time::Instant::now();
                    while !handshake_ok && start.elapsed() < Duration::from_secs(30) {
                        for hb in &candidates {
                            if let Ok(raw) = fs::read_to_string(hb) {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
                                    match v.get("status").and_then(|x| x.as_str()) {
                                        Some("ok") => {
                                            handshake_ok = true;
                                            break;
                                        }
                                        Some("error") => {
                                            error_msg = v
                                                .get("error")
                                                .and_then(|x| x.as_str())
                                                .map(|s| s.to_string());
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if handshake_ok || error_msg.is_some() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(500));
                    }

                    if !handshake_ok {
                        if PATCHING_IN_PROGRESS.load(Ordering::Acquire) || is_updater_running(None, None) {
                            zalo_was_running = zalo_is_running;
                            continue;
                        }
                        if error_msg.is_some() {
                            handler.speak(
                                "Cảnh báo. Zablind không tương thích với phiên bản Zalo này. Đã lưu nhật ký lỗi.",
                                Some("vi"),
                                true,
                            );
                        }
                        let report = format!(
                            "============================================================\nZABLIND CRASH REPORT (Rust)\nStatus: {}\n\n",
                            error_msg.as_deref().unwrap_or("Timeout waiting for heartbeat")
                        );
                        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&crash_log) {
                            use std::io::Write;
                            let _ = f.write_all(report.as_bytes());
                        }
                    }
                }
                zalo_was_running = zalo_is_running;
                thread::sleep(Duration::from_secs(2));
            }
        })
        .ok();
}
