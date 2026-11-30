use crate::paths::copy_dir_recursive;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub enum FilePayload {
    Bytes(Vec<u8>),
    FilePath(PathBuf),
}

enum PatchAction {
    Original { offset: u64, size: u64, ptr_key: String },
    OriginalUnpacked { rel_path: String },
    PatchedBytes { data: Vec<u8>, ptr_key: String },
    AddedUnpacked { src_path: PathBuf },
}

pub fn has_asar_integrity_protection(zalo_exe_path: &Path) -> bool {
    let marker: Vec<u8> = "ELECTRONASAR"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let Ok(mut f) = File::open(zalo_exe_path) else {
        return false;
    };
    let chunk_size = 4 * 1024 * 1024;
    let overlap = marker.len() + 16;
    let mut buf = vec![0u8; chunk_size];
    let mut window: Vec<u8> = Vec::with_capacity(chunk_size + overlap);
    let mut prev: Vec<u8> = Vec::new();

    loop {
        let Ok(n) = f.read(&mut buf) else {
            return false;
        };
        if n == 0 {
            break;
        }
        window.clear();
        window.extend_from_slice(&prev);
        window.extend_from_slice(&buf[..n]);
        if window.windows(marker.len()).any(|w| w == marker.as_slice()) {
            return true;
        }
        let start = n.saturating_sub(overlap);
        prev.clear();
        prev.extend_from_slice(&buf[start..n]);
    }
    false
}

pub fn is_valid_clean_asar(asar_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(asar_path) else {
        return false;
    };
    if meta.len() < 1024 * 1024 {
        return false;
    }
    let Ok(mut f) = File::open(asar_path) else {
        return false;
    };
    let mut hdr_prefix = [0u8; 16];
    if f.read_exact(&mut hdr_prefix).is_err() {
        return false;
    }
    let magic = u32::from_le_bytes(hdr_prefix[0..4].try_into().unwrap());
    if magic != 4 {
        return false;
    }
    let json_size = u32::from_le_bytes(hdr_prefix[12..16].try_into().unwrap()) as usize;
    if json_size == 0 || json_size > 50 * 1024 * 1024 {
        return false;
    }
    let mut json_buf = vec![0u8; json_size];
    if f.read_exact(&mut json_buf).is_err() {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<Value>(&json_buf) else {
        return false;
    };
    let Some(files) = val.get("files").and_then(|v| v.as_object()) else {
        return false;
    };
    files.contains_key("main-dist") && files.contains_key("bootstrap.js")
}

pub fn read_file_from_asar(asar_path: &Path, target_rel_path: &str) -> Option<Vec<u8>> {
    let mut f = File::open(asar_path).ok()?;
    let mut hdr_prefix = [0u8; 16];
    f.read_exact(&mut hdr_prefix).ok()?;
    let json_size = u32::from_le_bytes(hdr_prefix[12..16].try_into().ok()?) as usize;
    if json_size == 0 || json_size > 50 * 1024 * 1024 {
        return None;
    }
    let mut json_buf = vec![0u8; json_size];
    f.read_exact(&mut json_buf).ok()?;
    let header: Value = serde_json::from_slice(&json_buf).ok()?;
    let header_size = (json_size + 8 + 3) & !3;
    let base_offset = 8 + header_size as u64;

    let clean = target_rel_path.replace('\\', "/");
    let mut node = &header;
    for part in clean.split('/').filter(|p| !p.is_empty()) {
        node = node.get("files")?.get(part)?;
    }

    let offset_val = node.get("offset")?;
    let offset: u64 = match offset_val {
        Value::String(s) => s.parse().ok()?,
        Value::Number(n) => n.as_u64()?,
        _ => return None,
    };
    let size = node.get("size")?.as_u64()? as usize;
    f.seek(SeekFrom::Start(base_offset + offset)).ok()?;
    let mut out = vec![0u8; size];
    f.read_exact(&mut out).ok()?;
    Some(out)
}

pub fn backup_original_asar(resources_dir: &Path) -> std::io::Result<()> {
    let active_asar = resources_dir.join("app.asar");
    let backup_asar = resources_dir.join("app.asar.bak");
    let active_unpacked = resources_dir.join("app.asar.unpacked");
    let backup_unpacked = resources_dir.join("app.asar.bak.unpacked");

    if !backup_asar.exists() && active_asar.exists() {
        fs::copy(&active_asar, &backup_asar)?;
    }
    if !backup_unpacked.exists() && active_unpacked.exists() {
        let _ = copy_dir_recursive(&active_unpacked, &backup_unpacked);
    }
    Ok(())
}

fn is_unpacked_ext(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    lower.ends_with(".node") || lower.ends_with(".dll") || lower.ends_with(".exe")
}

fn set_node_offset(header: &mut Value, rel_path: &str, new_offset: u64) {
    let mut node = header;
    for part in rel_path.split('/').filter(|p| !p.is_empty()) {
        if let Some(files) = node.get_mut("files").and_then(|v| v.as_object_mut()) {
            if let Some(child) = files.get_mut(part) {
                node = child;
            } else {
                return;
            }
        } else {
            return;
        }
    }
    if let Some(obj) = node.as_object_mut() {
        obj.insert("offset".to_string(), Value::String(new_offset.to_string()));
    }
}

pub fn stream_patch_asar(
    orig_asar: &Path,
    new_asar: &Path,
    files_to_patch: &HashMap<String, Vec<u8>>,
    files_to_add: &HashMap<String, FilePayload>,
) -> Result<(), String> {
    let orig_unpacked = PathBuf::from(format!("{}.unpacked", orig_asar.display()));
    let new_unpacked = PathBuf::from(format!("{}.unpacked", new_asar.display()));

    if new_unpacked.exists() {
        let _ = fs::remove_dir_all(&new_unpacked);
    }
    fs::create_dir_all(&new_unpacked).map_err(|e| format!("mkdir unpacked: {e}"))?;

    let mut f_in = BufReader::new(File::open(orig_asar).map_err(|e| format!("open orig: {e}"))?);
    let mut hdr_prefix = [0u8; 16];
    f_in.read_exact(&mut hdr_prefix).map_err(|e| format!("read header: {e}"))?;
    let json_size = u32::from_le_bytes(hdr_prefix[12..16].try_into().unwrap()) as usize;
    let mut json_buf = vec![0u8; json_size];
    f_in.read_exact(&mut json_buf).map_err(|e| format!("read json: {e}"))?;

    let mut header: Value =
        serde_json::from_slice(&json_buf).map_err(|e| format!("parse asar json: {e}"))?;
    let orig_header_size = (json_size + 8 + 3) & !3;
    let orig_base_offset = 8 + orig_header_size as u64;

    let mut remaining_add: HashMap<String, FilePayload> = files_to_add.clone();
    let mut actions: Vec<PatchAction> = Vec::new();

    fn walk_node(
        node: &mut Value,
        cur_path: &str,
        files_to_patch: &HashMap<String, Vec<u8>>,
        remaining_add: &mut HashMap<String, FilePayload>,
        actions: &mut Vec<PatchAction>,
    ) -> Result<(), String> {
        let has_files = node.get("files").and_then(|v| v.as_object()).is_some();
        if has_files {
            if let Some(map) = node.get_mut("files").and_then(|v| v.as_object_mut()) {
                let keys: Vec<String> = map.keys().cloned().collect();
                for name in keys {
                    if let Some(child) = map.get_mut(&name) {
                        let next_path = if cur_path.is_empty() {
                            name.clone()
                        } else {
                            format!("{cur_path}/{name}")
                        };
                        walk_node(child, &next_path, files_to_patch, remaining_add, actions)?;
                    }
                }
            }
            return Ok(());
        }

        let rel_path = cur_path.replace('\\', "/");
        let obj = node.as_object_mut().ok_or("invalid node")?;

        if let Some(patched) = files_to_patch.get(&rel_path) {
            obj.insert("size".to_string(), Value::from(patched.len() as u64));
            obj.remove("integrity");
            obj.remove("unpacked");
            actions.push(PatchAction::PatchedBytes {
                data: patched.clone(),
                ptr_key: rel_path,
            });
        } else if let Some(payload) = remaining_add.remove(&rel_path) {
            obj.remove("integrity");
            match payload {
                FilePayload::FilePath(p) if is_unpacked_ext(&rel_path) => {
                    let sz = fs::metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?.len();
                    obj.insert("unpacked".to_string(), Value::Bool(true));
                    obj.insert("size".to_string(), Value::from(sz));
                    obj.remove("offset");
                    actions.push(PatchAction::AddedUnpacked { src_path: p });
                }
                FilePayload::FilePath(p) => {
                    let bytes = fs::read(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
                    obj.insert("size".to_string(), Value::from(bytes.len() as u64));
                    obj.remove("unpacked");
                    actions.push(PatchAction::PatchedBytes {
                        data: bytes,
                        ptr_key: rel_path,
                    });
                }
                FilePayload::Bytes(bytes) => {
                    obj.insert("size".to_string(), Value::from(bytes.len() as u64));
                    obj.remove("unpacked");
                    actions.push(PatchAction::PatchedBytes {
                        data: bytes,
                        ptr_key: rel_path,
                    });
                }
            }
        } else if obj.get("unpacked").and_then(|v| v.as_bool()) == Some(true) {
            actions.push(PatchAction::OriginalUnpacked { rel_path });
        } else {
            let off: u64 = match obj.get("offset") {
                Some(Value::String(s)) => s.parse().unwrap_or(0),
                Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
                _ => 0,
            };
            let sz = obj.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            actions.push(PatchAction::Original {
                offset: off,
                size: sz,
                ptr_key: rel_path,
            });
        }
        Ok(())
    }

    walk_node(&mut header, "", files_to_patch, &mut remaining_add, &mut actions)?;

    // Add remaining new files into header tree
    let mut keys_to_add: Vec<String> = remaining_add.keys().cloned().collect();
    keys_to_add.sort();
    for rel_path in keys_to_add {
        let payload = remaining_add.remove(&rel_path).unwrap();
        let parts: Vec<&str> = rel_path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut curr = &mut header;
        for part in &parts[..parts.len() - 1] {
            if curr.get("files").is_none() {
                curr.as_object_mut()
                    .unwrap()
                    .insert("files".to_string(), Value::Object(serde_json::Map::new()));
            }
            let files_map = curr.get_mut("files").unwrap().as_object_mut().unwrap();
            if !files_map.contains_key(*part) {
                let mut dir_obj = serde_json::Map::new();
                dir_obj.insert("files".to_string(), Value::Object(serde_json::Map::new()));
                files_map.insert((*part).to_string(), Value::Object(dir_obj));
            }
            curr = files_map.get_mut(*part).unwrap();
        }
        if curr.get("files").is_none() {
            curr.as_object_mut()
                .unwrap()
                .insert("files".to_string(), Value::Object(serde_json::Map::new()));
        }
        let fname = parts[parts.len() - 1];
        let mut node_obj = serde_json::Map::new();
        match payload {
            FilePayload::FilePath(p) if is_unpacked_ext(&rel_path) => {
                let sz = fs::metadata(&p).map_err(|e| format!("stat {}: {e}", p.display()))?.len();
                node_obj.insert("unpacked".to_string(), Value::Bool(true));
                node_obj.insert("size".to_string(), Value::from(sz));
                actions.push(PatchAction::AddedUnpacked { src_path: p });
            }
            FilePayload::FilePath(p) => {
                let bytes = fs::read(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
                node_obj.insert("size".to_string(), Value::from(bytes.len() as u64));
                actions.push(PatchAction::PatchedBytes {
                    data: bytes,
                    ptr_key: rel_path.clone(),
                });
            }
            FilePayload::Bytes(bytes) => {
                node_obj.insert("size".to_string(), Value::from(bytes.len() as u64));
                actions.push(PatchAction::PatchedBytes {
                    data: bytes,
                    ptr_key: rel_path.clone(),
                });
            }
        }
        curr.get_mut("files")
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(fname.to_string(), Value::Object(node_obj));
    }

    // Two-pass without holding giant payload buffer in RAM:
    // Pass 1: copy unpacked files & compute offsets, write payload to a temp body or compute offsets first!
    // Computing offsets first only needs sizes, so we stream directly to new_asar with zero giant RAM buffer!
    let mut offset_cursor: u64 = 0;
    for act in &actions {
        match act {
            PatchAction::Original { size, ptr_key, .. } => {
                set_node_offset(&mut header, ptr_key, offset_cursor);
                offset_cursor += *size;
            }
            PatchAction::PatchedBytes { data, ptr_key } => {
                set_node_offset(&mut header, ptr_key, offset_cursor);
                offset_cursor += data.len() as u64;
            }
            PatchAction::OriginalUnpacked { .. } | PatchAction::AddedUnpacked { .. } => {}
        }
    }

    let mut new_json = serde_json::to_vec(&header).map_err(|e| format!("serialize json: {e}"))?;
    let new_json_size = new_json.len() as u32;
    let padding_size = (4 - (new_json.len() % 4)) % 4;
    new_json.resize(new_json.len() + padding_size, 0);
    let new_header_size = (new_json_size as usize + padding_size + 8) as u32;

    let mut f_out = BufWriter::new(File::create(new_asar).map_err(|e| format!("create new asar: {e}"))?);
    f_out.write_all(&4u32.to_le_bytes()).map_err(|e| e.to_string())?;
    f_out.write_all(&new_header_size.to_le_bytes()).map_err(|e| e.to_string())?;
    f_out.write_all(&(new_header_size - 4).to_le_bytes()).map_err(|e| e.to_string())?;
    f_out.write_all(&new_json_size.to_le_bytes()).map_err(|e| e.to_string())?;
    f_out.write_all(&new_json).map_err(|e| e.to_string())?;

    let mut copy_buf = vec![0u8; 256 * 1024];
    for act in actions {
        match act {
            PatchAction::OriginalUnpacked { rel_path } => {
                let src = orig_unpacked.join(rel_path.replace('/', "\\"));
                let dst = new_unpacked.join(rel_path.replace('/', "\\"));
                if src.exists() {
                    if let Some(p) = dst.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let _ = fs::copy(&src, &dst);
                }
            }
            PatchAction::AddedUnpacked { src_path } => {
                // Find relative name under new_unpacked by checking files_to_add
                for (k, v) in files_to_add {
                    if let FilePayload::FilePath(p) = v {
                        if p == &src_path {
                            let dst = new_unpacked.join(k.replace('/', "\\"));
                            if let Some(par) = dst.parent() {
                                let _ = fs::create_dir_all(par);
                            }
                            fs::copy(&src_path, &dst).map_err(|e| format!("copy unpacked: {e}"))?;
                            break;
                        }
                    }
                }
            }
            PatchAction::Original { offset, size, .. } => {
                f_in.seek(SeekFrom::Start(orig_base_offset + offset))
                    .map_err(|e| format!("seek orig: {e}"))?;
                let mut left = size as usize;
                while left > 0 {
                    let to_read = left.min(copy_buf.len());
                    f_in.read_exact(&mut copy_buf[..to_read])
                        .map_err(|e| format!("read orig data: {e}"))?;
                    f_out
                        .write_all(&copy_buf[..to_read])
                        .map_err(|e| format!("write new data: {e}"))?;
                    left -= to_read;
                }
            }
            PatchAction::PatchedBytes { data, .. } => {
                f_out
                    .write_all(&data)
                    .map_err(|e| format!("write patched data: {e}"))?;
            }
        }
    }
    f_out.flush().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_electronasar_marker_scan() {
        let dir = std::env::temp_dir().join("zablind_test_asar");
        let _ = fs::create_dir_all(&dir);
        let p_locked = dir.join("locked.exe");
        let mut data = vec![0u8; 4096];
        let marker: Vec<u8> = "ELECTRONASAR".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        data.extend_from_slice(&marker);
        data.extend_from_slice(&[0u8; 512]);
        fs::write(&p_locked, &data).unwrap();
        assert!(has_asar_integrity_protection(&p_locked));

        let p_clean = dir.join("clean.exe");
        fs::write(&p_clean, vec![0x4Du8, 0x5A, 0x90, 0x00]).unwrap();
        assert!(!has_asar_integrity_protection(&p_clean));
        let _ = fs::remove_dir_all(&dir);
    }
}
