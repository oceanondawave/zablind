use crate::paths::{from_wide, get_clean_env, to_wide};
use std::collections::HashSet;
use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, STILL_ACTIVE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, SetProcessWorkingSetSize,
    PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_QUOTA, PROCESS_TERMINATE, PROCESS_VM_READ,
};

const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone)]
pub struct ProcEntry {
    pub pid: u32,
    pub parent_pid: u32,
    pub name_lower: String,
}

pub fn list_processes() -> Vec<ProcEntry> {
    let mut out = Vec::new();
    unsafe {
        let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) => h,
            Err(_) => return out,
        };
        if snap.is_invalid() {
            return out;
        }
        let mut pe: PROCESSENTRY32W = std::mem::zeroed();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let name_lower = from_wide(&pe.szExeFile).to_ascii_lowercase();
                out.push(ProcEntry {
                    pid: pe.th32ProcessID,
                    parent_pid: pe.th32ParentProcessID,
                    name_lower,
                });
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn find_pids_by_name(name_lower: &str) -> Vec<u32> {
    let target = name_lower.to_ascii_lowercase();
    list_processes()
        .into_iter()
        .filter(|p| p.name_lower == target)
        .map(|p| p.pid)
        .collect()
}

pub fn is_process_running(targets_lower: &[&str]) -> bool {
    let procs = list_processes();
    for p in procs {
        for &t in targets_lower {
            if p.name_lower == t {
                return true;
            }
        }
    }
    false
}

pub fn is_pid_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code).is_ok() && code == STILL_ACTIVE.0 as u32;
        let _ = CloseHandle(h);
        ok
    }
}

pub fn kill_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = windows::Win32::System::Threading::TerminateProcess(h, 0).is_ok();
        let _ = CloseHandle(h);
        ok
    }
}

pub fn kill_processes_by_name(targets_lower: &[&str], exclude_pids: &[u32]) -> bool {
    let procs = list_processes();
    let mut killed = false;
    for p in procs {
        if exclude_pids.contains(&p.pid) {
            continue;
        }
        if targets_lower.iter().any(|&t| p.name_lower == t) {
            if kill_pid(p.pid) {
                killed = true;
            }
        }
    }
    killed
}

pub fn kill_zalo_processes() {
    let targets = ["zalo.exe", "zaloexecutable.exe", "zalocall.exe", "zalocap.exe"];
    if kill_processes_by_name(&targets, &[]) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if !is_process_running(&targets) {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        thread::sleep(Duration::from_millis(300));
    }
}

pub fn stop_zalo_and_handler_processes() {
    let targets = [
        "zalo.exe",
        "zaloexecutable.exe",
        "zalocall.exe",
        "zalocap.exe",
        "zablindcallhandler.exe",
        "zablindcallhandler_x86.exe",
    ];
    let self_pid = std::process::id();
    kill_processes_by_name(&targets, &[self_pid]);
}

pub fn get_child_pids_recursive(root_pids: &[u32]) -> HashSet<u32> {
    let mut result: HashSet<u32> = root_pids.iter().copied().filter(|&p| p != 0).collect();
    if result.is_empty() {
        return result;
    }
    let procs = list_processes();
    let mut added = true;
    while added {
        added = false;
        for p in &procs {
            if p.parent_pid != 0 && result.contains(&p.parent_pid) && !result.contains(&p.pid) {
                result.insert(p.pid);
                added = true;
            }
        }
    }
    result
}

pub fn get_process_image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if ok && len > 0 {
            Some(String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            None
        }
    }
}

#[repr(C)]
struct ProcessBasicInformation {
    reserved1: *mut c_void,
    peb_base_address: *mut c_void,
    reserved2: [*mut c_void; 2],
    unique_process_id: usize,
    reserved3: *mut c_void,
}

#[repr(C)]
struct UnicodeString64 {
    length: u16,
    maximum_length: u16,
    _pad: u32,
    buffer: u64,
}

pub fn get_process_cmdline(pid: u32) -> Option<String> {
    type NtQueryInfoFn = unsafe extern "system" fn(
        HANDLE,
        u32,
        *mut c_void,
        u32,
        *mut u32,
    ) -> i32;

    unsafe {
        let ntdll: HMODULE = GetModuleHandleW(PCWSTR(to_wide("ntdll.dll").as_ptr())).ok()?;
        let proc_addr = GetProcAddress(ntdll, windows::core::PCSTR(b"NtQueryInformationProcess\0".as_ptr()))?;
        let nt_query: NtQueryInfoFn = std::mem::transmute(proc_addr);

        let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).ok()?;
        let mut pbi: ProcessBasicInformation = std::mem::zeroed();
        let mut ret_len: u32 = 0;
        let status = nt_query(
            h,
            0, // ProcessBasicInformation
            &mut pbi as *mut _ as *mut c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            &mut ret_len,
        );
        if status != 0 || pbi.peb_base_address.is_null() {
            let _ = CloseHandle(h);
            return None;
        }

        // In 64-bit PEB, ProcessParameters pointer is at offset 0x20
        let mut proc_params_ptr: u64 = 0;
        let mut read_bytes: usize = 0;
        if ReadProcessMemory(
            h,
            (pbi.peb_base_address as usize + 0x20) as *const c_void,
            &mut proc_params_ptr as *mut _ as *mut c_void,
            std::mem::size_of::<u64>(),
            Some(&mut read_bytes),
        )
        .is_err()
            || proc_params_ptr == 0
        {
            let _ = CloseHandle(h);
            return None;
        }

        // In 64-bit RTL_USER_PROCESS_PARAMETERS, CommandLine UNICODE_STRING is at offset 0x70
        let mut cmd_str: UnicodeString64 = std::mem::zeroed();
        if ReadProcessMemory(
            h,
            (proc_params_ptr as usize + 0x70) as *const c_void,
            &mut cmd_str as *mut _ as *mut c_void,
            std::mem::size_of::<UnicodeString64>(),
            Some(&mut read_bytes),
        )
        .is_err()
            || cmd_str.length == 0
            || cmd_str.buffer == 0
        {
            let _ = CloseHandle(h);
            return None;
        }

        let char_count = (cmd_str.length as usize / 2).min(16384);
        let mut wide_buf = vec![0u16; char_count];
        let ok = ReadProcessMemory(
            h,
            cmd_str.buffer as *const c_void,
            wide_buf.as_mut_ptr() as *mut c_void,
            char_count * 2,
            Some(&mut read_bytes),
        )
        .is_ok();
        let _ = CloseHandle(h);
        if ok {
            Some(String::from_utf16_lossy(&wide_buf))
        } else {
            None
        }
    }
}

pub fn trim_working_set(pids: &[u32]) {
    unsafe {
        for &pid in pids {
            if let Ok(h) = OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            ) {
                let _ = SetProcessWorkingSetSize(h, usize::MAX, usize::MAX);
                let _ = CloseHandle(h);
            }
        }
    }
}

pub fn start_zalo_unelevated(zalo_path: &Path, cwd: &Path) {
    let env_vars = get_clean_env();
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(zalo_path)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .env_clear();
    for (k, v) in &env_vars {
        cmd.env(k, v);
    }
    if cmd.spawn().is_err() {
        let mut fallback = Command::new(zalo_path);
        fallback
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .env_clear();
        for (k, v) in &env_vars {
            fallback.env(k, v);
        }
        let _ = fallback.spawn();
    }
}

pub fn remove_legacy_startup_reg() {
    unsafe {
        let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let val_name = to_wide("ZablindCallHandler");
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_list_and_self_cmdline() {
        let pid = std::process::id();
        assert!(is_pid_running(pid));
        let procs = list_processes();
        assert!(!procs.is_empty());
        assert!(get_process_image_path(pid).is_some());
        assert!(get_process_cmdline(pid).is_some());
    }
}
