pub mod assets {
    include!(concat!(env!("OUT_DIR"), "/bundled_assets.rs"));
}

use std::cmp::Ordering;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Security::Cryptography::{
    CertCloseStore, CertFindCertificateInStore, CertFreeCertificateContext, CertNameToStrW,
    CryptMsgClose, CryptMsgGetParam, CryptQueryObject, CERT_FIND_SUBJECT_CERT, CERT_INFO,
    CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED, CERT_QUERY_FORMAT_FLAG_BINARY,
    CERT_QUERY_OBJECT_FILE, CERT_X500_NAME_STR, CMSG_SIGNER_INFO, CMSG_SIGNER_INFO_PARAM,
    PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows::Win32::Security::WinTrust::{
    WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
    WTD_STATEACTION_VERIFY, WTD_UI_NONE,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
};

use zablind_core::asar::has_asar_integrity_protection;
use zablind_core::http::{download_file_with_progress, get_text};
use zablind_core::paths::{
    from_wide, get_appdata, get_clean_env, get_local_appdata, get_system_temp_dir,
    parse_ver_tuple, remove_readonly_and_delete, robust_copy_file, robust_copy_tree, to_wide,
};
use zablind_core::process::{
    remove_legacy_startup_reg, start_zalo_unelevated, stop_zalo_and_handler_processes,
};

pub const ZALO_COMPATIBLE_VERSION: &str = "26.11.12";
pub const ZALO_GITHUB_MIRROR_URL: &str =
    "https://github.com/oceanondawave/zablind/releases/download/v2.1.5/zalosetup-26-11-12.exe";
pub const ZALO_LEGACY_PAGE_URLS: &[(&str, &str)] = &[
    ("88362", "https://download.com.vn/download/zalo-83959?linkid=88362"),
    ("88286", "https://download.com.vn/download/zalo-83959?linkid=88286"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ZaloState {
    Missing,
    Locked,
    Outdated,
    Compatible,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallResult {
    Success,
    ZaloDownloadFailed,
    IntegrityLocked,
    Failed,
}

pub fn find_installed_zalo_state() -> (ZaloState, Option<String>, Option<PathBuf>) {
    let local_appdata = get_local_appdata();
    let zalo_base = local_appdata.join("Programs").join("Zalo");
    if !zalo_base.is_dir() {
        return (ZaloState::Missing, None, None);
    }

    let Ok(entries) = fs::read_dir(&zalo_base) else {
        return (ZaloState::Missing, None, None);
    };
    let mut subdirs: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|s| s.starts_with("Zalo-"))
        .collect();

    if subdirs.is_empty() {
        return (ZaloState::Missing, None, None);
    }

    subdirs.sort_by(|a, b| {
        parse_ver_tuple(a.trim_start_matches("Zalo-"))
            .cmp(&parse_ver_tuple(b.trim_start_matches("Zalo-")))
    });
    let latest_name = subdirs.pop().unwrap();
    let zalo_exe = zalo_base.join(&latest_name).join("Zalo.exe");
    let exe_ok = fs::metadata(&zalo_exe).map(|m| m.len() > 0).unwrap_or(false);
    if !exe_ok {
        return (ZaloState::Missing, None, None);
    }

    if has_asar_integrity_protection(&zalo_exe) {
        return (ZaloState::Locked, Some(latest_name), Some(zalo_exe));
    }

    let ver_tuple = parse_ver_tuple(latest_name.trim_start_matches("Zalo-"));
    let target_tuple = parse_ver_tuple(ZALO_COMPATIBLE_VERSION);
    if !ver_tuple.is_empty() && !target_tuple.is_empty() && ver_tuple < target_tuple {
        return (ZaloState::Outdated, Some(latest_name), Some(zalo_exe));
    }

    (ZaloState::Compatible, Some(latest_name), Some(zalo_exe))
}

/// Read PE ProductVersion via native Win32 version API (no PowerShell).
pub fn get_pe_product_version(exe_path: &Path) -> Option<String> {
    let wide = to_wide(&exe_path.to_string_lossy());
    unsafe {
        let mut handle = 0u32;
        let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), Some(&mut handle));
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if GetFileVersionInfoW(PCWSTR(wide.as_ptr()), handle, size, buf.as_mut_ptr() as *mut _)
            .is_err()
        {
            return None;
        }

        // First try StringFileInfo via translation table
        let trans_q = to_wide("\\VarFileInfo\\Translation");
        let mut trans_ptr: *mut c_void = std::ptr::null_mut();
        let mut trans_len = 0u32;
        if VerQueryValueW(
            buf.as_ptr() as *const _,
            PCWSTR(trans_q.as_ptr()),
            &mut trans_ptr,
            &mut trans_len,
        )
        .as_bool()
            && !trans_ptr.is_null()
            && trans_len >= 4
        {
            let langs = std::slice::from_raw_parts(trans_ptr as *const u16, 2);
            let sub = format!("\\StringFileInfo\\{:04x}{:04x}\\ProductVersion", langs[0], langs[1]);
            let sub_w = to_wide(&sub);
            let mut val_ptr: *mut c_void = std::ptr::null_mut();
            let mut val_len = 0u32;
            if VerQueryValueW(
                buf.as_ptr() as *const _,
                PCWSTR(sub_w.as_ptr()),
                &mut val_ptr,
                &mut val_len,
            )
            .as_bool()
                && !val_ptr.is_null()
                && val_len > 0
            {
                let sl = std::slice::from_raw_parts(val_ptr as *const u16, val_len as usize);
                let s = from_wide(sl).trim().to_string();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }

        // Fallback to VS_FIXEDFILEINFO
        let root_q = to_wide("\\");
        let mut ffi_ptr: *mut c_void = std::ptr::null_mut();
        let mut ffi_len = 0u32;
        if VerQueryValueW(
            buf.as_ptr() as *const _,
            PCWSTR(root_q.as_ptr()),
            &mut ffi_ptr,
            &mut ffi_len,
        )
        .as_bool()
            && !ffi_ptr.is_null()
            && ffi_len as usize >= std::mem::size_of::<VS_FIXEDFILEINFO>()
        {
            let ffi = &*(ffi_ptr as *const VS_FIXEDFILEINFO);
            let major = (ffi.dwProductVersionMS >> 16) & 0xFFFF;
            let minor = ffi.dwProductVersionMS & 0xFFFF;
            let build = (ffi.dwProductVersionLS >> 16) & 0xFFFF;
            let rev = ffi.dwProductVersionLS & 0xFFFF;
            return Some(format!("{major}.{minor}.{build}.{rev}"));
        }
        None
    }
}

/// Verify Authenticode trust and return signer X.500 Subject string via native Win32 Crypto APIs.
pub fn get_authenticode_signer_subject(exe_path: &Path) -> Option<String> {
    let wide = to_wide(&exe_path.to_string_lossy());
    unsafe {
        let mut file_info = WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: PCWSTR(wide.as_ptr()),
            ..Default::default()
        };
        let mut trust_data = WINTRUST_DATA {
            cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
            dwUIChoice: WTD_UI_NONE,
            fdwRevocationChecks: WTD_REVOKE_NONE,
            dwUnionChoice: WTD_CHOICE_FILE,
            Anonymous: WINTRUST_DATA_0 {
                pFile: &mut file_info,
            },
            dwStateAction: WTD_STATEACTION_VERIFY,
            ..Default::default()
        };
        let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let status = WinVerifyTrust(
            HWND::default(),
            &mut action,
            &mut trust_data as *mut _ as *mut c_void,
        );
        trust_data.dwStateAction = WTD_STATEACTION_CLOSE;
        let _ = WinVerifyTrust(
            HWND::default(),
            &mut action,
            &mut trust_data as *mut _ as *mut c_void,
        );
        if status != 0 {
            return None;
        }

        let mut store = windows::Win32::Security::Cryptography::HCERTSTORE::default();
        let mut msg: *mut c_void = std::ptr::null_mut();
        if CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide.as_ptr() as *const _,
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            None,
            None,
            None,
            Some(&mut store),
            Some(&mut msg),
            None,
        )
        .is_err()
        {
            return None;
        }

        let mut signer_len = 0u32;
        let _ = CryptMsgGetParam(msg, CMSG_SIGNER_INFO_PARAM, 0, None, &mut signer_len);
        let mut subject = None;
        if signer_len > 0 {
            let mut signer_buf = vec![0u8; signer_len as usize];
            if CryptMsgGetParam(
                msg,
                CMSG_SIGNER_INFO_PARAM,
                0,
                Some(signer_buf.as_mut_ptr() as *mut _),
                &mut signer_len,
            )
            .is_ok()
            {
                let signer_info = &*(signer_buf.as_ptr() as *const CMSG_SIGNER_INFO);
                let mut cert_info = CERT_INFO {
                    Issuer: signer_info.Issuer,
                    SerialNumber: signer_info.SerialNumber,
                    ..Default::default()
                };
                let cert_ctx = CertFindCertificateInStore(
                    store,
                    X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                    0,
                    CERT_FIND_SUBJECT_CERT,
                    Some(&mut cert_info as *mut _ as *const c_void),
                    None,
                );
                if !cert_ctx.is_null() {
                    let mut name_buf = [0u16; 512];
                    let chars = CertNameToStrW(
                        X509_ASN_ENCODING,
                        &(*(*cert_ctx).pCertInfo).Subject,
                        CERT_X500_NAME_STR,
                        Some(&mut name_buf),
                    );
                    if chars > 0 {
                        subject = Some(from_wide(&name_buf[..(chars as usize).min(name_buf.len())]));
                    }
                    let _ = CertFreeCertificateContext(Some(cert_ctx));
                }
            }
        }

        let _ = CryptMsgClose(Some(msg));
        let _ = CertCloseStore(store, 0);
        subject
    }
}

/// Verify downloaded installer is >= 50 MB, VNG-signed (Authenticode valid), and <= 26.11.12.
pub fn verify_vng_zalo_installer(exe_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(exe_path) else {
        return false;
    };
    if meta.len() < 50 * 1024 * 1024 {
        println!("[INSTALLER] Zalo setup size check failed ({} bytes).", meta.len());
        return false;
    }

    let Some(subject) = get_authenticode_signer_subject(exe_path) else {
        println!("[INSTALLER] Authenticode verification failed.");
        return false;
    };
    if !subject.to_ascii_uppercase().contains("VNG GROUP JSC") {
        println!("[INSTALLER] Unexpected signer subject: {subject}");
        return false;
    }

    let Some(ver_str) = get_pe_product_version(exe_path) else {
        println!("[INSTALLER] Could not read PE ProductVersion.");
        return false;
    };
    let ver_tuple = parse_ver_tuple(&ver_str);
    if ver_tuple.len() < 3 {
        println!("[INSTALLER] Invalid ProductVersion format: {ver_str}");
        return false;
    }
    let cmp_prefix = (ver_tuple[0], ver_tuple[1], ver_tuple[2]);
    if cmp_prefix > (26, 11, 12) {
        println!("[INSTALLER] Downloaded installer version unsupported: {ver_str}");
        return false;
    }

    println!("[INSTALLER] Verified VNG-signed Zalo setup v{ver_str} (Subject: {subject})");
    true
}

pub fn extract_downloadurl_for_linkid(html: &str, link_id: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("linkid=\"{}\"", link_id.to_ascii_lowercase());
    let needle_sq = format!("linkid='{}'", link_id.to_ascii_lowercase());

    let mut idx = 0usize;
    while let Some(a_start) = lower[idx..].find("<a") {
        let abs_start = idx + a_start;
        let Some(a_end_rel) = lower[abs_start..].find('>') else {
            break;
        };
        let abs_end = abs_start + a_end_rel + 1;
        let tag_lower = &lower[abs_start..abs_end];
        let tag_orig = &html[abs_start..abs_end];

        if tag_lower.contains(&needle) || tag_lower.contains(&needle_sq) {
            if let Some(url) = extract_attr_value(tag_orig, "downloadurl") {
                return Some(url);
            }
        }
        idx = abs_end;
    }

    // Fallback: any downloadurl="https://..."
    if let Some(pos) = lower.find("downloadurl=") {
        let rest = &html[pos..];
        if let Some(u) = extract_attr_value(rest, "downloadurl") {
            if u.starts_with("https://") {
                return Some(u);
            }
        }
    }
    None
}

fn extract_attr_value(snippet: &str, attr_name: &str) -> Option<String> {
    let lower = snippet.to_ascii_lowercase();
    let pat = format!("{attr_name}=");
    let pos = lower.find(&pat)?;
    let after = snippet[pos + pat.len()..].trim_start();
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

pub fn resolve_compatible_zalo_download_candidates() -> Vec<(String, String)> {
    let mut candidates = Vec::new();
    let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64)";
    for (link_id, page_url) in ZALO_LEGACY_PAGE_URLS {
        if let Ok(html) = get_text(page_url, ua, None, 20) {
            if let Some(matched) = extract_downloadurl_for_linkid(&html, link_id) {
                candidates.push((matched, (*page_url).to_string()));
            }
        }
    }
    candidates.push((
        ZALO_GITHUB_MIRROR_URL.to_string(),
        "https://github.com/oceanondawave/zablind/releases/tag/v2.1.5".to_string(),
    ));
    candidates
}

pub fn reset_zalo_downgrade_version_markers() {
    let dirs = [get_appdata(), get_local_appdata()];
    for base in dirs {
        let cfg_path = base.join("ZaloData").join("config.json");
        if !cfg_path.is_file() {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&cfg_path) else {
            continue;
        };
        let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let major_gt_6 = val
            .get("major_version")
            .and_then(|v| v.as_f64())
            .is_some_and(|n| n > 6.0);
        if major_gt_6 {
            if let Some(obj) = val.as_object_mut() {
                obj.remove("major_version");
                obj.remove("db_version");
            }
            if let Ok(out) = serde_json::to_string_pretty(&val) {
                let _ = fs::write(&cfg_path, out);
                println!(
                    "[INSTALLER] Cleared downgrade version markers in {}",
                    cfg_path.display()
                );
            }
        }
    }
}

pub fn download_and_install_compatible_zalo(status_cb: &(dyn Fn(&str) + Sync)) -> bool {
    let cached_setup = get_system_temp_dir().join(format!("ZaloSetup-{ZALO_COMPATIBLE_VERSION}-zablind.exe"));
    if !verify_vng_zalo_installer(&cached_setup) {
        let _ = fs::remove_file(&cached_setup);
        status_cb(&format!(
            "Đang tìm liên kết tải Zalo {ZALO_COMPATIBLE_VERSION}..."
        ));
        let candidates = resolve_compatible_zalo_download_candidates();
        if candidates.is_empty() {
            return false;
        }

        let part_file = PathBuf::from(format!("{}.part", cached_setup.display()));
        let mut downloaded_ok = false;
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64)";

        for (dl_url, ref_url) in candidates {
            let _ = fs::remove_file(&part_file);
            status_cb(&format!("Đang tải Zalo {ZALO_COMPATIBLE_VERSION} (0%)..."));
            let mut last_milestone = 0u64;
            let dl_res = download_file_with_progress(
                &dl_url,
                ua,
                Some(&ref_url),
                &part_file,
                120,
                |downloaded, total| {
                    if total > 0 {
                        let pct = downloaded * 100 / total;
                        let milestone = (pct / 25) * 25;
                        if milestone >= 25 && milestone > last_milestone && milestone < 100 {
                            last_milestone = milestone;
                            status_cb(&format!(
                                "Đang tải Zalo {ZALO_COMPATIBLE_VERSION} ({milestone}%)..."
                            ));
                        }
                    }
                },
            );
            if dl_res.is_err() {
                let _ = fs::remove_file(&part_file);
                continue;
            }
            let _ = fs::remove_file(&cached_setup);
            if fs::rename(&part_file, &cached_setup).is_err() {
                let _ = fs::remove_file(&part_file);
                continue;
            }

            status_cb("Đang kiểm tra chữ ký an toàn của bộ cài Zalo...");
            if verify_vng_zalo_installer(&cached_setup) {
                downloaded_ok = true;
                break;
            }
            let _ = fs::remove_file(&cached_setup);
        }

        if !downloaded_ok {
            return false;
        }
    }

    status_cb(&format!("Đang cài đặt Zalo {ZALO_COMPATIBLE_VERSION}..."));
    stop_zalo_and_handler_processes();
    thread::sleep(Duration::from_millis(1000));

    let local_appdata = get_local_appdata();
    let zalo_base = local_appdata.join("Programs").join("Zalo");
    let updater_cache = local_appdata.join("zalo-updater");
    let _ = remove_readonly_and_delete(&zalo_base);
    let _ = remove_readonly_and_delete(&updater_cache);

    let run = Command::new(&cached_setup)
        .arg("/S")
        .creation_flags(0x08000000)
        .output();
    match run {
        Ok(out) => {
            println!("[INSTALLER] Zalo setup exited with {:?}", out.status.code());
        }
        Err(e) => {
            println!("[INSTALLER] Error running Zalo setup: {e}");
            return false;
        }
    }

    thread::sleep(Duration::from_secs(2));
    stop_zalo_and_handler_processes();
    thread::sleep(Duration::from_secs(1));
    reset_zalo_downgrade_version_markers();

    let (state_after, _, _) = find_installed_zalo_state();
    state_after == ZaloState::Compatible
}

pub fn install_zablind_core(status_cb: &(dyn Fn(&str) + Sync)) -> InstallResult {
    status_cb("Bắt đầu cài đặt...");
    let local_appdata = get_local_appdata();
    let target_dir = local_appdata.join("Programs").join("zablind_call");

    status_cb("Đang dừng các ứng dụng liên quan...");
    stop_zalo_and_handler_processes();
    thread::sleep(Duration::from_millis(1500));

    let (zalo_state, zalo_ver, _) = find_installed_zalo_state();
    match zalo_state {
        ZaloState::Missing => {
            status_cb(&format!("Chưa có Zalo. Đang tải Zalo {ZALO_COMPATIBLE_VERSION}..."));
            if !download_and_install_compatible_zalo(status_cb) {
                status_cb("Không thể tải hoặc cài Zalo tương thích!");
                return InstallResult::ZaloDownloadFailed;
            }
        }
        ZaloState::Locked => {
            status_cb(&format!(
                "Zalo hiện tại đã khóa chỉnh sửa. Đang tải về Zalo {ZALO_COMPATIBLE_VERSION}..."
            ));
            if !download_and_install_compatible_zalo(status_cb) {
                status_cb("Không thể tải hoặc cài Zalo tương thích!");
                return InstallResult::ZaloDownloadFailed;
            }
        }
        ZaloState::Outdated => {
            let zv = zalo_ver.unwrap_or_default();
            status_cb(&format!(
                "Zalo {zv} cũ hơn phiên bản hỗ trợ. Đang nâng lên Zalo {ZALO_COMPATIBLE_VERSION}..."
            ));
            if !download_and_install_compatible_zalo(status_cb) {
                status_cb("Không thể tải hoặc cài Zalo tương thích!");
                return InstallResult::ZaloDownloadFailed;
            }
        }
        ZaloState::Compatible => {}
    }

    reset_zalo_downgrade_version_markers();

    status_cb("Đang chuẩn bị thư mục cài đặt...");
    let _ = remove_readonly_and_delete(&target_dir);
    if fs::create_dir_all(&target_dir).is_err() {
        return InstallResult::Failed;
    }

    status_cb("Đang sao chép các tệp tin...");
    // Extract embedded native assets directly to %LOCALAPPDATA%\Programs\zablind_call
    if assets::CALL_HANDLER_EXE.is_empty() {
        return InstallResult::Failed;
    }
    let root_handler = target_dir.join("ZablindCallHandler.exe");
    let bin_handler = target_dir.join("zablind").join("bin").join("ZablindCallHandler.exe");
    if let Some(p) = bin_handler.parent() {
        let _ = fs::create_dir_all(p);
    }
    if fs::write(&root_handler, assets::CALL_HANDLER_EXE).is_err() {
        return InstallResult::Failed;
    }
    if fs::write(&bin_handler, assets::CALL_HANDLER_EXE).is_err() {
        return InstallResult::Failed;
    }
    if fs::write(target_dir.join("preload-wrapper.js"), assets::PRELOAD_WRAPPER_JS).is_err() {
        return InstallResult::Failed;
    }
    if fs::write(target_dir.join("popup-viewer.html"), assets::POPUP_VIEWER_HTML).is_err() {
        return InstallResult::Failed;
    }
    for (rel, bytes) in assets::ZABLIND_TREE_FILES {
        let dst = target_dir.join(rel.replace('/', "\\"));
        if let Some(p) = dst.parent() {
            let _ = fs::create_dir_all(p);
        }
        if fs::write(&dst, bytes).is_err() {
            return InstallResult::Failed;
        }
    }

    status_cb("Đang dọn dẹp hệ thống...");
    remove_legacy_startup_reg();

    status_cb("Đang vá và khởi động lại Zalo...");
    let mut cmd = Command::new(&root_handler);
    cmd.arg("patch-once")
        .current_dir(&target_dir)
        .creation_flags(0x08000000)
        .env_clear();
    for (k, v) in get_clean_env() {
        cmd.env(k, v);
    }
    match cmd.output() {
        Ok(res) => match res.status.code() {
            Some(0) => {
                status_cb("Hoàn tất cài đặt!");
                InstallResult::Success
            }
            Some(2) => {
                status_cb("Phiên bản Zalo mới chưa hỗ trợ!");
                InstallResult::IntegrityLocked
            }
            _ => {
                // Fallback: try launching Zalo directly if patch-once returned non-zero
                let zalo_exe = local_appdata.join("Programs").join("Zalo").join("Zalo.exe");
                if zalo_exe.is_file() {
                    if let Some(cwd) = zalo_exe.parent() {
                        let _ = start_zalo_unelevated(&zalo_exe, cwd);
                    }
                }
                InstallResult::Success
            }
        },
        Err(_) => InstallResult::Failed,
    }
}

pub fn uninstall_zablind_core(status_cb: &(dyn Fn(&str) + Sync)) -> bool {
    status_cb("Bắt đầu gỡ cài đặt...");

    status_cb("Đang dừng các ứng dụng liên quan...");
    stop_zalo_and_handler_processes();
    thread::sleep(Duration::from_millis(1500));

    status_cb("Đang dọn dẹp hệ thống...");
    remove_legacy_startup_reg();

    status_cb("Đang khôi phục các tệp tin gốc của Zalo...");
    let local_appdata = get_local_appdata();
    let zalo_base = local_appdata.join("Programs").join("Zalo");
    if zalo_base.is_dir() {
        if let Ok(entries) = fs::read_dir(&zalo_base) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().to_string();
                if !name.starts_with("Zalo-") {
                    continue;
                }
                let res_dir = p.join("resources");
                if !res_dir.is_dir() {
                    continue;
                }
                let active_asar = res_dir.join("app.asar");
                let backup_asar = res_dir.join("app.asar.bak");
                if backup_asar.is_file() {
                    let _ = remove_readonly_and_delete(&active_asar);
                    if robust_copy_file(&backup_asar, &active_asar).is_ok() {
                        let _ = remove_readonly_and_delete(&backup_asar);
                    }
                }
                let active_unpacked = res_dir.join("app.asar.unpacked");
                let backup_unpacked = res_dir.join("app.asar.bak.unpacked");
                if backup_unpacked.is_dir() {
                    let _ = remove_readonly_and_delete(&active_unpacked);
                    if robust_copy_tree(&backup_unpacked, &active_unpacked).is_ok() {
                        let _ = remove_readonly_and_delete(&backup_unpacked);
                    }
                }
            }
        }
    }

    status_cb("Đang xóa thư mục cài đặt...");
    let target_dir = local_appdata.join("Programs").join("zablind_call");
    let _ = remove_readonly_and_delete(&target_dir);

    status_cb("Đang khởi động lại Zalo...");
    let zalo_exe = zalo_base.join("Zalo.exe");
    if zalo_exe.is_file() {
        let _ = start_zalo_unelevated(&zalo_exe, &zalo_base);
    }

    status_cb("Hoàn tất gỡ cài đặt!");
    let _ = Ordering::Equal;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_downloadurl_for_linkid() {
        let html = r#"
            <a class="btn" linkid="88362" downloadurl="https://dl.example.com/ZaloSetup-26.11.12.exe">Download</a>
        "#;
        assert_eq!(
            extract_downloadurl_for_linkid(html, "88362").as_deref(),
            Some("https://dl.example.com/ZaloSetup-26.11.12.exe")
        );
    }

    #[test]
    fn test_embedded_assets_non_empty() {
        assert!(!assets::ZABLIND_VERSION.is_empty());
        assert!(assets::CALL_HANDLER_EXE.len() > 100_000);
        assert!(!assets::PRELOAD_WRAPPER_JS.is_empty());
        assert!(!assets::POPUP_VIEWER_HTML.is_empty());
        assert!(!assets::ZABLIND_TREE_FILES.is_empty());
    }

    #[test]
    fn test_verify_vng_zalo_installer_real_setup_and_invalid() {
        assert!(!verify_vng_zalo_installer(Path::new("C:\\Windows\\System32\\notepad.exe")));
        let valid_26_11_12 = get_system_temp_dir().join("ZaloSetup-26.11.12-zablind.exe");
        if valid_26_11_12.is_file() {
            assert!(
                verify_vng_zalo_installer(&valid_26_11_12),
                "Expected ZaloSetup-26.11.12-zablind.exe to pass native Authenticode + VNG + <=26.11.12 check"
            );
        }
        let locked_26_11_20 = Path::new("C:\\Users\\Ocean\\Downloads\\ZaloSetup-x64-26.11.20.exe");
        if locked_26_11_20.is_file() {
            assert!(
                !verify_vng_zalo_installer(locked_26_11_20),
                "Expected ZaloSetup-x64-26.11.20.exe to be rejected (> 26.11.12)"
            );
        }
    }
}
