use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

pub fn get_local_appdata() -> PathBuf {
    if let Ok(v) = std::env::var("LOCALAPPDATA") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    if let Ok(v) = std::env::var("USERPROFILE") {
        if !v.is_empty() {
            return PathBuf::from(v).join("AppData").join("Local");
        }
    }
    std::env::temp_dir()
}

pub fn get_appdata() -> PathBuf {
    if let Ok(v) = std::env::var("APPDATA") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    if let Ok(v) = std::env::var("USERPROFILE") {
        if !v.is_empty() {
            return PathBuf::from(v).join("AppData").join("Roaming");
        }
    }
    get_local_appdata()
}

pub fn get_system_temp_dir() -> PathBuf {
    if let Ok(up) = std::env::var("USERPROFILE") {
        let candidate = PathBuf::from(up).join("AppData").join("Local").join("Temp");
        if candidate.is_dir() {
            return candidate;
        }
    }
    std::env::temp_dir()
}

pub fn get_zablind_dir() -> PathBuf {
    if let Ok(up) = std::env::var("USERPROFILE") {
        if !up.is_empty() {
            let p = PathBuf::from(up).join("AppData").join("Local").join("Zablind");
            let _ = fs::create_dir_all(&p);
            return p;
        }
    }
    let p = get_local_appdata().join("Zablind");
    let _ = fs::create_dir_all(&p);
    p
}

pub fn parse_ver_tuple(ver: &str) -> Vec<u32> {
    let mut nums = Vec::new();
    let mut cur = String::new();
    for ch in ver.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(n) = cur.parse::<u32>() {
                nums.push(n);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        if let Ok(n) = cur.parse::<u32>() {
            nums.push(n);
        }
    }
    nums
}

pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let va = parse_ver_tuple(a);
    let vb = parse_ver_tuple(b);
    let max_len = va.len().max(vb.len());
    for i in 0..max_len {
        let xa = *va.get(i).unwrap_or(&0);
        let xb = *vb.get(i).unwrap_or(&0);
        match xa.cmp(&xb) {
            Ordering::Equal => continue,
            ord => return ord,
        }
    }
    Ordering::Equal
}

pub fn is_new_version(local_v: &str, remote_v: &str) -> bool {
    compare_versions(remote_v, local_v) == Ordering::Greater
}

pub fn extract_config_version(content: &str) -> Option<String> {
    let idx = content.find("version")?;
    let rest = &content[idx + "version".len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let quote = after_colon.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let inner = &after_colon[1..];
    let end = inner.find(quote)?;
    Some(inner[..end].to_string())
}

pub fn extract_show_console(content: &str) -> bool {
    if let Some(idx) = content.find("showCallHandlerConsole") {
        let rest = &content[idx + "showCallHandlerConsole".len()..];
        if let Some(colon) = rest.find(':') {
            let val = rest[colon + 1..].trim_start();
            return val.starts_with("true");
        }
    }
    false
}

pub fn get_clean_env() -> Vec<(String, String)> {
    let mut env_list: Vec<(String, String)> = Vec::new();
    let mut userprofile: Option<String> = None;

    for (k, v) in std::env::vars() {
        let ku = k.to_ascii_uppercase();
        if ku == "USERPROFILE" {
            userprofile = Some(v.clone());
        }
        if ku.starts_with("_MEIPASS")
            || ku.starts_with("_MEI")
            || ku.starts_with("_PYI")
            || ku == "TCL_LIBRARY"
            || ku == "TK_LIBRARY"
        {
            continue;
        }
        if ku == "PATH" {
            let filtered: Vec<&str> = v.split(';').filter(|p| !p.contains("_MEI")).collect();
            env_list.push((k, filtered.join(";")));
        } else {
            env_list.push((k, v));
        }
    }

    if let Some(up) = userprofile {
        let std_temp = PathBuf::from(&up).join("AppData").join("Local").join("Temp");
        if std_temp.is_dir() {
            let s = std_temp.to_string_lossy().to_string();
            env_list.retain(|(k, _)| {
                let ku = k.to_ascii_uppercase();
                ku != "TEMP" && ku != "TMP"
            });
            env_list.push(("TEMP".to_string(), s.clone()));
            env_list.push(("TMP".to_string(), s));
        }
    }

    env_list
}

pub fn robust_copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(parent) = dst.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut last_err = None;
    for i in 0..5 {
        if dst.exists() {
            let _ = fs::remove_file(dst);
        }
        match fs::copy(src, dst) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if i < 4 {
                    thread::sleep(Duration::from_millis(500 * (i as u64 + 1)));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "copy failed")))
}

pub fn robust_copy_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    let mut last_err = None;
    for i in 0..5 {
        if dst.exists() {
            let _ = fs::remove_dir_all(dst);
        }
        match copy_dir_recursive(src, dst) {
            Ok(_) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if i < 4 {
                    thread::sleep(Duration::from_millis(500 * (i as u64 + 1)));
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::new(std::io::ErrorKind::Other, "copy tree failed")))
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else {
            fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}

pub fn normalize_slashes(p: &str) -> String {
    p.replace('\\', "/")
}

pub fn remove_readonly_and_delete(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if path.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for e in entries.flatten() {
                let _ = remove_readonly_and_delete(&e.path());
            }
        }
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
        fs::remove_dir_all(path)
    } else {
        if let Ok(meta) = fs::metadata(path) {
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                let _ = fs::set_permissions(path, perms);
            }
        }
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_compare() {
        assert_eq!(parse_ver_tuple("Zalo-26.11.12"), vec![26, 11, 12]);
        assert!(is_new_version("2.1.5", "v2.1.6"));
        assert!(!is_new_version("2.1.6", "v2.1.6"));
        assert_eq!(compare_versions("26.11.12.3564", "26.11.12"), Ordering::Greater);
        assert_eq!(compare_versions("26.10.20", "26.11.12"), Ordering::Less);
    }

    #[test]
    fn test_config_parse() {
        let js = r#"module.exports = { version: "2.1.6", showCallHandlerConsole: false };"#;
        assert_eq!(extract_config_version(js).as_deref(), Some("2.1.6"));
        assert!(!extract_show_console(js));
    }
}
