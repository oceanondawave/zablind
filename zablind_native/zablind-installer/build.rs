include!("../assets/ico_rsrc.rs");

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn extract_version(js: &str) -> String {
    if let Some(idx) = js.find("version") {
        let rest = &js[idx + 7..];
        if let Some(colon) = rest.find(':') {
            let after = rest[colon + 1..].trim_start();
            if let Some(q) = after.chars().next() {
                if q == '"' || q == '\'' {
                    if let Some(end) = after[1..].find(q) {
                        return after[1..1 + end].to_string();
                    }
                }
            }
        }
    }
    "2.1.6".to_string()
}

fn collect_zablind_dir(dir: &Path, base: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name == "__pycache__" || name.ends_with(".pyc") || name.ends_with(".tmp") {
            continue;
        }
        if p.is_dir() {
            collect_zablind_dir(&p, base, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(base) {
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if rel_slash.eq_ignore_ascii_case("bin/ZablindCallHandler.exe") {
                    continue;
                }
                out.push((format!("zablind/{rel_slash}"), p));
            }
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();

    let call_exe = repo_root.join("zablind_call").join("ZablindCallHandler.exe");
    let preload = repo_root.join("zablind_main").join("preload-wrapper.js");
    let popup = repo_root.join("zablind_main").join("html").join("popup-viewer.html");
    let zablind_dir = repo_root.join("zablind_main").join("zablind");
    let config_js = zablind_dir.join("config.js");
    let icon_path = manifest_dir.parent().unwrap().join("assets").join("favicon.ico");

    println!("cargo:rerun-if-changed={}", call_exe.display());
    println!("cargo:rerun-if-changed={}", preload.display());
    println!("cargo:rerun-if-changed={}", popup.display());
    println!("cargo:rerun-if-changed={}", zablind_dir.display());
    println!("cargo:rerun-if-changed={}", icon_path.display());

    let ver = fs::read_to_string(&config_js)
        .map(|t| extract_version(&t))
        .unwrap_or_else(|_| "2.1.6".to_string());

    let mut assets: Vec<(String, PathBuf)> = Vec::new();
    collect_zablind_dir(&zablind_dir, &zablind_dir, &mut assets);
    for (_, p) in &assets {
        println!("cargo:rerun-if-changed={}", p.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    if icon_path.is_file() {
        let obj_path = out_dir.join("zablind_icon.o");
        match emit_ico_rsrc_obj(&icon_path, &obj_path) {
            Ok(()) => println!(
                "cargo:rustc-link-arg-bin=zablind-installer={}",
                obj_path.display()
            ),
            Err(e) => println!("cargo:warning=icon resource failed: {e}"),
        }
    }
    let dest = out_dir.join("bundled_assets.rs");

    let mut code = String::new();
    code.push_str(&format!("pub const ZABLIND_VERSION: &str = {ver:?};\n"));
    if call_exe.is_file() {
        let p = call_exe.to_string_lossy().replace('\\', "\\\\");
        code.push_str(&format!(
            "pub const CALL_HANDLER_EXE: &[u8] = include_bytes!(\"{p}\");\n"
        ));
    } else {
        code.push_str("pub const CALL_HANDLER_EXE: &[u8] = b\"\";\n");
    }
    let preload_p = preload.to_string_lossy().replace('\\', "\\\\");
    let popup_p = popup.to_string_lossy().replace('\\', "\\\\");
    code.push_str(&format!(
        "pub const PRELOAD_WRAPPER_JS: &[u8] = include_bytes!(\"{preload_p}\");\n"
    ));
    code.push_str(&format!(
        "pub const POPUP_VIEWER_HTML: &[u8] = include_bytes!(\"{popup_p}\");\n"
    ));

    if icon_path.is_file() {
        let ico_p = icon_path.to_string_lossy().replace('\\', "\\\\");
        code.push_str(&format!("pub const FAVICON_ICO: &[u8] = include_bytes!(\"{ico_p}\");\n"));
    } else {
        code.push_str("pub const FAVICON_ICO: &[u8] = b\"\";\n");
    }

    code.push_str("pub const ZABLIND_TREE_FILES: &[(&str, &[u8])] = &[\n");
    for (rel, path) in &assets {
        let abs = path.to_string_lossy().replace('\\', "\\\\");
        code.push_str(&format!("    ({rel:?}, include_bytes!(\"{abs}\")),\n"));
    }
    code.push_str("];\n");

    fs::write(dest, code).unwrap();
}
